//! DOM §7.1 `DOMTokenList`: the token set of an element's attribute
//! (`classList`, `relList`, …), with `iterable<DOMString>` and a
//! `value` stringifier.
//!
//! The parsed token set is cached per [`Document::generation`]; changes go
//! through [`TokenList`], which writes the attribute with the journal, and
//! are followed by [`attribute_changed`] whenever the attribute
//! was set (DOM §7.1 "update steps").

use std::cell::RefCell;
use std::rc::Rc;

use ferrite_dom::tokens::TokenList;
use ferrite_dom::{Atom, Document, NodeId};
use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, HostData, InterfaceDef, LegacyHooks, MAX_STRING_LENGTH,
    MethodDef, Object, Realm, Throw, Value,
};

use crate::script::bindings::dom_exception::throw_dom_error;
use crate::script::bindings::webidl::{
    boolean, dom_string, require_args, string_too_long, this_data, unsigned_long,
};
use crate::script::bindings::{attribute_changed, with_doc};

/// The host data of a `DOMTokenList`.
pub(super) struct TokenListData {
    list: TokenList,
    /// The attribute's supported tokens, ASCII lowercase; `None` when it
    /// defines none.
    supported: Option<&'static [&'static str]>,
    /// The token set and the [`Document::generation`] it was parsed at.
    tokens: RefCell<Option<(u64, Rc<[String]>)>>,
}

impl TokenListData {
    /// The current token set (DOM §7.1 "token set").
    fn tokens(&self, doc: &Document) -> Rc<[String]> {
        let mut cache = self.tokens.borrow_mut();
        if let Some((generation, tokens)) = cache.as_ref()
            && *generation == doc.generation()
        {
            return Rc::clone(tokens);
        }
        let tokens: Rc<[String]> = self.list.tokens(doc).into();
        *cache = Some((doc.generation(), Rc::clone(&tokens)));
        tokens
    }
}

const DOM_TOKEN_LIST: InterfaceDef = InterfaceDef {
    name: "DOMTokenList",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "item",
            length: 1,
            f: item,
        },
        MethodDef {
            name: "contains",
            length: 1,
            f: contains,
        },
        MethodDef {
            name: "add",
            length: 0,
            f: add,
        },
        MethodDef {
            name: "remove",
            length: 0,
            f: remove,
        },
        MethodDef {
            name: "toggle",
            length: 1,
            f: toggle,
        },
        MethodDef {
            name: "replace",
            length: 2,
            f: replace,
        },
        MethodDef {
            name: "supports",
            length: 1,
            f: supports,
        },
        // `stringifier attribute value` (WebIDL §3.7.3.4).
        MethodDef {
            name: "toString",
            length: 0,
            f: get_value,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "length",
            get: length,
            set: None,
        },
        AttributeDef {
            name: "value",
            get: get_value,
            set: Some(set_value),
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

static HOOKS: LegacyHooks = LegacyHooks {
    index_count: Some(index_count),
    index_get: Some(index_get),
    index_set: None,
    names: None,
    named_get: None,
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: false,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&DOM_TOKEN_LIST)?;
    realm.define_indexed_iteration("DOMTokenList", true)
}

pub(super) fn new(
    realm: &mut dyn Realm,
    element: NodeId,
    attribute: &'static str,
    supported: Option<&'static [&'static str]>,
) -> Result<Object, Throw> {
    let data = Rc::new(TokenListData {
        list: TokenList::new(element, Atom::from(attribute)),
        supported,
        tokens: RefCell::new(None),
    });
    realm.new_legacy_platform_object("DOMTokenList", data, &HOOKS)
}

/// [`mutate`] for a change that adds `tokens` to the attribute: a RangeError
/// if it would be longer than a string can be (counted in bytes).
fn extend<R>(
    realm: &mut dyn Realm,
    data: &TokenListData,
    tokens: &[&str],
    f: impl FnOnce(&TokenList, &mut Document) -> Result<R, ferrite_dom::error::DomError>,
) -> Result<R, Throw> {
    let fits = with_doc(realm, |doc| {
        let old = data.list.attr(doc).map_or(0, str::len);
        let fits = |added: usize| old.saturating_add(added) <= MAX_STRING_LENGTH;
        // Tokens that the list has already are not added again.
        fits(tokens.iter().map(|token| token.len() + 1).sum())
            || fits(
                tokens
                    .iter()
                    .filter(|token| !data.list.contains(doc, token))
                    .map(|token| token.len() + 1)
                    .sum(),
            )
    })?;
    if !fits {
        return Err(string_too_long(realm));
    }
    mutate(realm, data, f)
}

/// Run a change on the token list; afterwards, if the attribute was set,
/// run the attribute change steps.
fn mutate<R>(
    realm: &mut dyn Realm,
    data: &TokenListData,
    f: impl FnOnce(&TokenList, &mut Document) -> Result<R, ferrite_dom::error::DomError>,
) -> Result<R, Throw> {
    let (result, changed) = with_doc(realm, |doc| {
        let before = doc.generation();
        let result = f(&data.list, doc);
        (result, doc.generation() != before)
    })?;
    let result = result.map_err(|e| throw_dom_error(realm, &e))?;
    if changed {
        attribute_changed(realm, data.list.element, &data.list.local)?;
    }
    Ok(result)
}

