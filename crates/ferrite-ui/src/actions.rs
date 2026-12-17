//! Every user-facing browser operation is a GPUI action. Bindings live in
//! three key contexts, innermost first when they overlap:
//!
//! - [`ADDRESS_BAR_CONTEXT`]: text editing in the address bar (caret
//!   movement, selection, clipboard, undo, Enter/Escape).
//! - [`CONTENT_CONTEXT`]: keyboard scrolling while the page has focus.
//! - [`KEY_CONTEXT`]: the window (tabs, navigation, zoom, focus).
//!
//! Shortcuts follow each platform's browser conventions: Cmd on macOS,
//! Ctrl elsewhere; Cmd+[ / Cmd+] and Cmd+Left/Right for history on macOS,
//! Alt+Left/Right elsewhere; F5, F6, Alt+D and Ctrl+F4 on Windows/Linux.
//! Quitting has a shortcut only on macOS (Cmd+Q); elsewhere closing the last
//! window quits (Ctrl+Shift+W closes the window), so there is no Ctrl+Q to
//! hit by accident next to Ctrl+W.

use gpui::{App, KeyBinding, actions};

/// Key context of the browser window's root element.
pub const KEY_CONTEXT: &str = "Browser";
/// Key context of the content area (set while the page is focused).
pub const CONTENT_CONTEXT: &str = "BrowserContent";
/// Key context of the address bar.
pub const ADDRESS_BAR_CONTEXT: &str = "AddressBar";

actions!(
    browser,
    [
        /// Go back one entry in the session history.
        Back,
        /// Go forward one entry in the session history.
        Forward,
        /// Reload the current page.
        Reload,
        /// Reload the current page, bypassing the cache.
        HardReload,
        /// Stop loading the current page.
        Stop,
        /// Focus the address bar and select its text.
        FocusAddressBar,
        /// Open a new tab.
        NewTab,
        /// Close the active tab (the window closes with its last tab).
        CloseTab,
        /// Close the window and all its tabs.
        CloseWindow,
        /// Activate the tab to the right (wrapping).
        NextTab,
        /// Activate the tab to the left (wrapping).
        PreviousTab,
        /// Activate the first tab.
        SelectTab1,
        /// Activate the second tab.
        SelectTab2,
        /// Activate the third tab.
        SelectTab3,
        /// Activate the fourth tab.
        SelectTab4,
        /// Activate the fifth tab.
        SelectTab5,
        /// Activate the sixth tab.
        SelectTab6,
        /// Activate the seventh tab.
        SelectTab7,
        /// Activate the eighth tab.
        SelectTab8,
        /// Activate the last tab.
        SelectLastTab,
        /// Zoom the page in one step.
        ZoomIn,
        /// Zoom the page out one step.
        ZoomOut,
        /// Reset the page zoom to 100%.
        ZoomReset,
        /// Keep waiting for a page that is not responding (hides the bar
        /// until the page is reported unresponsive again).
        WaitForPage,
        /// End a page that is not responding and show the crash page.
        ClosePage,
        /// Quit Ferrite.
        Quit,
    ]
);

actions!(
    content,
    [
        /// Scroll up one line (40px).
        ScrollLineUp,
        /// Scroll down one line (40px).
        ScrollLineDown,
        /// Scroll left one line (40px).
        ScrollLineLeft,
        /// Scroll right one line (40px).
        ScrollLineRight,
        /// Scroll up most of a viewport.
        ScrollPageUp,
        /// Scroll down most of a viewport.
        ScrollPageDown,
        /// Scroll to the top of the page.
        ScrollToTop,
        /// Scroll to the bottom of the page.
        ScrollToBottom,
    ]
);

