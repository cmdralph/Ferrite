//! `innerText` and `outerText` (HTML §3.2.8.1 "The innerText and
//! outerText properties"): the getter's "rendered text collection steps"
//! over the page's computed styles, and the setters' "rendered text
//! fragment".
//!
//! The getter needs the CSS text boxes a Text node produces after
//! `white-space` processing. Ferrite reads that from computed styles
//! rather than line boxes: white space collapses per `white-space-collapse`
//! across inline boundaries, collapsible spaces at the start and end of
//! every line (block boundaries, `<br>`, cell and row separators) are
//! removed, and `text-transform` applies. Line breaks introduced only by
//! wrapping are not line ends here (the spec removes trailing spaces only
//! on the last line of a block or before `<br>`, which is the same).

use ferrite_css::StyleMap;
use ferrite_css::values::{
    Display, DisplayInternal, DisplayOutside, TextTransform, Visibility, WhiteSpaceCollapse,
};
use ferrite_dom::{Document, NodeData, NodeId, atoms};
use ferrite_script::{CallArgs, Realm, Throw, Value};

use super::super::dom_exception::dom_exception;
use super::super::dom_exception::throw_dom_error;
use super::super::{node, post_insert, webidl, with_doc, with_page};
use super::reflect::this_element;

const I: &str = "HTMLElement";

/// Nodes the getter visits at most (a hostile document of millions of
/// nodes still returns in bounded time; the rest is not collected).
const MAX_NODES: usize = 1 << 22;

/// One item of the rendered text collection steps' results.
#[derive(Debug, PartialEq)]
enum Item {
    /// Text, and whether it ends with a space produced by collapsing
    /// (removed if a line ends right after it).
    Text(String, bool),
    /// A required line break count.
    Breaks(u32),
}

/// The text accumulated so far and the white space state that crosses
/// inline boundaries.
struct Collector<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    items: Vec<Item>,
    /// The last code point emitted was a collapsible space, or a line
    /// starts here: a following collapsible space is removed.
    suppress_space: bool,
    visited: usize,
    /// Inside a `select` element's box, whose `optgroup` and `option`
    /// children have block-level boxes whatever their computed style.
    select_depth: u32,
}

/// A step of the collector's walk.
enum Frame {
    /// Collect a node (its children are pushed after it).
    Enter(NodeId),
    /// Finish an element whose children were collected.
    Exit(Exit),
}

/// What the steps after an element's children need from the steps before
/// them.
struct Exit {
    node: NodeId,
    /// The element is a `select` (its children raised `select_depth`).
    select: bool,
    display: Option<Display>,
    /// Rendered and visible (steps 2 and 3): its own items are added.
    emits: bool,
    line_box: bool,
    block: bool,
    paragraph: bool,
}

fn is_block_level(display: Display) -> bool {
    matches!(
        display,
        Display::Normal {
            outside: DisplayOutside::Block,
            ..
        } | Display::Internal(DisplayInternal::TableCaption)
    )
}

/// Whether `display` starts a new line for white space processing: block
/// containers and table parts that are not inline-level.
fn breaks_lines(display: Display) -> bool {
    match display {
        Display::None | Display::Contents => false,
        Display::Normal { outside, .. } => outside != DisplayOutside::Inline,
        Display::Internal(_) => true,
    }
}

