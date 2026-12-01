//! The browser window: tab strip, toolbar (navigation buttons, address bar,
//! security indicator, load progress) and the content area that hosts a
//! [`DisplayListElement`].
//!
//! Milestone 1 has no engine yet, so a tab's page is a [`PageSource`]: a
//! layout function the window calls with the viewport width whenever it
//! changes (the stand-in for an engine relayout). Actions that need the engine
//! (history, reload, new tabs) are wired end to end and log that no backend
//! is attached.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ferrite_compositor::gpui_backend::{DisplayListElement, GpuiTextSystem, SurfaceState};
use ferrite_paint::DisplayList;
use gpui::{
    AnyElement, App, AppContext, Bounds, BoxShadow, Context, ElementId, FocusHandle, Focusable,
    Hsla, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels,
    Render, SharedString, Size, StatefulInteractiveElement, Styled, TitlebarOptions, Window,
    WindowBounds, WindowHandle, WindowOptions, div, point, prelude::FluentBuilder, px, relative,
    size, svg,
};

use crate::actions::{Back, CloseTab, FocusAddressBar, Forward, KEY_CONTEXT, NewTab, Reload};
use crate::assets::icon;
use crate::theme::{Theme, metrics};

/// Security state shown by the address bar's indicator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SecurityState {
    /// A built-in `ferrite://` page.
    Internal,
    /// A page loaded over a verified TLS connection.
    Secure,
    /// A page loaded without TLS (or with a broken certificate).
    Insecure,
    /// Nothing is loaded yet.
    #[default]
    Unknown,
}

impl SecurityState {
    /// The state implied by a URL's scheme alone (before any connection
    /// details are known).
    pub fn for_url(url: &str) -> Self {
        let scheme = url.split_once(':').map(|(s, _)| s.to_ascii_lowercase());
        match scheme.as_deref() {
            Some("ferrite" | "about" | "data") => Self::Internal,
            Some("https" | "wss") => Self::Secure,
            Some("http" | "ws" | "ftp") => Self::Insecure,
            _ => Self::Unknown,
        }
    }
}

/// Lays out a page for a viewport width (CSS px).
pub type PageLayout = Rc<dyn Fn(f32) -> DisplayList>;

/// What a tab shows.
#[derive(Clone)]
pub struct PageSource {
    pub url: SharedString,
    pub title: SharedString,
    pub security: SecurityState,
    pub layout: PageLayout,
}

impl std::fmt::Debug for PageSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageSource")
            .field("url", &self.url)
            .field("title", &self.title)
            .field("security", &self.security)
            .finish_non_exhaustive()
    }
}

/// Options for [`open_browser_window`].
pub struct BrowserWindowOptions {
    /// The GPUI-backed text system (shared with layout).
    pub text_system: Arc<GpuiTextSystem>,
    /// The first tab's page.
    pub page: PageSource,
    /// Page load progress in `0..=1`, or `None` when no load is in progress
    /// (the progress bar is hidden).
    pub load_progress: Option<f32>,
    /// Initial window content size (logical px).
    pub size: Size<Pixels>,
    /// Initial vertical scroll position of the page (CSS px; clamped to the
    /// page when painted).
    pub scroll_y: f32,
}

struct Tab {
    page: PageSource,
    list: Arc<DisplayList>,
    /// Width the current list was laid out for.
    layout_width: f32,
    surface: Rc<RefCell<SurfaceState>>,
}

/// The browser window's root view.
pub struct BrowserWindow {
    theme: Theme,
    focus: FocusHandle,
    address_focus: FocusHandle,
    tabs: Vec<Tab>,
    active: usize,
    load_progress: Option<f32>,
    /// Set by a mouse down on the tab strip background; the next mouse move
    /// starts a native window drag (macOS, where the strip is the titlebar).
    drag_pending: bool,
}

