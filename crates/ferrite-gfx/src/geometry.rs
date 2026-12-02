//! 2D geometry in CSS pixels (f32). All engine-side coordinates are CSS px;
//! compositors multiply by the device scale factor.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const ZERO: Point = Point { x: 0.0, y: 0.0 };

    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn translate(self, dx: f32, dy: f32) -> Self {
        Self::new(self.x + dx, self.y + dy)
    }
}

impl std::ops::Add for Point {
    type Output = Point;
    fn add(self, o: Point) -> Point {
        Point::new(self.x + o.x, self.y + o.y)
    }
}

impl std::ops::Sub for Point {
    type Output = Point;
    fn sub(self, o: Point) -> Point {
        Point::new(self.x - o.x, self.y - o.y)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

impl Size {
    pub const ZERO: Size = Size {
        width: 0.0,
        height: 0.0,
    };

    #[inline]
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        !(self.width > 0.0 && self.height > 0.0)
    }
}

/// Axis-aligned rectangle. `size` may be zero; negative sizes are treated as empty.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub origin: Point,
    pub size: Size,
}

impl Rect {
    pub const ZERO: Rect = Rect {
        origin: Point::ZERO,
        size: Size::ZERO,
    };

    #[inline]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            origin: Point::new(x, y),
            size: Size::new(width, height),
        }
    }

    #[inline]
    pub fn from_points(min: Point, max: Point) -> Self {
        Self::new(min.x, min.y, max.x - min.x, max.y - min.y)
    }

    #[inline]
    pub fn x(&self) -> f32 {
        self.origin.x
    }
    #[inline]
    pub fn y(&self) -> f32 {
        self.origin.y
    }
    #[inline]
    pub fn width(&self) -> f32 {
        self.size.width
    }
    #[inline]
    pub fn height(&self) -> f32 {
        self.size.height
    }
    #[inline]
    pub fn min_x(&self) -> f32 {
        self.origin.x
    }
    #[inline]
    pub fn min_y(&self) -> f32 {
        self.origin.y
    }
    #[inline]
    pub fn max_x(&self) -> f32 {
        self.origin.x + self.size.width
    }
    #[inline]
    pub fn max_y(&self) -> f32 {
        self.origin.y + self.size.height
    }
    #[inline]
    pub fn max(&self) -> Point {
        Point::new(self.max_x(), self.max_y())
    }
    #[inline]
    pub fn center(&self) -> Point {
        Point::new(
            self.origin.x + self.size.width / 2.0,
            self.origin.y + self.size.height / 2.0,
        )
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.size.is_empty()
    }

    /// True if every coordinate is finite (hostile content can produce NaN/inf).
    pub fn is_finite(&self) -> bool {
        self.origin.x.is_finite()
            && self.origin.y.is_finite()
            && self.size.width.is_finite()
            && self.size.height.is_finite()
    }

    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.min_x() && p.x < self.max_x() && p.y >= self.min_y() && p.y < self.max_y()
    }

    pub fn intersects(&self, o: &Rect) -> bool {
        !self.is_empty()
            && !o.is_empty()
            && self.min_x() < o.max_x()
            && o.min_x() < self.max_x()
            && self.min_y() < o.max_y()
            && o.min_y() < self.max_y()
    }

    /// Intersection, or `None` if the rectangles do not overlap.
    pub fn intersection(&self, o: &Rect) -> Option<Rect> {
        let min_x = self.min_x().max(o.min_x());
        let min_y = self.min_y().max(o.min_y());
        let max_x = self.max_x().min(o.max_x());
        let max_y = self.max_y().min(o.max_y());
        // `f32::max`/`min` ignore NaN, so non-finite inputs must be rejected
        // explicitly or a NaN rect would "intersect" everything.
        if !(self.is_finite() && o.is_finite()) {
            return None;
        }
        (max_x > min_x && max_y > min_y)
            .then(|| Rect::from_points(Point::new(min_x, min_y), Point::new(max_x, max_y)))
    }

    /// Smallest rectangle containing both. Empty rectangles are ignored.
    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        Rect::from_points(
            Point::new(self.min_x().min(o.min_x()), self.min_y().min(o.min_y())),
            Point::new(self.max_x().max(o.max_x()), self.max_y().max(o.max_y())),
        )
    }

    #[inline]
    pub fn translate(&self, dx: f32, dy: f32) -> Rect {
        Rect {
            origin: self.origin.translate(dx, dy),
            size: self.size,
        }
    }

    /// Grow (positive) or shrink (negative) on every side.
    pub fn inflate(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(
            self.origin.x - dx,
            self.origin.y - dy,
            (self.size.width + 2.0 * dx).max(0.0),
            (self.size.height + 2.0 * dy).max(0.0),
        )
    }

    /// Shrink by per-side insets (e.g. border-box -> padding-box).
    pub fn inset(&self, s: &SideOffsets) -> Rect {
        Rect::new(
            self.origin.x + s.left,
            self.origin.y + s.top,
            (self.size.width - s.left - s.right).max(0.0),
            (self.size.height - s.top - s.bottom).max(0.0),
        )
    }

    /// Grow by per-side outsets (e.g. border-box -> margin-box).
    pub fn outset(&self, s: &SideOffsets) -> Rect {
        Rect::new(
            self.origin.x - s.left,
            self.origin.y - s.top,
            self.size.width + s.left + s.right,
            self.size.height + s.top + s.bottom,
        )
    }

    /// Snap outward to integer coordinates (used for damage and layer bounds).
    pub fn round_out(&self) -> Rect {
        Rect::from_points(
            Point::new(self.min_x().floor(), self.min_y().floor()),
            Point::new(self.max_x().ceil(), self.max_y().ceil()),
        )
    }

    pub fn scale(&self, s: f32) -> Rect {
        Rect::new(
            self.origin.x * s,
            self.origin.y * s,
            self.size.width * s,
            self.size.height * s,
        )
    }
}

