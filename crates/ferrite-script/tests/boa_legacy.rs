//! Legacy platform objects (WebIDL §3.9) on the Boa backend, through toy
//! interfaces: indexed only (`NodeList`-like), indexed and unenumerable
//! named (`HTMLCollection`-like), named with setter and deleter and
//! [LegacyOverrideBuiltIns] (`DOMStringMap`-like), named only without a
//! setter, and an indexed setter.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::{eval, eval_bool, eval_err_message, eval_num, eval_str, realm, realm_with_limits};
use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, HostData, InterfaceDef, LegacyHooks, Limits, MethodDef,
    PropertyDef, Realm, Throw, Value,
};

/// The host data of every toy object.
#[derive(Default)]
struct Toy {
    items: RefCell<Vec<String>>,
    names: RefCell<Vec<(String, String)>>,
    /// How often the named getter ran.
    named_gets: Cell<u32>,
}

fn toy(data: &HostData) -> &Toy {
    data.downcast_ref::<Toy>().expect("toy data")
}

fn this_toy(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<HostData, Throw> {
    let data = match args.this {
        Value::Object(o) => realm.host_data(o),
        _ => None,
    };
    match data {
        Some(d) if d.downcast_ref::<Toy>().is_some() => Ok(d),
        _ => Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation")),
    }
}

// ----- hooks -----

fn count(_: &mut dyn Realm, data: &HostData) -> Result<u32, Throw> {
    Ok(u32::try_from(toy(data).items.borrow().len()).unwrap())
}

fn index_get(_: &mut dyn Realm, data: &HostData, i: u32) -> Result<Option<Value>, Throw> {
    let items = toy(data).items.borrow();
    Ok(items.get(i as usize).map(|s| Value::from(s.clone())))
}

fn index_set(realm: &mut dyn Realm, data: &HostData, i: u32, v: &Value) -> Result<(), Throw> {
    let value = realm.to_string(v)?;
    let mut items = toy(data).items.borrow_mut();
    let i = i as usize;
    if i < items.len() {
        items[i] = value;
    } else if i == items.len() {
        items.push(value);
    }
    Ok(())
}

fn names(_: &mut dyn Realm, data: &HostData) -> Result<Vec<String>, Throw> {
    Ok(toy(data)
        .names
        .borrow()
        .iter()
        .map(|(k, _)| k.clone())
        .collect())
}

fn named_get(realm: &mut dyn Realm, data: &HostData, name: &str) -> Result<Option<Value>, Throw> {
    let t = toy(data);
    t.named_gets.set(t.named_gets.get() + 1);
    if name == "boom" {
        return Err(realm.new_error(ErrorKind::TypeError, "boom"));
    }
    Ok(t.names
        .borrow()
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| Value::from(v.clone())))
}

fn named_set(realm: &mut dyn Realm, data: &HostData, name: &str, v: &Value) -> Result<(), Throw> {
    let value = realm.to_string(v)?;
    let mut names = toy(data).names.borrow_mut();
    match names.iter_mut().find(|(k, _)| k == name) {
        Some(entry) => entry.1 = value,
        None => names.push((name.to_string(), value)),
    }
    Ok(())
}

fn named_delete(_: &mut dyn Realm, data: &HostData, name: &str) -> Result<bool, Throw> {
    if name == "fixed" {
        return Ok(false);
    }
    toy(data).names.borrow_mut().retain(|(k, _)| k != name);
    Ok(true)
}

static LIST_HOOKS: LegacyHooks = LegacyHooks {
    index_count: Some(count),
    index_get: Some(index_get),
    index_set: None,
    names: None,
    named_get: None,
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: false,
};

static COLLECTION_HOOKS: LegacyHooks = LegacyHooks {
    index_count: Some(count),
    index_get: Some(index_get),
    index_set: None,
    names: Some(names),
    named_get: Some(named_get),
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: true,
};

static MAP_HOOKS: LegacyHooks = LegacyHooks {
    index_count: None,
    index_get: None,
    index_set: None,
    names: Some(names),
    named_get: Some(named_get),
    named_set: Some(named_set),
    named_delete: Some(named_delete),
    override_builtins: true,
    unenumerable_names: false,
};

static NAMED_HOOKS: LegacyHooks = LegacyHooks {
    index_count: None,
    index_get: None,
    index_set: None,
    names: Some(names),
    named_get: Some(named_get),
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: false,
};

