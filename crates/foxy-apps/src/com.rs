//! Late-bound COM automation through `IDispatch`: members are looked up by name at run time, so Office's type
//! libraries are not needed to build Foxy and any Office version works.
//!
//! Calls go to Office in another process. When Office is busy (a cell being edited, a modal dialog) it rejects
//! calls; a rejected call never ran, so it is retried for a short while before giving up with a plain message.

use std::cell::Cell;
use std::ffi::c_void;
use std::fmt;
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use windows::Win32::Foundation::{
    DISP_E_MEMBERNOTFOUND, DISP_E_PARAMNOTFOUND, DISP_E_UNKNOWNNAME, HWND, LPARAM,
    RPC_E_CALL_REJECTED, RPC_E_SERVERCALL_RETRYLATER, VARIANT_BOOL, VARIANT_FALSE, VARIANT_TRUE,
};
use windows::Win32::System::Com::{
    CLSCTX, CLSCTX_LOCAL_SERVER, CLSIDFromProgID, COINIT_MULTITHREADED, CoCreateInstance,
    CoInitializeEx, DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPPARAMS,
    EXCEPINFO, IDispatch, SAFEARRAY, SAFEARRAYBOUND,
};
use windows::Win32::System::Ole::{
    DISPID_PROPERTYPUT, GetActiveObject, SafeArrayCreate, SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound,
    SafeArrayGetUBound, SafeArrayGetVartype, SafeArrayPutElement,
};
use windows::Win32::System::Variant::{
    VAR_CHANGE_FLAGS, VARENUM, VARIANT, VARIANT_0_0_0, VT_ARRAY, VT_BOOL, VT_BSTR, VT_BYREF, VT_DATE, VT_DISPATCH,
    VT_EMPTY, VT_ERROR, VT_I4, VT_NULL, VT_R8, VT_UNKNOWN, VT_VARIANT, VariantChangeTypeEx, VariantClear,
};
use windows::Win32::UI::Accessibility::AccessibleObjectFromWindow;
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, FindWindowW, GetClassNameW, OBJID_NATIVEOM};
use windows::core::{BOOL, BSTR, GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR};

/// Names and numbers are exchanged in US English, so formulas use `,` and `.` whatever the user's locale.
const LCID_EN_US: u32 = 0x0409;
/// Dates are shown the way the user reads them (LOCALE_USER_DEFAULT).
const LCID_USER: u32 = 0x0400;
/// How long a call rejected by a busy app is retried.
const BUSY_WAIT: Duration = Duration::from_secs(5);
/// Excel's "application is busy" (VBA_E_IGNORE).
const VBA_E_IGNORE: HRESULT = HRESULT(0x800A_C472_u32 as i32);

thread_local! {
    static COM_READY: Cell<bool> = const { Cell::new(false) };
}

/// Make sure COM is initialised on this thread (multithreaded apartment), like foxy-eyes does. A thread that
/// already chose a single-threaded apartment keeps it; COM is never uninitialised.
pub(crate) fn ensure_com() {
    COM_READY.with(|ready| {
        if !ready.get() {
            // SAFETY: plain COM initialisation of the calling thread; any result is acceptable (see above).
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            ready.set(true);
        }
    });
}

/// A plain value read from an app: a cell, a property.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Empty,
    Bool(bool),
    Number(f64),
    Text(String),
    /// An Excel error value such as `#DIV/0!`.
    Error(String),
}

impl Value {
    pub fn is_empty(&self) -> bool {
        matches!(self, Value::Empty) || matches!(self, Value::Text(t) if t.is_empty())
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Empty => Ok(()),
            Value::Bool(b) => f.write_str(if *b { "TRUE" } else { "FALSE" }),
            Value::Number(x) => f.write_str(&number(*x)),
            Value::Text(t) | Value::Error(t) => f.write_str(t),
        }
    }
}

