//! DOM §2.9 event dispatch over a real [`Document`], driven by a fake host
//! whose "callbacks" are ids mapped to Rust closures that may mutate the
//! registry and the tree mid-dispatch.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ferrite_dom::events::{
    CallOutcome, DispatchError, DispatchHost, DispatchOptions, Event, EventInit, EventTarget,
    Listener, ListenerOptions, ListenerRegistry, dispatch, dispatch_event, dispatch_with_options,
    node_get_the_parent,
};
use ferrite_dom::{Document, NodeId};

type Action = Rc<dyn Fn(&mut Host, &mut Event)>;

struct Host {
    doc: Document,
    reg: ListenerRegistry<u32>,
    actions: HashMap<u32, Action>,
    names: HashMap<EventTarget, String>,
    has_browsing_context: bool,
    object_parents: HashMap<u64, EventTarget>,
    activatable: HashSet<EventTarget>,
    throwing: HashSet<u32>,
    log: Vec<String>,
}

struct Tree {
    html: NodeId,
    body: NodeId,
    div: NodeId,
    span: NodeId,
}

const BUBBLES: EventInit = EventInit {
    bubbles: true,
    cancelable: true,
    composed: false,
};

fn phase_name(phase: u16) -> &'static str {
    match phase {
        Event::CAPTURING_PHASE => "capture",
        Event::AT_TARGET => "target",
        Event::BUBBLING_PHASE => "bubble",
        _ => "none",
    }
}

impl Host {
    /// document > html > body > div > span
    fn new() -> (Self, Tree) {
        let mut doc = Document::new();
        let html = doc.create_html_element("html", &[]);
        let body = doc.create_html_element("body", &[]);
        let div = doc.create_html_element("div", &[]);
        let span = doc.create_html_element("span", &[]);
        let root = doc.root();
        doc.append_child(root, html).unwrap();
        doc.append_child(html, body).unwrap();
        doc.append_child(body, div).unwrap();
        doc.append_child(div, span).unwrap();
        let mut names = HashMap::new();
        names.insert(EventTarget::Window, "window".to_owned());
        for (id, n) in [
            (root, "document"),
            (html, "html"),
            (body, "body"),
            (div, "div"),
            (span, "span"),
        ] {
            names.insert(EventTarget::Node(id), n.to_owned());
        }
        let host = Self {
            doc,
            reg: ListenerRegistry::new(),
            actions: HashMap::new(),
            names,
            has_browsing_context: true,
            object_parents: HashMap::new(),
            activatable: HashSet::new(),
            throwing: HashSet::new(),
            log: Vec::new(),
        };
        (
            host,
            Tree {
                html,
                body,
                div,
                span,
            },
        )
    }

    fn name(&self, t: Option<EventTarget>) -> String {
        t.and_then(|t| self.names.get(&t).cloned())
            .unwrap_or_else(|| format!("{t:?}"))
    }

    /// Register callback `id` (logging only) as a listener; false if it
    /// was a duplicate.
    fn listen(
        &mut self,
        target: EventTarget,
        type_: &str,
        id: u32,
        options: ListenerOptions,
    ) -> bool {
        let doc = self.doc.clone();
        self.reg
            .add_event_listener(Some(&doc), target, type_, id, options)
            .is_some()
    }

    /// Register callback `id` that runs `action` after logging.
    fn listen_with(
        &mut self,
        target: EventTarget,
        type_: &str,
        id: u32,
        options: ListenerOptions,
        action: impl Fn(&mut Host, &mut Event) + 'static,
    ) {
        self.actions.insert(id, Rc::new(action));
        assert!(self.listen(target, type_, id, options));
    }

    fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }
}

impl DispatchHost<u32> for Host {
    fn get_the_parent(&mut self, target: EventTarget, event: &Event) -> Option<EventTarget> {
        match target {
            EventTarget::Node(id) => {
                node_get_the_parent(&self.doc, id, event, self.has_browsing_context)
            }
            EventTarget::Window => None,
            EventTarget::Object(n) => self.object_parents.get(&n).copied(),
        }
    }

