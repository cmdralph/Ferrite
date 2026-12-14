//! The readers a structured clone uses (`map_entries`, `set_values`,
//! `own_keys_within`, `builtin`, `error_message`) copy no more text than
//! the budget they are given, however often a page shares one string, and
//! the readers of resizable buffers and their views.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{eval, eval_str, realm};
use ferrite_script::{Builtin, ErrorMessage, Realm, SNAPSHOT_ITEM_BYTES, Value};

fn object(v: Value) -> ferrite_script::Object {
    match v {
        Value::Object(o) => o,
        other => panic!("not an object: {other:?}"),
    }
}

const MIB: usize = 1 << 20;

#[test]
fn map_entries_stop_at_the_budget() {
    let mut realm = realm();
    // 100 entries sharing one 1 MiB string: copied per entry that is 100 MiB.
    eval(
        realm.as_mut(),
        "var s = 'x'.repeat(1 << 20); var m = new Map(); \
         for (let i = 0; i < 100; i++) m.set(i, s);",
    );
    let m = object(eval(realm.as_mut(), "m"));
    assert!(realm.map_entries(&m, 32 * MIB).is_none());
    // Everything fits: 100 keys and values and one string each.
    let budget = 100 * (2 * SNAPSHOT_ITEM_BYTES + MIB);
    let entries = realm.map_entries(&m, budget).expect("fits");
    assert_eq!(entries.len(), 100);
    assert!(realm.map_entries(&m, budget - 1).is_none());
    // Not a Map: nothing in it.
    let o = object(eval(realm.as_mut(), "({})"));
    assert!(realm.map_entries(&o, 0).is_some_and(|e| e.is_empty()));
}

#[test]
fn set_values_stop_at_the_budget() {
    let mut realm = realm();
    // 100 distinct 1 MiB strings: a page holds them once.
    eval(
        realm.as_mut(),
        "var t = 'x'.repeat(1 << 20); var set = new Set(); \
         for (let i = 0; i < 100; i++) set.add(t + i);",
    );
    let set = object(eval(realm.as_mut(), "set"));
    assert!(realm.set_values(&set, 64 * MIB).is_none());
    let values = realm.set_values(&set, 128 * MIB).expect("fits");
    assert_eq!(values.len(), 100);
    // Ten values of 6 bytes each.
    eval(
        realm.as_mut(),
        "var few = new Set(); for (let i = 0; i < 10; i++) few.add('abcde' + i);",
    );
    let few = object(eval(realm.as_mut(), "few"));
    assert!(
        realm
            .set_values(&few, 10 * (SNAPSHOT_ITEM_BYTES + 6))
            .is_some()
    );
    assert!(
        realm
            .set_values(&few, 10 * (SNAPSHOT_ITEM_BYTES + 6) - 1)
            .is_none()
    );
}

#[test]
fn key_names_stop_at_the_budget() {
    let mut realm = realm();
    // An object with a 1 MiB key (a page shares the name of a property as
    // it does any string): reading its keys copies the name.
    eval(
        realm.as_mut(),
        "var K = 'k'.repeat(1 << 20); var o = { [K]: 0, a: 1 };",
    );
    let o = object(eval(realm.as_mut(), "o"));
    assert_eq!(realm.own_keys_within(&o, 10, MIB / 2).expect("keys"), None);
    let (keys, total) = realm
        .own_keys_within(&o, 10, 2 * MIB)
        .expect("keys")
        .expect("fits");
    assert_eq!((keys.len(), total, keys[0].len()), (2, 2, MIB));
    // Keys beyond `max` are not built and not counted against the budget.
    let (keys, total) = realm
        .own_keys_within(&o, 0, 0)
        .expect("keys")
        .expect("nothing built");
    assert_eq!((keys.len(), total), (0, 2));
    // The bounded reader without a budget is unchanged.
    assert_eq!(realm.own_keys_bounded(&o, 1).expect("keys").1, 2);
    // Index keys count too.
    let a = object(eval(realm.as_mut(), "new Array(1000).fill(0)"));
    assert_eq!(realm.own_keys_within(&a, 1000, 1000).expect("keys"), None);
    assert!(
        realm
            .own_keys_within(&a, 1000, 1000 * (SNAPSHOT_ITEM_BYTES + 3))
            .expect("keys")
            .is_some()
    );
}

#[test]
fn builtins_copy_text_only_within_the_budget() {
    let mut realm = realm();
    eval(
        realm.as_mut(),
        "var w = new String('x'.repeat(4 << 20)); \
         var n = Object(1n << (1n << 24n)); var small = Object(255n); \
         var r = new RegExp('a'.repeat(1 << 20));",
    );
    for name in ["w", "n", "r"] {
        let o = object(eval(realm.as_mut(), name));
        assert!(
            matches!(realm.builtin(&o, MIB / 2), Builtin::TooLarge),
            "{name}"
        );
    }
    let w = object(eval(realm.as_mut(), "w"));
    assert!(matches!(realm.builtin(&w, 4 * MIB), Builtin::String(s) if s.len() == 4 * MIB));
    let small = object(eval(realm.as_mut(), "small"));
    assert!(matches!(realm.builtin(&small, 16), Builtin::BigInt(d) if d == "ff"));
    let n = object(eval(realm.as_mut(), "n"));
    assert!(matches!(realm.builtin(&n, 8 * MIB), Builtin::BigInt(d) if d.len() == (1 << 22) + 1));
    let r = object(eval(realm.as_mut(), "r"));
    assert!(
        matches!(realm.builtin(&r, 2 * MIB), Builtin::RegExp { source, .. } if source.len() == MIB)
    );
    // A BigInt value is measured before its digits are built.
    let value = eval(realm.as_mut(), "2n ** 1000n");
    let Value::Other(opaque) = value else {
        panic!("not a BigInt")
    };
    assert_eq!(realm.bigint_bits(&opaque), Some(1001));
    let symbol = eval(realm.as_mut(), "Symbol()");
    let Value::Other(symbol) = symbol else {
        panic!("not a Symbol")
    };
    assert_eq!(realm.bigint_bits(&symbol), None);
}

