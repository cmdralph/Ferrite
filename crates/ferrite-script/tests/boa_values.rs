//! Values, objects, strings, binary data, JSON and iteration on the Boa
//! backend.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{eval, eval_bool, eval_err_message, eval_num, eval_str, realm};
use ferrite_script::{CallArgs, ErrorKind, OwnProperty, PropertyDef, Realm, Throw, Value};

fn object(v: Value) -> ferrite_script::Object {
    match v {
        Value::Object(o) => o,
        other => panic!("not an object: {other:?}"),
    }
}

// ----- strings -----

#[test]
fn lone_surrogates_become_replacement_characters() {
    let mut realm = realm();
    let r = realm.as_mut();
    assert_eq!(eval_str(r, "'\\uD800abc'"), "\u{FFFD}abc");
    assert_eq!(eval_str(r, "'x\\uDFFF'"), "x\u{FFFD}");
    assert_eq!(eval_str(r, "'\\uD83D\\uDE00'"), "😀");
    let lone = eval(r, "'\\uDC00'");
    assert_eq!(realm.to_string(&lone).expect("to_string"), "\u{FFFD}");
    let global = realm.global();
    realm.set(&global, "s", Value::from("😀é")).expect("set");
    assert_eq!(eval_num(realm.as_mut(), "s.length"), 3.0);
}

#[test]
fn conversions_run_user_code() {
    let mut realm = realm();
    let r = realm.as_mut();
    let custom = eval(r, "({ toString: function () { return 'custom'; } })");
    assert_eq!(realm.to_string(&custom).expect("toString"), "custom");
    let numeric = eval(realm.as_mut(), "({ valueOf: function () { return 41; } })");
    assert_eq!(realm.to_number(&numeric).expect("valueOf"), 41.0);
    let throwing = eval(
        realm.as_mut(),
        "({ toString: function () { throw new Error('no'); } })",
    );
    let thrown = realm.to_string(&throwing).expect_err("throws");
    assert_eq!(realm.error_report(&thrown).message, "Error: no");
    assert_eq!(realm.to_string(&Value::Null).expect("null"), "null");
    assert_eq!(realm.to_string(&Value::Number(1.5)).expect("num"), "1.5");
    assert!(realm.to_number(&Value::from("x")).expect("NaN").is_nan());
    assert_eq!(realm.to_number(&Value::from(" 12 ")).expect("12"), 12.0);
    let symbol = eval(realm.as_mut(), "Symbol('s')");
    assert!(matches!(symbol, Value::Other(_)));
    assert!(realm.to_number(&symbol).is_err());
    let big = eval(realm.as_mut(), "10n");
    assert!(matches!(big, Value::Other(_)));
    assert_eq!(realm.to_string(&big).expect("bigint"), "10");
}

#[test]
fn symbols_and_bigints_round_trip() {
    let mut realm = realm();
    let symbol = eval(realm.as_mut(), "var sym = Symbol('k'); sym");
    let again = eval(realm.as_mut(), "sym");
    assert!(symbol.strict_equals(&again));
    let other = eval(realm.as_mut(), "Symbol('k')");
    assert!(!symbol.strict_equals(&other));
    let global = realm.global();
    realm.set(&global, "back", symbol).expect("set");
    assert!(eval_bool(realm.as_mut(), "back === sym"));
    let big = eval(realm.as_mut(), "12345678901234567890n");
    realm.set(&global, "big", big).expect("set");
    assert!(eval_bool(realm.as_mut(), "big === 12345678901234567890n"));
}

// ----- objects -----

fn getter(_realm: &mut dyn Realm, _args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::from("got"))
}

