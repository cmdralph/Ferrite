//! WebIDL interfaces, platform objects, natives and re-entrancy on the Boa
//! backend.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use common::{eval, eval_bool, eval_err_message, eval_num, eval_str, realm};
use ferrite_script::{
    AttributeDef, CallArgs, ConstantDef, ErrorKind, HostData, InterfaceDef, MethodDef, Object,
    Realm, Throw, Value,
};

/// The host data of the toy DOM.
struct NodeData {
    id: u32,
    name: RefCell<String>,
}

fn node_data(data: &HostData) -> Option<&NodeData> {
    data.downcast_ref::<NodeData>()
}

/// Brand check (WebIDL §3.2 "implements"): `this` must be a platform
/// object carrying `NodeData`.
fn this_node(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<HostData, Throw> {
    let data = match args.this {
        Value::Object(o) => realm.host_data(o),
        _ => None,
    };
    match data {
        Some(data) if node_data(&data).is_some() => Ok(data),
        _ => Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation")),
    }
}

fn node_id(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_node(realm, args)?;
    Ok(Value::from(node_data(&data).map_or(0, |n| n.id)))
}

fn node_name_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_node(realm, args)?;
    Ok(Value::from(
        node_data(&data).map(|n| n.name.borrow().clone()),
    ))
}

fn node_name_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_node(realm, args)?;
    let name = realm.to_string(args.arg(0))?;
    if let Some(node) = node_data(&data) {
        *node.name.borrow_mut() = name;
    }
    Ok(Value::Undefined)
}

fn node_append(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_node(realm, args)?;
    Ok(args.arg(0).clone())
}

thread_local! {
    static NEXT_ID: Cell<u32> = const { Cell::new(100) };
}

fn next_id() -> u32 {
    NEXT_ID.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    })
}

fn node_create(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let name = realm.to_string(args.arg(0))?;
    let data: HostData = Rc::new(NodeData {
        id: next_id(),
        name: RefCell::new(name),
    });
    realm
        .new_platform_object("Element", data)
        .map(Value::Object)
}

/// `new Element(name)`, honouring NewTarget so subclasses work.
fn element_constructor(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let Some(new_target) = args.new_target else {
        return Err(realm.new_error(ErrorKind::TypeError, "constructor called without new"));
    };
    let proto = match realm.get(new_target, "prototype")? {
        Value::Object(proto) => proto,
        _ => realm
            .interface_prototype("Element")
            .ok_or_else(|| realm.new_error(ErrorKind::TypeError, "no Element"))?,
    };
    let name = realm.to_string(args.arg(0))?;
    let data: HostData = Rc::new(NodeData {
        id: next_id(),
        name: RefCell::new(name),
    });
    Ok(Value::Object(
        realm.new_platform_object_with_proto(&proto, data),
    ))
}

fn tag_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_node(realm, args)?;
    Ok(Value::from(
        node_data(&data).map(|n| n.name.borrow().to_uppercase()),
    ))
}

const NODE: InterfaceDef = InterfaceDef {
    name: "Node",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[MethodDef {
        name: "appendChild",
        length: 1,
        f: node_append,
    }],
    attributes: &[
        AttributeDef {
            name: "nodeId",
            get: node_id,
            set: None,
        },
        AttributeDef {
            name: "nodeName",
            get: node_name_get,
            set: Some(node_name_set),
        },
    ],
    constants: &[
        ConstantDef {
            name: "ELEMENT_NODE",
            value: 1.0,
        },
        ConstantDef {
            name: "TEXT_NODE",
            value: 3.0,
        },
    ],
    static_methods: &[MethodDef {
        name: "create",
        length: 1,
        f: node_create,
    }],
    global: true,
};

