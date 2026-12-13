//! Pair iterators: the members a WebIDL `iterable<K, V>` declaration adds
//! to an interface (WebIDL §3.7.10 "iterable declarations"), for
//! `URLSearchParams`, `Headers` and `FormData`.

use std::cell::Cell;
use std::rc::Rc;

use ferrite_script::{CallArgs, ErrorKind, HostData, Object, PropertyDef, Realm, Throw, Value};

use super::webidl::{callback_function, require_args, this_data};

/// An interface with a pair iterator.
#[derive(Debug)]
pub(crate) struct PairIterable {
    pub interface: &'static str,
    /// The `@@toStringTag` of its iterators: "<interface> Iterator".
    pub iterator_tag: &'static str,
    /// Whether host data is this interface's.
    pub implements: fn(&HostData) -> bool,
    /// The pair at `index` of the "value pairs to iterate over", or `None`
    /// past the end. Read again at every step, so changes made during an
    /// iteration show.
    pub pair: PairGetter,
}

/// See [`PairIterable::pair`].
pub(crate) type PairGetter =
    fn(&mut dyn Realm, &HostData, usize) -> Result<Option<(Value, Value)>, Throw>;

/// What each step of an iterator returns.
#[derive(Clone, Copy, Debug)]
enum Kind {
    Keys,
    Values,
    Entries,
}

/// The state shared by an interface's iteration methods: their data.
struct Method {
    iterable: &'static PairIterable,
    kind: Kind,
    /// The interface's iterator prototype object.
    prototype: Object,
}

/// An iterator (WebIDL §3.7.10.1 "default iterator objects"): its target,
/// kind and index.
struct Iterator {
    iterable: &'static PairIterable,
    kind: Kind,
    target: HostData,
    index: Cell<usize>,
    /// The "is finished" flag: once the end was reached, the iterator stays
    /// done even if pairs are added later.
    finished: Cell<bool>,
}

/// Define `entries`, `keys`, `values`, `forEach` and `@@iterator` (which is
/// `entries`) on `iterable`'s interface prototype object.
pub(crate) fn define_pair_iterable(
    realm: &mut dyn Realm,
    iterable: &'static PairIterable,
) -> Result<(), Throw> {
    let Some(interface) = realm.interface_prototype(iterable.interface) else {
        let message = format!("Unknown interface '{}'.", iterable.interface);
        return Err(realm.new_error(ErrorKind::TypeError, &message));
    };
    let prototype = realm.new_iterator_prototype(iterable.iterator_tag, next)?;
    for (name, kind) in [
        ("entries", Kind::Entries),
        ("keys", Kind::Keys),
        ("values", Kind::Values),
    ] {
        let method: HostData = Rc::new(Method {
            iterable,
            kind,
            prototype: prototype.clone(),
        });
        let f = realm.new_function(name, 0, iterate, Some(method));
        if matches!(kind, Kind::Entries) {
            realm.define_iterator_method(&interface, &f)?;
        }
        define_method(realm, &interface, name, f)?;
    }
    let method: HostData = Rc::new(Method {
        iterable,
        kind: Kind::Entries,
        prototype,
    });
    let f = realm.new_function("forEach", 1, for_each, Some(method));
    define_method(realm, &interface, "forEach", f)
}

/// An operation's property (WebIDL §3.7.6).
fn define_method(
    realm: &mut dyn Realm,
    target: &Object,
    name: &str,
    f: Object,
) -> Result<(), Throw> {
    realm.define_property(
        target,
        name,
        PropertyDef::Data {
            value: Value::Object(f),
            writable: true,
            enumerable: true,
            configurable: true,
        },
    )
}