#[test]
fn object_operations() {
    let mut realm = realm();
    let obj = realm.new_object();
    realm.set(&obj, "a", Value::from(1)).expect("set a");
    realm.set(&obj, "0", Value::from(2)).expect("set 0");
    realm
        .define_property(
            &obj,
            "hidden",
            PropertyDef::Data {
                value: Value::from(3),
                writable: false,
                enumerable: false,
                configurable: false,
            },
        )
        .expect("define hidden");
    realm
        .define_property(
            &obj,
            "computed",
            PropertyDef::Accessor {
                get: Some(getter),
                set: None,
                enumerable: true,
                configurable: true,
            },
        )
        .expect("define accessor");
    assert_eq!(
        realm.own_keys(&obj).expect("keys"),
        vec!["0", "a", "computed"]
    );
    assert_eq!(
        realm.get(&obj, "computed").expect("get").as_str(),
        Some("got")
    );
    assert!(realm.has(&obj, "hidden").expect("has"));
    assert!(realm.has(&obj, "toString").expect("inherited"));
    assert!(!realm.has(&obj, "nope").expect("has"));
    // Non-configurable: delete fails, define fails, set throws.
    assert!(!realm.delete(&obj, "hidden").expect("delete"));
    assert!(realm.delete(&obj, "a").expect("delete"));
    assert!(realm.get(&obj, "a").expect("get").is_undefined());
    assert!(realm.set(&obj, "hidden", Value::from(9)).is_err());
    assert!(
        realm
            .define_property(
                &obj,
                "hidden",
                PropertyDef::Data {
                    value: Value::from(4),
                    writable: true,
                    enumerable: true,
                    configurable: true,
                },
            )
            .is_err()
    );
    let global = realm.global();
    realm
        .set(&global, "o", Value::Object(obj.clone()))
        .expect("set");
    assert_eq!(
        eval_str(
            realm.as_mut(),
            "Object.getOwnPropertyDescriptor(o, 'computed').get.name"
        ),
        "get computed"
    );

    // Prototypes.
    let proto = realm.new_object();
    realm
        .set(&proto, "inherited", Value::from(true))
        .expect("set");
    realm.set_prototype(&obj, Some(&proto)).expect("set proto");
    assert_eq!(
        realm.get_prototype(&obj).expect("get proto"),
        Some(proto.clone())
    );
    assert!(realm.get(&obj, "inherited").expect("get").to_boolean());
    realm.set_prototype(&obj, None).expect("null proto");
    assert_eq!(realm.get_prototype(&obj).expect("get proto"), None);
    eval(realm.as_mut(), "Object.preventExtensions(o)");
    assert!(realm.set_prototype(&obj, Some(&proto)).is_err());

    // Getters run, and their exceptions propagate.
    let throwing = object(eval(
        realm.as_mut(),
        "({ get boom() { throw new RangeError('boom'); } })",
    ));
    let thrown = realm.get(&throwing, "boom").expect_err("throws");
    assert_eq!(realm.error_report(&thrown).message, "RangeError: boom");

    // Proxies trap.
    let proxy = object(eval(
        realm.as_mut(),
        "new Proxy({}, { get: function (t, k) { return 'trapped ' + k; },
                         getPrototypeOf: function () { return Array.prototype; } })",
    ));
    assert_eq!(
        realm.get(&proxy, "x").expect("get").as_str(),
        Some("trapped x")
    );
    let array_proto = object(eval(realm.as_mut(), "Array.prototype"));
    assert_eq!(
        realm.get_prototype(&proxy).expect("trap"),
        Some(array_proto)
    );
}

/// The host's direct paths for [[Get]], [[Set]] and [[HasProperty]] keep
/// the ordinary semantics: inherited getters and setters still run, a
/// non-writable inherited property still refuses the assignment, and an
/// array's `length` still converts and truncates.
#[test]
fn direct_property_paths_keep_ordinary_semantics() {
    let mut realm = realm();
    let obj = object(eval(
        realm.as_mut(),
        "globalThis.ran = []; const base = { get g() { ran.push('get'); return 'g'; },
           set s(v) { ran.push('set:' + v); } };
         Object.defineProperty(base, 'frozen', { value: 1, writable: false });
         Object.create(Object.create(base, { mid: { value: 'm', enumerable: true } }))",
    ));
    assert_eq!(realm.get(&obj, "g").expect("get").as_str(), Some("g"));
    assert_eq!(realm.get(&obj, "mid").expect("get").as_str(), Some("m"));
    assert!(realm.get(&obj, "absent").expect("get").is_undefined());
    realm.set(&obj, "s", Value::from(3)).expect("setter");
    assert!(realm.set(&obj, "frozen", Value::from(2)).is_err());
    assert!(realm.has(&obj, "g").expect("has"));
    assert!(realm.has(&obj, "frozen").expect("has"));
    assert_eq!(realm.own_keys(&obj).expect("keys"), Vec::<String>::new());
    realm.set(&obj, "own", Value::from(1)).expect("set");
    assert_eq!(realm.own_keys(&obj).expect("keys"), vec!["own"]);
    assert_eq!(eval_str(realm.as_mut(), "ran.join()"), "get,set:3");

    let array = object(eval(realm.as_mut(), "globalThis.arr = [1, 2, 3, 4]; arr"));
    realm
        .set(&array, "length", Value::from("2"))
        .expect("length");
    assert_eq!(eval_str(realm.as_mut(), "arr.join()"), "1,2");
    assert!(realm.set(&array, "length", Value::from(-1)).is_err());
    realm.set(&array, "5", Value::from(6)).expect("index");
    assert_eq!(eval_num(realm.as_mut(), "arr.length"), 6.0);
}

