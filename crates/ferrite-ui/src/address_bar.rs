//! The address bar: a single-line text input built on GPUI primitives, a
//! thin view over the pure [`LineEditor`] model.
//!
//! - Not focused (or focused without edits), it shows the tab's URL with the
//!   host emphasized; editing starts from the full URL.
//! - Keyboard and IME: actions in the [`ADDRESS_BAR_CONTEXT`] key context
//!   (see `actions.rs`) and [`EntityInputHandler`] for typed text and IME
//!   composition (the marked text is drawn underlined).
//! - Mouse: the first click into an unfocused field selects everything on
//!   mouse up (unless the mouse dragged); in a focused field, click places
//!   the caret, shift-click extends, double-click selects a word (dragging
//!   extends by words), triple-click selects all.
//! - Enter emits [`AddressBarEvent::Submit`] with the input for
//!   `EngineCommand::Navigate`; Escape reverts edits, or, without edits,
//!   emits [`AddressBarEvent::Dismiss`] so the window refocuses the page.
//! - The security indicator shows the committed document's
//!   [`SecurityState`].

use std::ops::Range;

use ferrite_engine::SecurityState;
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, DispatchPhase, Element,
    ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle,
    Focusable, GlobalElementId, Hsla, InspectorElementId, InteractiveElement, IntoElement,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, Render, ShapedLine, SharedString, Style, Styled, Subscription, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window, div, fill, point, prelude::FluentBuilder, px, relative,
    size, svg,
};

use crate::actions::{
    ADDRESS_BAR_CONTEXT, Backspace, Copy, Cut, Delete, DeleteToEnd, DeleteToStart, DeleteWordLeft,
    DeleteWordRight, MoveLeft, MoveRight, MoveToEnd, MoveToStart, MoveWordLeft, MoveWordRight,
    Paste, Redo, Revert, SelectAll, SelectLeft, SelectRight, SelectToEnd, SelectToStart,
    SelectWordLeft, SelectWordRight, ShowCharacterPalette, Submit, Undo,
};
use crate::assets::icon;
use crate::line_editor::{LineEditor, Motion, WordStyle};
use crate::tab_model::{MAX_DISPLAY_URL_LEN, truncate_bytes};
use crate::theme::{Theme, metrics};

/// Shown when the field is empty.
pub const PLACEHOLDER: &str = "Search or enter address";
/// Font size of the field's text (logical px).
const FONT_SIZE: f32 = 13.0;
/// Mouse travel (logical px) after a focusing click that turns it into a
/// drag selection instead of "select all".
const DRAG_THRESHOLD: f32 = 3.0;

/// Events the address bar emits to the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddressBarEvent {
    /// Enter: navigate to this input (already trimmed, never empty).
    Submit(String),
    /// Escape without edits: return focus to the page.
    Dismiss,
}

/// How a mouse drag extends the selection.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Drag {
    Chars,
    /// Double-click drag: whole words, around the word first clicked.
    Words(Range<usize>),
    /// Triple-click: everything stays selected.
    All,
}

/// The address bar view. See the module docs.
pub struct AddressBar {
    focus: FocusHandle,
    theme: Theme,
    editor: LineEditor,
    /// The tab's URL (untruncated): shown when not editing and submitted by
    /// Enter when the text was not edited.
    url: String,
    security: Option<SecurityState>,
    /// The user edited the text since it last showed `url`.
    dirty: bool,
    drag: Option<Drag>,
    drag_origin: Point<Pixels>,
    /// A click focused the field: select everything on mouse up.
    select_all_on_up: bool,
    /// The line painted last frame, its bounds, and whether it showed the
    /// editor's text (not the placeholder), for mouse and IME geometry.
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    layout_is_text: bool,
    /// Horizontal scroll of the text inside the field.
    scroll_x: Pixels,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AddressBarEvent> for AddressBar {}

impl Focusable for AddressBar {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl AddressBar {
    pub fn new(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let blur = cx.on_blur(&focus, window, |this: &mut Self, _window, cx| {
            this.drag = None;
            this.select_all_on_up = false;
            this.scroll_x = px(0.);
            if !this.dirty {
                this.editor.set_text(&this.url);
            }
            cx.notify();
        });
        Self {
            focus,
            theme,
            editor: LineEditor::new(),
            url: String::new(),
            security: None,
            dirty: false,
            drag: None,
            drag_origin: Point::default(),
            select_all_on_up: false,
            last_layout: None,
            last_bounds: None,
            layout_is_text: false,
            scroll_x: px(0.),
            _subscriptions: vec![blur],
        }
    }