static SETTABLE_HOOKS: LegacyHooks = LegacyHooks {
    index_count: Some(count),
    index_get: Some(index_get),
    index_set: Some(index_set),
    names: None,
    named_get: None,
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: false,
};

// ----- members -----

fn length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_toy(realm, args)?;
    Ok(Value::from(toy(&data).items.borrow().len() as f64))
}

fn item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_toy(realm, args)?;
    let i = realm.to_number(args.arg(0))?;
    let items = toy(&data).items.borrow();
    Ok(items
        .get(i as usize)
        .map_or(Value::Null, |s| Value::from(s.clone())))
}

const LENGTH: AttributeDef = AttributeDef {
    name: "length",
    get: length,
    set: None,
};
const ITEM: MethodDef = MethodDef {
    name: "item",
    length: 1,
    f: item,
};

const fn interface(name: &'static str, members: bool) -> InterfaceDef {
    InterfaceDef {
        name,
        parent: None,
        constructor: None,
        constructor_length: 0,
        methods: if members { &[ITEM] } else { &[] },
        attributes: if members { &[LENGTH] } else { &[] },
        constants: &[],
        static_methods: &[],
        global: true,
    }
}

/// `make(kind, items, names)`: a toy object of `kind`.
fn make(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let kind = realm.to_string(args.arg(0))?;
    let data = Toy::default();
    for (arg, items) in [(1, true), (2, false)] {
        let Value::Object(source) = args.arg(arg) else {
            continue;
        };
        let source = source.clone();
        for k in realm.own_keys(&source)? {
            let v = realm.get(&source, &k)?;
            let v = realm.to_string(&v)?;
            if items {
                data.items.borrow_mut().push(v);
            } else {
                data.names.borrow_mut().push((k, v));
            }
        }
    }
    let data: HostData = Rc::new(data);
    let (name, hooks): (&str, &'static LegacyHooks) = match kind.as_str() {
        "list" => ("ToyList", &LIST_HOOKS),
        "collection" => ("ToyCollection", &COLLECTION_HOOKS),
        "map" => ("ToyMap", &MAP_HOOKS),
        "named" => ("ToyNamed", &NAMED_HOOKS),
        "settable" => ("ToySettable", &SETTABLE_HOOKS),
        "properties" => {
            // A named properties object (WebIDL §3.7.4) above
            // ToyList.prototype.
            let proto = realm.interface_prototype("ToyList").unwrap();
            return Ok(Value::Object(realm.new_legacy_platform_object_with_proto(
                &proto,
                data,
                &NAMED_HOOKS,
            )));
        }
        _ => return Err(realm.new_error(ErrorKind::TypeError, "unknown kind")),
    };
    realm
        .new_legacy_platform_object(name, data, hooks)
        .map(Value::Object)
}

/// `namedGets(obj)`: how often obj's named getter ran.
fn named_gets(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let Value::Object(o) = args.arg(0) else {
        return Ok(Value::Undefined);
    };
    let data = realm.host_data(o).unwrap();
    Ok(Value::from(f64::from(toy(&data).named_gets.get())))
}

fn toy_realm() -> Box<dyn Realm> {
    toy_realm_with(realm())
}

fn toy_realm_with(mut realm: Box<dyn Realm>) -> Box<dyn Realm> {
    realm.define_interface(&interface("ToyList", true)).unwrap();
    realm
        .define_interface(&interface("ToyCollection", true))
        .unwrap();
    realm.define_interface(&interface("ToyMap", false)).unwrap();
    realm
        .define_interface(&interface("ToyNamed", false))
        .unwrap();
    realm
        .define_interface(&interface("ToySettable", true))
        .unwrap();
    realm.define_indexed_iteration("ToyList", true).unwrap();
    realm
        .define_indexed_iteration("ToyCollection", false)
        .unwrap();
    let global = realm.global();
    for (name, length, f) in [
        ("make", 3, make as ferrite_script::NativeFn),
        ("namedGets", 1, named_gets),
    ] {
        let function = realm.new_function(name, length, f, None);
        realm
            .define_property(
                &global,
                name,
                PropertyDef::Data {
                    value: Value::Object(function),
                    writable: true,
                    enumerable: false,
                    configurable: true,
                },
            )
            .unwrap();
    }
    realm
}

