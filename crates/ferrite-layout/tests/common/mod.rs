//! Test helpers: documents from HTML, styles built directly as
//! `ComputedStyle`s (no CSS parser), layout with the Ahem test font.
#![allow(dead_code)]

use std::sync::Arc;

use ferrite_css::computed::{BoxGroup, InheritedGroup, SpacingGroup};
use ferrite_css::values::*;
use ferrite_css::{ComputedStyle, PseudoElement, StyleMap};
use ferrite_dom::{Document, NodeData, NodeId};
pub use ferrite_gfx::Size as GSize;
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Point, Rect};
use ferrite_layout::fragment::{BoxFragment, Fragment, FragmentTree};
use ferrite_layout::{ImageResources, LayoutContext, LayoutStats, LayoutTree};

pub type StyleFn = Box<dyn Fn(&mut ComputedStyle)>;

/// A rule: selector (`tag`, `#id`, `.class`, `*`) and a mutation.
pub struct Rule {
    pub sel: String,
    pub pseudo: Option<PseudoElement>,
    pub f: StyleFn,
}

pub fn rule(sel: &str, f: impl Fn(&mut ComputedStyle) + 'static) -> Rule {
    Rule {
        sel: sel.to_owned(),
        pseudo: None,
        f: Box::new(f),
    }
}

pub fn pseudo_rule(sel: &str, p: PseudoElement, f: impl Fn(&mut ComputedStyle) + 'static) -> Rule {
    Rule {
        sel: sel.to_owned(),
        pseudo: Some(p),
        f: Box::new(f),
    }
}

pub fn px(v: f32) -> LengthPercentage {
    LengthPercentage::Px(v)
}
pub fn pct(v: f32) -> LengthPercentage {
    LengthPercentage::Percent(v)
}
pub fn spx(v: f32) -> ferrite_css::values::Size {
    ferrite_css::values::Size::Length(px(v))
}
pub fn mpx(v: f32) -> LengthPercentageOrAuto {
    LengthPercentageOrAuto::Length(px(v))
}

pub fn b(s: &mut ComputedStyle) -> &mut BoxGroup {
    Arc::make_mut(&mut s.box_)
}
pub fn sp(s: &mut ComputedStyle) -> &mut SpacingGroup {
    Arc::make_mut(&mut s.spacing)
}
pub fn inh(s: &mut ComputedStyle) -> &mut InheritedGroup {
    Arc::make_mut(&mut s.inherited)
}
pub fn font(s: &mut ComputedStyle) -> &mut ferrite_css::computed::FontGroup {
    Arc::make_mut(&mut s.font)
}
pub fn margin(s: &mut ComputedStyle, t: f32, r: f32, bo: f32, l: f32) {
    sp(s).margin = [mpx(t), mpx(r), mpx(bo), mpx(l)];
}
pub fn padding(s: &mut ComputedStyle, v: f32) {
    sp(s).padding = [px(v), px(v), px(v), px(v)];
}
pub fn border(s: &mut ComputedStyle, v: f32) {
    let bg = Arc::make_mut(&mut s.border);
    for side in &mut bg.sides {
        side.width = v;
        side.style = LineStyle::Solid;
    }
}
pub fn width(s: &mut ComputedStyle, v: f32) {
    b(s).width = spx(v);
}
pub fn height(s: &mut ComputedStyle, v: f32) {
    b(s).height = spx(v);
}

fn default_display(tag: &str) -> Display {
    match tag {
        "html" | "body" | "div" | "p" | "ul" | "ol" | "h1" | "h2" | "section" | "article"
        | "header" | "footer" | "nav" | "main" | "blockquote" | "pre" | "form" | "center"
        | "dl" | "dd" | "dt" | "figure" | "hr" => Display::BLOCK,
        "li" => Display::LIST_ITEM,
        "table" => Display::Normal {
            outside: DisplayOutside::Block,
            inside: DisplayInside::Table,
            list_item: false,
        },
        "tr" => Display::Internal(DisplayInternal::TableRow),
        "td" | "th" => Display::Internal(DisplayInternal::TableCell),
        "tbody" => Display::Internal(DisplayInternal::TableRowGroup),
        "thead" => Display::Internal(DisplayInternal::TableHeaderGroup),
        "tfoot" => Display::Internal(DisplayInternal::TableFooterGroup),
        "caption" => Display::Internal(DisplayInternal::TableCaption),
        "head" | "script" | "style" | "title" | "meta" | "link" => Display::None,
        _ => Display::INLINE,
    }
}

fn matches(doc: &Document, n: NodeId, sel: &str) -> bool {
    let Some(el) = doc.element(n) else {
        return false;
    };
    if sel == "*" {
        return true;
    }
    if let Some(id) = sel.strip_prefix('#') {
        return el.get_attr(&ferrite_dom::atoms::ID) == Some(id);
    }
    if let Some(c) = sel.strip_prefix('.') {
        return el
            .get_attr(&ferrite_dom::atoms::CLASS)
            .is_some_and(|v| v.split_whitespace().any(|x| x == c));
    }
    el.local_name().as_str() == sel
}