    pub fn text(&self) -> &str {
        self.editor.text()
    }

    pub fn editor(&self) -> &LineEditor {
        &self.editor
    }

    /// Whether the user has edited the text.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// Window bounds of the text area painted last frame.
    pub fn text_bounds(&self) -> Option<Bounds<Pixels>> {
        self.last_bounds
    }

    /// The security state the indicator shows.
    pub fn security(&self) -> Option<&SecurityState> {
        self.security.as_ref()
    }

    /// Show the tab's URL and security state. Edits in progress are kept;
    /// otherwise the text follows the URL (a focused field with everything
    /// selected stays fully selected).
    pub fn set_url(&mut self, url: &str, security: Option<SecurityState>, cx: &mut Context<Self>) {
        self.security = security;
        if self.url != url {
            self.url = url.to_owned();
            if !self.dirty {
                let all = self.editor.is_all_selected() && !self.editor.is_empty();
                self.editor.set_text(url);
                if all {
                    self.editor.select_all();
                }
            }
        }
        cx.notify();
    }

    /// Take the in-progress edit (for stashing when the tab is switched).
    pub fn take_edit(&mut self) -> Option<LineEditor> {
        self.dirty.then(|| self.editor.clone())
    }

    /// Switch to another tab's URL, restoring its stashed edit if any.
    pub fn show_tab(
        &mut self,
        url: &str,
        security: Option<SecurityState>,
        edit: Option<LineEditor>,
        cx: &mut Context<Self>,
    ) {
        self.url = url.to_owned();
        self.security = security;
        match edit {
            Some(editor) => {
                self.editor = editor;
                self.dirty = true;
            }
            None => {
                self.editor.set_text(url);
                self.dirty = false;
            }
        }
        self.scroll_x = px(0.);
        self.drag = None;
        cx.notify();
    }

    /// Focus the field and select its text (Cmd/Ctrl+L, Alt+D, F6).
    pub fn focus_and_select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.editor.select_all();
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn selection_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn text_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dirty = true;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn motion(
        &mut self,
        motion: Motion,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.move_caret(motion, extend);
        self.selection_changed(window, cx);
    }

    /// Run an editing operation; `false` from it means nothing changed (the
    /// system bell plays).
    fn edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        op: impl FnOnce(&mut LineEditor) -> bool,
    ) {
        if op(&mut self.editor) {
            self.text_changed(window, cx);
        } else {
            window.play_system_bell();
        }
    }

    // --- actions --------------------------------------------------------