impl Collector<'_> {
    fn display(&self, node: NodeId) -> Option<Display> {
        self.styles.get(node).map(|s| s.display())
    }

    /// End the current line: a trailing collapsible space is removed and
    /// the next line starts with space suppression.
    fn end_line(&mut self) {
        for item in self.items.iter_mut().rev() {
            match item {
                Item::Breaks(_) => break,
                Item::Text(t, _) if t.is_empty() => continue,
                Item::Text(t, collapsible_end) => {
                    if *collapsible_end {
                        t.pop();
                        *collapsible_end = false;
                    }
                    break;
                }
            }
        }
        self.suppress_space = true;
    }

    /// Push a separator (`\n`, `\t`) after which a line starts.
    fn push_separator(&mut self, separator: &str) {
        self.items.push(Item::Text(separator.to_string(), false));
        self.suppress_space = true;
    }

    /// HTML "rendered text collection steps" for the children of `root`,
    /// in tree order. The walk keeps its own stack of frames rather than
    /// recursing, so the depth of the tree costs heap, not native stack.
    fn collect_children(&mut self, root: NodeId) {
        let mut stack: Vec<Frame> = Vec::new();
        let select = self.push_children(root, &mut stack);
        while let Some(frame) = stack.pop() {
            match frame {
                Frame::Enter(node) => self.enter(node, &mut stack),
                Frame::Exit(exit) => self.exit(exit),
            }
        }
        if select {
            self.select_depth -= 1;
        }
    }

    /// Push the children of `node` that step 3 gives boxes (inside
    /// `select` only `optgroup` and `option`, inside such an `optgroup`
    /// only `option`) so that they pop in tree order. Returns whether
    /// `node` is a `select`, whose box its children are now inside
    /// (`select_depth` was raised; the caller lowers it after them).
    fn push_children(&mut self, node: NodeId, stack: &mut Vec<Frame>) -> bool {
        let doc = self.doc;
        let select = doc.is_html_element(node, &atoms::SELECT);
        let optgroup = self.select_depth > 0 && doc.is_html_element(node, &atoms::OPTGROUP);
        if select {
            self.select_depth += 1;
        }
        let mut child = doc.last_child(node);
        while let Some(c) = child {
            let keep = if select {
                doc.is_html_element(c, &atoms::OPTION) || doc.is_html_element(c, &atoms::OPTGROUP)
            } else if optgroup {
                doc.is_html_element(c, &atoms::OPTION)
            } else {
                true
            };
            if keep {
                stack.push(Frame::Enter(c));
            }
            child = doc.prev_sibling(c);
        }
        select
    }

    /// The steps for `node` before its children: Text nodes entirely,
    /// and for elements the line ends and required line breaks that
    /// precede the children (steps 8 and 9). Pushes the element's
    /// [`Exit`] frame, then its children.
    fn enter(&mut self, node: NodeId, stack: &mut Vec<Frame>) {
        self.visited += 1;
        if self.visited > MAX_NODES {
            return;
        }
        let doc = self.doc;
        let styles = self.styles;
        match &doc.node(node).data {
            NodeData::Text(text) => {
                self.collect_text(node, text);
                return;
            }
            NodeData::Element(_) => {}
            _ => return,
        }
        let style = styles.get(node);
        // Step 3's boxes for `select` contents: `optgroup` and `option`
        // children are non-replaced block-level boxes.
        let select_box = self.select_depth > 0
            && (doc.is_html_element(node, &atoms::OPTION)
                || doc.is_html_element(node, &atoms::OPTGROUP));
        let rendered = select_box || style.is_some_and(|s| !s.display().is_none());
        let display = style.map(|s| s.display());
        let line_box = select_box || (rendered && display.is_some_and(breaks_lines));
        if line_box {
            self.end_line();
        }
        let block = select_box || (rendered && display.is_some_and(is_block_level));
        let paragraph = rendered && doc.is_html_element(node, &atoms::P);
        // Steps 8 and 9 put the required line breaks before the children.
        if paragraph {
            self.items.push(Item::Breaks(2));
        }
        if block {
            self.items.push(Item::Breaks(1));
        }
        // Steps 2 and 3 (applied after the children): invisible or
        // unrendered elements add nothing of their own.
        let visible = style.map_or(select_box, |s| {
            s.inherited.visibility == Visibility::Visible
        });
        stack.push(Frame::Exit(Exit {
            node,
            select: doc.is_html_element(node, &atoms::SELECT),
            display,
            emits: visible && rendered,
            line_box,
            block,
            paragraph,
        }));
        // Step 1.
        self.push_children(node, stack);
    }

    /// The steps for an element after its children (steps 5 to 9).
    fn exit(&mut self, exit: Exit) {
        if exit.select {
            self.select_depth -= 1;
        }
        if !exit.emits {
            return;
        }
        let node = exit.node;
        if exit.line_box {
            self.end_line();
        }
        // Step 5.
        if self.doc.is_html_element(node, &atoms::BR) {
            self.end_line();
            self.push_separator("\n");
        }
        // Steps 6 and 7.
        match exit.display.unwrap_or(Display::None) {
            Display::Internal(DisplayInternal::TableCell) if !self.last_cell(node) => {
                self.push_separator("\t");
            }
            Display::Internal(DisplayInternal::TableRow) if !self.last_row(node) => {
                self.push_separator("\n");
            }
            _ => {}
        }
        if exit.block {
            self.items.push(Item::Breaks(1));
        }
        if exit.paragraph {
            self.items.push(Item::Breaks(2));
        }
    }

    /// Step 4 for a Text node: its text after `white-space` processing and
    /// `text-transform`, unless its parent is unrendered or invisible.
    fn collect_text(&mut self, node: NodeId, text: &str) {
        let Some(parent) = self.doc.parent(node) else {
            return;
        };
        let style = self.styles.get(parent).cloned();
        // Text in an `option` box inside `select` is rendered whatever the
        // option's computed `display`.
        let in_option_box =
            self.select_depth > 0 && self.doc.is_html_element(parent, &atoms::OPTION);
        match &style {
            Some(s) if s.inherited.visibility != Visibility::Visible => return,
            Some(s) if s.display().is_none() && !in_option_box => return,
            None if !in_option_box => return,
            _ => {}
        }
        let mode = style.as_ref().map_or(WhiteSpaceCollapse::Collapse, |s| {
            s.inherited.white_space_collapse
        });
        let mut out = String::with_capacity(text.len());
        // The last code point pushed is a space produced by collapsing.
        let mut collapsed_end = false;
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match mode {
                WhiteSpaceCollapse::Collapse => {
                    if is_collapsible(c) {
                        if !self.suppress_space {
                            out.push(' ');
                            collapsed_end = true;
                            self.suppress_space = true;
                        }
                    } else {
                        out.push(c);
                        collapsed_end = false;
                        self.suppress_space = false;
                    }
                }
                WhiteSpaceCollapse::PreserveBreaks => {
                    if c == '\n' || c == '\r' {
                        if c == '\r' && chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                        if collapsed_end {
                            out.pop();
                        } else if out.is_empty() {
                            self.end_line();
                        }
                        out.push('\n');
                        collapsed_end = false;
                        self.suppress_space = true;
                    } else if c == ' ' || c == '\t' {
                        if !self.suppress_space {
                            out.push(' ');
                            collapsed_end = true;
                            self.suppress_space = true;
                        }
                    } else {
                        out.push(c);
                        collapsed_end = false;
                        self.suppress_space = false;
                    }
                }
                WhiteSpaceCollapse::Preserve | WhiteSpaceCollapse::BreakSpaces => {
                    if c == '\r' {
                        if chars.peek() != Some(&'\n') {
                            out.push('\n');
                        }
                    } else {
                        out.push(c);
                    }
                    collapsed_end = false;
                    self.suppress_space = false;
                }
            }
        }
        if out.is_empty() {
            return;
        }
        let mode = style
            .as_ref()
            .map_or(TextTransform::None, |s| s.inherited.text_transform);
        let transformed = transform(&out, mode);
        self.items.push(Item::Text(transformed, collapsed_end));
    }

    /// Whether the cell is the last `table-cell` box of its row.
    fn last_cell(&self, cell: NodeId) -> bool {
        let mut next = self.doc.next_sibling(cell);
        while let Some(n) = next {
            if self.display(n) == Some(Display::Internal(DisplayInternal::TableCell)) {
                return false;
            }
            next = self.doc.next_sibling(n);
        }
        true
    }

    /// Whether the row is the last `table-row` box of its table: no later
    /// row among its siblings or in the following row groups.
    fn last_row(&self, row: NodeId) -> bool {
        let is_row = |c: &Collector<'_>, n| {
            c.display(n) == Some(Display::Internal(DisplayInternal::TableRow))
        };
        let mut next = self.doc.next_sibling(row);
        while let Some(n) = next {
            if is_row(self, n) {
                return false;
            }
            next = self.doc.next_sibling(n);
        }
        let Some(group) = self.doc.parent(row) else {
            return true;
        };
        let grouped = matches!(
            self.display(group),
            Some(Display::Internal(
                DisplayInternal::TableRowGroup
                    | DisplayInternal::TableHeaderGroup
                    | DisplayInternal::TableFooterGroup
            ))
        );
        if !grouped {
            return true;
        }
        let mut next = self.doc.next_sibling(group);
        while let Some(g) = next {
            if self.doc.children(g).any(|c| is_row(self, c)) {
                return false;
            }
            next = self.doc.next_sibling(g);
        }
        true
    }
}