    fn listeners(&mut self, target: EventTarget) -> Vec<Rc<Listener<u32>>> {
        self.reg.listeners(target)
    }

    fn remove_listener(&mut self, target: EventTarget, listener: &Rc<Listener<u32>>) {
        self.reg.remove_listener(target, listener);
    }

    fn call(&mut self, listener: &Listener<u32>, event: &mut Event) -> CallOutcome {
        let id = listener.callback();
        let entry = format!(
            "{}:{}:{}",
            self.name(event.current_target()),
            phase_name(event.event_phase()),
            id
        );
        self.log.push(entry);
        if let Some(action) = self.actions.get(&id).cloned() {
            action(self, event);
        }
        if self.throwing.contains(&id) {
            CallOutcome::Threw
        } else {
            CallOutcome::Completed
        }
    }

    fn has_activation_behavior(&mut self, target: EventTarget) -> bool {
        self.activatable.contains(&target)
    }

    fn legacy_pre_activation_behavior(&mut self, target: EventTarget, _event: &mut Event) {
        let entry = format!("pre-activation:{}", self.name(Some(target)));
        self.log.push(entry);
    }

    fn legacy_canceled_activation_behavior(&mut self, target: EventTarget, _event: &mut Event) {
        let entry = format!("canceled-activation:{}", self.name(Some(target)));
        self.log.push(entry);
    }

    fn activation_behavior(&mut self, target: EventTarget, event: &mut Event) {
        let entry = format!(
            "activation:{}:phase={}",
            self.name(Some(target)),
            event.event_phase()
        );
        self.log.push(entry);
    }
}

fn node(id: NodeId) -> EventTarget {
    EventTarget::Node(id)
}

const BUBBLE: ListenerOptions = ListenerOptions {
    capture: false,
    passive: None,
    once: false,
};
const CAPTURE: ListenerOptions = ListenerOptions {
    capture: true,
    passive: None,
    once: false,
};

#[test]
fn capture_target_bubble_order() {
    let (mut h, t) = Host::new();
    let doc = node(h.doc.root());
    for (i, target) in [
        EventTarget::Window,
        doc,
        node(t.html),
        node(t.body),
        node(t.div),
    ]
    .into_iter()
    .enumerate()
    {
        let i = u32::try_from(i).unwrap();
        h.listen(target, "click", 10 + i, BUBBLE);
        h.listen(target, "click", 20 + i, CAPTURE);
    }
    // At the target, capture listeners run before non-capture ones even
    // when registered later (DOM 2021 change).
    h.listen(node(t.span), "click", 1, BUBBLE);
    h.listen(node(t.span), "click", 2, CAPTURE);
    h.listen(node(t.span), "click", 3, BUBBLE);

    let mut e = Event::new("click", BUBBLES, 0.0);
    assert!(dispatch(&mut h, node(t.span), &mut e));
    assert_eq!(
        h.take_log(),
        [
            "window:capture:20",
            "document:capture:21",
            "html:capture:22",
            "body:capture:23",
            "div:capture:24",
            "span:target:2",
            "span:target:1",
            "span:target:3",
            "div:bubble:14",
            "body:bubble:13",
            "html:bubble:12",
            "document:bubble:11",
            "window:bubble:10",
        ]
    );
    // After dispatch: phase and currentTarget reset, path cleared, target kept
    // (clearTargets is false without shadow trees).
    assert_eq!(e.event_phase(), Event::NONE);
    assert_eq!(e.current_target(), None);
    assert_eq!(e.target(), Some(node(t.span)));
    assert!(e.composed_path().is_empty());
    assert!(!e.is_dispatching());
}