    fn move_left(&mut self, _: &MoveLeft, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::Left, false, w, cx);
    }
    fn move_right(&mut self, _: &MoveRight, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::Right, false, w, cx);
    }
    fn select_left(&mut self, _: &SelectLeft, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::Left, true, w, cx);
    }
    fn select_right(&mut self, _: &SelectRight, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::Right, true, w, cx);
    }
    fn move_word_left(&mut self, _: &MoveWordLeft, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::WordLeft(WordStyle::platform()), false, w, cx);
    }
    fn move_word_right(&mut self, _: &MoveWordRight, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::WordRight(WordStyle::platform()), false, w, cx);
    }
    fn select_word_left(&mut self, _: &SelectWordLeft, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::WordLeft(WordStyle::platform()), true, w, cx);
    }
    fn select_word_right(&mut self, _: &SelectWordRight, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::WordRight(WordStyle::platform()), true, w, cx);
    }
    fn move_to_start(&mut self, _: &MoveToStart, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::LineStart, false, w, cx);
    }
    fn move_to_end(&mut self, _: &MoveToEnd, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::LineEnd, false, w, cx);
    }
    fn select_to_start(&mut self, _: &SelectToStart, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::LineStart, true, w, cx);
    }
    fn select_to_end(&mut self, _: &SelectToEnd, w: &mut Window, cx: &mut Context<Self>) {
        self.motion(Motion::LineEnd, true, w, cx);
    }
    fn select_all(&mut self, _: &SelectAll, w: &mut Window, cx: &mut Context<Self>) {
        self.editor.select_all();
        self.selection_changed(w, cx);
    }
    fn backspace(&mut self, _: &Backspace, w: &mut Window, cx: &mut Context<Self>) {
        self.edit(w, cx, LineEditor::backspace);
    }
    fn delete(&mut self, _: &Delete, w: &mut Window, cx: &mut Context<Self>) {
        self.edit(w, cx, LineEditor::delete_forward);
    }
    fn delete_word_left(&mut self, _: &DeleteWordLeft, w: &mut Window, cx: &mut Context<Self>) {
        self.edit(w, cx, |e| e.delete_word_backward(WordStyle::platform()));
    }
    fn delete_word_right(&mut self, _: &DeleteWordRight, w: &mut Window, cx: &mut Context<Self>) {
        self.edit(w, cx, |e| e.delete_word_forward(WordStyle::platform()));
    }
    fn delete_to_start(&mut self, _: &DeleteToStart, w: &mut Window, cx: &mut Context<Self>) {
        self.edit(w, cx, LineEditor::delete_to_line_start);
    }
    fn delete_to_end(&mut self, _: &DeleteToEnd, w: &mut Window, cx: &mut Context<Self>) {
        self.edit(w, cx, LineEditor::delete_to_line_end);
    }
    fn undo(&mut self, _: &Undo, w: &mut Window, cx: &mut Context<Self>) {
        self.edit(w, cx, LineEditor::undo);
    }
    fn redo(&mut self, _: &Redo, w: &mut Window, cx: &mut Context<Self>) {
        self.edit(w, cx, LineEditor::redo);
    }

    /// The text to put on the clipboard for the selection: the full URL when
    /// an unedited (possibly display-truncated) URL is entirely selected.
    fn clipboard_text(&self) -> Option<String> {
        if !self.dirty && self.editor.is_all_selected() && !self.url.is_empty() {
            return Some(self.url.clone());
        }
        self.editor.copy()
    }

    fn copy(&mut self, _: &Copy, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.clipboard_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn cut(&mut self, _: &Cut, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.clipboard_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.edit(w, cx, |e| e.cut().is_some());
        }
    }

    fn paste(&mut self, _: &Paste, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.editor.paste(&text);
            self.text_changed(w, cx);
        }
    }

    fn submit(&mut self, _: &Submit, _w: &mut Window, cx: &mut Context<Self>) {
        let input = if self.dirty {
            self.editor.text().trim().to_owned()
        } else {
            self.url.trim().to_owned()
        };
        if input.is_empty() {
            return;
        }
        self.url = input.clone();
        self.editor.set_text(&input);
        self.dirty = false;
        cx.emit(AddressBarEvent::Submit(input));
        cx.notify();
    }

    fn revert(&mut self, _: &Revert, w: &mut Window, cx: &mut Context<Self>) {
        if self.dirty {
            self.dirty = false;
            self.editor.set_text(&self.url);
            self.editor.select_all();
            w.notify_text_input_changed(&self.focus);
            cx.notify();
        } else {
            cx.emit(AddressBarEvent::Dismiss);
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        w: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        w.show_character_palette();
    }

    // --- mouse ------------------------------------------------------------

    /// The text offset under a window position (0 while the placeholder is
    /// shown).
    fn index_for_position(&self, position: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (self.last_bounds, self.last_layout.as_ref()) else {
            return 0;
        };
        if !self.layout_is_text {
            return 0;
        }
        let x = position.x - bounds.left() + self.scroll_x;
        if x <= px(0.) {
            return 0;
        }
        self.editor.clamp_offset(line.closest_index_for_x(x))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Keep the tab strip's window drag and other parents out of it.
        cx.stop_propagation();
        window.request_virtual_keyboard();
        let index = self.index_for_position(event.position);
        self.drag_origin = event.position;
        if !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
            self.select_all_on_up = true;
            self.editor.move_to(index, false);
            self.drag = Some(Drag::Chars);
            self.selection_changed(window, cx);
            return;
        }
        match event.click_count {
            0 | 1 => {
                self.editor.move_to(index, event.modifiers.shift);
                self.drag = Some(Drag::Chars);
            }
            2 => {
                self.editor.select_word_at(index);
                self.drag = Some(Drag::Words(self.editor.selection()));
            }
            _ => {
                self.editor.select_all();
                self.drag = Some(Drag::All);
            }
        }
        self.selection_changed(window, cx);
    }

    fn drag_to(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.clone() else {
            return;
        };
        if self.select_all_on_up {
            let d = position - self.drag_origin;
            if f32::from(d.x).abs() < DRAG_THRESHOLD && f32::from(d.y).abs() < DRAG_THRESHOLD {
                return;
            }
            self.select_all_on_up = false;
        }
        let index = self.index_for_position(position);
        match drag {
            Drag::Chars => self.editor.move_to(index, true),
            Drag::Words(original) => self.editor.select_words_to(original, index),
            Drag::All => return,
        }
        self.selection_changed(window, cx);
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.select_all_on_up) {
            self.editor.select_all();
            self.selection_changed(window, cx);
        }
        self.drag = None;
    }

    // --- rendering ----------------------------------------------------------

    /// The text and runs to shape: the URL with its host emphasized while
    /// not editing, the editor's text (with the composition underlined)
    /// while editing, or the placeholder. The flag says whether the text is
    /// the editor's.
    fn display(&self, focused: bool, font: &gpui::Font) -> (SharedString, Vec<TextRun>, bool) {
        let theme = &self.theme;
        let run = |len: usize, color: Hsla| TextRun {
            len,
            font: font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        if self.editor.is_empty() {
            let text = SharedString::from(PLACEHOLDER);
            let runs = vec![run(text.len(), theme.text_disabled)];
            return (text, runs, false);
        }
        if !focused && !self.dirty {
            let shown = truncate_bytes(self.editor.text(), MAX_DISPLAY_URL_LEN);
            let (scheme, host, rest) = url_parts(shown);
            let runs = [
                (scheme, theme.text_muted),
                (host, theme.text),
                (rest, theme.text_muted),
            ]
            .into_iter()
            .filter(|(len, _)| *len > 0)
            .map(|(len, color)| run(len, color))
            .collect();
            return (SharedString::from(shown.to_owned()), runs, true);
        }
        let text = self.editor.text();
        let runs = match self.editor.marked_range() {
            Some(marked) if marked.end <= text.len() && marked.start < marked.end => {
                let underline = UnderlineStyle {
                    thickness: px(1.),
                    color: Some(theme.text),
                    wavy: false,
                };
                [
                    (marked.start, None),
                    (marked.len(), Some(underline)),
                    (text.len() - marked.end, None),
                ]
                .into_iter()
                .filter(|(len, _)| *len > 0)
                .map(|(len, underline)| TextRun {
                    underline,
                    ..run(len, theme.text)
                })
                .collect()
            }
            _ => vec![run(text.len(), theme.text)],
        };
        (SharedString::from(text.to_owned()), runs, true)
    }

    fn render_indicator(&self) -> gpui::AnyElement {
        let theme = &self.theme;
        let icon_el = |path: &'static str, color: Hsla| {
            svg()
                .path(path)
                .flex_none()
                .size(px(14.))
                .text_color(color)
                .into_any_element()
        };
        match &self.security {
            Some(SecurityState::Secure { .. }) => icon_el(icon::LOCK, theme.secure),
            Some(SecurityState::Internal) => icon_el(icon::INFO, theme.internal),
            Some(SecurityState::Local) => icon_el(icon::PAGE, theme.text_muted),
            Some(SecurityState::Insecure) => div()
                .id("not-secure")
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .pr(px(8.))
                .mr(px(2.))
                .border_r_1()
                .border_color(theme.border_subtle)
                .child(icon_el(icon::WARNING, theme.insecure))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.insecure)
                        .child("Not secure"),
                )
                .into_any_element(),
            None => icon_el(icon::SEARCH, theme.text_disabled),
        }
    }
}