/// A number the way a spreadsheet shows it: `3`, `0.3` (not `0.30000000000000004`), `-1.25`.
pub(crate) fn number(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        return format!("{}", x as i64);
    }
    let s = format!("{x:.10}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

/// Excel's error values arrive as VT_ERROR with the code in the low word.
fn excel_error(scode: i32) -> String {
    match scode & 0xFFFF {
        2000 => "#NULL!",
        2007 => "#DIV/0!",
        2015 => "#VALUE!",
        2023 => "#REF!",
        2029 => "#NAME?",
        2036 => "#NUM!",
        2042 => "#N/A",
        2043 => "#GETTING_DATA",
        2045 => "#SPILL!",
        2047 => "#BLOCKED!",
        2050 => "#CALC!",
        _ => "#ERROR",
    }
    .into()
}

/// An owned VARIANT, cleared (strings freed, objects released, arrays destroyed) when dropped.
#[repr(transparent)]
pub(crate) struct Var(VARIANT);

impl Drop for Var {
    fn drop(&mut self) {
        // SAFETY: the VARIANT is always initialised (zeroed = VT_EMPTY or filled by a constructor or COM).
        let _ = unsafe { VariantClear(&mut self.0) };
    }
}

impl Var {
    pub fn empty() -> Var {
        Var(VARIANT::default())
    }

    fn new(vt: VARENUM, fill: impl FnOnce(&mut VARIANT_0_0_0)) -> Var {
        let mut v = VARIANT::default();
        // SAFETY: the tag and the matching union member are written together, before anyone reads them.
        unsafe {
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = vt;
            fill(&mut inner.Anonymous);
        }
        Var(v)
    }

    pub fn str(s: &str) -> Var {
        Var::new(VT_BSTR, |a| a.bstrVal = ManuallyDrop::new(BSTR::from(s)))
    }

    pub fn num(x: f64) -> Var {
        Var::new(VT_R8, |a| a.dblVal = x)
    }

    pub fn int(x: i32) -> Var {
        Var::new(VT_I4, |a| a.lVal = x)
    }

    pub fn bool(b: bool) -> Var {
        Var::new(VT_BOOL, |a| a.boolVal = if b { VARIANT_TRUE } else { VARIANT_FALSE })
    }

    /// An optional argument left out, so arguments after it can be given by position.
    pub fn missing() -> Var {
        Var::new(VT_ERROR, |a| a.scode = DISP_E_PARAMNOTFOUND.0)
    }

    pub fn of(obj: &Dispatch) -> Var {
        Var::new(VT_DISPATCH, |a| a.pdispVal = ManuallyDrop::new(Some(obj.0.clone())))
    }

    /// A 1-based 2D array of values (rows × columns), the shape Excel's `Range.Value` and `Range.Formula` take.
    /// Short rows are padded with empty cells.
    pub fn grid(rows: &[Vec<Var>]) -> Result<Var> {
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if rows.is_empty() || cols == 0 {
            bail!("no values to write");
        }
        let bounds = [
            SAFEARRAYBOUND { cElements: rows.len() as u32, lLbound: 1 },
            SAFEARRAYBOUND { cElements: cols as u32, lLbound: 1 },
        ];
        // SAFETY: two valid bounds for a two-dimensional array of VARIANTs.
        let psa = unsafe { SafeArrayCreate(VT_VARIANT, 2, bounds.as_ptr()) };
        if psa.is_null() {
            bail!("out of memory for {} × {cols} values", rows.len());
        }
        // From here the array belongs to `out` and is destroyed with it, also on an early return.
        let out = Var::new(VARENUM(VT_ARRAY.0 | VT_VARIANT.0), |a| a.parray = psa);
        for (r, row) in rows.iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                let index = [r as i32 + 1, c as i32 + 1];
                // SAFETY: indexes are inside the bounds above; the array copies the VARIANT.
                unsafe { SafeArrayPutElement(psa, index.as_ptr(), (&v.0 as *const VARIANT).cast()) }?;
            }
        }
        Ok(out)
    }

    fn vt(&self) -> VARENUM {
        // SAFETY: reading the tag of an initialised VARIANT.
        unsafe { self.0.Anonymous.Anonymous.vt }
    }

    fn member(&self) -> &VARIANT_0_0_0 {
        // SAFETY: the union is only read through the member that `vt` names (checked by every caller).
        unsafe { &self.0.Anonymous.Anonymous.Anonymous }
    }

    /// Converted copy, e.g. to VT_R8 or VT_BSTR; None when the value can't be converted.
    fn changed(&self, vt: VARENUM, lcid: u32) -> Option<Var> {
        let mut out = Var::empty();
        // SAFETY: both VARIANTs are initialised; the copy is owned by `out`.
        unsafe { VariantChangeTypeEx(&mut out.0, &self.0, lcid, VAR_CHANGE_FLAGS(0), vt) }.ok()?;
        Some(out)
    }

    /// The value as plain data. Objects and arrays are described, not expanded (see [`Var::rows`]).
    pub fn value(&self) -> Value {
        let vt = self.vt();
        if vt.0 & VT_ARRAY.0 != 0 {
            return Value::Text("<array>".into());
        }
        // SAFETY (all union reads below): the member read matches the tag `vt`.
        match vt {
            VT_EMPTY | VT_NULL => Value::Empty,
            VT_BSTR => Value::Text(unsafe { String::from_utf16_lossy(&self.member().bstrVal) }),
            VT_BOOL => Value::Bool(unsafe { self.member().boolVal } != VARIANT_BOOL(0)),
            VT_ERROR => Value::Error(excel_error(unsafe { self.member().scode })),
            VT_DISPATCH | VT_UNKNOWN => Value::Text("<object>".into()),
            VT_DATE => self.changed(VT_BSTR, LCID_USER).map_or(Value::Empty, |v| v.value()),
            _ => match self.changed(VT_R8, LCID_EN_US) {
                Some(n) => Value::Number(unsafe { n.member().dblVal }),
                None => self.changed(VT_BSTR, LCID_USER).map_or(Value::Empty, |v| v.value()),
            },
        }
    }

    pub fn text(&self) -> String {
        self.value().to_string()
    }

    pub fn number(&self) -> Option<f64> {
        match self.value() {
            Value::Number(x) => Some(x),
            Value::Bool(b) => Some(if b { -1.0 } else { 0.0 }),
            _ => None,
        }
    }

    pub fn truthy(&self) -> bool {
        match self.value() {
            Value::Bool(b) => b,
            Value::Number(x) => x != 0.0,
            _ => false,
        }
    }

    pub fn into_object(self) -> Result<Dispatch> {
        if self.vt() != VT_DISPATCH {
            bail!("expected an object, got {}", self.value());
        }
        // SAFETY: the tag says the member is an IDispatch pointer; cloning adds a reference we own.
        let obj = unsafe { (*self.member().pdispVal).clone() };
        obj.map(Dispatch).ok_or_else(|| anyhow!("the app returned no object"))
    }

    /// A single value as one cell, or a 1D / 2D array of VARIANTs as rows of cells.
    pub fn rows(&self) -> Result<Vec<Vec<Value>>> {
        let vt = self.vt();
        if vt.0 & VT_ARRAY.0 == 0 {
            return Ok(vec![vec![self.value()]]);
        }
        // SAFETY: the tag says the member is an array (or a pointer to one when VT_BYREF).
        let psa: *mut SAFEARRAY =
            unsafe { if vt.0 & VT_BYREF.0 != 0 { *self.member().pparray } else { self.member().parray } };
        if psa.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: `psa` is a valid array owned by this VARIANT for the whole function.
        unsafe {
            if SafeArrayGetVartype(psa)? != VT_VARIANT {
                bail!("unsupported array type");
            }
            let read = |index: &[i32]| -> Result<Value> {
                let mut v = Var::empty();
                SafeArrayGetElement(psa, index.as_ptr(), (&mut v.0 as *mut VARIANT).cast::<c_void>())?;
                Ok(v.value())
            };
            match SafeArrayGetDim(psa) {
                1 => {
                    let (lo, hi) = (SafeArrayGetLBound(psa, 1)?, SafeArrayGetUBound(psa, 1)?);
                    Ok(vec![(lo..=hi).map(|i| read(&[i])).collect::<Result<_>>()?])
                }
                2 => {
                    let (r0, r1) = (SafeArrayGetLBound(psa, 1)?, SafeArrayGetUBound(psa, 1)?);
                    let (c0, c1) = (SafeArrayGetLBound(psa, 2)?, SafeArrayGetUBound(psa, 2)?);
                    (r0..=r1).map(|r| (c0..=c1).map(|c| read(&[r, c])).collect()).collect()
                }
                n => bail!("unsupported {n}-dimensional array"),
            }
        }
    }
}