#[test]
fn composed_path_and_target_during_dispatch() {
    let (mut h, t) = Host::new();
    let span = node(t.span);
    let expected = vec![
        span,
        node(t.div),
        node(t.body),
        node(t.html),
        node(h.doc.root()),
        EventTarget::Window,
    ];
    let check = move |_: &mut Host, e: &mut Event| {
        assert_eq!(e.composed_path(), expected);
        assert_eq!(e.target(), Some(span));
        assert!(e.is_dispatching());
    };
    h.listen_with(EventTarget::Window, "x", 1, BUBBLE, check.clone());
    h.listen_with(node(t.body), "x", 2, CAPTURE, check);
    let mut e = Event::new("x", BUBBLES, 0.0);
    dispatch(&mut h, span, &mut e);
    assert_eq!(h.take_log().len(), 2);
}

#[test]
fn stop_propagation_finishes_current_target() {
    let (mut h, t) = Host::new();
    h.listen_with(node(t.body), "click", 1, CAPTURE, |_, e| {
        e.stop_propagation()
    });
    h.listen(node(t.body), "click", 2, CAPTURE);
    h.listen(node(t.div), "click", 3, CAPTURE);
    h.listen(node(t.span), "click", 4, BUBBLE);
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert_eq!(h.take_log(), ["body:capture:1", "body:capture:2"]);
    // Flags are cleared after dispatch.
    assert!(!e.propagation_stopped());
}

#[test]
fn stop_immediate_propagation_skips_remaining_listeners() {
    let (mut h, t) = Host::new();
    h.listen_with(node(t.span), "click", 1, BUBBLE, |_, e| {
        e.stop_immediate_propagation();
    });
    h.listen(node(t.span), "click", 2, BUBBLE);
    h.listen(node(t.div), "click", 3, BUBBLE);
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert_eq!(h.take_log(), ["span:target:1"]);
    assert!(!e.immediate_propagation_stopped());
}

#[test]
fn cancel_bubble_stops_propagation() {
    let (mut h, t) = Host::new();
    h.listen_with(node(t.span), "click", 1, BUBBLE, |_, e| {
        e.set_cancel_bubble(true);
    });
    h.listen(node(t.span), "click", 2, BUBBLE);
    h.listen(node(t.div), "click", 3, BUBBLE);
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert_eq!(h.take_log(), ["span:target:1", "span:target:2"]);
}

#[test]
fn once_listener_runs_once() {
    let (mut h, t) = Host::new();
    let once = ListenerOptions {
        once: true,
        ..BUBBLE
    };
    h.listen(node(t.div), "click", 1, once);
    h.listen(node(t.div), "click", 2, BUBBLE);
    for _ in 0..2 {
        let mut e = Event::new("click", BUBBLES, 0.0);
        dispatch(&mut h, node(t.span), &mut e);
    }
    assert_eq!(
        h.take_log(),
        ["div:bubble:1", "div:bubble:2", "div:bubble:2"]
    );
    assert_eq!(h.reg.listeners(node(t.div)).len(), 1);
}

#[test]
fn once_listener_reentrant_dispatch_runs_once() {
    let (mut h, t) = Host::new();
    let span = node(t.span);
    let once = ListenerOptions {
        once: true,
        ..BUBBLE
    };
    // A once listener that re-dispatches a fresh event to its own target is
    // already removed, so it is not re-entered.
    h.listen_with(span, "x", 1, once, move |h, _| {
        let mut inner = Event::new("x", BUBBLES, 0.0);
        dispatch(h, span, &mut inner);
    });
    let mut e = Event::new("x", BUBBLES, 0.0);
    dispatch(&mut h, span, &mut e);
    assert_eq!(h.take_log(), ["span:target:1"]);
}