/// Byte lengths of (scheme + "://", host, rest) of a URL for display;
/// text without "://" is all host.
pub fn url_parts(url: &str) -> (usize, usize, usize) {
    let Some(sep) = url.find("://") else {
        return (0, url.len(), 0);
    };
    let scheme = sep + 3;
    let after = url.get(scheme..).unwrap_or("");
    let host = after.find(['/', '?', '#']).unwrap_or(after.len());
    (scheme, host, url.len() - scheme - host)
}

impl EntityInputHandler for AddressBar {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.editor.range_from_utf16(&range_utf16);
        *actual_range = Some(self.editor.range_to_utf16(&range));
        self.editor.text().get(range).map(str::to_owned)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.editor.range_to_utf16(&self.editor.selection()),
            reversed: self.editor.is_reversed(),
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.editor
            .marked_range()
            .map(|r| self.editor.range_to_utf16(&r))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.unmark();
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.editor.paste(&text);
            self.text_changed(window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16.map(|r| self.editor.range_from_utf16(&r));
        self.editor.replace_range(range, text);
        self.text_changed(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16.map(|r| self.editor.range_from_utf16(&r));
        let selected = new_selected_range_utf16.map(|r| {
            utf16_to_byte_offset(new_text, r.start)..utf16_to_byte_offset(new_text, r.end)
        });
        self.editor.replace_and_mark(range, new_text, selected);
        self.text_changed(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_layout.as_ref()?;
        if !self.layout_is_text {
            return Some(Bounds::new(bounds.origin, size(px(1.), bounds.size.height)));
        }
        let range = self.editor.range_from_utf16(&range_utf16);
        let left = bounds.left() - self.scroll_x;
        Some(Bounds::from_corners(
            point(left + line.x_for_index(range.start), bounds.top()),
            point(left + line.x_for_index(range.end), bounds.bottom()),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.last_layout.as_ref()?;
        let index = self.index_for_position(position);
        Some(self.editor.offset_to_utf16(index))
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.editor.range_from_utf16(&range_utf16);
        self.editor.set_selection(range, false);
        self.selection_changed(window, cx);
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.editor.len_utf16())
    }
}

/// Byte offset of UTF-16 offset `utf16` within `text` (clamped).
fn utf16_to_byte_offset(text: &str, utf16: usize) -> usize {
    let mut count = 0;
    for (i, c) in text.char_indices() {
        if count >= utf16 {
            return i;
        }
        count += c.len_utf16();
    }
    text.len()
}

impl Render for AddressBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let focused = self.focus.is_focused(window);
        div()
            .id("address-bar")
            .key_context(ADDRESS_BAR_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::move_left))
            .on_action(cx.listener(Self::move_right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::move_word_left))
            .on_action(cx.listener(Self::move_word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::move_to_start))
            .on_action(cx.listener(Self::move_to_end))
            .on_action(cx.listener(Self::select_to_start))
            .on_action(cx.listener(Self::select_to_end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::delete_to_start))
            .on_action(cx.listener(Self::delete_to_end))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::revert))
            .on_action(cx.listener(Self::show_character_palette))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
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
                    d.border_color(theme.focus_ring)
                        .shadow(vec![gpui::BoxShadow {
                            color: Hsla {
                                a: 0.35,
                                ..theme.focus_ring
                            },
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
            .cursor(CursorStyle::IBeam)
            .child(self.render_indicator())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .overflow_hidden()
                    .text_size(px(FONT_SIZE))
                    .child(AddressText { bar: cx.entity() }),
            )
    }
}