/// A late-bound automation object (Excel's Application, a Workbook, a Range…).
#[derive(Clone)]
pub(crate) struct Dispatch(IDispatch);

impl Dispatch {
    /// Create an object by ProgID in any server type (tests use in-process ones such as Scripting.Dictionary).
    #[cfg(test)]
    pub fn create(progid: &str) -> Result<Dispatch> {
        create(&clsid(progid).ok_or_else(|| anyhow!("{progid} is not registered"))?, windows::Win32::System::Com::CLSCTX_ALL)
    }

    fn id(&self, name: &str) -> Result<i32> {
        let wide = HSTRING::from(name);
        let names = [PCWSTR(wide.as_ptr())];
        let mut id = 0;
        // SAFETY: one name in, one id out.
        retry_busy(|| unsafe { self.0.GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), 1, LCID_EN_US, &mut id) })
            .map_err(|e| {
                if e.code() == DISP_E_UNKNOWNNAME { anyhow!("no member named {name}") } else { anyhow!("{name}: {}", e.message()) }
            })?;
        Ok(id)
    }

    /// One IDispatch call. For a property put the last argument is the new value.
    fn invoke(&self, name: &str, flags: DISPATCH_FLAGS, mut args: Vec<Var>) -> Result<Var> {
        let id = self.id(name)?;
        // IDispatch takes arguments last-first; a put's value goes first, named DISPID_PROPERTYPUT.
        args.reverse();
        let put = flags == DISPATCH_PROPERTYPUT;
        let mut named = DISPID_PROPERTYPUT;
        let params = DISPPARAMS {
            rgvarg: args.as_mut_ptr().cast::<VARIANT>(),
            rgdispidNamedArgs: if put { &mut named } else { std::ptr::null_mut() },
            cArgs: args.len() as u32,
            cNamedArgs: u32::from(put),
        };
        let started = Instant::now();
        loop {
            let mut result = Var::empty();
            let mut info = EXCEPINFO::default();
            let out = if put { None } else { Some(&mut result.0 as *mut VARIANT) };
            // SAFETY: `params` points at `args` and `named`, which outlive the call; out-pointers are valid.
            let r = unsafe { self.0.Invoke(id, &GUID::zeroed(), LCID_EN_US, flags, &params, out, Some(&mut info), None) };
            let detail = exception_text(&mut info);
            match r {
                Ok(()) => return Ok(result),
                Err(e) if is_busy(e.code()) && started.elapsed() < BUSY_WAIT => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) if is_busy(e.code()) => {
                    bail!("{name}: the app is busy (a cell is being edited or a dialog is open; press Esc or close it)")
                }
                Err(e) if e.code() == DISP_E_MEMBERNOTFOUND => bail!("{name}: not available here"),
                Err(e) => bail!("{name}: {}", detail.filter(|d| !d.is_empty()).unwrap_or_else(|| e.message())),
            }
        }
    }

    /// Read a property.
    pub fn get(&self, name: &str) -> Result<Var> {
        self.invoke(name, DISPATCH_PROPERTYGET, Vec::new())
    }

    /// Read a property that takes arguments (`Range("A1")`, `Item(1)`).
    pub fn get_with(&self, name: &str, args: Vec<Var>) -> Result<Var> {
        self.invoke(name, DISPATCH_PROPERTYGET, args)
    }

    pub fn put(&self, name: &str, value: Var) -> Result<()> {
        self.invoke(name, DISPATCH_PROPERTYPUT, vec![value]).map(drop)
    }

    /// Call a method (also accepted for properties, as VBScript does).
    pub fn call(&self, name: &str, args: Vec<Var>) -> Result<Var> {
        self.invoke(name, DISPATCH_FLAGS(DISPATCH_METHOD.0 | DISPATCH_PROPERTYGET.0), args)
    }

    pub fn obj(&self, name: &str) -> Result<Dispatch> {
        self.get(name)?.into_object()
    }

    pub fn obj_with(&self, name: &str, args: Vec<Var>) -> Result<Dispatch> {
        self.get_with(name, args)?.into_object()
    }

    pub fn text(&self, name: &str) -> Result<String> {
        Ok(self.get(name)?.text())
    }

    pub fn count(&self) -> Result<usize> {
        Ok(self.get("Count")?.number().unwrap_or(0.0).max(0.0) as usize)
    }

    /// `Item(i)` of a collection, 1-based.
    pub fn item(&self, i: usize) -> Result<Dispatch> {
        self.obj_with("Item", vec![Var::int(i as i32)])
    }
}