const ELEMENT: InterfaceDef = InterfaceDef {
    name: "Element",
    parent: Some("Node"),
    constructor: Some(element_constructor),
    constructor_length: 1,
    methods: &[],
    attributes: &[AttributeDef {
        name: "tagName",
        get: tag_name,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

fn dom_realm() -> Box<dyn Realm> {
    let mut realm = realm();
    realm.define_interface(&NODE).expect("define Node");
    realm.define_interface(&ELEMENT).expect("define Element");
    realm
}

#[test]
fn engine_is_named_and_shareable() {
    fn assert_send_sync<T: Send + Sync + Default>() {}
    assert_send_sync::<ferrite_script::BoaEngine>();
    use ferrite_script::ScriptEngine;
    assert_eq!(ferrite_script::BoaEngine.name(), "boa");
}

#[test]
fn interface_objects_and_prototype_chains() {
    let mut realm = dom_realm();
    let r = realm.as_mut();
    assert!(eval_bool(
        r,
        "typeof Node === 'function' && typeof Element === 'function'"
    ));
    assert!(eval_bool(
        r,
        "Object.getPrototypeOf(Node) === Function.prototype"
    ));
    assert!(eval_bool(r, "Object.getPrototypeOf(Element) === Node"));
    assert!(eval_bool(
        r,
        "Object.getPrototypeOf(Node.prototype) === Object.prototype"
    ));
    assert!(eval_bool(
        r,
        "Object.getPrototypeOf(Element.prototype) === Node.prototype"
    ));
    assert!(eval_bool(r, "Node.prototype.constructor === Node"));
    assert!(eval_bool(r, "Element.prototype.constructor === Element"));
    assert_eq!(eval_str(r, "Node.name"), "Node");
    assert_eq!(eval_num(r, "Node.length"), 0.0);
    assert_eq!(eval_num(r, "Element.length"), 1.0);
    assert_eq!(
        eval_str(r, "Object.prototype.toString.call(Element.prototype)"),
        "[object Element]"
    );

    let node = realm.interface_object("Node").expect("Node object");
    let global = realm.global();
    let global_node = realm.get(&global, "Node").expect("get Node");
    assert!(global_node.strict_equals(&Value::Object(node)));
    let proto = realm.interface_prototype("Element").expect("prototype");
    let from_js = eval(realm.as_mut(), "Element.prototype");
    assert!(from_js.strict_equals(&Value::Object(proto)));
}

#[test]
fn property_attributes_follow_webidl() {
    let mut realm = dom_realm();
    let r = realm.as_mut();
    let describe = |r: &mut dyn Realm, target: &str, key: &str| {
        eval_str(
            r,
            &format!(
                "(function() {{ var d = Object.getOwnPropertyDescriptor({target}, {key});
                   return [d.writable, d.enumerable, d.configurable].join(); }})()"
            ),
        )
    };
    // §3.7.1: `prototype` is fixed; §3.7.3: `constructor` is not enumerable.
    assert_eq!(describe(r, "Node", "'prototype'"), "false,false,false");
    assert_eq!(
        describe(r, "Node.prototype", "'constructor'"),
        "true,false,true"
    );
    // §3.7.4 constants, on both objects.
    assert_eq!(describe(r, "Node", "'ELEMENT_NODE'"), "false,true,false");
    assert_eq!(
        describe(r, "Node.prototype", "'TEXT_NODE'"),
        "false,true,false"
    );
    assert_eq!(
        eval_num(r, "Node.ELEMENT_NODE + Node.prototype.TEXT_NODE"),
        4.0
    );
    // §3.7.5 operations.
    assert_eq!(
        describe(r, "Node.prototype", "'appendChild'"),
        "true,true,true"
    );
    assert_eq!(
        eval_str(r, "Node.prototype.appendChild.name"),
        "appendChild"
    );
    assert_eq!(eval_num(r, "Node.prototype.appendChild.length"), 1.0);
    assert!(eval_bool(r, "!('prototype' in Node.prototype.appendChild)"));
    // Static operations live on the interface object.
    assert_eq!(describe(r, "Node", "'create'"), "true,true,true");
    assert!(eval_bool(r, "!('create' in Node.prototype)"));
    // §3.7.6 attributes: accessors with named getters and setters.
    assert!(eval_bool(
        r,
        "(function() { var d = Object.getOwnPropertyDescriptor(Node.prototype, 'nodeId');
           return d.enumerable && d.configurable && d.get.name === 'get nodeId'
             && d.set === undefined && d.get.length === 0; })()"
    ));
    assert!(eval_bool(
        r,
        "(function() { var d = Object.getOwnPropertyDescriptor(Node.prototype, 'nodeName');
           return d.set.name === 'set nodeName' && d.set.length === 1; })()"
    ));
    // @@toStringTag: configurable only.
    assert_eq!(
        describe(r, "Node.prototype", "Symbol.toStringTag"),
        "false,false,true"
    );
    // The global property: writable, configurable, not enumerable.
    assert_eq!(describe(r, "globalThis", "'Element'"), "true,false,true");
    assert!(eval_bool(r, "Object.keys(globalThis).indexOf('Node') < 0"));
}