/// Per-side lengths (margins, borders, padding, insets).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SideOffsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl SideOffsets {
    pub const ZERO: SideOffsets = SideOffsets {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    pub const fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    pub const fn uniform(v: f32) -> Self {
        Self::new(v, v, v, v)
    }

    pub fn horizontal(&self) -> f32 {
        self.left + self.right
    }

    pub fn vertical(&self) -> f32 {
        self.top + self.bottom
    }

    pub fn is_zero(&self) -> bool {
        self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0 && self.left == 0.0
    }
}

/// Elliptical corner radii (CSS Backgrounds 3 §5), each corner `(horizontal, vertical)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CornerRadii {
    pub top_left: Size,
    pub top_right: Size,
    pub bottom_right: Size,
    pub bottom_left: Size,
}

impl CornerRadii {
    pub const ZERO: CornerRadii = CornerRadii {
        top_left: Size::ZERO,
        top_right: Size::ZERO,
        bottom_right: Size::ZERO,
        bottom_left: Size::ZERO,
    };

    pub fn uniform(r: f32) -> Self {
        let s = Size::new(r, r);
        Self {
            top_left: s,
            top_right: s,
            bottom_right: s,
            bottom_left: s,
        }
    }

    pub fn is_zero(&self) -> bool {
        [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ]
        .iter()
        .all(|s| s.width <= 0.0 || s.height <= 0.0)
    }

    /// True when every corner is circular (h == v) and all four are equal.
    pub fn is_uniform_circular(&self) -> bool {
        let r = self.top_left.width;
        [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ]
        .iter()
        .all(|s| s.width == r && s.height == r)
    }

    /// True when every corner is circular (h == v), possibly different per corner.
    pub fn is_circular(&self) -> bool {
        [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ]
        .iter()
        .all(|s| s.width == s.height)
    }

    /// Scale radii down so adjacent radii never overlap (CSS Backgrounds 3 §5.5).
    pub fn normalized_for(&self, size: Size) -> CornerRadii {
        let mut f: f32 = 1.0;
        let mut check = |sum: f32, len: f32| {
            if sum > 0.0 && sum > len {
                f = f.min(len / sum);
            }
        };
        check(self.top_left.width + self.top_right.width, size.width);
        check(self.bottom_left.width + self.bottom_right.width, size.width);
        check(self.top_left.height + self.bottom_left.height, size.height);
        check(
            self.top_right.height + self.bottom_right.height,
            size.height,
        );
        let sc = |s: Size| Size::new((s.width * f).max(0.0), (s.height * f).max(0.0));
        CornerRadii {
            top_left: sc(self.top_left),
            top_right: sc(self.top_right),
            bottom_right: sc(self.bottom_right),
            bottom_left: sc(self.bottom_left),
        }
    }

    /// Radii of the inner edge after insetting by border widths (Backgrounds 3 §5.2).
    pub fn shrink(&self, s: &SideOffsets) -> CornerRadii {
        let sub =
            |r: Size, h: f32, v: f32| Size::new((r.width - h).max(0.0), (r.height - v).max(0.0));
        CornerRadii {
            top_left: sub(self.top_left, s.left, s.top),
            top_right: sub(self.top_right, s.right, s.top),
            bottom_right: sub(self.bottom_right, s.right, s.bottom),
            bottom_left: sub(self.bottom_left, s.left, s.bottom),
        }
    }

    pub fn scale(&self, k: f32) -> CornerRadii {
        let sc = |s: Size| Size::new(s.width * k, s.height * k);
        CornerRadii {
            top_left: sc(self.top_left),
            top_right: sc(self.top_right),
            bottom_right: sc(self.bottom_right),
            bottom_left: sc(self.bottom_left),
        }
    }
}