actions!(
    address_bar,
    [
        /// Move the caret one character left.
        MoveLeft,
        /// Move the caret one character right.
        MoveRight,
        /// Extend the selection one character left.
        SelectLeft,
        /// Extend the selection one character right.
        SelectRight,
        /// Move the caret one word left.
        MoveWordLeft,
        /// Move the caret one word right.
        MoveWordRight,
        /// Extend the selection one word left.
        SelectWordLeft,
        /// Extend the selection one word right.
        SelectWordRight,
        /// Move the caret to the start.
        MoveToStart,
        /// Move the caret to the end.
        MoveToEnd,
        /// Extend the selection to the start.
        SelectToStart,
        /// Extend the selection to the end.
        SelectToEnd,
        /// Select all text.
        SelectAll,
        /// Delete the selection or the character before the caret.
        Backspace,
        /// Delete the selection or the character after the caret.
        Delete,
        /// Delete the selection or the word before the caret.
        DeleteWordLeft,
        /// Delete the selection or the word after the caret.
        DeleteWordRight,
        /// Delete the selection or everything before the caret.
        DeleteToStart,
        /// Delete the selection or everything after the caret.
        DeleteToEnd,
        /// Copy the selection.
        Copy,
        /// Cut the selection.
        Cut,
        /// Paste (line breaks removed).
        Paste,
        /// Undo the last edit.
        Undo,
        /// Redo the last undone edit.
        Redo,
        /// Navigate to the address bar's text.
        Submit,
        /// Revert edits (or, without edits, return focus to the page).
        Revert,
        /// Show the platform's character palette (emoji picker).
        ShowCharacterPalette,
    ]
);

/// Bindings in the window context.
fn browser_bindings(mac: bool) -> Vec<KeyBinding> {
    let c = Some(KEY_CONTEXT);
    let mut b = vec![
        KeyBinding::new("f6", FocusAddressBar, c),
        KeyBinding::new("f5", Reload, c),
        KeyBinding::new("shift-f5", HardReload, c),
        KeyBinding::new("escape", Stop, c),
        KeyBinding::new("ctrl-tab", NextTab, c),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, c),
    ];
    // The platform's primary modifier: Cmd on macOS, Ctrl elsewhere.
    let p = |mac_keys: &'static str, other: &'static str| if mac { mac_keys } else { other };
    b.extend([
        KeyBinding::new(p("cmd-1", "ctrl-1"), SelectTab1, c),
        KeyBinding::new(p("cmd-2", "ctrl-2"), SelectTab2, c),
        KeyBinding::new(p("cmd-3", "ctrl-3"), SelectTab3, c),
        KeyBinding::new(p("cmd-4", "ctrl-4"), SelectTab4, c),
        KeyBinding::new(p("cmd-5", "ctrl-5"), SelectTab5, c),
        KeyBinding::new(p("cmd-6", "ctrl-6"), SelectTab6, c),
        KeyBinding::new(p("cmd-7", "ctrl-7"), SelectTab7, c),
        KeyBinding::new(p("cmd-8", "ctrl-8"), SelectTab8, c),
        KeyBinding::new(p("cmd-9", "ctrl-9"), SelectLastTab, c),
        KeyBinding::new(p("cmd-l", "ctrl-l"), FocusAddressBar, c),
        KeyBinding::new(p("cmd-r", "ctrl-r"), Reload, c),
        KeyBinding::new(p("cmd-shift-r", "ctrl-shift-r"), HardReload, c),
        KeyBinding::new(p("cmd-t", "ctrl-t"), NewTab, c),
        KeyBinding::new(p("cmd-w", "ctrl-w"), CloseTab, c),
        KeyBinding::new(p("cmd-shift-w", "ctrl-shift-w"), CloseWindow, c),
        KeyBinding::new(p("cmd-=", "ctrl-="), ZoomIn, c),
        KeyBinding::new(p("cmd-+", "ctrl-+"), ZoomIn, c),
        KeyBinding::new(p("cmd-shift-=", "ctrl-shift-="), ZoomIn, c),
        KeyBinding::new(p("cmd--", "ctrl--"), ZoomOut, c),
        KeyBinding::new(p("cmd-0", "ctrl-0"), ZoomReset, c),
    ]);
    if mac {
        b.extend([
            KeyBinding::new("cmd-[", Back, c),
            KeyBinding::new("cmd-]", Forward, c),
            KeyBinding::new("cmd-left", Back, c),
            KeyBinding::new("cmd-right", Forward, c),
            KeyBinding::new("cmd-shift-]", NextTab, c),
            KeyBinding::new("cmd-shift-[", PreviousTab, c),
            KeyBinding::new("cmd-alt-right", NextTab, c),
            KeyBinding::new("cmd-alt-left", PreviousTab, c),
            KeyBinding::new("cmd-q", Quit, c),
        ]);
    } else {
        b.extend([
            KeyBinding::new("alt-left", Back, c),
            KeyBinding::new("alt-right", Forward, c),
            KeyBinding::new("alt-d", FocusAddressBar, c),
            KeyBinding::new("ctrl-f5", HardReload, c),
            KeyBinding::new("ctrl-f4", CloseTab, c),
            KeyBinding::new("ctrl-pagedown", NextTab, c),
            KeyBinding::new("ctrl-pageup", PreviousTab, c),
        ]);
    }
    b
}