#[test]
fn constructors_and_illegal_constructors() {
    let mut realm = dom_realm();
    let r = realm.as_mut();
    assert_eq!(
        eval_err_message(r, "new Node()"),
        "TypeError: Illegal constructor"
    );
    assert!(eval_err_message(r, "Node()").starts_with("TypeError"));
    assert!(eval_err_message(r, "Element('x')").starts_with("TypeError"));
    assert!(eval_bool(
        r,
        "var e = new Element('div'); e instanceof Element && e instanceof Node"
    ));
    assert_eq!(eval_str(r, "e.tagName"), "DIV");
    assert_eq!(eval_str(r, "e.nodeName"), "div");
    eval(r, "e.nodeName = 'span'");
    assert_eq!(eval_str(r, "e.tagName"), "SPAN");
    assert_eq!(
        eval_str(r, "Object.prototype.toString.call(e)"),
        "[object Element]"
    );
    // Readonly attribute: ignored in sloppy mode, TypeError in strict mode.
    eval(r, "e.nodeId = 5");
    assert!(eval_num(r, "e.nodeId") >= 100.0);
    assert!(eval_err_message(r, "'use strict'; e.nodeId = 5").starts_with("TypeError"));
    // Static method creating a platform object.
    assert!(eval_bool(
        r,
        "var c = Node.create('p'); c instanceof Element && c.tagName === 'P'"
    ));
}

#[test]
fn brand_checks_use_host_data() {
    let mut realm = dom_realm();
    let r = realm.as_mut();
    assert_eq!(
        eval_err_message(
            r,
            "Object.getOwnPropertyDescriptor(Node.prototype, 'nodeId').get.call({})"
        ),
        "TypeError: Illegal invocation"
    );
    assert_eq!(
        eval_err_message(
            r,
            "Node.prototype.appendChild.call(Object.create(Node.prototype), 1)"
        ),
        "TypeError: Illegal invocation"
    );
    // Host data from Rust.
    let e = match eval(r, "new Element('a')") {
        Value::Object(o) => o,
        other => panic!("not an object: {other:?}"),
    };
    let data = realm.host_data(&e).expect("platform object data");
    let node = data.downcast_ref::<NodeData>().expect("NodeData");
    assert_eq!(*node.name.borrow(), "a");
    let plain = realm.new_object();
    assert!(realm.host_data(&plain).is_none());
}

#[test]
fn javascript_subclasses_honour_new_target() {
    let mut realm = dom_realm();
    let r = realm.as_mut();
    eval(
        r,
        "class Fancy extends Element {
           constructor() { super('fancy'); this.extra = 7; }
           shout() { return this.tagName + '!'; }
         }
         var f = new Fancy();",
    );
    assert!(eval_bool(
        r,
        "f instanceof Fancy && f instanceof Element && f instanceof Node"
    ));
    assert_eq!(eval_str(r, "f.shout()"), "FANCY!");
    assert_eq!(eval_num(r, "f.extra"), 7.0);
    assert!(eval_bool(r, "Object.getPrototypeOf(f) === Fancy.prototype"));
    // A subclass of an interface without a constructor still cannot be
    // constructed.
    assert_eq!(
        eval_err_message(r, "class N extends Node {}; new N()"),
        "TypeError: Illegal constructor"
    );
}

#[test]
fn interface_definition_errors() {
    let mut realm = dom_realm();
    let duplicate = realm.define_interface(&NODE);
    assert!(duplicate.is_err());
    const ORPHAN: InterfaceDef = InterfaceDef {
        name: "Orphan",
        parent: Some("Missing"),
        constructor: None,
        constructor_length: 0,
        methods: &[],
        attributes: &[],
        constants: &[],
        static_methods: &[],
        global: true,
    };
    let thrown = realm.define_interface(&ORPHAN).expect_err("unknown parent");
    assert!(realm.error_report(&thrown).message.starts_with("TypeError"));
    assert!(realm.interface_object("Orphan").is_none());
    let unknown = realm.new_platform_object("Missing", Rc::new(()));
    assert!(unknown.is_err());
}

#[test]
fn hidden_interfaces_are_not_globals() {
    const HIDDEN: InterfaceDef = InterfaceDef {
        name: "Hidden",
        parent: None,
        constructor: None,
        constructor_length: 0,
        methods: &[],
        attributes: &[],
        constants: &[],
        static_methods: &[],
        global: false,
    };
    let mut realm = realm();
    realm.define_interface(&HIDDEN).expect("define");
    assert!(eval_bool(realm.as_mut(), "typeof Hidden === 'undefined'"));
    let object = realm
        .new_platform_object("Hidden", Rc::new(1u8))
        .expect("platform object");
    let proto = realm.get_prototype(&object).expect("proto").expect("some");
    assert_eq!(Some(proto), realm.interface_prototype("Hidden"));
    let hidden = realm.interface_object("Hidden").expect("interface object");
    let global = realm.global();
    realm
        .set(&global, "H", Value::Object(hidden))
        .expect("set global");
    assert_eq!(eval_str(realm.as_mut(), "H.name"), "Hidden");
}

// ----- natives and re-entrancy -----

