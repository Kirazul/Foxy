//! Colour tokens: Claude-desktop-style warm neutrals with Foxy orange as the single accent.
//!
//! The theme follows Windows (`AppsUseLightTheme`). `FOXY_THEME=light|dark` overrides it for Foxy's own
//! windows only (handy for testing without touching the system theme).

/// A full palette, colours as `0xRRGGBB`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub dark: bool,
    /// Window surface.
    pub surface: u32,
    /// Raised surfaces: the composer, user messages.
    pub raised: u32,
    /// Hairline borders.
    pub border: u32,
    pub text: u32,
    pub secondary: u32,
    pub muted: u32,
    /// Selected text's background (Foxy orange, softened for the surface).
    pub selection: u32,
}

/// Foxy orange.
pub const ACCENT: u32 = 0xFF8A1F;
pub const ACCENT_HOVER: u32 = 0xF27A0F;
pub const ACCENT_PRESSED: u32 = 0xE06A00;
/// Text on the accent colour.
pub const ON_ACCENT: u32 = 0xFFFFFF;
/// Danger text / Stop outline.
pub const DANGER: u32 = 0xE5534B;

pub const DARK: Theme = Theme {
    dark: true,
    surface: 0x262624,
    raised: 0x30302E,
    border: 0x3E3E3B,
    text: 0xFAF9F5,
    secondary: 0xC2C0B6,
    muted: 0x8F8D86,
    selection: 0x6A4526,
};

pub const LIGHT: Theme = Theme {
    dark: false,
    surface: 0xFAF9F5,
    raised: 0xFFFFFF,
    border: 0xE3E1DA,
    text: 0x141413,
    secondary: 0x5E5D59,
    muted: 0x8F8D86,
    selection: 0xFCD9B4,
};

/// The bubble next to Foxy is always light.
pub const BUBBLE: Theme = Theme { surface: 0xFAF9F5, ..LIGHT };

/// The speech bubble's palette for theme `t`: the light bubble, or in dark mode the raised surface (a step lighter
/// than the chat, so it stands off a dark desktop) with a slightly stronger hairline.
pub fn bubble(t: Theme) -> Theme {
    if t.dark { Theme { surface: DARK.raised, border: 0x4A4945, ..DARK } } else { BUBBLE }
}

/// The current theme (cheap: one registry read).
pub fn current() -> Theme {
    match std::env::var("FOXY_THEME").ok().as_deref().map(str::trim) {
        Some("light") => LIGHT,
        Some("dark") => DARK,
        _ => {
            if crate::win::apps_light_theme() {
                LIGHT
            } else {
                DARK
            }
        }
    }
}

/// Mix two colours: `t` = 0 gives `a`, 1 gives `b`.
pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = (((a >> s) & 0xFF) as f32, ((b >> s) & 0xFF) as f32);
        ((x + (y - x) * t.clamp(0.0, 1.0)).round() as u32) << s
    };
    ch(16) | ch(8) | ch(0)
}