/// Open a browser window showing `options.page`.
pub fn open_browser_window(
    cx: &mut App,
    options: BrowserWindowOptions,
) -> anyhow::Result<WindowHandle<BrowserWindow>> {
    let bounds = Bounds::centered(None, options.size, cx);
    let title = options.page.title.clone();
    let mac = cfg!(target_os = "macos");
    let window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(title),
            // On macOS the tab strip is the titlebar (traffic lights sit in
            // it). Elsewhere the native titlebar stays.
            appears_transparent: mac,
            traffic_light_position: mac.then(|| point(px(14.), px(13.))),
        }),
        app_id: Some("dev.ferrite.Ferrite".to_owned()),
        window_min_size: Some(size(px(480.), px(320.))),
        ..Default::default()
    };
    let handle = cx.open_window(window_options, move |window, cx| {
        cx.new(|cx| BrowserWindow::new(options, window, cx))
    })?;
    handle.update(cx, |view, window, cx| {
        window.focus(&view.focus, cx);
        cx.activate(true);
    })?;
    Ok(handle)
}

impl BrowserWindow {
    fn new(options: BrowserWindowOptions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Lay the page out once for the initial content width so the first
        // frame is not empty; the element reports the exact viewport later.
        let width = f32::from(options.size.width);
        let list = Arc::new((options.page.layout)(width));
        let mut surface = SurfaceState::new(options.text_system);
        if options.scroll_y.is_finite() {
            surface.set_scroll_position(ferrite_gfx::Point::new(0.0, options.scroll_y));
        }
        let tab = Tab {
            page: options.page,
            list,
            layout_width: width,
            surface: surface.shared(),
        };
        window.set_window_title(&tab.page.title);
        Self {
            theme: Theme::dark(),
            focus: cx.focus_handle(),
            address_focus: cx.focus_handle(),
            tabs: vec![tab],
            active: 0,
            load_progress: options
                .load_progress
                .filter(|p| p.is_finite())
                .map(|p| p.clamp(0.0, 1.0)),
            drag_pending: false,
        }
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    /// Re-lay out tab `index` for a new viewport width.
    fn relayout(&mut self, index: usize, width: f32, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        if !width.is_finite() || (tab.layout_width - width).abs() < 0.5 {
            return;
        }
        tab.list = Arc::new((tab.page.layout)(width));
        tab.layout_width = width;
        cx.notify();
    }

    fn back(&mut self, _: &Back, _window: &mut Window, _cx: &mut Context<Self>) {
        tracing::info!("back: no session history yet (history arrives with ferrite-engine)");
    }

    fn forward(&mut self, _: &Forward, _window: &mut Window, _cx: &mut Context<Self>) {
        tracing::info!("forward: no session history yet (history arrives with ferrite-engine)");
    }

    fn reload(&mut self, _: &Reload, _window: &mut Window, _cx: &mut Context<Self>) {
        let url = self.active_tab().map(|t| t.page.url.clone());
        tracing::info!(?url, "reload: no engine attached yet");
    }

    fn focus_address_bar(
        &mut self,
        _: &FocusAddressBar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.address_focus, cx);
        tracing::info!("address bar focused (URL editing arrives in milestone 2)");
        cx.notify();
    }

    fn new_tab(&mut self, _: &NewTab, _window: &mut Window, _cx: &mut Context<Self>) {
        tracing::info!("new tab: no engine attached yet (tabs arrive with ferrite-engine)");
    }

    fn close_tab(&mut self, _: &CloseTab, _window: &mut Window, _cx: &mut Context<Self>) {
        let url = self.active_tab().map(|t| t.page.url.clone());
        tracing::info!(
            ?url,
            "close tab: no engine attached yet (tabs arrive with ferrite-engine)"
        );
    }

