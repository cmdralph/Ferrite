//! Helpers for hand-built fragment trees (Ahem text) and display-list
//! snapshots.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::*;
use ferrite_dom::NodeId;
use ferrite_gfx::test_font::{AHEM_FONT_ID, AhemFont};
use ferrite_gfx::{Color, ImageData, ImageKey, Point, Rect, SideOffsets, Size, TextMeasurer};
use ferrite_layout::ImageResources;
use ferrite_layout::fragment::*;
use ferrite_paint::{DisplayItem, DisplayList, PaintInput, build_from_fragments};

pub fn rgb(hex: u32) -> Color {
    Color::from_hex_rgb(hex)
}

pub const RED: u32 = 0xff0000;
pub const GREEN: u32 = 0x00ff00;
pub const BLUE: u32 = 0x0000ff;
pub const YELLOW: u32 = 0xffff00;
pub const BLACK: u32 = 0x000000;
pub const WHITE: u32 = 0xffffff;

pub fn nid(n: u32) -> Option<NodeId> {
    NodeId::from_u32(n)
}

/// A chainable `ComputedStyle` builder.
#[derive(Clone, Debug)]
pub struct St(pub ComputedStyle);

impl St {
    pub fn block() -> St {
        let mut s = ComputedStyle::initial();
        Arc::make_mut(&mut s.box_).display = Display::BLOCK;
        St(s)
    }
    pub fn inline() -> St {
        St(ComputedStyle::initial())
    }
    pub fn display(mut self, d: Display) -> St {
        Arc::make_mut(&mut self.0.box_).display = d;
        self
    }
    pub fn bg(mut self, c: u32) -> St {
        Arc::make_mut(&mut self.0.background).color = ColorValue::Rgba(rgb(c));
        self
    }
    pub fn bg_rgba(mut self, c: Color) -> St {
        Arc::make_mut(&mut self.0.background).color = ColorValue::Rgba(c);
        self
    }
    pub fn layers(mut self, layers: Vec<BackgroundLayer>) -> St {
        Arc::make_mut(&mut self.0.background).layers = Arc::from(layers);
        self
    }
    pub fn color(mut self, c: u32) -> St {
        Arc::make_mut(&mut self.0.inherited).color = rgb(c);
        self
    }
    pub fn font_size(mut self, px: f32) -> St {
        Arc::make_mut(&mut self.0.font).size = px;
        self
    }
    pub fn border(mut self, w: f32, style: LineStyle, c: u32) -> St {
        let side = BorderSide {
            width: w,
            style,
            color: ColorValue::Rgba(rgb(c)),
        };
        Arc::make_mut(&mut self.0.border).sides = [side.clone(), side.clone(), side.clone(), side];
        self
    }
    pub fn radius(mut self, r: f32) -> St {
        let c = CornerRadius {
            horizontal: LengthPercentage::Px(r),
            vertical: LengthPercentage::Px(r),
        };
        Arc::make_mut(&mut self.0.border).radii = [c.clone(), c.clone(), c.clone(), c];
        self
    }
    pub fn position(mut self, p: Position) -> St {
        Arc::make_mut(&mut self.0.box_).position = p;
        self
    }
    pub fn z(mut self, z: i32) -> St {
        Arc::make_mut(&mut self.0.box_).z_index = ZIndex::Integer(z);
        self
    }
    pub fn float_left(mut self) -> St {
        Arc::make_mut(&mut self.0.box_).float = Float::Left;
        self
    }
    pub fn opacity(mut self, o: f32) -> St {
        Arc::make_mut(&mut self.0.box_).opacity = o;
        self
    }
    pub fn transform(mut self, t: Vec<TransformFunction>) -> St {
        Arc::make_mut(&mut self.0.box_).transform = Arc::from(t);
        self
    }
    pub fn filter(mut self, f: Vec<FilterFunction>) -> St {
        Arc::make_mut(&mut self.0.box_).filter = Arc::from(f);
        self
    }
    pub fn blend(mut self, b: BlendModeValue) -> St {
        Arc::make_mut(&mut self.0.box_).mix_blend_mode = b;
        self
    }
    pub fn overflow(mut self, o: Overflow) -> St {
        let b = Arc::make_mut(&mut self.0.box_);
        b.overflow_x = o;
        b.overflow_y = o;
        self
    }
    pub fn outline(mut self, w: f32, style: OutlineStyle, c: u32, offset: f32) -> St {
        let b = Arc::make_mut(&mut self.0.border);
        b.outline_width = w;
        b.outline_style = style;
        b.outline_color = ColorValue::Rgba(rgb(c));
        b.outline_offset = offset;
        self
    }
    pub fn box_shadow(mut self, shadows: Vec<Shadow>) -> St {
        Arc::make_mut(&mut self.0.border).box_shadow = Arc::from(shadows);
        self
    }
    pub fn text_shadow(mut self, shadows: Vec<Shadow>) -> St {
        Arc::make_mut(&mut self.0.inherited).text_shadow = Arc::from(shadows);
        self
    }
    pub fn decoration(
        mut self,
        lines: TextDecorationLine,
        style: TextDecorationStyle,
        c: u32,
    ) -> St {
        let t = Arc::make_mut(&mut self.0.text_reset);
        t.text_decoration_line = lines;
        t.text_decoration_style = style;
        t.text_decoration_color = ColorValue::Rgba(rgb(c));
        self
    }
    pub fn list_style(mut self, t: ListStyleType) -> St {
        Arc::make_mut(&mut self.0.inherited).list_style_type = t;
        self
    }
    pub fn visibility(mut self, v: Visibility) -> St {
        Arc::make_mut(&mut self.0.inherited).visibility = v;
        self
    }
    pub fn arc(&self) -> Arc<ComputedStyle> {
        Arc::new(self.0.clone())
    }
}