#[test]
fn indexed_objects_look_like_platform_objects() {
    let mut realm = toy_realm();
    let r = realm.as_mut();
    eval(r, "var list = make('list', ['a', 'b', 'c']);");
    assert_eq!(eval_str(r, "typeof list"), "object");
    assert!(eval_bool(r, "list instanceof ToyList"));
    assert!(eval_bool(
        r,
        "Object.getPrototypeOf(list) === ToyList.prototype"
    ));
    assert_eq!(
        eval_str(r, "Object.prototype.toString.call(list)"),
        "[object ToyList]"
    );
    assert!(eval_bool(r, "!Array.isArray(list)"));
    assert_eq!(eval_num(r, "list.length"), 3.0);
    assert_eq!(eval_str(r, "list[0] + list[1] + list.item(2)"), "abc");
    assert!(eval_bool(
        r,
        "list[3] === undefined && list[-1] === undefined"
    ));
    assert!(eval_bool(
        r,
        "0 in list && !(3 in list) && list.hasOwnProperty('1')"
    ));
    assert!(eval_bool(r, "!list.hasOwnProperty('length')"));
    assert_eq!(
        eval_str(
            r,
            "JSON.stringify(Object.getOwnPropertyDescriptor(list, 0))"
        ),
        r#"{"value":"a","writable":false,"enumerable":true,"configurable":true}"#
    );
    // Enumeration: indices, then expandos.
    eval(r, "list.extra = 1;");
    assert_eq!(eval_str(r, "Object.keys(list).join()"), "0,1,2,extra");
    // Boa's for-in follows a Proxy's own [[Prototype]] slot (always
    // %Object.prototype%) rather than [[GetPrototypeOf]], so the
    // interface's prototype members are not enumerated (a documented
    // deviation; browsers list them after the own keys).
    assert_eq!(
        eval_str(r, "var k = []; for (var p in list) k.push(p); k.join()"),
        "0,1,2,extra"
    );
    assert_eq!(
        eval_str(r, "JSON.stringify(list)"),
        r#"{"0":"a","1":"b","2":"c","extra":1}"#
    );
    assert_eq!(eval_str(r, "[...list].join()"), "a,b,c");
    assert_eq!(eval_str(r, "Array.from(list).join()"), "a,b,c");
    assert_eq!(
        eval_str(r, "var s = ''; for (const x of list) s += x; s"),
        "abc"
    );
    assert_eq!(
        eval_str(r, "var s = ''; list.forEach((x, i) => s += i + x); s"),
        "0a1b2c"
    );
    assert_eq!(eval_str(r, "[...list.entries()].join(';')"), "0,a;1,b;2,c");
    assert_eq!(
        eval_str(
            r,
            "Array.prototype.map.call(list, x => x.toUpperCase()).join()"
        ),
        "A,B,C"
    );
    // Property caches keyed on object layout never answer for the list.
    assert!(eval_bool(
        r,
        "function len(o) { return o.length; } \
         for (var i = 0; i < 5; i++) len({ length: 7 }); \
         len(list) === 3 && len({ length: 7 }) === 7 && len(list) === 3"
    ));
    // Descriptors of every own property, without tripping an invariant.
    assert_eq!(
        eval_str(
            r,
            "Object.keys(Object.getOwnPropertyDescriptors(list)).join()"
        ),
        "0,1,2,extra"
    );
}

#[test]
fn indexed_properties_without_setter_are_read_only() {
    let mut realm = toy_realm();
    let r = realm.as_mut();
    eval(r, "var list = make('list', ['a']);");
    // Sloppy assignment fails silently; strict throws.
    assert_eq!(eval_str(r, "list[0] = 'x'; list[0]"), "a");
    assert_eq!(eval_str(r, "list[5] = 'x'; String(list[5])"), "undefined");
    assert_eq!(
        eval_str(
            r,
            "(function () { 'use strict'; try { list[0] = 'x'; return 'no'; } \
             catch (e) { return e.name; } })()"
        ),
        "TypeError"
    );
    assert!(eval_bool(
        r,
        "!Reflect.defineProperty(list, '0', { value: 'x' }) && \
         !Reflect.defineProperty(list, '7', { value: 'x' })"
    ));
    assert_eq!(
        eval_str(
            r,
            "try { Object.defineProperty(list, '0', { value: 1 }); 'no' } catch (e) { e.name }"
        ),
        "TypeError"
    );
    // Deleting: an existing index cannot be deleted, a missing one can.
    assert!(eval_bool(r, "!(delete list[0]) && (delete list[9])"));
    assert_eq!(
        eval_str(
            r,
            "(function () { 'use strict'; try { delete list[0]; return 'no'; } \
             catch (e) { return e.name; } })()"
        ),
        "TypeError"
    );
    // Expandos are ordinary properties.
    assert!(eval_bool(
        r,
        "list.x = 5; Object.defineProperty(list, 'y', { value: 6, configurable: false }); \
         list.x === 5 && list.y === 6 && delete list.x && !('x' in list) && !(delete list.y)"
    ));
    assert!(eval_bool(
        r,
        "Object.getOwnPropertyDescriptor(list, 'y').configurable === false"
    ));
    // Symbols are ordinary too.
    assert!(eval_bool(
        r,
        "var s = Symbol('t'); list[s] = 1; list[s] === 1 && \
         Object.getOwnPropertySymbols(list)[0] === s"
    ));
}