/// Bindings in the content context (keyboard scrolling).
fn content_bindings(mac: bool) -> Vec<KeyBinding> {
    let c = Some(CONTENT_CONTEXT);
    let mut b = vec![
        KeyBinding::new("up", ScrollLineUp, c),
        KeyBinding::new("down", ScrollLineDown, c),
        KeyBinding::new("left", ScrollLineLeft, c),
        KeyBinding::new("right", ScrollLineRight, c),
        KeyBinding::new("pageup", ScrollPageUp, c),
        KeyBinding::new("pagedown", ScrollPageDown, c),
        KeyBinding::new("space", ScrollPageDown, c),
        KeyBinding::new("shift-space", ScrollPageUp, c),
        KeyBinding::new("home", ScrollToTop, c),
        KeyBinding::new("end", ScrollToBottom, c),
    ];
    if mac {
        b.extend([
            KeyBinding::new("cmd-up", ScrollToTop, c),
            KeyBinding::new("cmd-down", ScrollToBottom, c),
            KeyBinding::new("alt-up", ScrollPageUp, c),
            KeyBinding::new("alt-down", ScrollPageDown, c),
        ]);
    } else {
        b.extend([
            KeyBinding::new("ctrl-home", ScrollToTop, c),
            KeyBinding::new("ctrl-end", ScrollToBottom, c),
        ]);
    }
    b
}