#[test]
fn passive_listener_cannot_cancel() {
    let (mut h, t) = Host::new();
    let passive = ListenerOptions {
        passive: Some(true),
        ..BUBBLE
    };
    h.listen_with(node(t.div), "click", 1, passive, |_, e| {
        assert!(e.in_passive_listener());
        e.prevent_default();
        assert!(!e.default_prevented());
    });
    let mut e = Event::new("click", BUBBLES, 0.0);
    assert!(dispatch(&mut h, node(t.span), &mut e));
    assert!(!e.in_passive_listener());

    // A later non-passive listener can.
    h.listen_with(node(t.body), "click", 2, BUBBLE, |_, e| e.prevent_default());
    let mut e = Event::new("click", BUBBLES, 0.0);
    assert!(!dispatch(&mut h, node(t.span), &mut e));
    assert!(e.default_prevented());
}

#[test]
fn wheel_on_body_is_passive_by_default() {
    let (mut h, t) = Host::new();
    h.listen_with(node(t.body), "wheel", 1, BUBBLE, |_, e| e.prevent_default());
    let mut e = Event::new("wheel", BUBBLES, 0.0);
    assert!(dispatch(&mut h, node(t.span), &mut e));
    h.listen_with(node(t.div), "wheel", 2, BUBBLE, |_, e| e.prevent_default());
    let mut e = Event::new("wheel", BUBBLES, 0.0);
    assert!(!dispatch(&mut h, node(t.span), &mut e));
}

#[test]
fn non_cancelable_event_cannot_be_canceled() {
    let (mut h, t) = Host::new();
    h.listen_with(node(t.span), "x", 1, BUBBLE, |_, e| e.prevent_default());
    let mut e = Event::new(
        "x",
        EventInit {
            bubbles: true,
            ..EventInit::default()
        },
        0.0,
    );
    assert!(dispatch(&mut h, node(t.span), &mut e));
}

#[test]
fn listener_added_during_dispatch_waits_for_next_target() {
    let (mut h, t) = Host::new();
    let span = node(t.span);
    let div = node(t.div);
    h.listen_with(span, "click", 1, BUBBLE, move |h, _| {
        // Same target: the list was cloned before invocation, not called.
        h.listen(span, "click", 2, BUBBLE);
        // An ancestor not yet reached in the bubble phase: called.
        h.listen(div, "click", 3, BUBBLE);
        // An ancestor whose capture phase is over: not called.
        h.listen(div, "click", 4, CAPTURE);
    });
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, span, &mut e);
    assert_eq!(h.take_log(), ["span:target:1", "div:bubble:3"]);
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, span, &mut e);
    assert_eq!(
        h.take_log(),
        [
            "div:capture:4",
            "span:target:1",
            "span:target:2",
            "div:bubble:3"
        ]
    );
}

#[test]
fn listener_removed_during_dispatch_is_not_called() {
    let (mut h, t) = Host::new();
    let span = node(t.span);
    let div = node(t.div);
    h.listen_with(span, "click", 1, BUBBLE, move |h, _| {
        assert!(h.reg.remove_event_listener(span, "click", &2, false));
        assert!(h.reg.remove_event_listener(div, "click", &3, false));
    });
    h.listen(span, "click", 2, BUBBLE);
    h.listen(div, "click", 3, BUBBLE);
    h.listen(div, "click", 4, BUBBLE);
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, span, &mut e);
    assert_eq!(h.take_log(), ["span:target:1", "div:bubble:4"]);
}

#[test]
fn remove_all_during_dispatch() {
    let (mut h, t) = Host::new();
    let span = node(t.span);
    h.listen_with(span, "click", 1, BUBBLE, move |h, _| h.reg.remove_all(span));
    h.listen(span, "click", 2, BUBBLE);
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, span, &mut e);
    assert_eq!(h.take_log(), ["span:target:1"]);
    assert!(h.reg.listeners(span).is_empty());
}