#[test]
fn legacy_objects_cannot_be_made_non_extensible() {
    let mut realm = toy_realm();
    let r = realm.as_mut();
    eval(r, "var list = make('list', ['a']);");
    assert!(eval_bool(
        r,
        "!Reflect.preventExtensions(list) && Object.isExtensible(list)"
    ));
    for op in ["preventExtensions", "freeze", "seal"] {
        assert_eq!(
            eval_str(
                r,
                &format!("try {{ Object.{op}(list); 'no' }} catch (e) {{ e.name }}")
            ),
            "TypeError",
            "{op}"
        );
    }
    assert!(eval_bool(
        r,
        "!Object.isFrozen(list) && !Object.isSealed(list)"
    ));
}

#[test]
fn indexed_setter_runs_only_for_the_object_itself() {
    let mut realm = toy_realm();
    let r = realm.as_mut();
    eval(r, "var s = make('settable', ['a']);");
    assert_eq!(
        eval_str(r, "s[0] = 'x'; s[1] = 'y'; s[0] + s[1] + s.length"),
        "xy2"
    );
    assert!(eval_bool(
        r,
        "Object.getOwnPropertyDescriptor(s, 0).writable"
    ));
    assert!(eval_bool(
        r,
        "Reflect.defineProperty(s, '2', { value: 'z' }) && s[2] === 'z'"
    ));
    // Accessor descriptors are refused.
    assert!(eval_bool(
        r,
        "!Reflect.defineProperty(s, '0', { get() {} })"
    ));
    // Non-configurable definitions run the setter but report failure.
    assert!(eval_bool(
        r,
        "!Reflect.defineProperty(s, '0', { value: 'q', configurable: false }) && s[0] === 'q'"
    ));
    // Another receiver gets an ordinary property instead.
    assert!(eval_bool(
        r,
        "var o = {}; Reflect.set(s, '0', 'r', o) && o[0] === 'r' && s[0] === 'q'"
    ));
    assert!(eval_bool(
        r,
        "var d = Object.create(s); d[0] = 'w'; d.hasOwnProperty('0') && s[0] === 'q'"
    ));
}

#[test]
fn named_properties_hide_behind_the_prototype_chain() {
    let mut realm = toy_realm();
    let r = realm.as_mut();
    eval(
        r,
        "var c = make('collection', ['a', 'b'], \
         { first: 'F', length: 'L', item: 'I', toString: 'T', 0: 'zero', 7: 'seven' });",
    );
    assert_eq!(eval_str(r, "c.first"), "F");
    // Prototype members win: the named getter is not even asked.
    eval(r, "var before = namedGets(c);");
    assert_eq!(eval_num(r, "c.length"), 2.0);
    assert_eq!(eval_str(r, "typeof c.item"), "function");
    assert_eq!(eval_str(r, "typeof c.toString"), "function");
    assert_eq!(eval_num(r, "namedGets(c) - before"), 0.0);
    // Array indices are indices, never names, when indices are supported.
    assert_eq!(eval_str(r, "c[0]"), "a");
    assert!(eval_bool(r, "c[7] === undefined && !(7 in c)"));
    // [LegacyUnenumerableNamedProperties].
    assert_eq!(eval_str(r, "Object.keys(c).join()"), "0,1");
    assert_eq!(
        eval_str(r, "Object.getOwnPropertyNames(c).join()"),
        "0,1,first"
    );
    assert_eq!(
        eval_str(
            r,
            "JSON.stringify(Object.getOwnPropertyDescriptor(c, 'first'))"
        ),
        r#"{"value":"F","writable":false,"enumerable":false,"configurable":true}"#
    );
    assert!(eval_bool(r, "'first' in c && c.hasOwnProperty('first')"));
    // No named setter: assignment to a supported name fails, to another
    // name creates an expando, which then hides nothing it should not.
    assert_eq!(eval_str(r, "c.first = 'x'; c.first"), "F");
    assert!(eval_bool(
        r,
        "!Reflect.defineProperty(c, 'first', { value: 1 })"
    ));
    assert!(eval_bool(r, "c.other = 1; c.other === 1"));
    assert!(eval_bool(r, "!(delete c.first) && c.first === 'F'"));
    // A prototype property added later hides the name again.
    assert!(eval_bool(
        r,
        "ToyCollection.prototype.first = 'P'; c.first === 'P'"
    ));
    assert_eq!(
        eval_str(r, "Object.getOwnPropertyNames(c).join()"),
        "0,1,other"
    );
    // Exceptions from hooks propagate.
    assert_eq!(eval_err_message(r, "c.boom"), "TypeError: boom");
}