fn is_busy(code: HRESULT) -> bool {
    code == RPC_E_CALL_REJECTED || code == RPC_E_SERVERCALL_RETRYLATER || code == VBA_E_IGNORE
}

fn retry_busy<T>(mut f: impl FnMut() -> windows::core::Result<T>) -> windows::core::Result<T> {
    let started = Instant::now();
    loop {
        match f() {
            Err(e) if is_busy(e.code()) && started.elapsed() < BUSY_WAIT => std::thread::sleep(Duration::from_millis(100)),
            r => return r,
        }
    }
}

/// The app's own error message (filled in on DISP_E_EXCEPTION), freeing the strings it came in.
fn exception_text(info: &mut EXCEPINFO) -> Option<String> {
    if let Some(fill) = info.pfnDeferredFillIn {
        // SAFETY: the server asked to fill the structure lazily through this function.
        let _ = unsafe { fill(info) };
    }
    let text = (!info.bstrDescription.is_empty()).then(|| String::from_utf16_lossy(&info.bstrDescription));
    // SAFETY: the BSTRs are either null or owned by us now; each is dropped exactly once.
    unsafe {
        ManuallyDrop::drop(&mut info.bstrSource);
        ManuallyDrop::drop(&mut info.bstrDescription);
        ManuallyDrop::drop(&mut info.bstrHelpFile);
    }
    text.map(|t| t.trim().to_string())
}