/// Compute styles: inheritance, default displays (`body` margin 0, root
/// font 10px Ahem with `line-height: normal` = 1em), then the rules in order.
pub fn style(doc: &Document, rules: &[Rule]) -> StyleMap {
    let mut map = StyleMap::new();
    let ids: Vec<NodeId> = doc.descendants(doc.root()).collect();
    for n in ids {
        let NodeData::Element(el) = &doc.node(n).data else {
            continue;
        };
        let parent = doc.parent_element(n).and_then(|p| map.get(p)).cloned();
        let mut s = match &parent {
            Some(p) => ComputedStyle::inherit_from(p),
            None => {
                let mut s = ComputedStyle::initial();
                font(&mut s).size = 10.0;
                s
            }
        };
        let d = default_display(el.local_name().as_str());
        {
            let bx = b(&mut s);
            bx.display = d;
            bx.original_display = d;
        }
        for r in rules.iter().filter(|r| r.pseudo.is_none()) {
            if matches(doc, n, &r.sel) {
                (r.f)(&mut s);
            }
        }
        // Blockify floats and absolutely positioned boxes (CSS Display 3 §2.7).
        if s.is_out_of_flow() {
            let bd = s.display().blockified();
            b(&mut s).display = bd;
        }
        let s = Arc::new(s);
        map.set(n, s.clone());
        for r in rules.iter().filter(|r| r.pseudo.is_some()) {
            if matches(doc, n, &r.sel)
                && let Some(p) = r.pseudo
            {
                let mut ps = ComputedStyle::inherit_from(&s);
                ps.pseudo = Some(p);
                (r.f)(&mut ps);
                map.set_pseudo(n, p, Arc::new(ps));
            }
        }
    }
    map
}

pub struct Laid {
    pub doc: Document,
    pub styles: StyleMap,
    pub tree: LayoutTree,
    pub images: ImageResources,
    pub viewport: GSize,
    pub stats: LayoutStats,
}

pub fn parse(html: &str) -> Document {
    ferrite_html::parse_document(html, &Default::default())
}

pub fn layout_with(html: &str, rules: &[Rule], viewport: GSize, images: ImageResources) -> Laid {
    let mut doc = parse(html);
    let styles = style(&doc, rules);
    let mut tree = LayoutTree::new();
    let stats = {
        let ctx = LayoutContext {
            styles: &styles,
            text: &AhemFont,
            images: &images,
            viewport,
        };
        tree.layout(&mut doc, &ctx)
    };
    Laid {
        doc,
        styles,
        tree,
        images,
        viewport,
        stats,
    }
}

pub fn layout(html: &str, rules: &[Rule]) -> Laid {
    layout_with(
        html,
        rules,
        GSize::new(800.0, 600.0),
        ImageResources::default(),
    )
}

impl Laid {
    pub fn relayout(&mut self) -> LayoutStats {
        let ctx = LayoutContext {
            styles: &self.styles,
            text: &AhemFont,
            images: &self.images,
            viewport: self.viewport,
        };
        self.stats = self.tree.layout(&mut self.doc, &ctx);
        self.stats
    }

    pub fn id(&self, id: &str) -> NodeId {
        self.doc
            .get_element_by_id(self.doc.root(), id)
            .unwrap_or_else(|| panic!("no element #{id}"))
    }

    /// Page-coordinate border box of the (first) box of `#id`.
    pub fn rect(&self, id: &str) -> Rect {
        let n = self.id(id);
        *self
            .tree
            .border_boxes(n)
            .first()
            .unwrap_or_else(|| panic!("no box for #{id}"))
    }

    pub fn rects(&self, id: &str) -> Vec<Rect> {
        self.tree.border_boxes(self.id(id))
    }

    pub fn frags(&self) -> &FragmentTree {
        self.tree.fragments()
    }

    /// The (first) fragment of `#id` with its page origin.
    pub fn frag(&self, id: &str) -> (Arc<BoxFragment>, Point) {
        let n = self.id(id);
        find(self.frags(), n).unwrap_or_else(|| panic!("no fragment for #{id}"))
    }

    /// Lines (page rects) of the block `#id`.
    pub fn lines(&self, id: &str) -> Vec<Rect> {
        let (f, o) = self.frag(id);
        f.children
            .iter()
            .filter_map(|c| match c {
                Fragment::Line(l) => Some(l.rect.translate(o.x, o.y)),
                _ => None,
            })
            .collect()
    }

    /// Text of each line of `#id`.
    pub fn line_texts(&self, id: &str) -> Vec<String> {
        let (f, _) = self.frag(id);
        f.children
            .iter()
            .filter_map(|c| match c {
                Fragment::Line(l) => {
                    let mut s = String::new();
                    collect_text(&l.children, &mut s);
                    Some(s)
                }
                _ => None,
            })
            .collect()
    }
}

pub fn collect_text(children: &[Fragment], out: &mut String) {
    for c in children {
        match c {
            Fragment::Text(t) => out.push_str(&t.text),
            Fragment::Box(b) => collect_text(&b.children, out),
            Fragment::Line(l) => collect_text(&l.children, out),
        }
    }
}

pub fn find(tree: &FragmentTree, node: NodeId) -> Option<(Arc<BoxFragment>, Point)> {
    let root = tree.root.as_ref()?;
    if root.node == Some(node) {
        return Some((root.clone(), root.border_box.origin));
    }
    let mut stack: Vec<(&Fragment, Point)> = root
        .children
        .iter()
        .rev()
        .map(|c| (c, root.border_box.origin))
        .collect();
    while let Some((f, o)) = stack.pop() {
        match f {
            Fragment::Box(b) => {
                let r = b.border_box.translate(o.x, o.y);
                if b.node == Some(node) && b.pseudo.is_none() {
                    return Some((b.clone(), r.origin));
                }
                for c in b.children.iter().rev() {
                    stack.push((c, r.origin));
                }
            }
            Fragment::Line(l) => {
                let r = l.rect.translate(o.x, o.y);
                for c in l.children.iter().rev() {
                    stack.push((c, r.origin));
                }
            }
            Fragment::Text(_) => {}
        }
    }
    None
}

pub fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w, h)
}
