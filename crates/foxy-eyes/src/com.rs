//! Per-thread COM initialisation.

use std::cell::Cell;

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

thread_local! {
    static COM_READY: Cell<bool> = const { Cell::new(false) };
}

/// Make sure COM is initialised on this thread (multithreaded apartment).
///
/// If the thread already chose a single-threaded apartment (`RPC_E_CHANGED_MODE`) that apartment is used as is.
/// COM is never uninitialised: Foxy's worker threads live as long as the process, and objects created here may
/// outlive any scope we could tie an uninitialise to.
pub(crate) fn ensure_com() {
    COM_READY.with(|ready| {
        if !ready.get() {
            // SAFETY: plain COM initialisation of the calling thread; any result is acceptable (see above).
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            ready.set(true);
        }
    });
}