/// CSS Text 3 §4.1.1: spaces, tabs and segment breaks collapse.
fn is_collapsible(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

/// CSS Text 3 §2.1 `text-transform`.
fn transform(text: &str, mode: TextTransform) -> String {
    match mode {
        TextTransform::None => text.to_string(),
        TextTransform::Uppercase => text.to_uppercase(),
        TextTransform::Lowercase => text.to_lowercase(),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(text.len());
            let mut word_start = true;
            for c in text.chars() {
                if c.is_alphanumeric() {
                    if word_start {
                        out.extend(c.to_uppercase());
                    } else {
                        out.push(c);
                    }
                    word_start = false;
                } else {
                    out.push(c);
                    word_start = c.is_whitespace();
                }
            }
            out
        }
        TextTransform::FullWidth => text
            .chars()
            .map(|c| match c {
                ' ' => '\u{3000}',
                '!'..='~' => char::from_u32(u32::from(c) - 0x21 + 0xFF01).unwrap_or(c),
                other => other,
            })
            .collect(),
    }
}

/// Steps 4–7 of the getter: drop empty strings and leading/trailing
/// required line breaks, turn each run of required line breaks into as
/// many line feeds as its largest count, and concatenate.
fn finish(items: Vec<Item>) -> String {
    let mut out = String::new();
    let mut pending: u32 = 0;
    let mut started = false;
    for item in items {
        match item {
            Item::Breaks(n) => pending = pending.max(n),
            Item::Text(t, _) if t.is_empty() => {}
            Item::Text(t, _) => {
                if started {
                    for _ in 0..pending {
                        out.push('\n');
                    }
                }
                pending = 0;
                started = true;
                out.push_str(&t);
            }
        }
    }
    out
}