/// Bindings in the address bar context (text editing).
fn address_bar_bindings(mac: bool) -> Vec<KeyBinding> {
    let c = Some(ADDRESS_BAR_CONTEXT);
    let mut b = vec![
        KeyBinding::new("left", MoveLeft, c),
        KeyBinding::new("right", MoveRight, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("home", MoveToStart, c),
        KeyBinding::new("end", MoveToEnd, c),
        KeyBinding::new("shift-home", SelectToStart, c),
        KeyBinding::new("shift-end", SelectToEnd, c),
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("shift-backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("enter", Submit, c),
        KeyBinding::new("escape", Revert, c),
    ];
    if mac {
        b.extend([
            KeyBinding::new("alt-left", MoveWordLeft, c),
            KeyBinding::new("alt-right", MoveWordRight, c),
            KeyBinding::new("alt-shift-left", SelectWordLeft, c),
            KeyBinding::new("alt-shift-right", SelectWordRight, c),
            KeyBinding::new("cmd-left", MoveToStart, c),
            KeyBinding::new("cmd-right", MoveToEnd, c),
            KeyBinding::new("cmd-shift-left", SelectToStart, c),
            KeyBinding::new("cmd-shift-right", SelectToEnd, c),
            KeyBinding::new("up", MoveToStart, c),
            KeyBinding::new("down", MoveToEnd, c),
            KeyBinding::new("ctrl-a", MoveToStart, c),
            KeyBinding::new("ctrl-e", MoveToEnd, c),
            KeyBinding::new("alt-backspace", DeleteWordLeft, c),
            KeyBinding::new("alt-delete", DeleteWordRight, c),
            KeyBinding::new("cmd-backspace", DeleteToStart, c),
            KeyBinding::new("cmd-delete", DeleteToEnd, c),
            KeyBinding::new("ctrl-k", DeleteToEnd, c),
            KeyBinding::new("cmd-a", SelectAll, c),
            KeyBinding::new("cmd-c", Copy, c),
            KeyBinding::new("cmd-x", Cut, c),
            KeyBinding::new("cmd-v", Paste, c),
            KeyBinding::new("cmd-z", Undo, c),
            KeyBinding::new("cmd-shift-z", Redo, c),
            KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, c),
        ]);
    } else {
        b.extend([
            KeyBinding::new("ctrl-left", MoveWordLeft, c),
            KeyBinding::new("ctrl-right", MoveWordRight, c),
            KeyBinding::new("ctrl-shift-left", SelectWordLeft, c),
            KeyBinding::new("ctrl-shift-right", SelectWordRight, c),
            KeyBinding::new("ctrl-backspace", DeleteWordLeft, c),
            KeyBinding::new("ctrl-delete", DeleteWordRight, c),
            KeyBinding::new("ctrl-a", SelectAll, c),
            KeyBinding::new("ctrl-c", Copy, c),
            KeyBinding::new("ctrl-insert", Copy, c),
            KeyBinding::new("ctrl-x", Cut, c),
            KeyBinding::new("shift-delete", Cut, c),
            KeyBinding::new("ctrl-v", Paste, c),
            KeyBinding::new("shift-insert", Paste, c),
            KeyBinding::new("ctrl-z", Undo, c),
            KeyBinding::new("ctrl-y", Redo, c),
            KeyBinding::new("ctrl-shift-z", Redo, c),
        ]);
    }
    b
}

/// The default key bindings for this platform (see the module docs).
pub fn default_bindings() -> Vec<KeyBinding> {
    let mac = cfg!(target_os = "macos");
    let mut b = browser_bindings(mac);
    b.extend(content_bindings(mac));
    b.extend(address_bar_bindings(mac));
    b
}

/// Bind the default keys and install the application-level handlers.
pub fn init(cx: &mut App) {
    cx.bind_keys(default_bindings());
    cx.on_action(|_: &Quit, cx| {
        tracing::info!("quit requested");
        cx.quit();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Action;

    fn bound<'a>(bindings: &'a [KeyBinding], action: &dyn Action) -> Vec<&'a KeyBinding> {
        bindings
            .iter()
            .filter(|b| b.action().partial_eq(action))
            .collect()
    }

    #[test]
    fn quit_is_bound_only_on_macos() {
        assert_eq!(bound(&browser_bindings(true), &Quit).len(), 1);
        assert!(bound(&browser_bindings(false), &Quit).is_empty());
    }

    #[test]
    fn every_platform_has_the_essential_shortcuts() {
        for mac in [true, false] {
            let all: Vec<KeyBinding> = browser_bindings(mac)
                .into_iter()
                .chain(content_bindings(mac))
                .chain(address_bar_bindings(mac))
                .collect();
            let essential: [&dyn Action; 22] = [
                &Back,
                &Forward,
                &Reload,
                &HardReload,
                &FocusAddressBar,
                &NewTab,
                &CloseTab,
                &CloseWindow,
                &NextTab,
                &PreviousTab,
                &SelectTab1,
                &SelectTab8,
                &SelectLastTab,
                &ZoomIn,
                &ZoomOut,
                &ZoomReset,
                &ScrollPageDown,
                &MoveWordLeft,
                &SelectAll,
                &Paste,
                &Undo,
                &Redo,
            ];
            for action in essential {
                assert!(
                    !bound(&all, action).is_empty(),
                    "{} unbound (mac = {mac})",
                    action.name()
                );
            }
        }
    }

    #[test]
    fn windows_linux_conventions() {
        let b = browser_bindings(false);
        assert_eq!(bound(&b, &CloseTab).len(), 2, "ctrl-w and ctrl-f4");
        assert_eq!(bound(&b, &FocusAddressBar).len(), 3, "ctrl-l, alt-d, f6");
        assert_eq!(bound(&b, &Back).len(), 1);
        assert_eq!(bound(&b, &HardReload).len(), 3);
    }
}