pub fn shadow(dx: f32, dy: f32, blur: f32, spread: f32, c: u32, inset: bool) -> Shadow {
    Shadow {
        offset_x: dx,
        offset_y: dy,
        blur,
        spread,
        color: ColorValue::Rgba(rgb(c)),
        inset,
    }
}

/// A box fragment; border widths come from the style.
pub fn bx(
    kind: BoxFragmentKind,
    node: u32,
    rect: Rect,
    style: &St,
    children: Vec<Fragment>,
) -> Arc<BoxFragment> {
    let st = style.arc();
    let w = |i: usize| st.border.sides[i].width;
    let border = SideOffsets::new(w(0), w(1), w(2), w(3));
    Arc::new(BoxFragment {
        node: nid(node),
        pseudo: None,
        style: Arc::clone(&st),
        kind,
        border_box: rect,
        border,
        padding: SideOffsets::ZERO,
        margin: SideOffsets::ZERO,
        children,
        scrollable_overflow: Rect::new(0.0, 0.0, rect.width(), rect.height()),
        baseline: None,
        scroll_id: None,
    })
}

pub fn block(node: u32, rect: Rect, style: &St, children: Vec<Fragment>) -> Fragment {
    Fragment::Box(bx(BoxFragmentKind::Block, node, rect, style, children))
}

pub fn inline(node: u32, rect: Rect, style: &St, children: Vec<Fragment>) -> Fragment {
    Fragment::Box(bx(
        BoxFragmentKind::Inline {
            edges: InlineEdges::default(),
        },
        node,
        rect,
        style,
        children,
    ))
}

pub fn line(rect: Rect, baseline: f32, children: Vec<Fragment>) -> Fragment {
    Fragment::Line(Arc::new(LineFragment {
        rect,
        baseline,
        children,
    }))
}

/// Ahem text at (x, y) relative to its parent; 1em per character, baseline 0.8em.
pub fn text(node: u32, x: f32, y: f32, s: &str, size: f32, style: &St) -> Fragment {
    let shaped = AhemFont.shape(s, AHEM_FONT_ID, size);
    Fragment::Text(Arc::new(TextFragment {
        node: nid(node).unwrap_or_else(|| panic!("node id 0")),
        style: style.arc(),
        rect: Rect::new(x, y, shaped.width, size),
        baseline: 0.8 * size,
        runs: vec![GlyphRunData {
            font: AHEM_FONT_ID,
            size,
            glyphs: shaped
                .glyphs
                .iter()
                .map(|g| PositionedGlyph {
                    id: g.id,
                    x: g.x,
                    y: g.y,
                })
                .collect(),
            is_color: false,
        }],
        metrics: AhemFont.metrics(AHEM_FONT_ID, size),
        source_range: None,
        text: Arc::from(s),
    }))
}

