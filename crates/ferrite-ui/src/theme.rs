//! The chrome's dark theme: colors and metrics in one place.

use gpui::{Hsla, Pixels, Rgba, px, rgb};

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn ca(hex: u32, alpha: f32) -> Hsla {
    let mut color: Rgba = rgb(hex);
    color.a = alpha;
    color.into()
}

/// Colors of the dark chrome theme.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub tab_strip_bg: Hsla,
    pub tab_active_bg: Hsla,
    pub tab_hover_bg: Hsla,
    pub toolbar_bg: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,
    pub field_bg: Hsla,
    pub field_hover_bg: Hsla,
    pub focus_ring: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_disabled: Hsla,
    pub button_hover_bg: Hsla,
    pub button_active_bg: Hsla,
    pub accent: Hsla,
    pub progress: Hsla,
    pub secure: Hsla,
    pub insecure: Hsla,
    pub internal: Hsla,
    pub content_bg: Hsla,
    /// Overlays drawn over the page (crash and error pages).
    pub overlay_bg: Hsla,
    pub overlay_text: Hsla,
    pub overlay_text_muted: Hsla,
    pub overlay_button_bg: Hsla,
    pub overlay_button_hover_bg: Hsla,
    pub overlay_button_text: Hsla,
    /// The bar above the page for a page that is not responding.
    pub notice_bg: Hsla,
    pub notice_border: Hsla,
    pub notice_text: Hsla,
    pub notice_button_bg: Hsla,
    pub notice_button_hover_bg: Hsla,
    /// The hovered-link status bubble.
    pub status_bg: Hsla,
    pub status_border: Hsla,
    pub status_text: Hsla,
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            tab_strip_bg: c(0x1c1e22),
            tab_active_bg: c(0x2a2d34),
            tab_hover_bg: c(0x24272d),
            toolbar_bg: c(0x2a2d34),
            border: c(0x15171a),
            border_subtle: c(0x393d46),
            field_bg: c(0x1d1f24),
            field_hover_bg: c(0x202329),
            focus_ring: c(0x4c8df0),
            text: c(0xdde1e7),
            text_muted: c(0x9ba2ae),
            text_disabled: c(0x5d636e),
            button_hover_bg: ca(0xffffff, 0.07),
            button_active_bg: ca(0xffffff, 0.12),
            accent: c(0x4c8df0),
            progress: c(0x5ea2ff),
            secure: c(0x7ec88f),
            insecure: c(0xe3ac5e),
            internal: c(0x8ea6c8),
            content_bg: c(0xffffff),
            overlay_bg: c(0xf6f7f9),
            overlay_text: c(0x202124),
            overlay_text_muted: c(0x5f6368),
            overlay_button_bg: c(0x2f6fdb),
            overlay_button_hover_bg: c(0x255fc2),
            overlay_button_text: c(0xffffff),
            notice_bg: c(0x3a3222),
            notice_border: c(0x15171a),
            notice_text: c(0xf0e6d0),
            notice_button_bg: ca(0xffffff, 0.10),
            notice_button_hover_bg: ca(0xffffff, 0.18),
            status_bg: c(0x2a2d34),
            status_border: c(0x15171a),
            status_text: c(0xdde1e7),
        }
    }
}

/// Layout metrics (logical px).
pub mod metrics {
    use super::*;

    pub fn tab_strip_height() -> Pixels {
        px(40.)
    }
    pub fn tab_height() -> Pixels {
        px(32.)
    }
    pub fn tab_max_width() -> Pixels {
        px(240.)
    }
    /// Narrowest a tab gets before the strip clips (favicon only).
    pub fn tab_min_width() -> Pixels {
        px(44.)
    }
    /// Below this width a tab shows no title.
    pub fn tab_title_min_width() -> Pixels {
        px(72.)
    }
    /// Below this width only the active tab shows its close button.
    pub fn tab_close_min_width() -> Pixels {
        px(96.)
    }
    pub fn new_tab_button_width() -> Pixels {
        px(34.)
    }
    pub fn toolbar_height() -> Pixels {
        px(44.)
    }
    pub fn nav_button_size() -> Pixels {
        px(30.)
    }
    pub fn address_bar_height() -> Pixels {
        px(30.)
    }
    /// Height of the bar for a page that is not responding.
    pub fn notice_bar_height() -> Pixels {
        px(38.)
    }
    pub fn progress_height() -> Pixels {
        px(2.)
    }
    /// Room left of the tabs for the macOS window buttons.
    pub fn traffic_light_padding() -> Pixels {
        px(78.)
    }
}