#[test]
fn override_builtins_named_setter_and_deleter() {
    let mut realm = toy_realm();
    let r = realm.as_mut();
    eval(
        r,
        "var m = make('map', [], { a: '1', toString: 'shadow' });",
    );
    // [LegacyOverrideBuiltIns]: names shadow the prototype chain.
    assert_eq!(eval_str(r, "m.toString"), "shadow");
    assert_eq!(eval_str(r, "Object.keys(m).join()"), "a,toString");
    assert_eq!(
        eval_str(r, "JSON.stringify(m)"),
        r#"{"a":"1","toString":"shadow"}"#
    );
    // Assignment runs the setter (with ToString), for any string key.
    assert_eq!(eval_str(r, "m.b = 2; m[0] = 3; m.b + m[0]"), "23");
    assert_eq!(eval_str(r, "Object.keys(m).join()"), "a,toString,b,0");
    assert!(eval_bool(
        r,
        "Object.getOwnPropertyDescriptor(m, 'a').writable"
    ));
    assert!(eval_bool(
        r,
        "Reflect.defineProperty(m, 'c', { value: 'v' }) && m.c === 'v'"
    ));
    assert!(eval_bool(
        r,
        "!Reflect.defineProperty(m, 'c', { get() {} })"
    ));
    // The deleter.
    assert!(eval_bool(
        r,
        "delete m.a && !('a' in m) && m.a === undefined"
    ));
    assert!(eval_bool(
        r,
        "m.fixed = 'f'; !(delete m.fixed) && m.fixed === 'f'"
    ));
    assert_eq!(
        eval_str(
            r,
            "(function () { 'use strict'; try { delete m.fixed; return 'no'; } \
             catch (e) { return e.name; } })()"
        ),
        "TypeError"
    );
    // Symbols are never names.
    assert!(eval_bool(
        r,
        "m[Symbol.iterator] = 1; m[Symbol.iterator] === 1 && \
         Object.getOwnPropertySymbols(m).length === 1"
    ));
    // Setters do not run for another receiver.
    assert!(eval_bool(
        r,
        "var d = Object.create(m); d.z = 'q'; d.hasOwnProperty('z') && !('z' in m)"
    ));
    // Removing a shadowing name uncovers the builtin.
    assert!(eval_bool(
        r,
        "delete m.toString; typeof m.toString === 'function'"
    ));
}

#[test]
fn named_only_without_setter() {
    let mut realm = toy_realm();
    let r = realm.as_mut();
    eval(
        r,
        "var n = make('named', [], { x: '1', 5: 'five', hasOwnProperty: 'h' });",
    );
    assert_eq!(eval_str(r, "n.x + n[5]"), "1five");
    // Without [LegacyOverrideBuiltIns], Object.prototype members win.
    assert_eq!(eval_str(r, "typeof n.hasOwnProperty"), "function");
    assert_eq!(eval_str(r, "Object.keys(n).join()"), "5,x");
    // Not creating, no setter: refused. Creating: an ordinary property.
    assert!(eval_bool(
        r,
        "!Reflect.defineProperty(n, 'x', { value: 2 }) && n.x === '1'"
    ));
    assert!(eval_bool(
        r,
        "Reflect.defineProperty(n, 'y', { value: 2 }) && n.y === 2"
    ));
    // An expando on a supported name is unreachable as such (no setter,
    // not creating), so the named property stays visible.
    assert_eq!(eval_str(r, "n.x = 'z'; n.x"), "1");
    assert!(eval_bool(r, "!(delete n.x)"));
}