fn clsid(progid: &str) -> Option<GUID> {
    ensure_com();
    // SAFETY: plain registry lookup of a ProgID.
    unsafe { CLSIDFromProgID(&HSTRING::from(progid)) }.ok()
}

fn create(clsid: &GUID, ctx: CLSCTX) -> Result<Dispatch> {
    ensure_com();
    // SAFETY: creating a COM object by class id.
    let obj: IDispatch = unsafe { CoCreateInstance(clsid, None, ctx) }?;
    Ok(Dispatch(obj))
}

/// An Office app Foxy can drive: its ProgID, a readable name, and its main and document window classes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Office {
    pub progid: &'static str,
    pub name: &'static str,
    /// (frame class, document window class) used to reach an instance that is not in the Running Object Table.
    pub windows: Option<(&'static str, &'static str)>,
}

pub(crate) const EXCEL: Office = Office { progid: "Excel.Application", name: "Excel", windows: Some(("XLMAIN", "EXCEL7")) };
pub(crate) const WORD: Office = Office { progid: "Word.Application", name: "Word", windows: Some(("OpusApp", "_WwG")) };
pub(crate) const OUTLOOK: Office = Office { progid: "Outlook.Application", name: "Outlook", windows: None };
pub(crate) const POWERPOINT: Office = Office { progid: "PowerPoint.Application", name: "PowerPoint", windows: None };

/// What to do when the app is not running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// Fail with "Excel is not open".
    Never,
    /// Start it and show it to the user.
    Visible,
}

