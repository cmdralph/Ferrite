//! Every user-facing browser operation is a GPUI action, bound in the
//! [`KEY_CONTEXT`] key context.

use gpui::{App, KeyBinding, actions};

/// Key context of the browser window's root element.
pub const KEY_CONTEXT: &str = "Browser";

actions!(
    browser,
    [
        /// Go back one entry in the session history.
        Back,
        /// Go forward one entry in the session history.
        Forward,
        /// Reload the current page.
        Reload,
        /// Focus the address bar.
        FocusAddressBar,
        /// Open a new tab.
        NewTab,
        /// Close the active tab.
        CloseTab,
        /// Quit Ferrite.
        Quit,
    ]
);

/// The default key bindings as (keystrokes, action) pairs for this platform:
/// the platform's primary modifier (cmd on macOS, ctrl elsewhere), and the
/// platform's history navigation keys (cmd-[ / cmd-] on macOS, alt-left /
/// alt-right elsewhere).
pub fn default_bindings() -> Vec<KeyBinding> {
    let context = Some(KEY_CONTEXT);
    if cfg!(target_os = "macos") {
        vec![
            KeyBinding::new("cmd-l", FocusAddressBar, context),
            KeyBinding::new("cmd-r", Reload, context),
            KeyBinding::new("cmd-[", Back, context),
            KeyBinding::new("cmd-]", Forward, context),
            KeyBinding::new("cmd-t", NewTab, context),
            KeyBinding::new("cmd-w", CloseTab, context),
            KeyBinding::new("cmd-q", Quit, context),
        ]
    } else {
        vec![
            KeyBinding::new("ctrl-l", FocusAddressBar, context),
            KeyBinding::new("ctrl-r", Reload, context),
            KeyBinding::new("alt-left", Back, context),
            KeyBinding::new("alt-right", Forward, context),
            KeyBinding::new("ctrl-t", NewTab, context),
            KeyBinding::new("ctrl-w", CloseTab, context),
            KeyBinding::new("ctrl-q", Quit, context),
        ]
    }
}

/// Bind the default keys and install the application-level handlers.
pub fn init(cx: &mut App) {
    cx.bind_keys(default_bindings());
    cx.on_action(|_: &Quit, cx| {
        tracing::info!("quit requested");
        cx.quit();
    });
}