#[test]
fn event_handler_slot_ordering() {
    let (mut h, t) = Host::new();
    let div = node(t.div);
    let doc = h.doc.clone();
    h.listen(div, "click", 1, BUBBLE);
    h.reg.set_event_handler(Some(&doc), div, "click", Some(100));
    h.listen(div, "click", 2, BUBBLE);
    assert_eq!(h.reg.event_handler(div, "click"), Some(100));
    assert_eq!(h.reg.event_handler(div, "input"), None);

    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, div, &mut e);
    assert_eq!(
        h.take_log(),
        ["div:target:1", "div:target:100", "div:target:2"]
    );

    // Replacing a non-null value keeps the handler's position.
    h.reg.set_event_handler(Some(&doc), div, "click", Some(101));
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, div, &mut e);
    assert_eq!(
        h.take_log(),
        ["div:target:1", "div:target:101", "div:target:2"]
    );
    assert!(h.reg.listeners(div).iter().any(|l| l.is_event_handler()));

    // Null removes it; a new value is appended at the end.
    h.reg.set_event_handler(Some(&doc), div, "click", None);
    assert_eq!(h.reg.event_handler(div, "click"), None);
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, div, &mut e);
    assert_eq!(h.take_log(), ["div:target:1", "div:target:2"]);
    h.reg.set_event_handler(Some(&doc), div, "click", Some(102));
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, div, &mut e);
    assert_eq!(
        h.take_log(),
        ["div:target:1", "div:target:2", "div:target:102"]
    );

    // removeEventListener never removes a handler's listener, even with an
    // equal callback.
    assert!(!h.reg.remove_event_listener(div, "click", &102, false));
    // A plain listener with the handler's callback value is not a duplicate.
    assert!(h.listen(div, "click", 102, BUBBLE));
    assert_eq!(h.reg.listeners(div).len(), 4);
}

#[test]
fn event_handler_changed_during_dispatch_uses_new_value() {
    let (mut h, t) = Host::new();
    let div = node(t.div);
    let doc = h.doc.clone();
    h.listen_with(div, "click", 1, BUBBLE, move |h, _| {
        h.reg.set_event_handler(None, div, "click", Some(200));
    });
    h.reg.set_event_handler(Some(&doc), div, "click", Some(100));
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, div, &mut e);
    assert_eq!(h.take_log(), ["div:target:1", "div:target:200"]);
}

