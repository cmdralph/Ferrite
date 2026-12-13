//! Geometry Interfaces Module: `DOMRectReadOnly`, `DOMRect` (§4) and
//! CSSOM View's `DOMRectList` (what `getClientRects()` returns).
//!
//! `DOMPoint`, `DOMQuad` and `DOMMatrix` are not defined (nothing in the
//! CSSOM View surface Ferrite implements needs them).

use std::cell::Cell;
use std::rc::Rc;

use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, HostData, InterfaceDef, LegacyHooks, MethodDef, Object,
    Realm, Throw, Value,
};

use crate::script::bindings::webidl::{dictionary_member, require_args, this_data, unsigned_long};

/// The host data of a `DOMRectReadOnly` or `DOMRect`: its four
/// coordinates (any `unrestricted double`, NaN and infinities included).
pub(crate) struct RectData {
    x: Cell<f64>,
    y: Cell<f64>,
    width: Cell<f64>,
    height: Cell<f64>,
    /// A `DOMRect`: the coordinates are writable.
    mutable: bool,
}

impl RectData {
    fn new(x: f64, y: f64, width: f64, height: f64, mutable: bool) -> Self {
        Self {
            x: Cell::new(x),
            y: Cell::new(y),
            width: Cell::new(width),
            height: Cell::new(height),
            mutable,
        }
    }

    /// `[x, y, width, height]`.
    fn get(&self) -> [f64; 4] {
        [
            self.x.get(),
            self.y.get(),
            self.width.get(),
            self.height.get(),
        ]
    }
}

/// The host data of a `DOMRectList`: its `DOMRect`s, created with the
/// list so that `list[0] === list[0]`.
struct RectListData(Vec<Object>);

const RECT_READ_ONLY: InterfaceDef = InterfaceDef {
    name: "DOMRectReadOnly",
    parent: None,
    constructor: Some(construct_read_only),
    constructor_length: 0,
    methods: &[MethodDef {
        name: "toJSON",
        length: 0,
        f: to_json,
    }],
    attributes: &[
        AttributeDef {
            name: "x",
            get: get_x,
            set: None,
        },
        AttributeDef {
            name: "y",
            get: get_y,
            set: None,
        },
        AttributeDef {
            name: "width",
            get: get_width,
            set: None,
        },
        AttributeDef {
            name: "height",
            get: get_height,
            set: None,
        },
        AttributeDef {
            name: "top",
            get: get_top,
            set: None,
        },
        AttributeDef {
            name: "right",
            get: get_right,
            set: None,
        },
        AttributeDef {
            name: "bottom",
            get: get_bottom,
            set: None,
        },
        AttributeDef {
            name: "left",
            get: get_left,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[MethodDef {
        name: "fromRect",
        length: 0,
        f: from_rect_read_only,
    }],
    global: true,
};

const RECT: InterfaceDef = InterfaceDef {
    name: "DOMRect",
    parent: Some("DOMRectReadOnly"),
    constructor: Some(construct_mutable),
    constructor_length: 0,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "x",
            get: get_x,
            set: Some(set_x),
        },
        AttributeDef {
            name: "y",
            get: get_y,
            set: Some(set_y),
        },
        AttributeDef {
            name: "width",
            get: get_width,
            set: Some(set_width),
        },
        AttributeDef {
            name: "height",
            get: get_height,
            set: Some(set_height),
        },
    ],
    constants: &[],
    static_methods: &[MethodDef {
        name: "fromRect",
        length: 0,
        f: from_rect_mutable,
    }],
    global: true,
};

