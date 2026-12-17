//! DirectComposition presenter for the fox at the screen edge. Each pose's sprite is uploaded once into a
//! composition surface; slides and glides are offset animations and pose changes opacity animations, all played
//! by the desktop compositor on its own clock. The UI thread only starts them, so motion is vsync-locked at any
//! refresh rate and costs almost no CPU (measured with `examples/anim_bench.rs`: ~1 ms of CPU per peek instead
//! of ~25 ms, at the display's refresh rate instead of a ~62 Hz timer with hitches).
//!
//! The window is a click-through strip along the whole edge of the work area, so a glide along the edge is an
//! animation too, not a moving window. Surfaces are filled through a D3D11 WARP (software) device: Foxy's few
//! small sprites need no GPU, and WARP costs ~7 MB where a GPU driver costs ~30 MB.
//!
//! If anything here fails, [`CompLane::create`] returns None and the overlay draws with GDI instead.
//! `FOXY_COMPOSITION=0` forces GDI.

use std::collections::HashMap;

use foxy_core::Rect;
use windows::Win32::Foundation::{COLORREF, HWND, POINT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionAnimation, IDCompositionDevice, IDCompositionEffectGroup,
    IDCompositionSurface, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, HWND_TOPMOST, LWA_ALPHA, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetLayeredWindowAttributes,
    SetWindowPos, ShowWindow, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{Interface, Result};

use crate::assets::{Image, PoseFile};
use crate::{edge::Edge, ui};

/// Animation keys are this far apart (s): finer than any display's frame, and the compositor interpolates
/// between them.
const STEP_S: f64 = 1.0 / 240.0;

/// True unless the user turned composition off (`FOXY_COMPOSITION=0`).
pub fn wanted() -> bool {
    !std::env::var("FOXY_COMPOSITION").is_ok_and(|v| switched_off(&v))
}

fn switched_off(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
}

/// The click-through strip along `edge` of the work area that a lane of `lane` size moves in.
pub fn strip_rect(edge: Edge, wa: &Rect, lane: (i32, i32)) -> Rect {
    let (w, h) = lane;
    match edge {
        Edge::Right => Rect::new(wa.x + wa.w - w, wa.y, w, wa.h),
        Edge::Left => Rect::new(wa.x, wa.y, w, wa.h),
        Edge::Bottom => Rect::new(wa.x, wa.y + wa.h - h, wa.w, h),
        Edge::Top => Rect::new(wa.x, wa.y, wa.w, h),
    }
}

/// `f` (value at a time in ms) over `ms` as linear pieces: (start s, value, slope per s), STEP_S apart.
pub fn pieces(ms: f64, f: impl Fn(f64) -> f64) -> Vec<(f64, f32, f32)> {
    let end = (ms / 1000.0).max(STEP_S);
    // The epsilon keeps a length that is a whole number of steps from gaining an empty last piece.
    let n = (end / STEP_S - 1e-9).ceil() as usize;
    (0..n)
        .map(|i| {
            let t0 = i as f64 * STEP_S;
            let t1 = ((i + 1) as f64 * STEP_S).min(end);
            let (v0, v1) = (f(t0 * 1000.0), f(t1 * 1000.0));
            (t0, v0 as f32, ((v1 - v0) / (t1 - t0)) as f32)
        })
        .collect()
}

/// A value the compositor holds still or plays over time.
pub enum Motion<'a> {
    At(f32),
    /// Plays `f` (value at a time in ms) for `ms`, then holds `f(ms)`.
    Over(f64, &'a dyn Fn(f64) -> f64),
}

/// One pose layer: a visual with its sprite and an opacity effect (for crossfades).
struct Layer {
    visual: IDCompositionVisual,
    effect: IDCompositionEffectGroup,
    file: Option<PoseFile>,
}

pub struct CompLane {
    hwnd: HWND,
    ctx: ID3D11DeviceContext,
    _d3d: ID3D11Device,
    device: IDCompositionDevice,
    _target: IDCompositionTarget,
    /// Carries the slide and glide offsets; the pose layers sit inside it.
    fox: IDCompositionVisual,
    /// [previous pose fading out, current pose].
    layers: [Layer; 2],
    surfaces: HashMap<PoseFile, IDCompositionSurface>,
    strip: Rect,
}

impl CompLane {
    /// A strip window of window class `class` with a composition tree, or None (then use GDI).
    pub fn create(class: &[u16]) -> Option<CompLane> {
        if !wanted() {
            return None;
        }
        let hwnd = ui::create(
            class,
            WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_TOPMOST,
            WS_POPUP,
        )
        .ok()?;
        match Self::build(hwnd) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("foxy-face: DirectComposition unavailable, drawing with GDI: {e}");
                // SAFETY: the window was created above and nothing else refers to it.
                let _ = unsafe { DestroyWindow(hwnd) };
                None
            }
        }
    }

    fn build(hwnd: HWND) -> Result<CompLane> {
        // SAFETY: plain COM and window calls on objects created here; all live as long as the CompLane.
        unsafe {
            // A layered window without a redirection bitmap: click-through, showing only the composition tree.
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
            let (mut d3d, mut ctx) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                Some(&mut ctx),
            )?;
            let (d3d, ctx): (ID3D11Device, ID3D11DeviceContext) =
                (d3d.ok_or_else(windows::core::Error::empty)?, ctx.ok_or_else(windows::core::Error::empty)?);
            let device: IDCompositionDevice = DCompositionCreateDevice(&d3d.cast::<IDXGIDevice>()?)?;
            let target = device.CreateTargetForHwnd(hwnd, true)?;
            let fox = device.CreateVisual()?;
            let layer = || -> Result<Layer> {
                let visual = device.CreateVisual()?;
                let effect = device.CreateEffectGroup()?;
                effect.SetOpacity2(0.0)?;
                visual.SetEffect(&effect)?;
                fox.AddVisual(&visual, true, None::<&IDCompositionVisual>)?;
                Ok(Layer { visual, effect, file: None })
            };
            let layers = [layer()?, layer()?];
            target.SetRoot(&fox)?;
            device.Commit()?;
            Ok(CompLane { hwnd, ctx, _d3d: d3d, device, _target: target, fox, layers, surfaces: HashMap::new(), strip: Rect::default() })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Cover `strip` and show the window; sprites from an earlier lane (other edge or size) are dropped.
    pub fn place(&mut self, strip: Rect) {
        self.surfaces.clear();
        for l in &mut self.layers {
            l.file = None;
        }
        self.strip = strip;
        // SAFETY: our own window; top-most without activation.
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), strip.x, strip.y, strip.w, strip.h, SWP_NOACTIVATE);
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    pub fn strip(&self) -> Rect {
        self.strip
    }

    pub fn hide(&mut self) {
        // SAFETY: our own window.
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        for l in &mut self.layers {
            l.file = None;
            // SAFETY: live effect.
            let _ = unsafe { l.effect.SetOpacity2(0.0) };
        }
        self.commit();
    }

    /// Show pose `file` (sprite `img` at `at` inside the fox), crossfading from the pose shown before over
    /// `fade_ms` (0 = switch at once). Nothing happens if that pose is already shown and no fade is asked.
    pub fn set_pose(&mut self, file: PoseFile, img: &Image, at: (i32, i32), fade_ms: f64) {
        if self.layers[1].file == Some(file) && fade_ms <= 0.0 {
            return;
        }
        if let Err(e) = self.try_set_pose(file, img, at, fade_ms) {
            eprintln!("foxy-face: composition pose change failed: {e}");
        }
    }

    fn try_set_pose(&mut self, file: PoseFile, img: &Image, at: (i32, i32), fade_ms: f64) -> Result<()> {
        let surface = match self.surfaces.get(&file) {
            Some(s) => s.clone(),
            None => {
                let s = self.upload(img)?;
                self.surfaces.insert(file, s.clone());
                s
            }
        };
        // The current layer becomes the fading one; the fading one takes the new pose.
        self.layers.swap(0, 1);
        let fade = fade_ms > 0.0 && self.layers[0].file.is_some();
        // SAFETY: live composition objects.
        unsafe {
            let new = &self.layers[1];
            new.visual.SetContent(&surface)?;
            new.visual.SetOffsetX2(at.0 as f32)?;
            new.visual.SetOffsetY2(at.1 as f32)?;
            // Keep the new pose above the old one.
            self.fox.RemoveVisual(&new.visual)?;
            self.fox.AddVisual(&new.visual, true, None::<&IDCompositionVisual>)?;
            if fade {
                new.effect.SetOpacity(&self.animation(fade_ms, &|ms| ms / fade_ms)?)?;
                self.layers[0].effect.SetOpacity(&self.animation(fade_ms, &|ms| 1.0 - ms / fade_ms)?)?;
            } else {
                new.effect.SetOpacity2(1.0)?;
                self.layers[0].effect.SetOpacity2(0.0)?;
            }
        }
        self.layers[1].file = Some(file);
        if !fade {
            self.layers[0].file = None;
        }
        self.commit();
        Ok(())
    }

    /// Move the fox (its top-left inside the strip): each axis held or animated. Commits.
    pub fn set_offset(&mut self, x: Motion, y: Motion) {
        // SAFETY: live composition objects.
        let r = unsafe {
            match x {
                Motion::At(v) => self.fox.SetOffsetX2(v),
                Motion::Over(ms, f) => self.animation(ms, f).and_then(|a| self.fox.SetOffsetX(&a)),
            }
            .and_then(|_| match y {
                Motion::At(v) => self.fox.SetOffsetY2(v),
                Motion::Over(ms, f) => self.animation(ms, f).and_then(|a| self.fox.SetOffsetY(&a)),
            })
        };
        if let Err(e) = r {
            eprintln!("foxy-face: composition move failed: {e}");
        }
        self.commit();
    }

    fn animation(&self, ms: f64, f: &dyn Fn(f64) -> f64) -> Result<IDCompositionAnimation> {
        // SAFETY: a new animation object on a live device.
        unsafe {
            let a = self.device.CreateAnimation()?;
            for (t, v, slope) in pieces(ms, f) {
                a.AddCubic(t, v, slope, 0.0, 0.0)?;
            }
            a.End(ms / 1000.0, f(ms) as f32)?;
            Ok(a)
        }
    }

    /// A composition surface holding `img` (premultiplied BGRA).
    fn upload(&self, img: &Image) -> Result<IDCompositionSurface> {
        let (w, h) = (img.w.max(1), img.h.max(1));
        // SAFETY: BeginDraw hands out a texture region of at least w x h at `off`; the source rows are w pixels.
        unsafe {
            let s = self.device.CreateSurface(w as u32, h as u32, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
            let mut off = POINT::default();
            let tex: ID3D11Texture2D = s.BeginDraw(None, &mut off)?;
            if img.px.len() >= (w * h) as usize {
                let b = D3D11_BOX {
                    left: off.x as u32,
                    top: off.y as u32,
                    front: 0,
                    right: (off.x + w) as u32,
                    bottom: (off.y + h) as u32,
                    back: 1,
                };
                self.ctx.UpdateSubresource(&tex, 0, Some(&b), img.px.as_ptr().cast(), (w * 4) as u32, 0);
            }
            s.EndDraw()?;
            Ok(s)
        }
    }

    fn commit(&self) {
        let started = std::time::Instant::now();
        // SAFETY: live device.
        if let Err(e) = unsafe { self.device.Commit() } {
            eprintln!("foxy-face: composition commit failed: {e}");
        }
        crate::perf::frame("lane", started);
    }
}