#[test]
fn document_parent_is_window_except_for_load() {
    let (mut h, t) = Host::new();
    h.listen(EventTarget::Window, "load", 1, BUBBLE);
    h.listen(EventTarget::Window, "load", 2, CAPTURE);
    h.listen(node(h.doc.root()), "load", 3, BUBBLE);
    h.listen(EventTarget::Window, "click", 4, BUBBLE);
    let mut e = Event::new("load", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert_eq!(h.take_log(), ["document:bubble:3"]);

    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert_eq!(h.take_log(), ["window:bubble:4"]);

    // Without a browsing context the Document has no parent.
    h.has_browsing_context = false;
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert!(h.take_log().is_empty());
}

#[test]
fn legacy_target_override_for_window_events() {
    let (mut h, _t) = Host::new();
    let doc = node(h.doc.root());
    h.listen_with(EventTarget::Window, "load", 1, BUBBLE, move |_, e| {
        assert_eq!(e.target(), Some(doc));
        assert_eq!(e.current_target(), Some(EventTarget::Window));
        assert_eq!(e.event_phase(), Event::AT_TARGET);
    });
    let mut e = Event::new_trusted("load", EventInit::default(), 0.0);
    let outcome = dispatch_with_options(
        &mut h,
        EventTarget::Window,
        &mut e,
        DispatchOptions {
            legacy_target_override: Some(doc),
        },
    );
    assert!(outcome.not_canceled);
    assert!(!outcome.listeners_threw);
    assert_eq!(h.take_log(), ["window:target:1"]);
}

#[test]
fn non_bubbling_event_skips_bubble_phase() {
    let (mut h, t) = Host::new();
    h.listen(node(t.body), "focus", 1, BUBBLE);
    h.listen(node(t.body), "focus", 2, CAPTURE);
    h.listen(node(t.span), "focus", 3, BUBBLE);
    h.listen(node(t.span), "focus", 4, CAPTURE);
    let mut e = Event::new("focus", EventInit::default(), 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert_eq!(
        h.take_log(),
        ["body:capture:2", "span:target:4", "span:target:3"]
    );
}

#[test]
fn activation_behavior_runs_after_dispatch() {
    let (mut h, t) = Host::new();
    h.activatable.insert(node(t.div));
    h.listen(node(t.body), "click", 1, BUBBLE);
    let mut e = Event::new("click", BUBBLES, 0.0);
    e.is_mouse_event = true;
    assert!(dispatch(&mut h, node(t.span), &mut e));
    // The span has no activation behaviour; the bubbling click activates the
    // nearest activatable ancestor, after dispatch (phase NONE).
    assert_eq!(
        h.take_log(),
        [
            "pre-activation:div",
            "body:bubble:1",
            "activation:div:phase=0"
        ]
    );
}

#[test]
fn canceled_activation() {
    let (mut h, t) = Host::new();
    h.activatable.insert(node(t.span));
    h.activatable.insert(node(t.div));
    h.listen_with(node(t.body), "click", 1, BUBBLE, |_, e| e.prevent_default());
    let mut e = Event::new("click", BUBBLES, 0.0);
    e.is_mouse_event = true;
    assert!(!dispatch(&mut h, node(t.span), &mut e));
    assert_eq!(
        h.take_log(),
        [
            "pre-activation:span",
            "body:bubble:1",
            "canceled-activation:span"
        ]
    );
}

#[test]
fn activation_requires_mouse_click() {
    let (mut h, t) = Host::new();
    h.activatable.insert(node(t.span));
    // Not a MouseEvent.
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    // A MouseEvent of another type.
    let mut e = Event::new("mousedown", BUBBLES, 0.0);
    e.is_mouse_event = true;
    dispatch(&mut h, node(t.span), &mut e);
    assert!(h.take_log().is_empty());

    // A non-bubbling click only activates the target itself.
    h.activatable.clear();
    h.activatable.insert(node(t.div));
    let mut e = Event::new("click", EventInit::default(), 0.0);
    e.is_mouse_event = true;
    dispatch(&mut h, node(t.span), &mut e);
    assert!(h.take_log().is_empty());
}

#[test]
fn detached_subtree_path_stops_at_its_root() {
    let (mut h, t) = Host::new();
    h.doc.detach(t.div);
    h.listen(EventTarget::Window, "click", 1, BUBBLE);
    h.listen(node(t.body), "click", 2, BUBBLE);
    h.listen(node(t.div), "click", 3, BUBBLE);
    h.listen(node(t.span), "click", 4, BUBBLE);
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert_eq!(h.take_log(), ["span:target:4", "div:bubble:3"]);

    // A lone detached node.
    let lone = h.doc.create_html_element("p", &[]);
    h.names.insert(node(lone), "p".to_owned());
    h.listen(node(lone), "click", 5, CAPTURE);
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, node(lone), &mut e);
    assert_eq!(h.take_log(), ["p:target:5"]);
}

#[test]
fn template_contents_do_not_reach_the_template() {
    let (mut h, t) = Host::new();
    let template = h.doc.create_html_element("template", &[]);
    h.doc.append_child(t.body, template).unwrap();
    let contents = h.doc.template_contents(template).unwrap();
    let p = h.doc.create_html_element("p", &[]);
    h.doc.append_child(contents, p).unwrap();
    h.listen(node(template), "click", 1, BUBBLE);
    h.listen(node(contents), "click", 2, BUBBLE);
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, node(p), &mut e);
    assert_eq!(h.take_log().len(), 1);
}