/// The `innerText`/`outerText` getter for `element`, with styles current.
fn rendered_text(doc: &Document, styles: &StyleMap, element: NodeId) -> String {
    // Step 1: an element that is not being rendered returns its
    // descendant text content.
    let rendered = doc.is_connected(element)
        && styles
            .get(element)
            .is_some_and(|s| !matches!(s.display(), Display::None | Display::Contents));
    if !rendered {
        return doc.text_content(element);
    }
    let mut collector = Collector {
        doc,
        styles,
        items: Vec::new(),
        suppress_space: true,
        visited: 0,
        select_depth: u32::from(
            doc.is_html_element(element, &atoms::OPTGROUP)
                && doc
                    .ancestors(element)
                    .any(|a| doc.is_html_element(a, &atoms::SELECT)),
        ),
    };
    collector.collect_children(element);
    collector.end_line();
    finish(collector.items)
}

/// `innerText` / `outerText` getter.
pub(crate) fn inner_text_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let text = with_page(realm, |page| {
        // The getter needs up-to-date computed styles (a style flush, as
        // in every engine).
        page.update_style();
        rendered_text(&page.doc, page.styles(), element)
    })?;
    Ok(text.into())
}

/// HTML "rendered text fragment": `input` split at line breaks into Text
/// nodes and `<br>` elements, in a new fragment.
fn rendered_text_fragment(doc: &mut Document, input: &str) -> NodeId {
    let fragment = doc.create_fragment();
    let mut rest = input;
    while !rest.is_empty() {
        let end = rest.find(['\n', '\r']).unwrap_or(rest.len());
        if end > 0 {
            let text = doc.create_text(&rest[..end]);
            // Cannot fail: fresh nodes, a fragment accepts Text.
            let _ = doc.append_child(fragment, text);
        }
        rest = &rest[end..];
        while let Some(c) = rest.chars().next().filter(|&c| c == '\n' || c == '\r') {
            rest = &rest[1..];
            if c == '\r' && rest.starts_with('\n') {
                rest = &rest[1..];
            }
            let br = doc.create_html_element("br", &[]);
            let _ = doc.append_child(fragment, br);
        }
    }
    fragment
}