/// The arguments from `from` on, converted to `DOMString` (variadic
/// `DOMString... tokens`).
fn strings_from(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    from: usize,
) -> Result<Vec<String>, Throw> {
    let mut out = Vec::with_capacity(args.args.len().saturating_sub(from));
    for v in args.args.iter().skip(from) {
        out.push(dom_string(realm, v)?);
    }
    Ok(out)
}

fn length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<TokenListData>(realm, args)?;
    let n = with_doc(realm, |doc| data.tokens(doc).len())?;
    Ok(Value::from(u32::try_from(n).unwrap_or(u32::MAX)))
}

fn item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<TokenListData>(realm, args)?;
    require_args(realm, args, 1, "DOMTokenList.item")?;
    let index = unsigned_long(realm, args.arg(0))?;
    let token = with_doc(realm, |doc| token_at(&data, doc, index))?;
    Ok(token.map_or(Value::Null, Value::String))
}

fn token_at(data: &TokenListData, doc: &Document, index: u32) -> Option<String> {
    let index = usize::try_from(index).ok()?;
    data.tokens(doc).get(index).cloned()
}

fn contains(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<TokenListData>(realm, args)?;
    require_args(realm, args, 1, "DOMTokenList.contains")?;
    let token = dom_string(realm, args.arg(0))?;
    let found = with_doc(realm, |doc| data.tokens(doc).contains(&token))?;
    Ok(Value::Bool(found))
}

fn add(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<TokenListData>(realm, args)?;
    let tokens = strings_from(realm, args, 0)?;
    let refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    extend(realm, &data, &refs, |list, doc| list.add(doc, &refs))?;
    Ok(Value::Undefined)
}

fn remove(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<TokenListData>(realm, args)?;
    let tokens = strings_from(realm, args, 0)?;
    let refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    mutate(realm, &data, |list, doc| list.remove(doc, &refs))?;
    Ok(Value::Undefined)
}

/// `toggle(token, optional boolean force)`: an `undefined` force is
/// missing (WebIDL §3.7.6).
fn toggle(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<TokenListData>(realm, args)?;
    require_args(realm, args, 1, "DOMTokenList.toggle")?;
    let token = dom_string(realm, args.arg(0))?;
    let force = match args.arg(1) {
        Value::Undefined => None,
        v => Some(boolean(v)),
    };
    let present = extend(realm, &data, &[&token], |list, doc| {
        list.toggle(doc, &token, force)
    })?;
    Ok(Value::Bool(present))
}

fn replace(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<TokenListData>(realm, args)?;
    require_args(realm, args, 2, "DOMTokenList.replace")?;
    let token = dom_string(realm, args.arg(0))?;
    let new_token = dom_string(realm, args.arg(1))?;
    let replaced = extend(realm, &data, &[&new_token], |list, doc| {
        list.replace(doc, &token, &new_token)
    })?;
    Ok(Value::Bool(replaced))
}

/// DOM §7.1 "validation steps": TypeError when the attribute defines no
/// supported tokens; otherwise whether the ASCII-lowercased token is one.
fn supports(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<TokenListData>(realm, args)?;
    require_args(realm, args, 1, "DOMTokenList.supports")?;
    let token = dom_string(realm, args.arg(0))?;
    let Some(supported) = data.supported else {
        let message = format!(
            "Failed to execute 'supports' on 'DOMTokenList': The '{}' attribute has no supported tokens.",
            data.list.local
        );
        return Err(realm.new_error(ErrorKind::TypeError, &message));
    };
    let lower = token.to_ascii_lowercase();
    Ok(Value::Bool(supported.iter().any(|s| *s == lower)))
}

fn get_value(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<TokenListData>(realm, args)?;
    let value = with_doc(realm, |doc| data.list.value(doc))?;
    Ok(Value::String(value))
}

/// The `value` setter: "set an attribute value" (always a change).
fn set_value(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<TokenListData>(realm, args)?;
    require_args(realm, args, 1, "DOMTokenList.value")?;
    let value = dom_string(realm, args.arg(0))?;
    mutate(realm, &data, |list, doc| {
        list.set_value(doc, &value);
        Ok(())
    })?;
    Ok(Value::Undefined)
}

fn index_count(realm: &mut dyn Realm, data: &HostData) -> Result<u32, Throw> {
    match data.downcast_ref::<TokenListData>() {
        Some(data) => with_doc(realm, |doc| {
            u32::try_from(data.tokens(doc).len()).unwrap_or(u32::MAX)
        }),
        None => Ok(0),
    }
}

fn index_get(realm: &mut dyn Realm, data: &HostData, index: u32) -> Result<Option<Value>, Throw> {
    match data.downcast_ref::<TokenListData>() {
        Some(data) => Ok(with_doc(realm, |doc| token_at(data, doc, index))?.map(Value::String)),
        None => Ok(None),
    }
}