/// 2D affine transform, column-vector convention:
/// `x' = a*x + c*y + e`, `y' = b*x + d*y + f` (same layout as CSS `matrix(a,b,c,d,e,f)`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transform2D {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Default for Transform2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform2D {
    pub const IDENTITY: Transform2D = Transform2D {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub const fn new(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> Self {
        Self { a, b, c, d, e, f }
    }

    pub const fn translation(x: f32, y: f32) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, x, y)
    }

    pub const fn scaling(sx: f32, sy: f32) -> Self {
        Self::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }

    pub fn rotation(radians: f32) -> Self {
        let (s, c) = radians.sin_cos();
        Self::new(c, s, -s, c, 0.0, 0.0)
    }

    pub fn skew(ax: f32, ay: f32) -> Self {
        Self::new(1.0, ay.tan(), ax.tan(), 1.0, 0.0, 0.0)
    }

    /// `self` applied first, then `other` (i.e. `other * self`).
    pub fn then(&self, o: &Transform2D) -> Transform2D {
        Transform2D {
            a: o.a * self.a + o.c * self.b,
            b: o.b * self.a + o.d * self.b,
            c: o.a * self.c + o.c * self.d,
            d: o.b * self.c + o.d * self.d,
            e: o.a * self.e + o.c * self.f + o.e,
            f: o.b * self.e + o.d * self.f + o.f,
        }
    }

    /// `other` applied first, then `self` (i.e. `self * other`); matches CSS
    /// transform-list composition where later functions apply first.
    pub fn pre_then(&self, o: &Transform2D) -> Transform2D {
        o.then(self)
    }

    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }

    pub fn is_translation(&self) -> bool {
        self.a == 1.0 && self.b == 0.0 && self.c == 0.0 && self.d == 1.0
    }

    /// Scale + translate only (no rotation/skew); rectangles stay axis-aligned.
    pub fn is_axis_aligned(&self) -> bool {
        self.b == 0.0 && self.c == 0.0
    }

    pub fn determinant(&self) -> f32 {
        self.a * self.d - self.b * self.c
    }

    pub fn inverse(&self) -> Option<Transform2D> {
        let det = self.determinant();
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let inv = 1.0 / det;
        Some(Transform2D {
            a: self.d * inv,
            b: -self.b * inv,
            c: -self.c * inv,
            d: self.a * inv,
            e: (self.c * self.f - self.d * self.e) * inv,
            f: (self.b * self.e - self.a * self.f) * inv,
        })
    }

    pub fn transform_point(&self, p: Point) -> Point {
        Point::new(
            self.a * p.x + self.c * p.y + self.e,
            self.b * p.x + self.d * p.y + self.f,
        )
    }

    /// Axis-aligned bounding box of the transformed rectangle.
    pub fn outer_rect(&self, r: &Rect) -> Rect {
        let pts = [
            self.transform_point(r.origin),
            self.transform_point(Point::new(r.max_x(), r.min_y())),
            self.transform_point(Point::new(r.min_x(), r.max_y())),
            self.transform_point(r.max()),
        ];
        let (mut min, mut max) = (pts[0], pts[0]);
        for p in &pts[1..] {
            min.x = min.x.min(p.x);
            min.y = min.y.min(p.y);
            max.x = max.x.max(p.x);
            max.y = max.y.max(p.y);
        }
        Rect::from_points(min, max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_ops() {
        let a = Rect::new(0.0, 0.0, 10.0, 10.0);
        let b = Rect::new(5.0, 5.0, 10.0, 10.0);
        assert_eq!(a.intersection(&b), Some(Rect::new(5.0, 5.0, 5.0, 5.0)));
        assert_eq!(a.union(&b), Rect::new(0.0, 0.0, 15.0, 15.0));
        assert!(a.intersection(&Rect::new(20.0, 0.0, 1.0, 1.0)).is_none());
        assert!(a.contains(Point::new(9.9, 0.0)));
        assert!(!a.contains(Point::new(10.0, 0.0)));
    }

    #[test]
    fn transform_inverse_roundtrip() {
        let t = Transform2D::rotation(0.3)
            .then(&Transform2D::scaling(2.0, 3.0))
            .then(&Transform2D::translation(5.0, -2.0));
        let inv = t.inverse().unwrap_or_default();
        let p = Point::new(3.0, 4.0);
        let q = inv.transform_point(t.transform_point(p));
        assert!((q.x - p.x).abs() < 1e-4 && (q.y - p.y).abs() < 1e-4);
    }

    #[test]
    fn radii_normalize() {
        let r = CornerRadii::uniform(60.0).normalized_for(Size::new(100.0, 100.0));
        assert!((r.top_left.width - 50.0).abs() < 1e-4);
    }
}
