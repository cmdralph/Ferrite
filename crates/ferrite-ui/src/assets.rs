//! Embedded UI assets: the chrome's icons, served to GPUI's `svg()` element
//! through an [`AssetSource`]. The icons are simple 16×16 stroke glyphs drawn
//! for Ferrite. GPUI renders them as alpha masks tinted by the element's text
//! color, so the paint color in the files is irrelevant.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

/// Icon asset paths, for `svg().path(..)`.
pub mod icon {
    pub const ARROW_LEFT: &str = "icons/arrow_left.svg";
    pub const ARROW_RIGHT: &str = "icons/arrow_right.svg";
    pub const RELOAD: &str = "icons/reload.svg";
    pub const CLOSE: &str = "icons/close.svg";
    pub const PLUS: &str = "icons/plus.svg";
    pub const LOCK: &str = "icons/lock.svg";
    pub const INFO: &str = "icons/info.svg";
    pub const WARNING: &str = "icons/warning.svg";
    pub const PAGE: &str = "icons/page.svg";
    pub const SEARCH: &str = "icons/search.svg";
    /// A three-quarter ring, rotated continuously as the loading indicator.
    pub const SPINNER: &str = "icons/spinner.svg";
    /// A broken page, for the "tab crashed" and load-error overlays.
    pub const BROKEN: &str = "icons/broken.svg";
}

const ICONS: &[(&str, &str)] = &[
    (
        icon::ARROW_LEFT,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M13 8H3.25"/><path d="M7.25 3.75 3 8l4.25 4.25"/></svg>"##,
    ),
    (
        icon::ARROW_RIGHT,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M3 8h9.75"/><path d="M8.75 3.75 13 8l-4.25 4.25"/></svg>"##,
    ),
    (
        icon::RELOAD,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M12.75 8a4.75 4.75 0 1 1-1.39-3.36"/><path d="M12.25 2.25v2.75H9.5"/></svg>"##,
    ),
    (
        icon::CLOSE,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.6" stroke-linecap="round"><path d="M4.5 4.5l7 7"/><path d="M11.5 4.5l-7 7"/></svg>"##,
    ),
    (
        icon::PLUS,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round"><path d="M8 3.25v9.5"/><path d="M3.25 8h9.5"/></svg>"##,
    ),
    (
        icon::LOCK,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect x="3.25" y="7" width="9.5" height="6.75" rx="1.6" fill="#000"/><path d="M5.5 7V5.25a2.5 2.5 0 0 1 5 0V7" fill="none" stroke="#000" stroke-width="1.5"/></svg>"##,
    ),
    (
        icon::INFO,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><circle cx="8" cy="8" r="5.75" fill="none" stroke="#000" stroke-width="1.4"/><path d="M8 7.25v3.75" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round"/><circle cx="8" cy="5.1" r="0.95" fill="#000"/></svg>"##,
    ),
    (
        icon::WARNING,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M8 2.6 13.9 12.9H2.1z" fill="none" stroke="#000" stroke-width="1.4" stroke-linejoin="round"/><path d="M8 6.6v3" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round"/><circle cx="8" cy="11.2" r="0.85" fill="#000"/></svg>"##,
    ),
    (
        icon::PAGE,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.3" stroke-linejoin="round"><path d="M4 2.5h5l3 3v8H4z"/><path d="M9 2.5v3h3"/></svg>"##,
    ),
    (
        icon::SEARCH,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round"><circle cx="7" cy="7" r="4.25"/><path d="M10.25 10.25 13.25 13.25"/></svg>"##,
    ),
    (
        icon::SPINNER,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.75" stroke-linecap="round"><path d="M8 2.25a5.75 5.75 0 1 1-5.75 5.75"/></svg>"##,
    ),
    (
        icon::BROKEN,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.2" stroke-linejoin="round" stroke-linecap="round"><path d="M4 2.5h5l3 3v3.25l-1.5 1-1.5-1-1.5 1-1.5-1-1.5 1L4 9z"/><path d="M4 11.25l.5-.25 1.5 1 1.5-1 1.5 1 1.5-1 1.5 1v1.5H4z"/><path d="M9 2.5v3h3"/></svg>"##,
    ),
];

/// The chrome's [`AssetSource`]; install with `Application::with_assets`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, svg)| Cow::Borrowed(svg.as_bytes())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| SharedString::from(*p))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_loads() {
        for (path, _) in ICONS {
            let data = Assets.load(path).ok().flatten();
            assert!(data.is_some_and(|d| d.starts_with(b"<svg")), "{path}");
        }
        assert!(matches!(Assets.load("icons/missing.svg"), Ok(None)));
        assert_eq!(
            Assets.list("icons/").map(|l| l.len()).ok(),
            Some(ICONS.len())
        );
    }
}