/// Inspecting properties (`own_property`, `own_keys_bounded`,
/// `to_string_tag`, `is_proxy`) runs no getter, setter or proxy trap, and
/// lists huge typed arrays and String objects without building every key.
#[test]
fn property_inspection_runs_no_script() {
    let mut realm = realm();
    let obj = object(eval(
        realm.as_mut(),
        "globalThis.ran = [];
         const o = { a: 1, 2: 'two', 1: 'one' };
         Object.defineProperty(o, 'g', { get() { ran.push('g'); return 1; }, enumerable: true });
         Object.defineProperty(o, 's', { set(v) { ran.push('s'); } });
         Object.defineProperty(o, 'hidden', { value: 0 });
         Object.defineProperty(o, Symbol.toStringTag, { get() { ran.push('tag'); return 'T'; } });
         o",
    ));
    match realm.own_property(&obj, "a").expect("a") {
        Some(OwnProperty::Data { value, enumerable }) => {
            assert_eq!(value.as_number(), Some(1.0));
            assert!(enumerable);
        }
        other => panic!("a: {other:?}"),
    }
    assert!(matches!(
        realm.own_property(&obj, "g").expect("g"),
        Some(OwnProperty::Accessor {
            get: true,
            set: false,
            enumerable: true
        })
    ));
    assert!(matches!(
        realm.own_property(&obj, "s").expect("s"),
        Some(OwnProperty::Accessor {
            get: false,
            set: true,
            enumerable: false
        })
    ));
    assert!(matches!(
        realm.own_property(&obj, "hidden").expect("hidden"),
        Some(OwnProperty::Data {
            enumerable: false,
            ..
        })
    ));
    assert!(
        realm
            .own_property(&obj, "toString")
            .expect("inherited")
            .is_none()
    );
    assert_eq!(
        realm.own_keys_bounded(&obj, 3).expect("keys"),
        (vec!["1".to_string(), "2".to_string(), "a".to_string()], 4)
    );
    assert_eq!(realm.to_string_tag(&obj), "Object");
    assert!(!realm.is_proxy(&obj));

    let tagged = object(eval(realm.as_mut(), "({ [Symbol.toStringTag]: 'Tagged' })"));
    assert_eq!(realm.to_string_tag(&tagged), "Tagged");
    for (source, tag) in [
        ("[]", "Array"),
        ("(function () {})", "Function"),
        ("new Error('e')", "Error"),
        ("new Map()", "Map"),
        ("Math", "Math"),
        ("new Date(0)", "Date"),
    ] {
        let value = object(eval(realm.as_mut(), source));
        assert_eq!(realm.to_string_tag(&value), tag, "{source}");
    }

    let proxy = object(eval(
        realm.as_mut(),
        "new Proxy({ a: 1 }, new Proxy({}, { get(t, k) { ran.push('trap:' + String(k)); } }))",
    ));
    assert!(realm.is_proxy(&proxy));
    assert!(realm.own_property(&proxy, "a").expect("proxy").is_none());
    assert_eq!(
        realm.own_keys_bounded(&proxy, 10).expect("proxy keys"),
        (Vec::new(), 0)
    );
    assert_eq!(realm.to_string_tag(&proxy), "Object");

    let bytes = object(eval(realm.as_mut(), "new Uint8Array(50000000)"));
    let started = std::time::Instant::now();
    assert_eq!(
        realm.own_keys_bounded(&bytes, 2).expect("typed array"),
        (vec!["0".to_string(), "1".to_string()], 50_000_000)
    );
    let text = object(eval(
        realm.as_mut(),
        "Object.assign(new String('abc'), { x: 1 })",
    ));
    assert_eq!(
        realm.own_keys_bounded(&text, 10).expect("string"),
        (
            vec![
                "0".to_string(),
                "1".to_string(),
                "2".to_string(),
                "x".to_string()
            ],
            4
        )
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    assert_eq!(eval_str(realm.as_mut(), "ran.join()"), "");
}

#[test]
fn arrays_globals_and_identity() {
    let mut realm = realm();
    let array = realm.new_array(vec![Value::from(1), Value::from("two"), Value::Null]);
    assert!(
        realm
            .is_array(&Value::Object(array.clone()))
            .expect("is array")
    );
    let global = realm.global();
    realm
        .set(&global, "arr", Value::Object(array.clone()))
        .expect("set");
    assert_eq!(
        eval_str(realm.as_mut(), "JSON.stringify(arr)"),
        "[1,\"two\",null]"
    );
    assert!(eval_bool(realm.as_mut(), "Array.isArray(arr)"));
    let proxy = eval(realm.as_mut(), "new Proxy([], {})");
    assert!(realm.is_array(&proxy).expect("proxy of array"));
    let plain = Value::Object(realm.new_object());
    assert!(!realm.is_array(&plain).expect("plain"));
    assert!(!realm.is_array(&Value::from(1)).expect("number"));
    let revoked = eval(
        realm.as_mut(),
        "var r = Proxy.revocable([], {}); r.revoke(); r.proxy",
    );
    assert!(realm.is_array(&revoked).is_err());
    // Script replacing built-ins does not affect host operations.
    eval(
        realm.as_mut(),
        "Array.isArray = function () { return false; }",
    );
    assert!(
        realm
            .is_array(&Value::Object(array.clone()))
            .expect("original")
    );
    // Object identity.
    let again = object(eval(realm.as_mut(), "arr"));
    assert_eq!(again, array);
    assert_ne!(again, realm.new_object());
    assert_eq!(realm.global(), object(eval(realm.as_mut(), "globalThis")));
}

#[test]
fn calls_and_constructs() {
    let mut realm = realm();
    let add = eval(
        realm.as_mut(),
        "(function (a, b) { return this.base + a + b; })",
    );
    let this = Value::Object(object(eval(realm.as_mut(), "({ base: 100 })")));
    let sum = realm
        .call(&add, &this, &[Value::from(1), Value::from(2)])
        .expect("call");
    assert_eq!(sum.as_number(), Some(103.0));
    let thrown = realm
        .call(&Value::from(5), &Value::Undefined, &[])
        .expect_err("not callable");
    assert!(realm.error_report(&thrown).message.starts_with("TypeError"));
    let date = object(eval(realm.as_mut(), "Date"));
    let made = realm
        .construct(&date, &[Value::from(0)])
        .expect("construct");
    let global = realm.global();
    realm
        .set(&global, "made", Value::Object(made))
        .expect("set");
    assert!(eval_bool(
        realm.as_mut(),
        "made instanceof Date && made.getTime() === 0"
    ));
    let arrow = object(eval(realm.as_mut(), "(() => 1)"));
    assert!(realm.construct(&arrow, &[]).is_err());
    for (kind, name) in [
        (ErrorKind::Error, "Error"),
        (ErrorKind::TypeError, "TypeError"),
        (ErrorKind::RangeError, "RangeError"),
        (ErrorKind::SyntaxError, "SyntaxError"),
        (ErrorKind::ReferenceError, "ReferenceError"),
    ] {
        let thrown = realm.new_error(kind, "msg");
        realm.set(&global, "err", thrown.0).expect("set");
        assert!(eval_bool(
            realm.as_mut(),
            &format!("err instanceof {name} && err.message === 'msg'")
        ));
    }
}

// ----- binary data -----

#[test]
fn array_buffers_and_views() {
    let mut realm = realm();
    let buffer = realm.new_array_buffer(vec![1, 2, 3, 4, 5]).expect("buffer");
    let bytes = realm.new_uint8_array(vec![9, 8, 7]).expect("uint8");
    let global = realm.global();
    realm
        .set(&global, "buf", Value::Object(buffer.clone()))
        .expect("set");
    realm
        .set(&global, "u8", Value::Object(bytes.clone()))
        .expect("set");
    let r = realm.as_mut();
    assert!(eval_bool(
        r,
        "buf instanceof ArrayBuffer && buf.byteLength === 5"
    ));
    assert!(eval_bool(
        r,
        "u8 instanceof Uint8Array && u8.length === 3 && u8[0] === 9"
    ));
    assert_eq!(
        realm.buffer_source_bytes(&Value::Object(buffer)),
        Some(vec![1, 2, 3, 4, 5])
    );
    assert_eq!(
        realm.buffer_source_bytes(&Value::Object(bytes)),
        Some(vec![9, 8, 7])
    );
    let cases = [
        (
            "new Uint8Array([1, 2, 3, 4]).subarray(1, 3)",
            Some(vec![2, 3]),
        ),
        ("new Uint16Array([0x0102, 0x0304])", Some(vec![2, 1, 4, 3])),
        (
            "new DataView(new Uint8Array([5, 6, 7, 8]).buffer, 1, 2)",
            Some(vec![6, 7]),
        ),
        ("new Float64Array(0)", Some(vec![])),
        ("new SharedArrayBuffer(4)", None),
        ("[1, 2, 3]", None),
        ("'bytes'", None),
    ];
    for (src, expected) in cases {
        let value = eval(realm.as_mut(), src);
        assert_eq!(realm.buffer_source_bytes(&value), expected, "{src}");
    }
}

// ----- JSON -----

#[test]
fn json_round_trips() {
    let mut realm = realm();
    let parsed = object(
        realm
            .json_parse(r#"{"a": [1, 2, {"b": null}], "c": "é"}"#)
            .expect("parse"),
    );
    assert_eq!(realm.own_keys(&parsed).expect("keys"), vec!["a", "c"]);
    let a = object(realm.get(&parsed, "a").expect("a"));
    assert!(realm.is_array(&Value::Object(a)).expect("array"));
    assert_eq!(
        realm
            .json_stringify(&Value::Object(parsed))
            .expect("stringify")
            .as_deref(),
        Some(r#"{"a":[1,2,{"b":null}],"c":"é"}"#)
    );
    // Well-formed JSON.stringify (ECMA-262 §25.5.2.3 QuoteJSONString)
    // escapes lone surrogates, so they survive the trip to Rust.
    let lone = eval(realm.as_mut(), "({ c: '\\uD800' })");
    assert_eq!(
        realm.json_stringify(&lone).expect("stringify").as_deref(),
        Some(r#"{"c":"\ud800"}"#)
    );
    assert_eq!(
        realm.json_stringify(&Value::Undefined).expect("undefined"),
        None
    );
    let function = eval(realm.as_mut(), "(function () {})");
    assert_eq!(realm.json_stringify(&function).expect("function"), None);
    assert_eq!(
        realm
            .json_stringify(&Value::from("q\""))
            .expect("string")
            .as_deref(),
        Some(r#""q\"""#)
    );
    let thrown = realm.json_parse("{bad").expect_err("syntax error");
    assert!(
        realm
            .error_report(&thrown)
            .message
            .starts_with("SyntaxError")
    );
    let cyclic = eval(realm.as_mut(), "var c = {}; c.c = c; c");
    let thrown = realm.json_stringify(&cyclic).expect_err("cycle");
    assert!(realm.error_report(&thrown).message.starts_with("TypeError"));
    // Scripts replacing JSON do not affect the host.
    eval(
        realm.as_mut(),
        "JSON.parse = JSON.stringify = function () { return 'evil'; }",
    );
    assert_eq!(realm.json_parse("7").expect("parse").as_number(), Some(7.0));
    assert_eq!(
        realm
            .json_stringify(&Value::from(true))
            .expect("stringify")
            .as_deref(),
        Some("true")
    );
}

// ----- iteration -----

#[test]
fn iterate_uses_the_iterator_protocol() {
    let mut realm = realm();
    let numbers = |values: Vec<Value>| -> Vec<f64> {
        values
            .iter()
            .map(|v| v.as_number().expect("number"))
            .collect()
    };
    let array = eval(realm.as_mut(), "[1, 2, 3]");
    assert_eq!(
        numbers(realm.iterate(&array, 10).expect("array")),
        vec![1.0, 2.0, 3.0]
    );
    let generator = eval(realm.as_mut(), "(function* () { yield 4; yield 5; })()");
    assert_eq!(
        numbers(realm.iterate(&generator, 10).expect("generator")),
        vec![4.0, 5.0]
    );
    let set = eval(realm.as_mut(), "new Set([6, 6, 7])");
    assert_eq!(
        numbers(realm.iterate(&set, 10).expect("set")),
        vec![6.0, 7.0]
    );
    let map = eval(realm.as_mut(), "new Map([['k', 1]])");
    let entries = realm.iterate(&map, 10).expect("map");
    assert_eq!(entries.len(), 1);
    let chars = realm.iterate(&Value::from("a😀"), 10).expect("string");
    let chars: Vec<String> = chars
        .iter()
        .map(|v| v.as_str().expect("string").to_string())
        .collect();
    assert_eq!(chars, vec!["a", "😀"]);
    assert!(realm.iterate(&Value::from(1), 10).is_err());
    assert!(realm.iterate(&Value::Undefined, 10).is_err());

    // Past `max`: RangeError, and the iterator is closed.
    let endless = eval(
        realm.as_mut(),
        "var closed = false;
         (function* () { try { for (var i = 0; ; i++) yield i; } finally { closed = true; } })()",
    );
    let thrown = realm.iterate(&endless, 5).expect_err("too many");
    assert!(
        realm
            .error_report(&thrown)
            .message
            .starts_with("RangeError")
    );
    assert!(eval_bool(realm.as_mut(), "closed"));
    let exact = eval(realm.as_mut(), "[1, 2, 3]");
    assert_eq!(realm.iterate(&exact, 3).expect("exactly max").len(), 3);
    let empty = eval(realm.as_mut(), "[]");
    assert!(realm.iterate(&empty, 0).expect("empty").is_empty());

    // Errors from the iterator propagate.
    let broken = eval(
        realm.as_mut(),
        "({ [Symbol.iterator]: function () { return { next: function () { throw new TypeError('broken'); } }; } })",
    );
    let thrown = realm.iterate(&broken, 5).expect_err("broken");
    assert_eq!(realm.error_report(&thrown).message, "TypeError: broken");
    assert!(eval_err_message(realm.as_mut(), "for (var x of 5) {}").starts_with("TypeError"));
}

// ----- accessors carrying host data -----

fn data_getter(_realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let name = args
        .data
        .and_then(|d| d.downcast_ref::<&'static str>())
        .copied()
        .unwrap_or("none");
    Ok(Value::from(format!("get {name}")))
}

fn data_setter(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let name = args
        .data
        .and_then(|d| d.downcast_ref::<&'static str>())
        .copied()
        .unwrap_or("none");
    let value = realm.to_string(args.arg(0))?;
    let global = realm.global();
    realm.set(&global, "last", Value::from(format!("{name}={value}")))?;
    Ok(Value::Undefined)
}

#[test]
fn accessors_with_data_tell_each_property_apart() {
    let mut realm = realm();
    let obj = realm.new_object();
    for name in ["alpha", "beta"] {
        realm
            .define_property(
                &obj,
                name,
                PropertyDef::AccessorWithData {
                    get: Some(data_getter),
                    set: Some(data_setter),
                    data: std::rc::Rc::new(name),
                    enumerable: true,
                    configurable: true,
                },
            )
            .expect("define");
    }
    let global = realm.global();
    realm.set(&global, "o", Value::Object(obj)).expect("set o");
    assert_eq!(
        eval_str(realm.as_mut(), "o.alpha + '|' + o.beta"),
        "get alpha|get beta"
    );
    assert_eq!(eval_str(realm.as_mut(), "o.beta = 7; last"), "beta=7");
    // WebIDL names: `get alpha`, `set alpha`; enumerable.
    assert_eq!(
        eval_str(
            realm.as_mut(),
            "const d = Object.getOwnPropertyDescriptor(o, 'alpha'); \
             [d.get.name, d.set.name, d.get.length, d.set.length, d.enumerable].join()"
        ),
        "get alpha,set alpha,0,1,true"
    );
}