/// `innerText` setter: replace all children with the rendered text
/// fragment of the value.
pub(crate) fn inner_text_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let value = webidl::dom_string_null_empty(realm, args.arg(0))?;
    let fragment = with_doc(realm, |doc| rendered_text_fragment(doc, &value))?;
    node::adopt_into(realm, fragment, element)?;
    let inserted = with_doc(realm, |doc| {
        let inserted: Vec<NodeId> = doc.children(fragment).collect();
        doc.replace_all(Some(fragment), element).map(|()| inserted)
    })?;
    match inserted {
        Ok(inserted) => post_insert(realm, &inserted)?,
        Err(e) => return Err(throw_dom_error(realm, &e)),
    }
    Ok(Value::Undefined)
}

/// `outerText` setter: replace the element itself with the rendered text
/// fragment, then merge the Text nodes that end up adjacent.
pub(crate) fn outer_text_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, I)?;
    let value = webidl::dom_string_null_empty(realm, args.arg(0))?;
    let Some(parent) = with_doc(realm, |doc| doc.parent(element))? else {
        return Err(dom_exception(
            realm,
            "NoModificationAllowedError",
            "The element has no parent.",
        ));
    };
    // The new text merges with the text around it.
    let fits = with_doc(realm, |doc| {
        let around = [doc.prev_sibling(element), doc.next_sibling(element)];
        let around = around.into_iter().flatten().filter_map(|n| doc.text(n));
        webidl::fits_string(around.chain([value.as_str()]))
    })?;
    if !fits {
        return Err(webidl::string_too_long(realm));
    }
    let (fragment, next, previous) = with_doc(realm, |doc| {
        let next = doc.next_sibling(element);
        let previous = doc.prev_sibling(element);
        let fragment = rendered_text_fragment(doc, &value);
        if doc.first_child(fragment).is_none() {
            let empty = doc.create_text("");
            let _ = doc.append_child(fragment, empty);
        }
        (fragment, next, previous)
    })?;
    node::adopt_into(realm, fragment, parent)?;
    let result = with_doc(realm, |doc| {
        let inserted: Vec<NodeId> = doc.children(fragment).collect();
        doc.replace_child_checked(element, fragment, parent)?;
        if let Some(next) = next
            && let Some(before) = doc.prev_sibling(next)
        {
            merge_with_next_text(doc, before)?;
        }
        if let Some(previous) = previous {
            merge_with_next_text(doc, previous)?;
        }
        Ok(inserted)
    })?;
    match result {
        Ok(inserted) => post_insert(realm, &inserted)?,
        Err(e) => return Err(throw_dom_error(realm, &e)),
    }
    Ok(Value::Undefined)
}

/// HTML "merge with the next text node".
fn merge_with_next_text(
    doc: &mut Document,
    node: NodeId,
) -> Result<(), ferrite_dom::error::DomError> {
    if doc.text(node).is_none() {
        return Ok(());
    }
    let Some(next) = doc.next_sibling(node) else {
        return Ok(());
    };
    let Some(data) = doc.text(next).map(str::to_string) else {
        return Ok(());
    };
    doc.append_data(node, &data)?;
    doc.remove(next);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_collapses_required_breaks() {
        let items = vec![
            Item::Breaks(2),
            Item::Text("a".into(), false),
            Item::Breaks(1),
            Item::Breaks(2),
            Item::Text(String::new(), false),
            Item::Text("b".into(), false),
            Item::Breaks(1),
        ];
        assert_eq!(finish(items), "a\n\nb");
    }

    #[test]
    fn text_transform() {
        assert_eq!(
            transform("hello world", TextTransform::Capitalize),
            "Hello World"
        );
        assert_eq!(transform("ab", TextTransform::Uppercase), "AB");
        assert_eq!(
            transform("A!", TextTransform::FullWidth),
            "\u{FF21}\u{FF01}"
        );
    }
}