/// A connection to a running Office app.
pub struct App {
    pub(crate) obj: Dispatch,
    /// Foxy started this instance (so only it may ever be closed by Foxy).
    pub(crate) started: bool,
}

impl App {
    /// True when Foxy started this instance (the user had none open).
    pub fn started(&self) -> bool {
        self.started
    }

    /// The user's running instance, else (with [`Start::Visible`]) a new visible one.
    pub(crate) fn connect(office: Office, start: Start) -> Result<App> {
        let id = clsid(office.progid).ok_or_else(|| anyhow!("{} is not installed", office.name))?;
        if let Some(obj) = running(&id).or_else(|| office.windows.and_then(|(f, d)| from_window(f, d))) {
            return Ok(App { obj, started: false });
        }
        if start == Start::Never {
            bail!("{} is not open", office.name);
        }
        let obj = create(&id, CLSCTX_LOCAL_SERVER)?;
        // PowerPoint refuses to be hidden, and Outlook has no Visible; either error is fine.
        let _ = obj.put("Visible", Var::bool(true));
        Ok(App { obj, started: true })
    }

    /// A new, hidden instance that never attaches to the user's (Excel and Word start a separate process).
    #[cfg(test)]
    pub(crate) fn start_hidden(office: Office) -> Result<App> {
        let id = clsid(office.progid).ok_or_else(|| anyhow!("{} is not installed", office.name))?;
        Ok(App { obj: create(&id, CLSCTX_LOCAL_SERVER)?, started: true })
    }

    /// True when the user has this app open (tests use it to stay away from the user's instance).
    #[cfg(test)]
    pub(crate) fn is_running(office: Office) -> bool {
        clsid(office.progid).is_some_and(|id| running(&id).is_some())
    }

    /// Quit the app, only if Foxy started it. The user's own instance is never closed.
    #[cfg(test)]
    pub(crate) fn quit_if_started(self) {
        if self.started {
            let _ = self.obj.put("DisplayAlerts", Var::bool(false));
            let _ = self.obj.call("Quit", Vec::new());
        }
    }
}

/// True when the ProgID is registered on this PC (the app is installed).
pub fn installed(progid: &str) -> bool {
    clsid(progid).is_some()
}

/// The instance registered in the Running Object Table.
fn running(clsid: &GUID) -> Option<Dispatch> {
    let mut unknown: Option<IUnknown> = None;
    // SAFETY: looks up a registered object; the out-pointer is valid.
    unsafe { GetActiveObject(clsid, None, &mut unknown) }.ok()?;
    unknown?.cast::<IDispatch>().ok().map(Dispatch)
}

/// Office registers in the Running Object Table only once its window has lost focus after starting, so an app the
/// user just opened may be missing there. Its document window still hands out the object model.
fn from_window(frame_class: &str, doc_class: &str) -> Option<Dispatch> {
    // SAFETY: FindWindowW only reads the class name.
    let frame = unsafe { FindWindowW(&HSTRING::from(frame_class), PCWSTR::null()) }.ok()?;
    let doc = find_child(frame, doc_class)?;
    let mut raw: *mut c_void = std::ptr::null_mut();
    // SAFETY: asks the window for its native object model as IDispatch; on success we own one reference.
    unsafe { AccessibleObjectFromWindow(doc, OBJID_NATIVEOM.0 as u32, &IDispatch::IID, &mut raw) }.ok()?;
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is an IDispatch reference handed to us.
    let window = Dispatch(unsafe { IDispatch::from_raw(raw) });
    window.obj("Application").ok()
}

