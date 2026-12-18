//! Moving, resizing and snapping windows without the mouse or the foreground: `SetWindowPos` on the window
//! itself, measured on its visible frame (Windows 10/11 windows have invisible resize borders around it).

use std::ffi::c_void;

use anyhow::{Result, bail};
use foxy_core::Rect;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsIconic, IsWindow, IsZoomed, SW_MAXIMIZE, SW_RESTORE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPos, ShowWindow,
};

/// Where to put a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Top-left corner of the visible frame at (x, y), size unchanged.
    Move(i32, i32),
    /// Visible frame resized to w x h, top-left unchanged.
    Resize(i32, i32),
    /// Visible frame exactly at x, y, w, h.
    Exact(Rect),
    /// A half or quarter of its monitor's work area, like Windows snap: "left", "right", "top", "bottom",
    /// "top-left", "top-right", "bottom-left", "bottom-right"; or "center" (same size, centred).
    Snap(Snap),
    Maximize,
    Minimize,
    Restore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snap {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Center,
}

impl Snap {
    pub fn parse(s: &str) -> Option<Snap> {
        Some(match s.trim().to_ascii_lowercase().replace(['_', ' '], "-").as_str() {
            "left" => Snap::Left,
            "right" => Snap::Right,
            "top" => Snap::Top,
            "bottom" => Snap::Bottom,
            "top-left" => Snap::TopLeft,
            "top-right" => Snap::TopRight,
            "bottom-left" => Snap::BottomLeft,
            "bottom-right" => Snap::BottomRight,
            "center" | "centre" => Snap::Center,
            _ => return None,
        })
    }