/// The method's data and the host data of `this`, which must implement the
/// interface.
fn receiver(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<(Rc<Method>, HostData), Throw> {
    let method = args
        .data
        .and_then(|data| Rc::clone(data).downcast::<Method>().ok());
    if let (Some(method), Value::Object(this)) = (method, args.this)
        && let Some(target) = realm.host_data(this)
        && (method.iterable.implements)(&target)
    {
        return Ok((method, target));
    }
    Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
}

/// `entries()`, `keys()`, `values()` and `[@@iterator]()`.
fn iterate(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (method, target) = receiver(realm, args)?;
    let iterator = Rc::new(Iterator {
        iterable: method.iterable,
        kind: method.kind,
        target,
        index: Cell::new(0),
        finished: Cell::new(false),
    });
    Ok(realm
        .new_platform_object_with_proto(&method.prototype, iterator)
        .into())
}

/// `forEach(callback, thisArg)`: `callback(value, key, this)` for each pair.
fn for_each(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (method, target) = receiver(realm, args)?;
    require_args(realm, args, 1, "forEach")?;
    let callback = Value::Object(callback_function(realm, args.arg(0))?);
    let mut index = 0;
    while let Some((key, value)) = (method.iterable.pair)(realm, &target, index)? {
        realm.call(&callback, args.arg(1), &[value, key, args.this.clone()])?;
        index += 1;
    }
    Ok(Value::Undefined)
}

/// The iterator prototype object's `next` (WebIDL §3.7.10.2).
fn next(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let iterator = this_data::<Iterator>(realm, args)?;
    let index = iterator.index.get();
    let pair = if iterator.finished.get() {
        None
    } else {
        (iterator.iterable.pair)(realm, &iterator.target, index)?
    };
    let (value, done) = match pair {
        Some((key, value)) => {
            iterator.index.set(index + 1);
            let value = match iterator.kind {
                Kind::Keys => key,
                Kind::Values => value,
                Kind::Entries => realm.new_array(vec![key, value]).into(),
            };
            (value, false)
        }
        None => {
            iterator.finished.set(true);
            (Value::Undefined, true)
        }
    };
    let result = realm.new_object();
    realm.set(&result, "value", value)?;
    realm.set(&result, "done", done.into())?;
    Ok(result.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_script::{InterfaceDef, RealmOptions, ScriptEngine, ScriptOrigin};

    struct Pairs(std::cell::RefCell<Vec<(&'static str, &'static str)>>);

    static PAIRS: PairIterable = PairIterable {
        interface: "Pairs",
        iterator_tag: "Pairs Iterator",
        implements: |data| data.is::<Pairs>(),
        pair: |_, data, index| {
            let pairs = data.downcast_ref::<Pairs>();
            Ok(pairs
                .and_then(|p| p.0.borrow().get(index).copied())
                .map(|(k, v)| (k.into(), v.into())))
        },
    };

    #[test]
    fn pair_iterables_follow_webidl() {
        let mut realm = ferrite_script::BoaEngine.new_realm(&RealmOptions::default());
        let realm = &mut *realm;
        realm
            .define_interface(&InterfaceDef {
                name: "Pairs",
                parent: None,
                constructor: None,
                constructor_length: 0,
                methods: &[],
                attributes: &[],
                constants: &[],
                static_methods: &[],
                global: true,
            })
            .unwrap();
        define_pair_iterable(realm, &PAIRS).unwrap();
        let data = Rc::new(Pairs(vec![("a", "1"), ("b", "2")].into()));
        let object = realm.new_platform_object("Pairs", data.clone()).unwrap();
        let global = realm.global();
        realm.set(&global, "p", object.into()).unwrap();
        let source = "var it = p.entries(), P = Pairs.prototype, out = [];
            p.forEach(function (v, k, o) { out.push(k + v + (o === p) + this); }, 'T');
            [JSON.stringify([...p]), [...p.keys()], [...p.values()], out,
             P[Symbol.iterator] === P.entries, P.propertyIsEnumerable('keys'),
             P.propertyIsEnumerable(Symbol.iterator), String(it),
             it[Symbol.iterator]() === it,
             Object.getPrototypeOf(Object.getPrototypeOf(it)) ===
                 Object.getPrototypeOf(Object.getPrototypeOf([].values())), JSON.stringify(it.next()),
             Object.keys(Object.getPrototypeOf(it))].join('|')";
        let origin = ScriptOrigin::new("test");
        let value = realm.eval_script(source, &origin).unwrap();
        assert_eq!(
            value.as_str(),
            Some(
                "[[\"a\",\"1\"],[\"b\",\"2\"]]|a,b|1,2|a1trueT,b2trueT|true|true|false|\
                 [object Pairs Iterator]|true|true|{\"value\":[\"a\",\"1\"],\"done\":false}|next"
            )
        );
        // Pairs added during the iteration show.
        data.0.borrow_mut().push(("c", "3"));
        let rest = "[...it].join(';') + (function () {
            try { P.keys.call({}); } catch (e) { return e instanceof TypeError; } })()";
        let value = realm.eval_script(rest, &origin).unwrap();
        assert_eq!(value.as_str(), Some("b,2;c,3true"));
    }
}