    fn render_tab_strip(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let mac = cfg!(target_os = "macos");
        let tabs: Vec<AnyElement> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| self.render_tab(ix, tab, window, cx))
            .collect();
        div()
            .id("tab-strip")
            .flex()
            .flex_row()
            .items_end()
            .flex_none()
            .w_full()
            .h(metrics::tab_strip_height())
            .bg(theme.tab_strip_bg)
            .map(|d| {
                if mac && !window.is_fullscreen() {
                    d.pl(metrics::traffic_light_padding())
                } else {
                    d.pl(px(8.))
                }
            })
            .when(mac, |d| {
                d.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, _cx| {
                        if event.click_count >= 2 {
                            this.drag_pending = false;
                            window.titlebar_double_click();
                        } else {
                            this.drag_pending = true;
                        }
                    }),
                )
                .on_mouse_move(cx.listener(|this, _, window, _cx| {
                    if this.drag_pending {
                        this.drag_pending = false;
                        window.start_window_move();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _window, _cx| this.drag_pending = false),
                )
            })
            .children(tabs)
            .child(
                div()
                    .h(metrics::tab_height())
                    .flex()
                    .items_center()
                    .pl(px(4.))
                    .child(
                        icon_button("new-tab", icon::PLUS, px(26.), px(14.), true, &theme)
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(NewTab), cx)),
                    ),
            )
    }

    fn render_tab(
        &self,
        ix: usize,
        tab: &Tab,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let active = ix == self.active;
        div()
            .id(ElementId::NamedInteger("tab".into(), ix as u64))
            .group("tab")
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .h(metrics::tab_height())
            .w(metrics::tab_max_width())
            .min_w(metrics::tab_min_width())
            .flex_shrink(1.0)
            .pl(px(12.))
            .pr(px(6.))
            .rounded_t(px(8.))
            .map(|d| {
                if active {
                    d.bg(theme.tab_active_bg)
                } else {
                    d.hover(|s| s.bg(theme.tab_hover_bg))
                }
            })
            .child(
                svg()
                    .path(icon::PAGE)
                    .flex_none()
                    .size(px(14.))
                    .text_color(theme.internal),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.5))
                    .text_color(if active { theme.text } else { theme.text_muted })
                    .child(tab.page.title.clone()),
            )
            .child(
                icon_button(
                    ElementId::NamedInteger("close-tab".into(), ix as u64),
                    icon::CLOSE,
                    px(20.),
                    px(12.),
                    true,
                    &theme,
                )
                .on_click(|_, window, cx| window.dispatch_action(Box::new(CloseTab), cx)),
            )
            .into_any_element()
    }

    fn render_toolbar(&self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let button = metrics::nav_button_size();
        let focused = self.address_focus.is_focused(window);
        let (url, security) = self
            .active_tab()
            .map(|t| (t.page.url.clone(), t.page.security))
            .unwrap_or_default();
        let (scheme, host, rest) = split_url(&url);

        let indicator: AnyElement = match security {
            SecurityState::Internal => security_icon(icon::INFO, theme.internal),
            SecurityState::Secure => security_icon(icon::LOCK, theme.secure),
            SecurityState::Unknown => security_icon(icon::INFO, theme.text_disabled),
            SecurityState::Insecure => div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .pr(px(8.))
                .mr(px(2.))
                .border_r_1()
                .border_color(theme.border_subtle)
                .child(
                    svg()
                        .path(icon::WARNING)
                        .size(px(14.))
                        .text_color(theme.insecure),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.insecure)
                        .child("Not secure"),
                )
                .into_any_element(),
        };

        let address_bar = div()
            .id("address-bar")
            .track_focus(&self.address_focus)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .flex_1()
            .min_w(px(0.))
            .h(metrics::address_bar_height())
            .px(px(10.))
            .rounded(px(8.))
            .bg(theme.field_bg)
            .border_1()
            .map(|d| {
                if focused {
                    d.border_color(theme.focus_ring).shadow(vec![BoxShadow {
                        color: with_alpha(theme.focus_ring, 0.35),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: px(2.),
                        inset: false,
                    }])
                } else {
                    d.border_color(theme.border_subtle)
                        .hover(|s| s.bg(theme.field_hover_bg))
                }
            })
            .cursor_text()
            .on_click(|_, window, cx| window.dispatch_action(Box::new(FocusAddressBar), cx))
            .child(indicator)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(13.))
                    .child(div().text_color(theme.text_muted).child(scheme))
                    .child(div().text_color(theme.text).child(host))
                    .child(div().text_color(theme.text_muted).child(rest)),
            );

        div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .gap(px(2.))
            .w_full()
            .h(metrics::toolbar_height())
            .px(px(8.))
            .bg(theme.toolbar_bg)
            .border_b_1()
            .border_color(theme.border)
            // No session history yet: back/forward are disabled. The actions
            // stay reachable from the keyboard and log that.
            .child(icon_button(
                "back",
                icon::ARROW_LEFT,
                button,
                px(16.),
                false,
                &theme,
            ))
            .child(icon_button(
                "forward",
                icon::ARROW_RIGHT,
                button,
                px(16.),
                false,
                &theme,
            ))
            .child(
                icon_button("reload", icon::RELOAD, button, px(16.), true, &theme)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(Reload), cx)),
            )
            .child(div().w(px(6.)))
            .child(address_bar)
            .child(div().w(px(6.)))
            .when_some(self.load_progress, |d, progress| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .bottom(px(-1.))
                        .h(metrics::progress_height())
                        .w(relative(progress))
                        .bg(theme.progress)
                        .rounded_r(px(1.)),
                )
            })
    }
}