    /// The rectangle for this snap in a work area, for a window now of `size`.
    pub fn area(self, work: Rect, size: (i32, i32)) -> Rect {
        let (hw, hh) = (work.w / 2, work.h / 2);
        let (x, y, w, h) = (work.x, work.y, work.w, work.h);
        match self {
            Snap::Left => Rect::new(x, y, hw, h),
            Snap::Right => Rect::new(x + hw, y, w - hw, h),
            Snap::Top => Rect::new(x, y, w, hh),
            Snap::Bottom => Rect::new(x, y + hh, w, h - hh),
            Snap::TopLeft => Rect::new(x, y, hw, hh),
            Snap::TopRight => Rect::new(x + hw, y, w - hw, hh),
            Snap::BottomLeft => Rect::new(x, y + hh, hw, h - hh),
            Snap::BottomRight => Rect::new(x + hw, y + hh, w - hw, h - hh),
            Snap::Center => {
                let (cw, ch) = (size.0.min(w), size.1.min(h));
                Rect::new(x + (w - cw) / 2, y + (h - ch) / 2, cw, ch)
            }
        }
    }
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

fn rect_of(r: &RECT) -> Rect {
    Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
}

/// The window's outer rectangle (with the invisible borders) and its visible frame.
fn frames(h: isize) -> Result<(Rect, Rect)> {
    let mut outer = RECT::default();
    // SAFETY: valid out pointers; any handle value is accepted.
    unsafe { GetWindowRect(hwnd(h), &mut outer)? };
    let mut visible = RECT::default();
    // SAFETY: the attribute is a RECT, sized as given.
    let ok = unsafe {
        DwmGetWindowAttribute(hwnd(h), DWMWA_EXTENDED_FRAME_BOUNDS, &mut visible as *mut RECT as *mut c_void, size_of::<RECT>() as u32)
    }
    .is_ok();
    Ok((rect_of(&outer), if ok { rect_of(&visible) } else { rect_of(&outer) }))
}

/// The visible frame of a window on screen.
pub fn window_rect(h: isize) -> Result<Rect> {
    frames(h).map(|(_, v)| v)
}

/// The work area (screen minus taskbar) of the monitor the window is on.
fn work_area(h: isize) -> Rect {
    // SAFETY: plain queries; the struct is sized as the API requires.
    unsafe {
        let mon = MonitorFromWindow(hwnd(h), MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(mon, &mut mi).as_bool() { rect_of(&mi.rcWork) } else { crate::input::virtual_screen() }
    }
}

/// The outer rectangle to give `SetWindowPos` so the visible frame lands on `want`.
pub(crate) fn outer_for(want: Rect, outer: Rect, visible: Rect) -> Rect {
    let (l, t) = (visible.x - outer.x, visible.y - outer.y);
    let (r, b) = ((outer.x + outer.w) - (visible.x + visible.w), (outer.y + outer.h) - (visible.y + visible.h));
    Rect::new(want.x - l, want.y - t, want.w + l + r, want.h + t + b)
}

/// Places a window (see [`Placement`]) without activating it and returns its visible frame afterwards.
pub fn place_window(h: isize, placement: Placement) -> Result<Rect> {
    // SAFETY: IsWindow accepts any handle value.
    if !unsafe { IsWindow(Some(hwnd(h))) }.as_bool() {
        bail!("that window no longer exists");
    }
    // SAFETY: ShowWindow and the state queries accept any window handle.
    unsafe {
        match placement {
            Placement::Maximize => {
                let _ = ShowWindow(hwnd(h), SW_MAXIMIZE);
                return window_rect(h);
            }
            Placement::Minimize => {
                let _ = ShowWindow(hwnd(h), SW_SHOWMINNOACTIVE);
                return window_rect(h);
            }
            Placement::Restore => {
                let _ = ShowWindow(hwnd(h), SW_RESTORE);
                return window_rect(h);
            }
            _ => {
                // A maximised or minimised window ignores a new position: restore it first, in the background.
                if IsZoomed(hwnd(h)).as_bool() || IsIconic(hwnd(h)).as_bool() {
                    let _ = ShowWindow(hwnd(h), SW_SHOWNOACTIVATE);
                }
            }
        }
    }
    let (outer, visible) = frames(h)?;
    let want = match placement {
        Placement::Move(x, y) => Rect::new(x, y, visible.w, visible.h),
        Placement::Resize(w, h) => Rect::new(visible.x, visible.y, w.max(120), h.max(80)),
        Placement::Exact(r) => Rect::new(r.x, r.y, r.w.max(120), r.h.max(80)),
        Placement::Snap(s) => s.area(work_area(h), (visible.w, visible.h)),
        _ => unreachable!("handled above"),
    };
    let o = outer_for(want, outer, visible);
    // SAFETY: plain window positioning; no activation, no z-order change.
    unsafe { SetWindowPos(hwnd(h), None, o.x, o.y, o.w, o.h, SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER)? };
    window_rect(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_split_the_work_area() {
        let work = Rect::new(0, 0, 1920, 1040);
        assert_eq!(Snap::Left.area(work, (800, 600)), Rect::new(0, 0, 960, 1040));
        assert_eq!(Snap::BottomRight.area(work, (800, 600)), Rect::new(960, 520, 960, 520));
        assert_eq!(Snap::Center.area(work, (800, 600)), Rect::new(560, 220, 800, 600));
        assert_eq!(Snap::parse("Top Left"), Some(Snap::TopLeft));
        assert_eq!(Snap::parse("bottom_right"), Some(Snap::BottomRight));
        assert_eq!(Snap::parse("middle"), None);
    }

    #[test]
    fn invisible_borders_are_accounted_for() {
        // Windows 11: 7 px invisible borders left, right and bottom; none on top.
        let outer = Rect::new(93, 100, 814, 607);
        let visible = Rect::new(100, 100, 800, 600);
        assert_eq!(outer_for(Rect::new(0, 0, 960, 1040), outer, visible), Rect::new(-7, 0, 974, 1047));
    }

    #[test]
    fn missing_windows_are_reported() {
        assert!(place_window(0x1, Placement::Move(0, 0)).is_err());
    }
}