/// The first descendant window of `parent` with the class `class`.
fn find_child(parent: HWND, class: &str) -> Option<HWND> {
    struct Search {
        class: Vec<u16>,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam is the `Search` below, alive for the whole enumeration.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut buf = [0u16; 64];
        // SAFETY: the buffer is valid for its length.
        let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
        if buf[..n] == search.class[..] {
            search.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search { class: class.encode_utf16().collect(), found: None };
    // SAFETY: the callback only touches `search`, which outlives the call.
    let _ = unsafe { EnumChildWindows(Some(parent), Some(visit), LPARAM(&mut search as *mut Search as isize)) };
    search.found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_like_a_spreadsheet() {
        assert_eq!(number(3.0), "3");
        assert_eq!(number(0.1 + 0.2), "0.3");
        assert_eq!(number(-1.25), "-1.25");
        assert_eq!(number(1e20), "100000000000000000000");
        assert_eq!(excel_error(0x800A_07D7_u32 as i32), "#DIV/0!");
        assert_eq!(excel_error(0x800A_07FA_u32 as i32), "#N/A");
    }

    #[test]
    fn values_convert_both_ways() {
        assert_eq!(Var::str("héllo").value(), Value::Text("héllo".into()));
        assert_eq!(Var::num(2.5).value(), Value::Number(2.5));
        assert_eq!(Var::int(7).value(), Value::Number(7.0));
        assert_eq!(Var::bool(true).value(), Value::Bool(true));
        assert_eq!(Var::empty().value(), Value::Empty);
        assert!(Var::missing().value() != Value::Empty);
        assert!(Var::bool(true).truthy() && !Var::int(0).truthy());
    }

    #[test]
    fn grids_keep_rows_and_columns_apart() {
        let rows = vec![vec![Var::str("a"), Var::num(1.0), Var::bool(false)], vec![Var::str("b")]];
        let grid = Var::grid(&rows).unwrap();
        let back = grid.rows().unwrap();
        assert_eq!(back.len(), 2, "two rows");
        assert_eq!(back[0], vec![Value::Text("a".into()), Value::Number(1.0), Value::Bool(false)]);
        assert_eq!(back[1], vec![Value::Text("b".into()), Value::Empty, Value::Empty], "short rows are padded");
        assert!(Var::grid(&[]).is_err());
    }

    /// Scripting.Dictionary ships with every Windows, so the late-binding layer is tested without Office.
    #[test]
    fn drives_an_automation_object_by_name() {
        let d = Dispatch::create("Scripting.Dictionary").expect("Scripting.Dictionary");
        d.call("Add", vec![Var::str("fox"), Var::num(1.5)]).unwrap();
        d.call("Add", vec![Var::str("cub"), Var::str("small")]).unwrap();
        assert_eq!(d.count().unwrap(), 2);
        assert_eq!(d.get_with("Item", vec![Var::str("fox")]).unwrap().value(), Value::Number(1.5));
        // A property put with an index argument: Item("fox") = 3.
        d.invoke("Item", DISPATCH_PROPERTYPUT, vec![Var::str("fox"), Var::int(3)]).unwrap();
        assert_eq!(d.get_with("Item", vec![Var::str("fox")]).unwrap().value(), Value::Number(3.0));
        let items = d.call("Items", Vec::new()).unwrap().rows().unwrap();
        assert_eq!(items, vec![vec![Value::Number(3.0), Value::Text("small".into())]]);
        assert!(d.call("Exists", vec![Var::str("cub")]).unwrap().truthy());
        // Errors carry the app's own message, and unknown members are named.
        let dup = d.call("Add", vec![Var::str("fox"), Var::int(0)]).err().unwrap().to_string();
        assert!(dup.starts_with("Add: ") && dup.len() > 5, "{dup}");
        assert!(d.get("NoSuchThing").err().unwrap().to_string().contains("NoSuchThing"));
        // Objects pass through as arguments and come back as objects.
        let other = Dispatch::create("Scripting.Dictionary").unwrap();
        d.call("Add", vec![Var::str("obj"), Var::of(&other)]).unwrap();
        assert!(d.get_with("Item", vec![Var::str("obj")]).unwrap().into_object().is_ok());
    }

    #[test]
    fn unknown_apps_are_not_installed() {
        assert!(!installed("Foxy.NoSuchApp.Application"));
        assert!(installed("Scripting.Dictionary"));
        let err = App::connect(Office { progid: "Foxy.NoSuchApp", name: "NoSuchApp", windows: None }, Start::Never);
        assert_eq!(err.err().unwrap().to_string(), "NoSuchApp is not installed");
    }
}