#[test]
fn error_messages_are_read_within_the_budget() {
    let mut realm = realm();
    eval(
        realm.as_mut(),
        "var e = new Error('x'.repeat(4 << 20)); var none = new Error(); \
         var odd = new Error('a'); odd.message = { toString() { return 'made'; } }; \
         var acc = new Error('a'); Object.defineProperty(acc, 'message', { get() { return 'g'; } });",
    );
    let e = object(eval(realm.as_mut(), "e"));
    assert_eq!(
        realm.error_message(&e, MIB).expect("read"),
        ErrorMessage::TooLarge
    );
    match realm.error_message(&e, 4 * MIB).expect("read") {
        ErrorMessage::Text(text) => assert_eq!(text.len(), 4 * MIB),
        other => panic!("{other:?}"),
    }
    let none = object(eval(realm.as_mut(), "none"));
    assert_eq!(
        realm.error_message(&none, 0).expect("read"),
        ErrorMessage::Absent
    );
    let odd = object(eval(realm.as_mut(), "odd"));
    assert_eq!(
        realm.error_message(&odd, 100).expect("read"),
        ErrorMessage::Text("made".to_string())
    );
    // An accessor is not an own data property.
    let acc = object(eval(realm.as_mut(), "acc"));
    assert_eq!(
        realm.error_message(&acc, 100).expect("read"),
        ErrorMessage::Absent
    );
}

#[test]
fn resizable_buffers_and_length_tracking_views_are_told_apart() {
    let mut realm = realm();
    eval(
        realm.as_mut(),
        "var fixed = new ArrayBuffer(8); var rz = new ArrayBuffer(8, { maxByteLength: 16 }); \
         var same = new ArrayBuffer(8, { maxByteLength: 8 }); \
         var tracking = new Uint16Array(rz, 2); var bounded = new Uint16Array(rz, 2, 2); \
         var plain = new Uint8Array(fixed); var dv = new DataView(rz); var dvf = new DataView(fixed);",
    );
    let buffer = |realm: &mut Box<dyn Realm>, name: &str| {
        let o = object(eval(realm.as_mut(), name));
        match realm.builtin(&o, usize::MAX) {
            Builtin::ArrayBuffer {
                byte_length,
                max_byte_length,
            } => (byte_length, max_byte_length),
            other => panic!("{name}: {other:?}"),
        }
    };
    assert_eq!(buffer(&mut realm, "fixed"), (8, None));
    assert_eq!(buffer(&mut realm, "rz"), (8, Some(16)));
    assert_eq!(buffer(&mut realm, "same"), (8, Some(8)));
    let view = |realm: &mut Box<dyn Realm>, name: &str| {
        let o = object(eval(realm.as_mut(), name));
        match realm.builtin(&o, usize::MAX) {
            Builtin::View {
                byte_offset,
                byte_length,
                ..
            } => Some((byte_offset, byte_length)),
            Builtin::Other => None,
            other => panic!("{name}: {other:?}"),
        }
    };
    assert_eq!(view(&mut realm, "tracking"), Some((2, None)));
    assert_eq!(view(&mut realm, "bounded"), Some((2, Some(4))));
    assert_eq!(view(&mut realm, "plain"), Some((0, Some(8))));
    assert_eq!(view(&mut realm, "dvf"), Some((0, Some(8))));
    // A DataView on a resizable buffer cannot be told from a fixed one.
    assert_eq!(view(&mut realm, "dv"), None);
    // Out of bounds: the buffer shrank below the view.
    eval(realm.as_mut(), "rz.resize(3);");
    assert_eq!(view(&mut realm, "bounded"), None);
    // (A tracking view is in bounds while its offset is within the buffer.)
    assert_eq!(view(&mut realm, "tracking"), Some((2, None)));
    eval(realm.as_mut(), "rz.resize(1);");
    assert_eq!(view(&mut realm, "tracking"), None);
    eval(realm.as_mut(), "rz.resize(6);");
    assert_eq!(view(&mut realm, "tracking"), Some((2, None)));
    assert_eq!(view(&mut realm, "bounded"), Some((2, Some(4))));
    // The constructors.
    let bytes = vec![1, 2, 3, 4, 5, 6];
    let made = realm.new_resizable_array_buffer(bytes, 10).expect("buffer");
    let global = realm.global();
    realm
        .set(&global, "made", Value::Object(made.clone()))
        .expect("set");
    assert_eq!(
        eval_str(
            realm.as_mut(),
            "[made.resizable, made.maxByteLength, made.byteLength].join()"
        ),
        "true,10,6"
    );
    assert!(realm.new_resizable_array_buffer(vec![0; 4], 3).is_err());
    let tracking = realm
        .new_view(ferrite_script::ViewKind::Uint16, &made, 2, None)
        .expect("view");
    realm
        .set(&global, "t", Value::Object(tracking))
        .expect("set");
    assert_eq!(
        eval_str(
            realm.as_mut(),
            "var before = t.length; made.resize(10); [before, t.length].join()"
        ),
        "2,4"
    );
    assert!(
        realm
            .new_view(ferrite_script::ViewKind::DataView, &made, 0, None)
            .is_err()
    );
}