/// `callBack(f, x)`: calls `f(x)` and returns its result plus one.
fn call_back(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let result = realm.call(args.arg(0), &Value::Undefined, &[args.arg(1).clone()])?;
    let n = realm.to_number(&result)?;
    Ok(Value::from(n + 1.0))
}

/// `bump()`: increments the counter in the realm's embedder data.
fn bump(realm: &mut dyn Realm, _args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = realm.embedder_data().expect("embedder data");
    let counter = data.downcast_ref::<Cell<u32>>().expect("counter");
    counter.set(counter.get() + 1);
    Ok(Value::from(counter.get()))
}

/// `tagged()`: returns the function's own host data.
fn tagged(_realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = args.data.and_then(|d| d.downcast_ref::<String>().cloned());
    Ok(Value::from(data))
}

/// `thisAndArgs(...)`: reports `this` and the argument count.
fn this_and_args(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    assert!(args.new_target.is_none());
    let this = realm.to_string(args.this)?;
    Ok(Value::from(format!("{this}:{}", args.args.len())))
}

fn install(realm: &mut dyn Realm, name: &str, length: u32, f: ferrite_script::NativeFn) {
    let function = realm.new_function(name, length, f, None);
    let global = realm.global();
    realm
        .set(&global, name, Value::Object(function))
        .expect("install native");
}

#[test]
fn natives_reenter_the_same_realm() {
    let mut realm = realm();
    realm.set_embedder_data(Rc::new(Cell::new(0u32)));
    install(realm.as_mut(), "callBack", 2, call_back);
    install(realm.as_mut(), "bump", 0, bump);
    // native → JavaScript → native → JavaScript → native.
    let n = eval_num(
        realm.as_mut(),
        "callBack(function (x) { bump(); return callBack(function (y) { bump(); return y * 2; }, x); }, 20)",
    );
    assert_eq!(n, 42.0);
    let data = realm.embedder_data().expect("embedder data");
    assert_eq!(data.downcast_ref::<Cell<u32>>().map(Cell::get), Some(2));
    // Exceptions thrown by JavaScript propagate through natives.
    assert_eq!(
        eval_err_message(
            realm.as_mut(),
            "callBack(function () { throw new RangeError('deep'); }, 0)"
        ),
        "RangeError: deep"
    );
    assert!(eval_bool(
        realm.as_mut(),
        "try { callBack(function () { throw 'x'; }, 0); false } catch (e) { e === 'x' }"
    ));
}

#[test]
fn native_functions_carry_data_name_and_length() {
    let mut realm = realm();
    let function = realm.new_function("tagged", 3, tagged, Some(Rc::new("hello".to_string())));
    let global = realm.global();
    realm
        .set(&global, "tagged", Value::Object(function.clone()))
        .expect("set");
    let r = realm.as_mut();
    assert_eq!(eval_str(r, "tagged()"), "hello");
    assert_eq!(eval_str(r, "tagged.name"), "tagged");
    assert_eq!(eval_num(r, "tagged.length"), 3.0);
    assert!(eval_err_message(r, "new tagged()").starts_with("TypeError"));
    assert!(realm.is_callable(&Value::Object(function)));
    assert!(!realm.is_callable(&Value::Number(1.0)));
    install(realm.as_mut(), "thisAndArgs", 0, this_and_args);
    assert_eq!(
        eval_str(realm.as_mut(), "thisAndArgs.call('me', 1, 2, 3)"),
        "me:3"
    );
}

#[test]
fn embedder_data_round_trips() {
    let mut realm = realm();
    assert!(realm.embedder_data().is_none());
    let data: HostData = Rc::new(RefCell::new(vec![1, 2, 3]));
    realm.set_embedder_data(data.clone());
    let back = realm.embedder_data().expect("set");
    assert!(Rc::ptr_eq(&back, &data));
    back.downcast_ref::<RefCell<Vec<i32>>>()
        .expect("type")
        .borrow_mut()
        .push(4);
    assert_eq!(
        data.downcast_ref::<RefCell<Vec<i32>>>()
            .map(|v| v.borrow().len()),
        Some(4)
    );
}

#[test]
fn host_data_is_released_with_the_realm() {
    let data: HostData = Rc::new(5u32);
    let weak = Rc::downgrade(&data);
    {
        let mut realm = realm();
        let proto = realm.new_object();
        let object = realm.new_platform_object_with_proto(&proto, data);
        // A cycle through host data: the data holds the object's handle.
        let cyclic: HostData = Rc::new(RefCell::new(Some(object.clone())));
        let wrapper = realm.new_platform_object_with_proto(&object, cyclic);
        let _keep: Object = wrapper;
        assert!(weak.upgrade().is_some());
    }
    assert!(weak.upgrade().is_none(), "host data outlived its realm");
}