/// The element that shapes and paints the field's line, caret and
/// selection, and registers the IME input handler.
struct AddressText {
    bar: Entity<AddressBar>,
}

struct TextPrepaint {
    line: ShapedLine,
    is_text: bool,
    scroll_x: Pixels,
    caret: Option<Pixels>,
    selection: Option<(Pixels, Pixels)>,
    focused: bool,
}

impl Element for AddressText {
    type RequestLayoutState = ();
    type PrepaintState = TextPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let bar = self.bar.read(cx);
        let focused = bar.focus.is_focused(window);
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let (text, runs, is_text) = bar.display(focused, &style.font());
        let line = window
            .text_system()
            .shape_line(text, font_size, &runs, None);

        let editing = focused && is_text;
        let cursor = bar.editor.cursor();
        let selection = bar.editor.selection();
        let (caret, selection) = if !focused {
            (None, None)
        } else if !is_text {
            (Some(px(0.)), None)
        } else if selection.is_empty() {
            (Some(line.x_for_index(cursor)), None)
        } else {
            (
                None,
                Some((
                    line.x_for_index(selection.start),
                    line.x_for_index(selection.end),
                )),
            )
        };

        // Keep the caret in view while editing; show the start otherwise.
        let width = bounds.size.width;
        let margin = px(2.);
        let mut scroll_x = if editing { bar.scroll_x } else { px(0.) };
        if editing {
            let caret_x = line.x_for_index(cursor);
            if caret_x - scroll_x > width - margin {
                scroll_x = caret_x - width + margin;
            }
            if caret_x < scroll_x {
                scroll_x = caret_x;
            }
            let max = (line.width() - width + margin).max(px(0.));
            scroll_x = scroll_x.clamp(px(0.), max);
        }
        TextPrepaint {
            line,
            is_text,
            scroll_x,
            caret,
            selection,
            focused,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (focus, theme) = {
            let bar = self.bar.read(cx);
            (bar.focus.clone(), bar.theme)
        };
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.bar.clone()),
            cx,
        );

        // Drag selection follows the mouse anywhere in the window.
        let bar = self.bar.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || event.pressed_button != Some(MouseButton::Left) {
                return;
            }
            bar.update(cx, |bar, cx| {
                if bar.drag.is_some() {
                    bar.drag_to(event.position, window, cx);
                }
            });
        });

        let left = bounds.left() - prepaint.scroll_x;
        let line_height = bounds.size.height;
        let mid = bounds.top() + line_height / 2.;
        let highlight = px(FONT_SIZE * 1.45);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if let Some((a, b)) = prepaint.selection {
                let color = Hsla {
                    a: if prepaint.focused { 0.38 } else { 0.2 },
                    ..theme.accent
                };
                window.paint_quad(fill(
                    Bounds::from_corners(
                        point(left + a, mid - highlight / 2.),
                        point(left + b, mid + highlight / 2.),
                    ),
                    color,
                ));
            }
            if let Err(err) = prepaint.line.paint(
                point(left, bounds.top()),
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            ) {
                tracing::warn!("address bar text failed to paint: {err:#}");
            }
            if let Some(x) = prepaint.caret {
                let caret_height = px(FONT_SIZE * 1.3);
                window.paint_quad(fill(
                    Bounds::new(
                        point(left + x, mid - caret_height / 2.),
                        size(px(1.5), caret_height),
                    ),
                    theme.focus_ring,
                ));
            }
        });

        let line = prepaint.line.clone();
        let (is_text, scroll_x) = (prepaint.is_text, prepaint.scroll_x);
        self.bar.update(cx, |bar, _cx| {
            bar.last_layout = Some(line);
            bar.last_bounds = Some(bounds);
            bar.layout_is_text = is_text;
            bar.scroll_x = scroll_x;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_display_parts() {
        assert_eq!(url_parts("https://example.com/a?b#c"), (8, 11, 6));
        assert_eq!(url_parts("ferrite://demo"), (10, 4, 0));
        assert_eq!(url_parts("not a url"), (0, 9, 0));
        assert_eq!(url_parts("https://ü.example/ä"), (8, 10, 3));
        assert_eq!(url_parts("x://"), (4, 0, 0));
        assert_eq!(url_parts(""), (0, 0, 0));
    }

    #[test]
    fn utf16_offsets_within_inserted_text() {
        assert_eq!(utf16_to_byte_offset("a🙂b", 0), 0);
        assert_eq!(utf16_to_byte_offset("a🙂b", 1), 1);
        assert_eq!(utf16_to_byte_offset("a🙂b", 3), 5);
        assert_eq!(utf16_to_byte_offset("a🙂b", 2), 5);
        assert_eq!(utf16_to_byte_offset("a🙂b", 99), 6);
    }
}