#[test]
fn brand_checks_see_through_our_proxies_only() {
    let mut realm = toy_realm();
    let r = realm.as_mut();
    eval(r, "var list = make('list', ['a', 'b']);");
    let getter = "Object.getOwnPropertyDescriptor(ToyList.prototype, 'length').get";
    assert_eq!(eval_num(r, &format!("{getter}.call(list)")), 2.0);
    assert_eq!(
        eval_err_message(r, &format!("{getter}.call(new Proxy(list, {{}}))")),
        "TypeError: Illegal invocation"
    );
    assert_eq!(
        eval_err_message(r, "ToyList.prototype.item.call(Object.create(list), 0)"),
        "TypeError: Illegal invocation"
    );
    assert_eq!(
        eval_err_message(r, "ToyList.prototype.item.call({ length: 1, 0: 'a' }, 0)"),
        "TypeError: Illegal invocation"
    );
    // A page proxy around the list behaves like the list otherwise.
    assert_eq!(eval_str(r, "new Proxy(list, {})[1]"), "b");
    // Nothing about the implementation leaks.
    assert!(eval_bool(
        r,
        "Object.getOwnPropertySymbols(list).length === 0 && \
         Reflect.ownKeys(list).join() === '0,1'"
    ));
    let host = {
        let global = r.global();
        let list = r.get(&global, "list").unwrap();
        let Value::Object(list) = list else {
            panic!("list is an object")
        };
        r.host_data(&list)
    };
    assert!(host.is_some_and(|d| d.downcast_ref::<Toy>().is_some()));
    // Constructing is illegal, as for any interface without a constructor.
    assert_eq!(
        eval_str(r, "try { new ToyList(); 'no' } catch (e) { e.name }"),
        "TypeError"
    );
}

#[test]
fn named_properties_object_with_explicit_prototype() {
    let mut realm = toy_realm();
    let r = realm.as_mut();
    eval(
        r,
        "var props = make('properties', [], { thing: 'T', item: 'shadowed' }); \
         var g = Object.create(props);",
    );
    assert!(eval_bool(
        r,
        "Object.getPrototypeOf(props) === ToyList.prototype"
    ));
    assert_eq!(eval_str(r, "g.thing"), "T");
    assert!(eval_bool(r, "'thing' in g && !g.hasOwnProperty('thing')"));
    // ToyList.prototype.item is above it: visible first.
    assert_eq!(eval_str(r, "typeof g.item"), "function");
    assert_eq!(eval_str(r, "String(g.missing)"), "undefined");
    // An own property of the inheriting object shadows the name.
    assert!(eval_bool(
        r,
        "g.thing = 'own'; g.thing === 'own' && props.thing === 'T'"
    ));
}

#[test]
fn hostile_prototype_chains_end_in_an_error() {
    common::on_tab_thread(|| {
        let mut realm = toy_realm_with(realm_with_limits(Limits::default()));
        let r = realm.as_mut();
        eval(r, "var c = make('collection', ['a'], { n: 'v' });");
        // A prototype chain of ever-new proxies: the visibility algorithm
        // gives up instead of looping forever.
        let message = eval_err_message(
            r,
            "var h = { getPrototypeOf() { return new Proxy({}, h); } }; \
             Object.setPrototypeOf(c, new Proxy({}, h)); c.whatever",
        );
        assert!(!message.is_empty());
        // The realm still works afterwards.
        assert_eq!(eval_num(r, "1 + 1"), 2.0);
    });
}

#[test]
fn hooks_may_reenter_javascript() {
    let mut realm = toy_realm();
    let r = realm.as_mut();
    // The setter converts with ToString, which runs page code that reads
    // the same object.
    eval(r, "var m = make('map', [], { a: '1' });");
    assert_eq!(
        eval_str(r, "m.b = { toString() { return 'saw ' + m.a; } }; m.b"),
        "saw 1"
    );
    assert_eq!(
        eval_str(
            r,
            "var s = make('settable', []); s[0] = { toString() { return s.length + 'x'; } }; s[0]"
        ),
        "0x"
    );
}