impl Drop for CompLane {
    fn drop(&mut self) {
        // SAFETY: our own window; the composition objects are released after it.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_run_along_the_whole_edge() {
        let wa = Rect::new(-1920, 40, 1920, 1000);
        assert_eq!(strip_rect(Edge::Right, &wa, (150, 200)), Rect::new(-150, 40, 150, 1000));
        assert_eq!(strip_rect(Edge::Left, &wa, (150, 200)), Rect::new(-1920, 40, 150, 1000));
        assert_eq!(strip_rect(Edge::Bottom, &wa, (150, 200)), Rect::new(-1920, 840, 1920, 200));
        assert_eq!(strip_rect(Edge::Top, &wa, (150, 200)), Rect::new(-1920, 40, 1920, 200));
    }

    #[test]
    fn pieces_follow_the_curve() {
        let p = pieces(100.0, |ms| ms * ms);
        assert_eq!(p.len(), 24, "100 ms in 1/240 s steps");
        assert_eq!(p[0].0, 0.0);
        // Every piece starts on the curve and its slope lands on the curve at the next key.
        for w in p.windows(2) {
            let ((t0, v0, s), (t1, v1, _)) = (w[0], w[1]);
            assert!((v0 as f64 - (t0 * 1000.0).powi(2)).abs() < 0.5);
            assert!((v0 as f64 + s as f64 * (t1 - t0) - v1 as f64).abs() < 0.5);
        }
        let last = p.last().unwrap();
        assert!(last.0 < 0.1 && last.0 + STEP_S > 0.1 - 1e-9);
    }

    #[test]
    fn composition_can_be_switched_off() {
        for v in ["0", " Off", "false", "no"] {
            assert!(switched_off(v), "{v}");
        }
        assert!(!switched_off("1") && !switched_off(""));
    }
}