const RECT_LIST: InterfaceDef = InterfaceDef {
    name: "DOMRectList",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[MethodDef {
        name: "item",
        length: 1,
        f: list_item,
    }],
    attributes: &[AttributeDef {
        name: "length",
        get: list_length,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// Indexed properties only.
static LIST_HOOKS: LegacyHooks = LegacyHooks {
    index_count: Some(list_index_count),
    index_get: Some(list_index_get),
    index_set: None,
    names: None,
    named_get: None,
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: false,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&RECT_READ_ONLY)?;
    realm.define_interface(&RECT)?;
    realm.define_interface(&RECT_LIST)?;
    // An indexed getter: `@@iterator` is %Array.prototype.values%.
    realm.define_indexed_iteration("DOMRectList", false)
}

/// A new `DOMRect` with these coordinates (`getBoundingClientRect()`).
pub(super) fn new_rect(realm: &mut dyn Realm, rect: [f64; 4]) -> Result<Object, Throw> {
    let data = RectData::new(rect[0], rect[1], rect[2], rect[3], true);
    realm.new_platform_object("DOMRect", Rc::new(data))
}

/// A new `DOMRectList` holding a `DOMRect` for each of `rects`.
pub(super) fn new_rect_list(realm: &mut dyn Realm, rects: &[[f64; 4]]) -> Result<Object, Throw> {
    let mut objects = Vec::with_capacity(rects.len());
    for r in rects {
        objects.push(new_rect(realm, *r)?);
    }
    realm.new_legacy_platform_object("DOMRectList", Rc::new(RectListData(objects)), &LIST_HOOKS)
}

// ----------------------------------------------------------------------
// Construction
// ----------------------------------------------------------------------

/// WebIDL `unrestricted double` (§3.2.6): ToNumber, NaN and infinities
/// kept.
pub(super) fn unrestricted(realm: &mut dyn Realm, v: &Value) -> Result<f64, Throw> {
    realm.to_number(v)
}

/// An optional `unrestricted double` argument with default 0.
fn optional_unrestricted(realm: &mut dyn Realm, v: &Value) -> Result<f64, Throw> {
    if v.is_undefined() {
        Ok(0.0)
    } else {
        unrestricted(realm, v)
    }
}

/// `NewTarget.prototype` when it is an object (subclasses), else the
/// interface's prototype.
fn prototype_from(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    interface: &str,
) -> Result<Option<Object>, Throw> {
    if let Some(new_target) = args.new_target
        && let Value::Object(proto) = realm.get(new_target, "prototype")?
    {
        return Ok(Some(proto));
    }
    Ok(realm.interface_prototype(interface))
}

fn construct(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    interface: &'static str,
    mutable: bool,
) -> Result<Value, Throw> {
    let x = optional_unrestricted(realm, args.arg(0))?;
    let y = optional_unrestricted(realm, args.arg(1))?;
    let width = optional_unrestricted(realm, args.arg(2))?;
    let height = optional_unrestricted(realm, args.arg(3))?;
    let proto = prototype_from(realm, args, interface)?;
    let data = Rc::new(RectData::new(x, y, width, height, mutable));
    let object = match proto {
        Some(proto) => realm.new_platform_object_with_proto(&proto, data),
        None => realm.new_platform_object(interface, data)?,
    };
    Ok(Value::Object(object))
}

/// `new DOMRectReadOnly(x, y, width, height)`.
fn construct_read_only(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    construct(realm, args, "DOMRectReadOnly", false)
}

/// `new DOMRect(x, y, width, height)`.
fn construct_mutable(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    construct(realm, args, "DOMRect", true)
}

/// `DOMRect.fromRect(other)`: the `DOMRectInit` members are read in
/// lexicographic order (WebIDL §3.2.17).
fn from_rect(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    interface: &'static str,
    mutable: bool,
) -> Result<Value, Throw> {
    let init = args.arg(0);
    let member = |realm: &mut dyn Realm, name: &str| -> Result<f64, Throw> {
        let v = dictionary_member(realm, init, name)?;
        optional_unrestricted(realm, &v)
    };
    let height = member(realm, "height")?;
    let width = member(realm, "width")?;
    let x = member(realm, "x")?;
    let y = member(realm, "y")?;
    let data = Rc::new(RectData::new(x, y, width, height, mutable));
    Ok(Value::Object(realm.new_platform_object(interface, data)?))
}

fn from_rect_read_only(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    from_rect(realm, args, "DOMRectReadOnly", false)
}

fn from_rect_mutable(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    from_rect(realm, args, "DOMRect", true)
}

// ----------------------------------------------------------------------
// Attributes
// ----------------------------------------------------------------------

/// The smaller of `a` and `b`, NaN if either is NaN (`f64::min` ignores a
/// NaN operand).
fn min_nan(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

/// The larger of `a` and `b`, NaN if either is NaN.
fn max_nan(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

/// Geometry Interfaces §4.2: `top`, `right`, `bottom` and `left` derive
/// from the coordinates (so a negative size flips them).
fn derived(rect: [f64; 4]) -> [f64; 4] {
    let [x, y, w, h] = rect;
    [
        min_nan(y, y + h),
        max_nan(x, x + w),
        max_nan(y, y + h),
        min_nan(x, x + w),
    ]
}

macro_rules! getters {
    ($($name:ident => |$r:ident| $value:expr),* $(,)?) => {
        $(
            fn $name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
                let data = this_data::<RectData>(realm, args)?;
                let $r = data.get();
                Ok(Value::Number($value))
            }
        )*
    };
}

getters! {
    get_x => |r| r[0],
    get_y => |r| r[1],
    get_width => |r| r[2],
    get_height => |r| r[3],
    get_top => |r| derived(r)[0],
    get_right => |r| derived(r)[1],
    get_bottom => |r| derived(r)[2],
    get_left => |r| derived(r)[3],
}

/// The coordinate setters of `DOMRect`: the brand check comes first, then
/// the value's conversion (WebIDL §3.7.6).
fn set_coordinate(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    cell: fn(&RectData) -> &Cell<f64>,
) -> Result<Value, Throw> {
    let data = this_data::<RectData>(realm, args)?;
    if !data.mutable {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    }
    require_args(realm, args, 1, "set")?;
    let value = unrestricted(realm, args.arg(0))?;
    cell(&data).set(value);
    Ok(Value::Undefined)
}

fn set_x(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    set_coordinate(realm, args, |d| &d.x)
}

fn set_y(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    set_coordinate(realm, args, |d| &d.y)
}

fn set_width(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    set_coordinate(realm, args, |d| &d.width)
}

fn set_height(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    set_coordinate(realm, args, |d| &d.height)
}

/// `toJSON()` (WebIDL §3.7.8 default toJSON operation): the eight
/// attributes in IDL order.
fn to_json(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<RectData>(realm, args)?;
    let [x, y, width, height] = data.get();
    let [top, right, bottom, left] = derived(data.get());
    let object = realm.new_object();
    for (name, value) in [
        ("x", x),
        ("y", y),
        ("width", width),
        ("height", height),
        ("top", top),
        ("right", right),
        ("bottom", bottom),
        ("left", left),
    ] {
        realm.set(&object, name, Value::Number(value))?;
    }
    Ok(Value::Object(object))
}

// ----------------------------------------------------------------------
// DOMRectList
// ----------------------------------------------------------------------

fn list_length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let list = this_data::<RectListData>(realm, args)?;
    Ok(Value::from(u32::try_from(list.0.len()).unwrap_or(u32::MAX)))
}

/// `item(index)`: the index-th rectangle, or null.
fn list_item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let list = this_data::<RectListData>(realm, args)?;
    require_args(realm, args, 1, "DOMRectList.item")?;
    let index = unsigned_long(realm, args.arg(0))?;
    Ok(list
        .0
        .get(index as usize)
        .map_or(Value::Null, |o| Value::Object(o.clone())))
}

fn list_index_count(_realm: &mut dyn Realm, data: &HostData) -> Result<u32, Throw> {
    Ok(data
        .downcast_ref::<RectListData>()
        .map_or(0, |l| u32::try_from(l.0.len()).unwrap_or(u32::MAX)))
}

fn list_index_get(
    _realm: &mut dyn Realm,
    data: &HostData,
    index: u32,
) -> Result<Option<Value>, Throw> {
    Ok(data
        .downcast_ref::<RectListData>()
        .and_then(|l| l.0.get(index as usize))
        .map(|o| Value::Object(o.clone())))
}