impl Focusable for BrowserWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for BrowserWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let content = self.active_tab().map(|tab| {
            let entity = cx.entity().downgrade();
            let index = self.active;
            DisplayListElement::new(tab.list.clone(), tab.surface.clone()).on_viewport_resize(
                move |viewport, _window, cx| {
                    let _ = entity.update(cx, |this, cx| this.relayout(index, viewport.width, cx));
                },
            )
        });
        div()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::back))
            .on_action(cx.listener(Self::forward))
            .on_action(cx.listener(Self::reload))
            .on_action(cx.listener(Self::focus_address_bar))
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::close_tab))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.toolbar_bg)
            .font_family(".SystemUIFont")
            .text_color(theme.text)
            .child(self.render_tab_strip(window, cx))
            .child(self.render_toolbar(window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .overflow_hidden()
                    .bg(theme.content_bg)
                    .children(content),
            )
    }
}

fn with_alpha(color: Hsla, alpha: f32) -> Hsla {
    Hsla { a: alpha, ..color }
}

/// A square icon button. Disabled buttons are dimmed and have no hover state.
/// Mouse downs never reach the tab strip's window-drag handler.
fn icon_button(
    id: impl Into<ElementId>,
    path: &'static str,
    size: Pixels,
    icon_size: Pixels,
    enabled: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let theme = *theme;
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        .rounded(px(7.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(svg().path(path).size(icon_size).text_color(if enabled {
            theme.text
        } else {
            theme.text_disabled
        }))
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(theme.button_hover_bg))
                .active(|s| s.bg(theme.button_active_bg))
        })
}

fn security_icon(path: &'static str, color: Hsla) -> AnyElement {
    svg()
        .path(path)
        .flex_none()
        .size(px(14.))
        .text_color(color)
        .into_any_element()
}

/// Split a URL for display into (scheme + "://", host, rest). Text that is
/// not an absolute URL with an authority is returned as the host part.
pub fn split_url(url: &str) -> (SharedString, SharedString, SharedString) {
    let Some((scheme, after)) = url.split_once("://") else {
        return (
            SharedString::default(),
            url.to_owned().into(),
            SharedString::default(),
        );
    };
    let host_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let (host, rest) = after.split_at(host_end);
    (
        format!("{scheme}://").into(),
        host.to_owned().into(),
        rest.to_owned().into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn security_from_scheme() {
        assert_eq!(
            SecurityState::for_url("ferrite://demo"),
            SecurityState::Internal
        );
        assert_eq!(
            SecurityState::for_url("HTTPS://example.com"),
            SecurityState::Secure
        );
        assert_eq!(
            SecurityState::for_url("http://example.com"),
            SecurityState::Insecure
        );
        assert_eq!(
            SecurityState::for_url("example.com"),
            SecurityState::Unknown
        );
    }

    #[test]
    fn url_display_split() {
        let parts = |u: &str| {
            let (a, b, c) = split_url(u);
            (a.to_string(), b.to_string(), c.to_string())
        };
        assert_eq!(
            parts("https://example.com/a?b#c"),
            ("https://".into(), "example.com".into(), "/a?b#c".into())
        );
        assert_eq!(
            parts("ferrite://demo"),
            ("ferrite://".into(), "demo".into(), String::new())
        );
        assert_eq!(
            parts("not a url"),
            (String::new(), "not a url".into(), String::new())
        );
        // Multi-byte text never splits inside a character.
        assert_eq!(parts("https://ü.example/ä").1, "ü.example");
    }
}