pub fn tree(root: Fragment, w: f32, h: f32) -> FragmentTree {
    let Fragment::Box(root) = root else {
        panic!("root must be a box");
    };
    FragmentTree {
        root: Some(root),
        initial_containing_block: Rect::new(0.0, 0.0, w, h),
        canvas_background: None,
    }
}

#[derive(Default)]
pub struct Inputs {
    pub images: BTreeMap<ImageKey, Arc<ImageData>>,
    pub resources: ImageResources,
    pub scroll_offsets: HashMap<u64, Point>,
    pub visible: Option<Rect>,
}

pub fn build_with(t: &FragmentTree, inputs: &Inputs) -> DisplayList {
    let icb = t.initial_containing_block;
    let list = build_from_fragments(&PaintInput {
        fragments: t,
        canvas_size: icb.size,
        images: &inputs.images,
        resources: &inputs.resources,
        scroll_offsets: &inputs.scroll_offsets,
        visible: inputs.visible.unwrap_or(icb),
        doc: None,
        styles: None,
    });
    if let Err(e) = list.validate() {
        panic!("invalid display list: {e}\n{list:#?}");
    }
    list
}

pub fn build(t: &FragmentTree) -> DisplayList {
    build_with(t, &Inputs::default())
}

/// Colors of the solid `Rect` items in list order (a compact order check).
pub fn rect_colors(list: &DisplayList) -> Vec<u32> {
    list.items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Rect { color, .. } => {
                let [r, g, b, _] = color.to_rgba8();
                Some((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b))
            }
            _ => None,
        })
        .collect()
}

/// A one-line-per-item summary of a list (structure plus kinds).
pub fn outline(list: &DisplayList) -> Vec<String> {
    list.items
        .iter()
        .map(|i| match i {
            DisplayItem::Rect { rect, color, .. } => {
                let [r, g, b, a] = color.to_rgba8();
                format!(
                    "rect {:?} #{r:02x}{g:02x}{b:02x}{a:02x}",
                    (rect.x(), rect.y(), rect.width(), rect.height())
                )
            }
            DisplayItem::Border(b) => format!(
                "border {:?}",
                (b.rect.x(), b.rect.y(), b.rect.width(), b.rect.height())
            ),
            DisplayItem::Text(t) => format!("text {} glyphs", t.glyphs.len()),
            DisplayItem::PushStackingContext(sc) => format!(
                "push-sc opacity={} fixed={} filters={}",
                sc.opacity,
                sc.fixed,
                sc.filters.len()
            ),
            DisplayItem::PopStackingContext => "pop-sc".into(),
            DisplayItem::PushClip { rect, .. } => format!(
                "push-clip {:?}",
                (rect.x(), rect.y(), rect.width(), rect.height())
            ),
            DisplayItem::PopClip => "pop-clip".into(),
            DisplayItem::PushScrollFrame { id, offset, .. } => {
                format!("push-scroll {} {:?}", id.0, (offset.x, offset.y))
            }
            DisplayItem::PopScrollFrame => "pop-scroll".into(),
            other => format!("{other:?}").chars().take(60).collect(),
        })
        .collect()
}

/// Compare `list` with `tests/snapshots/<name>.json` (regenerate with
/// `FERRITE_UPDATE_SNAPSHOTS=1`).
pub fn check_snapshot(name: &str, list: &DisplayList) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
    let path = dir.join(format!("{name}.json"));
    let mut json = serde_json::to_string_pretty(list).unwrap_or_else(|e| panic!("serialize: {e}"));
    json.push('\n');
    if std::env::var("FERRITE_UPDATE_SNAPSHOTS").is_ok_and(|v| v == "1") {
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&path, &json))
            .unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "missing snapshot {} ({e}); regenerate with FERRITE_UPDATE_SNAPSHOTS=1",
            path.display()
        )
    });
    if expected != json {
        let actual = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.actual.json"));
        let _ = std::fs::write(&actual, &json);
        let line = expected
            .lines()
            .zip(json.lines())
            .position(|(a, b)| a != b)
            .unwrap_or(expected.lines().count().min(json.lines().count()));
        panic!(
            "{name}: display list differs from {} (first difference at line {}); actual written to {}",
            path.display(),
            line + 1,
            actual.display()
        );
    }
}

pub fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w, h)
}

pub fn size(w: f32, h: f32) -> Size {
    Size::new(w, h)
}