#[test]
fn tree_mutation_during_dispatch_does_not_change_path() {
    let (mut h, t) = Host::new();
    let div = t.div;
    h.listen_with(node(t.span), "click", 1, BUBBLE, move |h, _| {
        h.doc.detach(div);
    });
    h.listen(node(t.body), "click", 2, BUBBLE);
    let mut e = Event::new("click", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert_eq!(h.take_log(), ["span:target:1", "body:bubble:2"]);
}

#[test]
fn dispatch_event_rejects_uninitialized_and_reentrant() {
    let (mut h, t) = Host::new();
    let span = node(t.span);
    let mut e = Event::new_uninitialized(0.0);
    assert_eq!(
        dispatch_event(&mut h, span, &mut e),
        Err(DispatchError::InvalidState)
    );
    h.listen_with(span, "x", 1, BUBBLE, move |h, e| {
        assert_eq!(dispatch_event(h, span, e), Err(DispatchError::InvalidState));
    });
    e.init_event("x", true, true);
    e.set_trusted(true);
    assert_eq!(dispatch_event(&mut h, span, &mut e), Ok(true));
    assert!(!e.is_trusted());
    assert_eq!(h.take_log(), ["span:target:1"]);
    // Re-dispatching a finished event is allowed.
    assert_eq!(dispatch_event(&mut h, span, &mut e), Ok(true));
}

#[test]
fn legacy_prefixed_types_for_trusted_events() {
    let (mut h, t) = Host::new();
    h.listen_with(node(t.div), "webkitTransitionEnd", 1, BUBBLE, |_, e| {
        assert_eq!(e.type_(), "webkitTransitionEnd");
    });
    let mut e = Event::new_trusted("transitionend", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert_eq!(e.type_(), "transitionend");
    assert_eq!(h.take_log(), ["div:bubble:1"]);

    // Untrusted: no fallback.
    let mut e = Event::new("transitionend", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert!(h.take_log().is_empty());

    // An unprefixed listener anywhere on a target suppresses the fallback
    // there.
    h.listen(node(t.div), "transitionend", 2, CAPTURE);
    let mut e = Event::new_trusted("transitionend", BUBBLES, 0.0);
    dispatch(&mut h, node(t.span), &mut e);
    assert_eq!(h.take_log(), ["div:capture:2"]);
}

#[test]
fn object_targets_and_thrown_exceptions() {
    let (mut h, _t) = Host::new();
    // request (1) -> transaction (2) -> database (3), IndexedDB-style.
    h.object_parents.insert(1, EventTarget::Object(2));
    h.object_parents.insert(2, EventTarget::Object(3));
    h.names.insert(EventTarget::Object(1), "req".to_owned());
    h.names.insert(EventTarget::Object(2), "tx".to_owned());
    h.names.insert(EventTarget::Object(3), "db".to_owned());
    h.throwing.insert(2);
    h.listen(EventTarget::Object(1), "error", 1, BUBBLE);
    h.listen(EventTarget::Object(2), "error", 2, BUBBLE);
    h.listen(EventTarget::Object(3), "error", 3, CAPTURE);
    let mut e = Event::new_trusted("error", BUBBLES, 0.0);
    let outcome = dispatch_with_options(
        &mut h,
        EventTarget::Object(1),
        &mut e,
        DispatchOptions::default(),
    );
    assert!(outcome.listeners_threw);
    // Non-node parents get their own shadow-adjusted target (DOM §2.9 step
    // 5.9.6), so each is invoked in the AT_TARGET phase.
    assert_eq!(h.take_log(), ["db:target:3", "req:target:1", "tx:target:2"]);
}

#[test]
fn related_target_is_kept() {
    let (mut h, t) = Host::new();
    let div = node(t.div);
    h.listen_with(node(t.body), "mouseover", 1, BUBBLE, move |_, e| {
        assert_eq!(e.related_target(), Some(div));
    });
    let mut e = Event::new("mouseover", BUBBLES, 0.0);
    e.set_related_target(Some(div));
    dispatch(&mut h, node(t.span), &mut e);
    assert_eq!(h.take_log().len(), 1);
    assert_eq!(e.related_target(), Some(div));
}
