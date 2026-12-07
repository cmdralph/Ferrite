//! DOM events from script, end to end on a real page (Boa): `EventTarget`
//! (DOM §2.7), `Event` and its interfaces with their init dictionaries,
//! `AbortController`/`AbortSignal` (DOM §3.1–3.2), `window.event`, the
//! Window's event handler IDL attributes (HTML §8.1.8), and the `error`
//! and `unhandledrejection` events of uncaught exceptions and rejections.
//!
//! Node-level behaviour (the event path through the tree, content
//! attribute handlers, link activation) is covered by the unit tests in
//! `script::bindings::events`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

use std::time::Instant;

use ferrite_engine::HeadlessPage;

/// `thrown(f)`: the name of what `f` throws (`DOMException:` and the
/// exception name for `DOMException`s), or `none`.
const PRELUDE: &str = "
globalThis.thrown = function (f) {
    try { f(); return 'none'; }
    catch (e) { return (e instanceof DOMException ? 'DOMException:' : '') + e.name; }
};";

/// A scripted page with the [`PRELUDE`].
fn page() -> HeadlessPage {
    let mut page = js::page("<!doctype html><title>events</title>");
    js::run_clean(&mut page, PRELUDE);
    page
}

/// Evaluate `source` in a block of its own (so its `const`s do not clash
/// with earlier scripts') and compare its completion value with
/// `expected`.
fn check(page: &mut HeadlessPage, source: &str, expected: &str) {
    let block = format!("{{\n{source}\n}}");
    assert_eq!(js::eval(page, &block), expected, "--- script ---\n{source}");
}

// ----- EventTarget -----

#[test]
fn listeners_run_in_order_once_per_callback_and_capture() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const t = new EventTarget();
             const log = [];
             function f(e) {
                 log.push([e.type, this === t, e.currentTarget === t, e.target === t,
                           e.eventPhase].join(':'));
             }
             t.addEventListener('x', f);
             t.addEventListener('x', f);
             t.addEventListener('x', f, true);
             t.addEventListener('x', f, {capture: true});
             const ev = new Event('x');
             log.push(t.dispatchEvent(ev));
             log.push(ev.eventPhase, String(ev.currentTarget), ev.target === t);
             t.removeEventListener('x', f, {capture: true});
             t.dispatchEvent(new Event('x'));
             t.removeEventListener('x', f);
             log.push(t.dispatchEvent(new Event('x')));
             log.join(' ')",
            "x:true:true:true:2 x:true:true:true:2 true 0 null true x:true:true:true:2 true",
        );
    });
}

#[test]
fn once_passive_and_handle_event_objects() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const t = new EventTarget();
             let n = 0;
             t.addEventListener('a', () => n++, {once: true});
             t.dispatchEvent(new Event('a'));
             t.dispatchEvent(new Event('a'));
             let m = 0;
             t.addEventListener('r', () => { m++; t.dispatchEvent(new Event('r')); }, {once: true});
             t.dispatchEvent(new Event('r'));
             let inner;
             t.addEventListener('p', e => { e.preventDefault(); inner = e.defaultPrevented; },
                                {passive: true});
             const p = new Event('p', {cancelable: true});
             const notCanceled = t.dispatchEvent(p);
             const obj = { calls: 0, handleEvent(e) { this.calls++; this.self = this; } };
             t.addEventListener('h', obj);
             t.dispatchEvent(new Event('h'));
             obj.handleEvent = function () { this.calls += 10; };
             t.dispatchEvent(new Event('h'));
             let fnCalls = 0;
             const fn = function () { fnCalls++; };
             fn.handleEvent = function () { fnCalls += 100; };
             t.addEventListener('h', fn);
             t.dispatchEvent(new Event('h'));
             [n, m, inner, notCanceled, p.defaultPrevented, obj.calls, obj.self === obj,
              fnCalls].join()",
            "1,1,false,true,false,21,true,1",
        );
    });
}

#[test]
fn listener_list_changes_during_dispatch() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const t = new EventTarget();
             const log = [];
             function b() { log.push('b'); }
             function c() { log.push('c'); }
             t.addEventListener('x', function a() {
                 log.push('a');
                 t.removeEventListener('x', b);
                 t.addEventListener('x', c);
             });
             t.addEventListener('x', b);
             t.dispatchEvent(new Event('x'));
             log.push('|');
             t.dispatchEvent(new Event('x'));
             log.join('')",
            "a|ac",
        );
    });
}

#[test]
fn argument_conversion_and_brand_check_errors() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const t = new EventTarget();
             const f = () => {};
             [
                 thrown(() => t.addEventListener('x')),
                 thrown(() => t.addEventListener()),
                 thrown(() => t.addEventListener('x', 5)),
                 thrown(() => t.addEventListener('x', 'f')),
                 thrown(() => t.addEventListener('x', null)),
                 thrown(() => t.addEventListener(Symbol(), f)),
                 thrown(() => t.addEventListener('x', f, {signal: 5})),
                 thrown(() => t.addEventListener('x', f, {signal: null})),
                 thrown(() => t.removeEventListener('x')),
                 thrown(() => t.removeEventListener('x', null)),
                 thrown(() => t.dispatchEvent()),
                 thrown(() => t.dispatchEvent({type: 'x'})),
                 thrown(() => EventTarget.prototype.addEventListener.call({}, 'x', f)),
                 thrown(() => EventTarget.prototype.dispatchEvent.call(5, new Event('x'))),
                 thrown(() => EventTarget()),
                 thrown(() => new Event()),
                 thrown(() => Event('x')),
                 thrown(() => new Event('x', 5)),
                 thrown(() => Object.getOwnPropertyDescriptor(Event.prototype, 'type').get.call({})),
                 thrown(() => new Event('x').initEvent()),
             ].join()",
            "TypeError,TypeError,TypeError,TypeError,none,TypeError,TypeError,TypeError,\
             TypeError,none,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,\
             TypeError,TypeError,TypeError,TypeError",
        );
        check(
            &mut page,
            "let message;
             try { EventTarget.prototype.addEventListener.call({}, 'x', () => {}); }
             catch (e) { message = e.message; }
             message",
            "Illegal invocation",
        );
        // `this` undefined is the Window (WebIDL operations of the global).
        check(
            &mut page,
            "let hit = false;
             const add = EventTarget.prototype.addEventListener;
             add.call(undefined, 'own', () => { hit = true; });
             globalThis.dispatchEvent(new Event('own'));
             hit",
            "true",
        );
    });
}

#[test]
fn dispatching_an_event_being_dispatched_is_an_invalid_state_error() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const t = new EventTarget();
             const other = new EventTarget();
             let result;
             t.addEventListener('x', e => {
                 let code;
                 try { other.dispatchEvent(e); } catch (err) { code = err.code; }
                 result = [thrown(() => t.dispatchEvent(e)), thrown(() => other.dispatchEvent(e)),
                           code].join();
             });
             t.dispatchEvent(new Event('x'));
             let count = 0;
             t.addEventListener('y', () => count++);
             const again = new Event('y');
             t.dispatchEvent(again);
             t.dispatchEvent(again);
             [result, count, again.isTrusted].join()",
            "DOMException:InvalidStateError,DOMException:InvalidStateError,11,2,false",
        );
    });
}

#[test]
fn propagation_flags_and_cancelation() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const t = new EventTarget();
             const log = [];
             t.addEventListener('x', e => { log.push(1); e.stopImmediatePropagation(); });
             t.addEventListener('x', () => log.push(2));
             t.dispatchEvent(new Event('x'));
             t.addEventListener('y', e => { log.push(3); e.stopPropagation(); });
             t.addEventListener('y', () => log.push(4));
             t.dispatchEvent(new Event('y'));
             const pre = new Event('y');
             pre.cancelBubble = true;
             log.push(pre.cancelBubble);
             t.dispatchEvent(pre);
             log.push(pre.cancelBubble);
             pre.cancelBubble = true;
             pre.cancelBubble = false;
             log.push(pre.cancelBubble);
             log.join()",
            "1,3,4,true,false,true",
        );
        check(
            &mut page,
            "const t = new EventTarget();
             t.addEventListener('x', e => { e.preventDefault(); });
             const a = new Event('x', {cancelable: true});
             const b = new Event('x');
             const r1 = t.dispatchEvent(a), r2 = t.dispatchEvent(b);
             const c = new Event('x', {cancelable: true});
             c.returnValue = true;
             const rv1 = c.returnValue;
             c.returnValue = false;
             const d = new Event('d', {cancelable: true});
             d.preventDefault();
             const r3 = new EventTarget().dispatchEvent(d);
             [r1, a.defaultPrevented, a.returnValue, r2, b.defaultPrevented, b.returnValue,
              rv1, c.returnValue, c.defaultPrevented, r3].join()",
            "false,true,false,true,false,true,true,false,true,false",
        );
        // initEvent re-initializes, except while dispatching.
        check(
            &mut page,
            "const t = new EventTarget();
             const e = new Event('a', {cancelable: true});
             e.preventDefault();
             e.initEvent('b', true);
             const first = [e.type, e.bubbles, e.cancelable, e.defaultPrevented].join();
             let during;
             t.addEventListener('b', ev => { ev.initEvent('z', false, true); during = ev.type; });
             t.dispatchEvent(e);
             [first, during, e.type, e.bubbles].join()",
            "b,true,false,false,b,b,true",
        );
    });
}

#[test]
fn event_attributes_constants_and_unforgeable_is_trusted() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const e = new Event('t', {bubbles: 1, cancelable: '', composed: {}});
             [e.type, e.bubbles, e.cancelable, e.composed, String(e.target),
              String(e.currentTarget), String(e.srcElement), e.eventPhase, e.defaultPrevented,
              e.returnValue, e.isTrusted, e.cancelBubble, typeof e.timeStamp, e.timeStamp >= 0,
              e.composedPath().length, Event.NONE, Event.CAPTURING_PHASE, Event.AT_TARGET,
              Event.BUBBLING_PHASE, e.AT_TARGET, Event.length,
              Object.prototype.toString.call(e)].join()",
            "t,true,false,true,null,null,null,0,false,true,false,false,number,true,0,0,1,2,3,2,1,\
             [object Event]",
        );
        check(
            &mut page,
            "const e = new Event('x');
             const d = Object.getOwnPropertyDescriptor(e, 'isTrusted');
             [typeof d.get, String(d.set), d.enumerable, d.configurable,
              Event.prototype.hasOwnProperty('isTrusted'),
              thrown(() => { 'use strict'; e.isTrusted = true; }), e.isTrusted,
              delete e.isTrusted,
              thrown(() => Object.defineProperty(e, 'isTrusted', {value: true})),
              d.get.call(new Event('y'))].join()",
            "function,undefined,true,false,false,TypeError,false,false,TypeError,false",
        );
        // The path while dispatching at an object target is that target.
        check(
            &mut page,
            "const t = new EventTarget();
             let path;
             t.addEventListener('x', e => { path = e.composedPath(); });
             const e = new Event('x');
             t.dispatchEvent(e);
             [path.length, path[0] === t, e.composedPath().length].join()",
            "1,true,0",
        );
    });
}

#[test]
fn subclasses_of_event_target_event_and_abort_controller() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "class Emitter extends EventTarget {
                 constructor() { super(); this.n = 0; }
                 bump() { this.n++; }
             }
             const em = new Emitter();
             em.addEventListener('x', function () { this.bump(); });
             em.dispatchEvent(new Event('x'));
             class MyEvent extends Event {
                 constructor(d) { super('my', {bubbles: true}); this.d = d; }
             }
             const me = new MyEvent(7);
             let seen;
             em.addEventListener('my', e => { seen = e; });
             em.dispatchEvent(me);
             class MyCustom extends CustomEvent {}
             const mc = new MyCustom('c', {detail: 3});
             class MyController extends AbortController {}
             const ctl = new MyController();
             function F() {}
             F.prototype = 5;
             const fallback = Reflect.construct(Event, ['x'], F);
             const arrayed = Reflect.construct(MouseEvent, ['x'], Array);
             [em instanceof Emitter, em instanceof EventTarget, em.n, me instanceof MyEvent,
              me instanceof Event, me.type, me.bubbles, me.d, seen === me,
              mc instanceof MyCustom, mc.detail, ctl instanceof MyController,
              ctl.signal instanceof AbortSignal,
              Object.getPrototypeOf(fallback) === Event.prototype,
              Object.getPrototypeOf(arrayed) === Array.prototype].join()",
            "true,true,1,true,true,my,true,7,true,true,3,true,true,true,true",
        );
    });
}

// ----- Event interfaces -----

#[test]
fn mouse_event_init_members_are_read_in_webidl_order() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const order = [];
             const dict = new Proxy({}, {
                 get(_, k) { if (typeof k === 'string') order.push(k); return undefined; },
             });
             new MouseEvent('click', dict);
             order.join(' ')",
            "bubbles cancelable composed detail view which altKey ctrlKey metaKey \
             modifierAltGraph modifierCapsLock modifierFn modifierFnLock modifierHyper \
             modifierNumLock modifierScrollLock modifierSuper modifierSymbol \
             modifierSymbolLock shiftKey button buttons clientX clientY movementX movementY \
             relatedTarget screenX screenY",
        );
        // A throwing member stops the conversion there.
        check(
            &mut page,
            "const order = [];
             const dict = new Proxy({}, {
                 get(_, k) {
                     order.push(k);
                     if (k === 'clientX') throw new RangeError('stop');
                     return undefined;
                 },
             });
             [thrown(() => new MouseEvent('click', dict)), order[order.length - 1],
              order.includes('screenX')].join()",
            "RangeError,clientX,false",
        );
    });
}

#[test]
fn ui_mouse_pointer_wheel_and_focus_events() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const t = new EventTarget();
             const m = new MouseEvent('click', {bubbles: true, clientX: 10.5, clientY: -3,
                 screenX: 1, button: 2, buttons: 3, ctrlKey: true, modifierCapsLock: true,
                 relatedTarget: t, view: globalThis, detail: 2});
             const md = new MouseEvent('click');
             [m.clientX, m.clientY, m.x, m.y, m.screenX, m.button, m.buttons, m.ctrlKey,
              m.shiftKey, m.getModifierState('Control'), m.getModifierState('CapsLock'),
              m.getModifierState('Accel'), m.relatedTarget === t, m.view === globalThis,
              m.detail, m.which, m.bubbles, md.button, md.which, String(md.relatedTarget),
              String(md.view), md.detail, md.clientX, md.movementX].join()",
            "10.5,-3,10.5,-3,1,2,3,true,false,true,true,false,true,true,2,3,true,0,1,null,\
             null,0,0,0",
        );
        check(
            &mut page,
            "const wrapped = new MouseEvent('m', {button: 70000, buttons: -1});
             const p = new PointerEvent('pointerdown', {pointerId: 5, isPrimary: true,
                 pointerType: 'pen', pressure: 0.5});
             const pd = new PointerEvent('pointermove');
             const w = new WheelEvent('wheel', {deltaY: 3, deltaMode: 1});
             [wrapped.button, wrapped.buttons, p.pointerId, p.isPrimary, p.pointerType,
              p.pressure, p.width, p.height, pd.pointerType, pd.width, pd.pressure, pd.tiltX,
              pd.altitudeAngle === Math.PI / 2, p instanceof MouseEvent,
              p.getCoalescedEvents().length, w.deltaY, w.deltaX, w.deltaMode,
              WheelEvent.DOM_DELTA_LINE, w instanceof MouseEvent].join()",
            "4464,65535,5,true,pen,0.5,1,1,,1,0,0,true,true,0,3,0,1,1,true",
        );
        check(
            &mut page,
            "const t = new EventTarget();
             const f = new FocusEvent('focus', {relatedTarget: t});
             const u = new UIEvent('u', {view: globalThis, detail: 2, which: 7});
             [f.relatedTarget === t, String(new FocusEvent('blur').relatedTarget),
              f instanceof UIEvent, u.view === globalThis, u.detail, u.which].join()",
            "true,null,true,true,2,7",
        );
        // Each interface's members accept only its own events.
        check(
            &mut page,
            "const mouseRelated = Object.getOwnPropertyDescriptor(MouseEvent.prototype,
                                                                  'relatedTarget').get;
             const focusRelated = Object.getOwnPropertyDescriptor(FocusEvent.prototype,
                                                                  'relatedTarget').get;
             const keyCtrl = Object.getOwnPropertyDescriptor(KeyboardEvent.prototype,
                                                             'ctrlKey').get;
             [thrown(() => mouseRelated.call(new FocusEvent('f'))),
              thrown(() => focusRelated.call(new MouseEvent('m'))),
              thrown(() => MouseEvent.prototype.getModifierState.call(new KeyboardEvent('k'),
                                                                      'Alt')),
              thrown(() => keyCtrl.call(new MouseEvent('m'))),
              thrown(() => new MouseEvent('m').getModifierState()),
              thrown(() => Object.getOwnPropertyDescriptor(UIEvent.prototype, 'detail')
                               .get.call(new Event('e'))),
              String(mouseRelated.call(new PointerEvent('p')))].join()",
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,null",
        );
    });
}

#[test]
fn keyboard_input_and_composition_events() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const k = new KeyboardEvent('keydown', {key: 'a', code: 'KeyA', location: 1,
                 repeat: true, isComposing: true, ctrlKey: true, keyCode: 65});
             const kd = new KeyboardEvent('keyup');
             const press = new KeyboardEvent('keypress', {charCode: 97});
             [k.key, k.code, k.location, k.repeat, k.isComposing, k.ctrlKey, k.altKey,
              k.getModifierState('Control'), k.keyCode, k.charCode, k.which,
              KeyboardEvent.DOM_KEY_LOCATION_LEFT, KeyboardEvent.DOM_KEY_LOCATION_NUMPAD,
              kd.key, kd.keyCode, kd.which, press.which, k instanceof UIEvent].join()",
            "a,KeyA,1,true,true,true,false,true,65,0,65,1,3,,0,0,97,true",
        );
        check(
            &mut page,
            "const i = new InputEvent('input', {data: 'x', inputType: 'insertText',
                                                isComposing: true});
             const c = new CompositionEvent('compositionend', {data: 'z'});
             [i.data, i.inputType, i.isComposing, String(new InputEvent('i').data),
              new InputEvent('i').inputType, c.data, new CompositionEvent('c').data,
              c instanceof UIEvent].join()",
            "x,insertText,true,null,,z,,true",
        );
    });
}

#[test]
fn custom_error_rejection_and_navigation_events() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const custom = new CustomEvent('c', {detail: {a: 1}});
             const cd = new CustomEvent('c');
             cd.initCustomEvent('d', true, true, 42);
             const err = new Error('e');
             const ee = new ErrorEvent('error', {message: 'm', filename: 'f.js', lineno: 3,
                                                  colno: 4, error: err});
             const eed = new ErrorEvent('error');
             const p = Promise.resolve();
             const pre = new PromiseRejectionEvent('unhandledrejection',
                                                   {promise: p, reason: 'r', cancelable: true});
             [custom.detail.a, String(new CustomEvent('x').detail), cd.type, cd.detail,
              cd.bubbles, ee.message, ee.filename, ee.lineno, ee.colno, ee.error === err,
              eed.message, eed.filename, eed.lineno, typeof eed.error, pre.promise === p,
              pre.reason, pre.cancelable, typeof new PromiseRejectionEvent('u', {promise: p})
                  .reason].join()",
            "1,null,d,42,true,m,f.js,3,4,true,,,0,undefined,true,r,true,undefined",
        );
        check(
            &mut page,
            "const state = {};
             const pt = new PageTransitionEvent('pageshow', {persisted: true});
             const hc = new HashChangeEvent('hashchange', {oldURL: 'a', newURL: 'b'});
             const ps = new PopStateEvent('popstate', {state});
             const pr = new ProgressEvent('progress', {lengthComputable: true, loaded: 1.5,
                                                       total: 10});
             [pt.persisted, new PageTransitionEvent('pagehide').persisted, hc.oldURL,
              hc.newURL, new HashChangeEvent('h').newURL === '', ps.state === state,
              String(new PopStateEvent('popstate').state), ps.hasUAVisualTransition,
              pr.lengthComputable, pr.loaded, pr.total, new ProgressEvent('p').loaded].join()",
            "true,false,a,b,true,true,null,false,true,1.5,10,0",
        );
        check(
            &mut page,
            "const me = new MessageEvent('message', {data: 7, origin: 'https://o.test',
                 lastEventId: 'id', source: globalThis, ports: []});
             const med = new MessageEvent('message');
             [me.data, me.origin, me.lastEventId, me.source === globalThis, me.ports.length,
              Object.isFrozen(me.ports), me.ports === me.ports, String(med.data),
              String(med.source), med.origin, med.ports.length].join()",
            "7,https://o.test,id,true,0,true,true,null,null,,0",
        );
        check(
            &mut page,
            "const p = Promise.resolve();
             [
                 thrown(() => new PromiseRejectionEvent('x')),
                 thrown(() => new PromiseRejectionEvent('x', {})),
                 thrown(() => new PromiseRejectionEvent('x', {promise: 5})),
                 thrown(() => new ProgressEvent('p', {loaded: Infinity})),
                 thrown(() => new ProgressEvent('p', {total: NaN})),
                 thrown(() => new MessageEvent('m', {source: {}})),
                 thrown(() => new MessageEvent('m', {source: new EventTarget()})),
                 thrown(() => new MessageEvent('m', {ports: [{}]})),
                 thrown(() => new MessageEvent('m', {ports: 5})),
                 thrown(() => new BeforeUnloadEvent('b')),
                 thrown(() => new MouseEvent('m', {clientX: NaN})),
                 thrown(() => new FocusEvent('f', {relatedTarget: {}})),
                 thrown(() => new UIEvent('u', {view: {}})),
                 thrown(() => new CustomEvent()),
                 thrown(() => Object.getOwnPropertyDescriptor(CustomEvent.prototype, 'detail')
                                  .get.call(new Event('x'))),
                 thrown(() => Object.getOwnPropertyDescriptor(ErrorEvent.prototype, 'message')
                                  .get.call(new CustomEvent('x'))),
             ].join()",
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,\
             TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
        );
        check(
            &mut page,
            "let message;
             try { new BeforeUnloadEvent('b'); } catch (e) { message = e.message; }
             message",
            "Illegal constructor",
        );
    });
}

// ----- AbortController and AbortSignal -----

#[test]
fn abort_controller_aborts_once_with_an_abort_error() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const c = new AbortController();
             const s = c.signal;
             const log = [];
             s.onabort = e => log.push(['h', e.type, e.isTrusted, e.target === s,
                                        e instanceof Event, e.cancelable, e.bubbles].join(':'));
             s.addEventListener('abort', () => log.push('l:' + s.aborted));
             log.push(s.aborted, String(s.reason), thrown(() => s.throwIfAborted()),
                      c.signal === s);
             c.abort();
             const r = s.reason;
             log.push(s.aborted, r instanceof DOMException, r.name, r.code, r.message);
             c.abort('again');
             log.push(s.reason === r, thrown(() => s.throwIfAborted()));
             let same;
             try { s.throwIfAborted(); } catch (e) { same = e === r; }
             log.push(same);
             log.join(' ')",
            "false undefined none true h:abort:true:true:true:false:false l:true true true \
             AbortError 20 signal is aborted without reason true DOMException:AbortError true",
        );
        check(
            &mut page,
            "const obj = {};
             const c2 = new AbortController(); c2.abort(obj);
             const c3 = new AbortController(); c3.abort(undefined);
             const c4 = new AbortController(); c4.abort(null);
             const s1 = AbortSignal.abort(), s2 = AbortSignal.abort(5);
             let fired = 0;
             s1.onabort = () => fired++;
             [c2.signal.reason === obj, c3.signal.reason.name, String(c4.signal.reason),
              s1.aborted, s1.reason.name, s2.reason, s2 instanceof EventTarget, fired].join()",
            "true,AbortError,null,true,AbortError,5,true,0",
        );
        check(
            &mut page,
            "[
                 thrown(() => new AbortSignal()),
                 thrown(() => AbortSignal()),
                 thrown(() => AbortController()),
                 thrown(() => Object.getOwnPropertyDescriptor(AbortSignal.prototype, 'aborted')
                                  .get.call(new EventTarget())),
                 thrown(() => AbortSignal.prototype.throwIfAborted.call({})),
                 thrown(() => AbortController.prototype.abort.call({})),
                 thrown(() => Object.getOwnPropertyDescriptor(AbortController.prototype,
                                                              'signal').get.call({})),
                 thrown(() => AbortSignal.any()),
                 thrown(() => AbortSignal.any(5)),
                 thrown(() => AbortSignal.any([{}])),
                 thrown(() => AbortSignal.any([new EventTarget()])),
             ].join()",
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,\
             TypeError,TypeError,TypeError",
        );
    });
}

#[test]
fn abort_signal_timeout_enforces_its_range() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "[
                 thrown(() => AbortSignal.timeout()),
                 thrown(() => AbortSignal.timeout(-1)),
                 thrown(() => AbortSignal.timeout(NaN)),
                 thrown(() => AbortSignal.timeout(Infinity)),
                 thrown(() => AbortSignal.timeout(2 ** 53)),
                 thrown(() => AbortSignal.timeout('x')),
                 AbortSignal.timeout(0).aborted,
                 AbortSignal.timeout(2 ** 53 - 1).aborted,
                 AbortSignal.timeout(-0.5) instanceof AbortSignal,
                 String(AbortSignal.timeout(1.9).reason),
             ].join()",
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,false,false,true,\
             undefined",
        );
    });
}

#[test]
fn abort_signal_timeout_aborts_with_a_timeout_error() {
    js::on_tab_thread(|| {
        let mut page = js::scripted_page();
        page.enable_virtual_time();
        page.load_html("<!doctype html><title>timeout</title>", js::URL);
        js::run_clean(
            &mut page,
            "globalThis.seen = []; const s = AbortSignal.timeout(50); \
             s.onabort = (e) => seen.push(e.type, s.reason.name, s.reason instanceof DOMException);",
        );
        page.advance_time(std::time::Duration::from_millis(49));
        assert_eq!(js::eval(&mut page, "seen.join()"), "");
        page.advance_time(std::time::Duration::from_millis(1));
        assert_eq!(
            js::eval(&mut page, "seen.join()"),
            "abort,TimeoutError,true"
        );
        // Event time stamps use the same clock as `performance.now()`.
        assert_eq!(
            js::eval(&mut page, "new Event('x').timeStamp === performance.now()"),
            "true"
        );
    });
}

#[test]
fn abort_signal_any_follows_its_sources_in_order() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const a = new AbortController(), b = new AbortController();
             const any = AbortSignal.any([a.signal, b.signal]);
             const any2 = AbortSignal.any([any, a.signal]);
             const order = [];
             b.signal.addEventListener('abort', () => order.push('b'));
             any.addEventListener('abort', () => order.push('any:' + any.reason));
             any2.addEventListener('abort', () => order.push('any2:' + any2.reason));
             const before = [any.aborted, any2.aborted].join();
             b.abort('B');
             a.abort('A');
             const done = AbortSignal.any([AbortSignal.abort('early'), a.signal]);
             [before, order.join(' '), any.reason, any2.reason, a.signal.reason, done.aborted,
              done.reason, AbortSignal.any([]).aborted].join()",
            "false,false,b any:B any2:B,B,B,A,true,early,false",
        );
    });
}

#[test]
fn aborting_removes_the_listeners_added_with_the_signal() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const t = new EventTarget();
             const c = new AbortController();
             let n = 0;
             const f = () => n++;
             t.addEventListener('x', f, {signal: c.signal});
             t.dispatchEvent(new Event('x'));
             c.abort();
             t.dispatchEvent(new Event('x'));
             t.addEventListener('x', f);
             t.dispatchEvent(new Event('x'));
             t.addEventListener('x', () => { n += 100; }, {signal: AbortSignal.abort()});
             t.dispatchEvent(new Event('x'));
             const c2 = new AbortController();
             const u = new EventTarget();
             const order = [];
             u.addEventListener('x', () => { order.push('a'); c2.abort(); });
             u.addEventListener('x', () => order.push('b'), {signal: c2.signal});
             u.dispatchEvent(new Event('x'));
             const c3 = new AbortController();
             const v = new EventTarget();
             let k = 0;
             const h = () => k++;
             v.addEventListener('x', h, {signal: c3.signal});
             v.removeEventListener('x', h);
             v.addEventListener('x', h);
             c3.abort();
             v.dispatchEvent(new Event('x'));
             const c4 = new AbortController();
             let w = 0;
             globalThis.addEventListener('wx', () => w++, {signal: c4.signal, once: true});
             c4.abort();
             globalThis.dispatchEvent(new Event('wx'));
             [n, order.join(''), k, w].join()",
            "3,a,1,0",
        );
    });
}

// ----- window.event -----

#[test]
fn window_event_is_the_current_event_only_inside_listeners() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const before = typeof globalThis.event;
             const t = new EventTarget();
             let inside, nested, afterNested;
             const outer = new Event('x'), inner = new Event('y');
             t.addEventListener('y', () => { nested = globalThis.event === inner; });
             t.addEventListener('x', () => {
                 inside = globalThis.event === outer;
                 t.dispatchEvent(inner);
                 afterNested = globalThis.event === outer;
             });
             t.dispatchEvent(outer);
             const d = Object.getOwnPropertyDescriptor(globalThis, 'event');
             [before, inside, nested, afterNested, typeof globalThis.event, typeof d.get,
              typeof d.set, d.enumerable, d.configurable].join()",
            "undefined,true,true,true,undefined,function,function,true,true",
        );
        // A listener that throws restores it too.
        page.evaluate_script(
            "const thrower = new EventTarget();
             thrower.addEventListener('x', () => { throw new Error('in listener'); });
             thrower.dispatchEvent(new Event('x'));",
        );
        assert_eq!(js::errors(&page).len(), 1, "{:?}", js::errors(&page));
        check(&mut page, "typeof globalThis.event", "undefined");
    });
}

#[test]
fn window_event_is_replaceable() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "globalThis.event = 5;
             const d = Object.getOwnPropertyDescriptor(globalThis, 'event');
             const t = new EventTarget();
             let seen;
             t.addEventListener('x', () => { seen = globalThis.event; });
             t.dispatchEvent(new Event('x'));
             [globalThis.event, 'value' in d, d.writable, seen].join()",
            "5,true,true,5",
        );
    });
}

// ----- Event handler IDL attributes of the Window -----

#[test]
fn window_handlers_keep_their_position_and_convert_values() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const d = Object.getOwnPropertyDescriptor(globalThis, 'onclick');
             const log = [];
             const l1 = () => log.push('l1'), l2 = () => log.push('l2');
             const h2 = () => log.push('h2'), h3 = () => log.push('h3');
             const initial = String(globalThis.onclick);
             globalThis.addEventListener('click', l1);
             globalThis.onclick = () => log.push('h');
             globalThis.addEventListener('click', l2);
             globalThis.onclick = h2;
             globalThis.dispatchEvent(new Event('click'));
             log.push('|');
             globalThis.onclick = null;
             globalThis.onclick = h3;
             globalThis.dispatchEvent(new Event('click'));
             [initial, typeof d.get, typeof d.set, d.enumerable, d.configurable, d.get.name,
              globalThis.onclick === h3, log.join(' ')].join()",
            "null,function,function,true,true,get onclick,true,l1 h2 l2 | l1 l2 h3",
        );
        js::run_clean(
            &mut page,
            "const obj = {};
             globalThis.onclick = obj;
             if (globalThis.onclick !== obj) throw new Error('object not kept');
             globalThis.dispatchEvent(new Event('click'));
             globalThis.onclick = 5;
             if (globalThis.onclick !== null) throw new Error('number kept');
             globalThis.onclick = 'throw new Error(1)';
             if (globalThis.onclick !== null) throw new Error('string kept');
             globalThis.dispatchEvent(new Event('click'));",
        );
        check(
            &mut page,
            "const names = ['onabort', 'onblur', 'onerror', 'onload', 'onresize', 'onscroll',
                 'onanimationend', 'ontransitionend', 'onpointerdown', 'onselectionchange',
                 'onwebkitanimationend', 'onafterprint', 'onbeforeunload', 'onhashchange',
                 'onmessage', 'onoffline', 'onpagehide', 'onpageshow', 'onpopstate',
                 'onstorage', 'onunhandledrejection', 'onrejectionhandled', 'onunload'];
             names.filter(n => !globalThis.hasOwnProperty(n) || globalThis[n] !== null).join()",
            "",
        );
    });
}

#[test]
fn window_handler_return_values_this_and_arguments() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const results = [];
             for (const ret of [false, true, 0, undefined, 'false']) {
                 globalThis.onkeydown = () => ret;
                 const e = new Event('keydown', {cancelable: true});
                 results.push(globalThis.dispatchEvent(e) + '/' + e.defaultPrevented);
             }
             let self, type, count;
             globalThis.onfocus = function (e) {
                 self = this; type = e.type; count = arguments.length;
             };
             globalThis.dispatchEvent(new Event('focus'));
             let fired = 0;
             globalThis.onwebkitanimationend = () => fired++;
             globalThis.dispatchEvent(new Event('webkitAnimationEnd'));
             globalThis.dispatchEvent(new Event('webkitanimationend'));
             [results.join(' '), self === globalThis, type, count, fired].join()",
            "false/true true/false true/false true/false true/false,true,focus,1,1",
        );
        // onerror gets one argument for plain events and five for ErrorEvents;
        // returning true cancels the latter.
        check(
            &mut page,
            "let args;
             globalThis.onerror = function () { args = Array.from(arguments); return true; };
             const plain = new Event('error', {cancelable: true});
             const r1 = globalThis.dispatchEvent(plain);
             const plainArgs = [args.length, args[0] === plain].join(':');
             const err = new Error('x');
             const ee = new ErrorEvent('error', {message: 'm', filename: 'f', lineno: 3,
                                                  colno: 4, error: err, cancelable: true});
             const r2 = globalThis.dispatchEvent(ee);
             const errorArgs = [args.length, args[0], args[1], args[2], args[3],
                                args[4] === err].join(':');
             const elsewhere = new EventTarget();
             const r3 = elsewhere.dispatchEvent(new ErrorEvent('error', {cancelable: true}));
             globalThis.onerror = null;
             [plainArgs, r1, errorArgs, r2, r3].join()",
            "1:true,true,5:m:f:3:4:true,false,true",
        );
    });
}

#[test]
fn lenient_this_and_brand_checks_of_window_handlers() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const enter = Object.getOwnPropertyDescriptor(globalThis, 'onmouseenter');
             const click = Object.getOwnPropertyDescriptor(globalThis, 'onclick');
             const f = () => {};
             globalThis.onclick = f;
             [String(enter.get.call({})), thrown(() => enter.set.call({}, () => {})),
              thrown(() => click.get.call({})), thrown(() => click.set.call({}, null)),
              click.get.call(undefined) === f, globalThis.onclick === f].join()",
            "undefined,none,TypeError,TypeError,true,true",
        );
    });
}

// ----- Errors and rejections -----

#[test]
fn uncaught_errors_fire_error_events_at_the_window() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.log = [];
             globalThis.addEventListener('error', e => {
                 log.push([e.constructor.name, e.message,
                           e.error instanceof Error ? e.error.message : String(e.error),
                           e.cancelable, e.isTrusted, e.bubbles, typeof e.filename,
                           typeof e.lineno, typeof e.colno, e.target === globalThis].join('|'));
                 if (e.error && e.error.message === 'quiet') e.preventDefault();
             });",
        );
        page.evaluate_script("throw new Error('quiet')");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
        page.evaluate_script("throw new Error('loud')");
        let errors = js::errors(&page);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("loud"), "{errors:?}");
        page.evaluate_script("throw 5");
        check(
            &mut page,
            "log.join('\\n')",
            "ErrorEvent|Uncaught Error: quiet|quiet|true|true|false|string|number|number|true\n\
             ErrorEvent|Uncaught Error: loud|loud|true|true|false|string|number|number|true\n\
             ErrorEvent|Uncaught 5|5|true|true|false|string|number|number|true",
        );
    });
}

#[test]
fn onerror_receives_five_arguments_and_true_cancels() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.calls = [];
             globalThis.onerror = function (message, source, line, column, error) {
                 calls.push([arguments.length, message, typeof source, typeof line,
                             typeof column, error.message].join('|'));
                 return error.message === 'handled';
             };",
        );
        page.evaluate_script("throw new Error('handled')");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
        page.evaluate_script("throw new Error('unhandled')");
        let errors = js::errors(&page);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("unhandled"), "{errors:?}");
        check(
            &mut page,
            "calls.join('\\n')",
            "5|Uncaught Error: handled|string|number|number|handled\n\
             5|Uncaught Error: unhandled|string|number|number|unhandled",
        );
    });
}

#[test]
fn errors_in_error_listeners_are_logged_without_refiring() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.count = 0;
             globalThis.addEventListener('error', () => { count++; throw new Error('inner'); });",
        );
        page.evaluate_script("throw new Error('outer')");
        let errors = js::errors(&page);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].contains("inner"), "{errors:?}");
        assert!(errors[1].contains("outer"), "{errors:?}");
        check(&mut page, "count", "1");
    });
}

#[test]
fn listener_exceptions_are_reported_and_dispatch_continues() {
    js::on_tab_thread(|| {
        let mut page = page();
        page.evaluate_script(
            "globalThis.order = [];
             globalThis.reported = [];
             globalThis.addEventListener('error', e => reported.push(e.error && e.error.name));
             const t = new EventTarget();
             t.addEventListener('x', () => { order.push(1); throw new TypeError('l1'); });
             t.addEventListener('x', {handleEvent: 5});
             t.addEventListener('x', { get handleEvent() { throw new RangeError('getter'); } });
             t.addEventListener('x', () => { order.push(2); throw 'plain'; });
             t.addEventListener('x', () => order.push(3));
             order.push(t.dispatchEvent(new Event('x')));",
        );
        let errors = js::errors(&page);
        assert_eq!(errors.len(), 4, "{errors:?}");
        assert!(errors[0].contains("TypeError: l1"), "{errors:?}");
        assert!(
            errors[1].contains("'handleEvent' is not a function"),
            "{errors:?}"
        );
        assert!(errors[2].contains("RangeError: getter"), "{errors:?}");
        assert!(errors[3].contains("plain"), "{errors:?}");
        check(
            &mut page,
            "[order.join(), reported.join()].join(' ')",
            "1,2,3,true TypeError,TypeError,RangeError,",
        );
    });
}

#[test]
fn unhandled_rejections_fire_events_before_logging() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.seen = [];
             globalThis.addEventListener('unhandledrejection', e => {
                 seen.push([e.constructor.name, String(e.reason), e.promise instanceof Promise,
                            e.cancelable, e.isTrusted, e.target === globalThis].join('|'));
                 globalThis.lastPromise = e.promise;
                 if (e.reason === 'quiet') e.preventDefault();
             });",
        );
        page.evaluate_script("globalThis.p = Promise.reject('quiet');");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
        check(&mut page, "lastPromise === p", "true");
        page.evaluate_script("Promise.reject('loud');");
        let errors = js::errors(&page);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("(in promise)"), "{errors:?}");
        assert!(errors[0].contains("loud"), "{errors:?}");
        // Handled in time: no event.
        js::run_clean(&mut page, "Promise.reject('late').catch(() => {});");
        // Async functions reject their promise; returning false from the
        // handler attribute cancels.
        js::run_clean(
            &mut page,
            "globalThis.onunhandledrejection = () => false;
             (async () => { throw new Error('async'); })();",
        );
        check(
            &mut page,
            "seen.join('\\n')",
            "PromiseRejectionEvent|quiet|true|true|true|true\n\
             PromiseRejectionEvent|loud|true|true|true|true\n\
             PromiseRejectionEvent|Error: async|true|true|true|true",
        );
    });
}

// ----- Hostile scripts -----

#[test]
fn runaway_recursive_dispatch_ends_with_an_error() {
    js::on_tab_thread(|| {
        let mut page = page();
        page.evaluate_script(
            "globalThis.depth = 0;
             globalThis.deepest = 0;
             const t = new EventTarget();
             t.addEventListener('x', () => {
                 depth++;
                 deepest = Math.max(deepest, depth);
                 t.dispatchEvent(new Event('x'));
                 depth--;
             });
             t.dispatchEvent(new Event('x'));",
        );
        assert!(!js::errors(&page).is_empty());
        let deepest: u32 = js::eval(&mut page, "deepest").parse().unwrap();
        assert!((1..=300).contains(&deepest), "{deepest}");
        check(&mut page, "1 + 1", "2");
    });
}

#[test]
fn rejection_storms_are_bounded() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.rounds = 0;
             globalThis.addEventListener('unhandledrejection', e => {
                 e.preventDefault();
                 if (rounds++ < 100000) Promise.reject('again');
             });
             Promise.reject('first');",
        );
        let rounds: u32 = js::eval(&mut page, "rounds").parse().unwrap();
        assert!(rounds < 100_000, "{rounds}");
        check(&mut page, "1 + 1", "2");
    });
}

#[test]
fn hostile_listener_options_types_and_counts() {
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const t = new EventTarget();
             const order = [];
             const opts = new Proxy({}, {
                 get(_, k) { order.push(String(k)); return undefined; },
             });
             t.addEventListener('x', () => {}, opts);
             t.removeEventListener('x', () => {}, opts);
             let n = 0;
             const r = thrown(() => t.addEventListener('y', () => n++,
                 { get once() { throw new RangeError('once'); } }));
             t.dispatchEvent(new Event('y'));
             const order2 = [];
             thrown(() => t.addEventListener({ toString() { order2.push('type'); return 'z'; } },
                                             5));
             [order.join(' '), r, n, order2.join()].join('|')",
            "capture once passive signal capture|RangeError|0|type",
        );
        check(
            &mut page,
            "const t = new EventTarget();
             let n = 0;
             const fs = [];
             for (let i = 0; i < 5000; i++) {
                 const f = () => n++;
                 fs.push(f);
                 t.addEventListener('x', f);
             }
             t.dispatchEvent(new Event('x'));
             for (const f of fs) t.removeEventListener('x', f);
             t.dispatchEvent(new Event('x'));
             const big = 'x'.repeat(1 << 20);
             let got = 0;
             t.addEventListener(big, () => got++);
             t.dispatchEvent(new Event(big));
             [n, new Event(big).type.length, got].join()",
            "5000,1048576,1",
        );
        check(
            &mut page,
            "const c = new AbortController();
             let s = c.signal;
             for (let i = 0; i < 2000; i++) s = AbortSignal.any([s, c.signal]);
             let fired = 0;
             s.onabort = () => fired++;
             const many = AbortSignal.any(Array.from({length: 1000},
                                                     () => new AbortController().signal));
             c.abort('x');
             [s.aborted, s.reason, fired, many.aborted].join()",
            "true,x,1,false",
        );
    });
}

#[test]
fn listeners_that_cannot_be_called_leave_the_caller_intact() {
    // A class constructor, a revoked proxy and a proxy whose `apply` trap
    // getter throws all fail before their code runs; the dispatch reports
    // them and goes on, and the script that dispatched keeps its values.
    js::on_tab_thread(|| {
        let mut page = page();
        check(
            &mut page,
            "const o = [];
             const t = new EventTarget();
             const revoked = Proxy.revocable(function () {}, {});
             revoked.revoke();
             const trap = new Proxy(function () {}, { get apply() { throw new Error('trap'); } });
             t.addEventListener('x', class {});
             t.addEventListener('x', () => o.push(2));
             t.addEventListener('x', revoked.proxy);
             t.addEventListener('x', trap);
             t.addEventListener('x', () => o.push(3));
             function f(a, b) {
                 const c = a + b;
                 const r = t.dispatchEvent(new Event('x'));
                 return [a, b, c, r].join('-');
             }
             o.push(t.dispatchEvent(new Event('x')));
             [f(1, 2), f(4, 5), o.join()].join(' ')",
            "1-2-3-true 4-5-9-true 2,3,true,2,3,2,3",
        );
        assert_eq!(js::errors(&page).len(), 9, "{:?}", js::errors(&page));
        check(&mut page, "[1, 2, 3].map(x => x * 2).join()", "2,4,6");
    });
}

#[test]
fn dispatch_at_the_recursion_limit_leaves_the_caller_intact() {
    // Recursing to every depth near the realm's limit, then dispatching:
    // where the listener can no longer be called, the dispatch reports
    // that and returns, and the deepest frame's values are intact.
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.bad = 0;
             globalThis.heard = 0;
             globalThis.t = new EventTarget();
             t.addEventListener('x', () => heard++);
             globalThis.down = function (n) {
                 if (n === 0) {
                     const a = 1, b = 2;
                     const box = [];
                     try {
                         box.push(t.dispatchEvent(new Event('x')));
                     } catch (e) {
                         if (e instanceof TypeError) bad++;
                     }
                     if (a + b !== 3 || box.length !== 1 || box[0] !== true) bad++;
                     return;
                 }
                 const keep = n;
                 down(n - 1);
                 if (keep !== n) bad++;
             };",
        );
        for n in 2030..2050 {
            page.evaluate_script(&format!("down({n});"));
            assert_eq!(
                js::eval(&mut page, "bad"),
                "0",
                "after down({n}): {:?}",
                js::errors(&page)
            );
        }
        assert_ne!(js::eval(&mut page, "heard"), "0");
        check(&mut page, "[1, 2, 3].map(x => x * 2).join()", "2,4,6");
    });
}

#[test]
fn a_late_handler_fires_rejectionhandled() {
    js::on_tab_thread(|| {
        let mut page = page();
        js::run_clean(
            &mut page,
            "globalThis.seen = [];
             addEventListener('unhandledrejection', e => {
                 seen.push('unhandled:' + e.reason);
                 e.preventDefault();
             });
             addEventListener('rejectionhandled', e => {
                 seen.push('handled:' + (e.promise === late) + ':' + e.reason);
             });
             globalThis.late = Promise.reject('r1');
             Promise.reject('r2').catch(() => {});",
        );
        check(&mut page, "seen.join()", "unhandled:r1");
        js::run_clean(&mut page, "late.catch(() => {});");
        check(&mut page, "seen.join()", "unhandled:r1,handled:true:r1");
        // Handling it again is not news.
        js::run_clean(&mut page, "late.then(() => {}, () => {});");
        check(&mut page, "seen.join()", "unhandled:r1,handled:true:r1");
    });
}

// ----- inert documents -----

#[test]
fn inert_documents_do_not_bubble_to_the_window_or_navigate() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><body><template id=t><a href='#from-template'>x</a></template></body>",
        );
        // DOM §4.5 "get the parent": a document without a browsing context
        // has no parent.
        assert_eq!(
            js::eval(
                &mut page,
                "var d = document.implementation.createHTMLDocument(''); var log = [];\
                 window.addEventListener('x', function () { log.push('window'); });\
                 d.addEventListener('x', function () { log.push('doc'); });\
                 d.body.dispatchEvent(new Event('x', {bubbles: true}));\
                 new Document().dispatchEvent(new Event('x', {bubbles: true}));\
                 log.join()"
            ),
            "doc"
        );
        // HTML §7.4 "cannot navigate": the node document is not fully
        // active (a document script created, a template's contents).
        js::run_clean(
            &mut page,
            "var d4 = document.implementation.createHTMLDocument(''); var a = d4.createElement('a');\
             a.href = '#foreign'; d4.body.appendChild(a); a.click();",
        );
        assert_eq!(page.url().to_string(), js::URL);
        js::run_clean(
            &mut page,
            "document.getElementById('t').content.querySelector('a').click();",
        );
        assert_eq!(page.url().to_string(), js::URL);
        // The page's own document still bubbles to its window, and its
        // links still navigate.
        assert_eq!(
            js::eval(
                &mut page,
                "var n = 0; window.addEventListener('y', function () { n++; });\
                 document.body.dispatchEvent(new Event('y', {bubbles: true})); String(n)"
            ),
            "1"
        );
        js::run_clean(
            &mut page,
            "var own = document.createElement('a'); own.href = '#own';\
             document.body.appendChild(own); own.click();",
        );
        assert_eq!(page.url().to_string(), format!("{}#own", js::URL));
    });
}

#[test]
fn body_handlers_of_inert_documents_do_not_touch_the_window() {
    // HTML §8.1.8.1 "determining the target of an event handler" step 3:
    // null for a body whose node document is not active, so the getter
    // returns null, the setter does nothing and the attribute change
    // steps do nothing.
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body></body>");
        assert_eq!(
            js::eval(
                &mut page,
                "var d2 = document.implementation.createHTMLDocument('');\
                 d2.body.onload = function () { };\
                 String(window.onload) + '|' + String(d2.body.onload)"
            ),
            "null|null"
        );
        js::eval(
            &mut page,
            "var d3 = document.implementation.createHTMLDocument('');\
             d3.body.setAttribute('onerror', 'window.pwned = (window.pwned || 0) + 1');\
             var t = document.createElement('template');\
             t.content.appendChild(document.createElement('body'))\
               .setAttribute('onerror', 'window.pwned = (window.pwned || 0) + 1');\
             t.content.firstChild.onfocus = function () {}; 1",
        );
        assert_eq!(
            js::eval(
                &mut page,
                "String(window.onerror) + '|' + String(window.onfocus) + '|'\
                 + String(t.content.firstChild.onfocus)"
            ),
            "null|null|null"
        );
        page.evaluate_script("throw new Error('boom')");
        assert_eq!(js::eval(&mut page, "String(window.pwned)"), "undefined");
        // Removing the inert body's attribute leaves the window's handler.
        assert_eq!(
            js::eval(
                &mut page,
                "window.onerror = function () { return true; };\
                 d3.body.removeAttribute('onerror'); typeof window.onerror"
            ),
            "function"
        );
        // The active document's body still reflects the window's handlers.
        assert_eq!(
            js::eval(
                &mut page,
                "document.body.onload = function () {};\
                 String(window.onload === document.body.onload)"
            ),
            "true"
        );
    });
}

#[test]
fn attributes_a_second_body_tag_merges_activate_event_handlers() {
    // HTML "in body" insertion mode, a `body` start tag: the parser adds
    // the new attributes to the body element, and the attribute change
    // steps (HTML §8.1.8.1) activate their handlers, even after the
    // body's handlers were looked at.
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><body onclick=\"log.push('first')\"><script>var log = [];\
             window.addEventListener('x', function () {});\
             document.body.onclick = function () { log.push('idl'); };</script><p>x</p>\
             <body onload=\"log.push('onload')\" onclick=\"log.push('ignored')\"\
              onkeydown=\"log.push('key')\">",
        );
        assert_eq!(
            js::eval(
                &mut page,
                "document.body.dispatchEvent(new Event('click'));\
                 document.body.dispatchEvent(new Event('keydown'));\
                 log.join() + '|' + (window.onload === null)"
            ),
            "onload,idl,key|false"
        );
    });
}

// ----- event handler compilation -----

#[test]
fn a_handler_set_while_its_compile_error_is_reported_survives() {
    // HTML §8.1.8.1 "getting the current value of the event handler": the
    // value is set to null before the SyntaxError is reported.
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><body><div id=d onclick='}'>x</div><script>var log = [];\
             window.onerror = function () { if (!window.once) { window.once = 1;\
               document.getElementById('d').setAttribute('onclick', 'log.push(\"new\")'); }\
               return true; };</script></body>",
        );
        assert_eq!(
            js::eval(
                &mut page,
                "var d = document.getElementById('d'); d.dispatchEvent(new Event('click'));\
                 d.dispatchEvent(new Event('click'));\
                 log.join() + '|' + d.getAttribute('onclick') + '|' + String(d.onclick === null)"
            ),
            "new|log.push(\"new\")|false"
        );
    });
}

// ----- activation -----

#[test]
fn click_builds_its_event_without_object_prototype() {
    // HTML "fire a synthetic pointer event": only bubbles, cancelable,
    // composed, the modifier keys and view are set.
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body><a id=l href='#x'>l</a></body>");
        assert_eq!(
            js::eval(
                &mut page,
                "var calls = 0;\
                 Object.defineProperty(Object.prototype, 'relatedTarget', {get: function () { calls++; return document.body; }, configurable: true});\
                 Object.defineProperty(Object.prototype, 'bubbles', {get: function () { return false; }, set: function () {}, configurable: true});\
                 Object.prototype.button = 1; Object.prototype.detail = 7; Object.prototype.clientX = 99;\
                 var seen = [];\
                 document.body.addEventListener('click', function (e) {\
                   seen.push(e.button + ':' + e.detail + ':' + e.clientX + ':' + (e.relatedTarget === null) + ':' + e.bubbles);\
                   e.preventDefault(); });\
                 document.getElementById('l').click();\
                 delete Object.prototype.relatedTarget; delete Object.prototype.bubbles;\
                 delete Object.prototype.button; delete Object.prototype.detail; delete Object.prototype.clientX;\
                 seen.join() + ' calls=' + calls"
            ),
            "0:0:0:true:true calls=0"
        );
        assert_eq!(page.url().to_string(), js::URL);
    });
}

#[test]
fn a_link_with_an_unparsable_href_is_the_activation_target() {
    // HTML §4.6.4: an `a` with an href has activation behaviour; "follow
    // the hyperlink" does nothing when the URL does not parse, and the
    // enclosing link is not followed instead.
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body><a id=o href='#outer'>o</a></body>");
        js::run_clean(
            &mut page,
            "var inner = document.createElement('a'); inner.setAttribute('href', 'http://[::1');\
             document.getElementById('o').appendChild(inner); inner.click();",
        );
        assert_eq!(page.url().to_string(), js::URL);
        // An inner element without an href leaves the outer link to follow.
        js::run_clean(
            &mut page,
            "var span = document.createElement('span');\
             document.getElementById('o').appendChild(span); span.click();",
        );
        assert_eq!(page.url().to_string(), format!("{}#outer", js::URL));
    });
}

// ----- cost -----

/// Run `setup`, then time `measured` alone (milliseconds).
fn time(page: &mut HeadlessPage, setup: &str, measured: &str) -> f64 {
    js::run_clean(page, setup);
    let start = Instant::now();
    js::run_clean(page, measured);
    start.elapsed().as_secs_f64() * 1000.0
}

#[test]
fn abort_signals_scale_linearly() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body></body>");
        let n = 40_000;
        let plain = time(
            &mut page,
            &format!(
                "var ts = []; for (var i = 0; i < {n}; i++) ts.push(new EventTarget());\
                 var f = function () {{}};"
            ),
            &format!("for (var i = 0; i < {n}; i++) ts[i].addEventListener('x', f);"),
        );
        let signalled = time(
            &mut page,
            &format!(
                "var c = new AbortController(); var ts = [];\
                 for (var i = 0; i < {n}; i++) ts.push(new EventTarget());"
            ),
            &format!(
                "for (var i = 0; i < {n}; i++) ts[i].addEventListener('x', f, {{signal: c.signal}});"
            ),
        );
        assert!(
            signalled < 4.0 * plain + 200.0,
            "{n} listeners: {signalled} ms with one signal, {plain} ms without"
        );
        let any = time(
            &mut page,
            "var ss = []; for (var i = 0; i < 65536; i++) ss.push(new AbortController().signal);",
            "AbortSignal.any(ss);",
        );
        assert!(
            any < 500.0,
            "AbortSignal.any() of 65536 signals took {any} ms"
        );
        let fan_out = time(
            &mut page,
            "var big = []; for (var i = 0; i < 2048; i++) big.push(new AbortController().signal);\
             var dep = AbortSignal.any(big); var arr = [];\
             for (var i = 0; i < 2048; i++) arr.push(dep);",
            "AbortSignal.any(arr);",
        );
        assert!(
            fan_out < 500.0,
            "AbortSignal.any() of one dependent 2048 times took {fan_out} ms"
        );
        let repeated = time(
            &mut page,
            "var sc = new AbortController(); var s = sc.signal; var keep = [];",
            "for (var i = 0; i < 40000; i++) keep.push(AbortSignal.any([s]));",
        );
        assert!(
            repeated < 2000.0,
            "40000 AbortSignal.any([s]) took {repeated} ms"
        );
        // Still correct: aborting reaches every listener's removal and
        // every dependent.
        check(
            &mut page,
            "var heard = 0; var t = new EventTarget();\
             t.addEventListener('x', function () { heard++; }, {signal: keep[123]});\
             t.dispatchEvent(new Event('x')); sc.abort('r'); t.dispatchEvent(new Event('x'));\
             var ctl = new AbortController();\
             var dep2 = AbortSignal.any([ctl.signal, AbortSignal.any([ctl.signal]), ctl.signal]);\
             ctl.abort('why');\
             [heard, keep[0].aborted, keep[39999].reason, dep2.aborted, dep2.reason].join()",
            "1,true,r,true,why",
        );
    });
}

#[test]
fn dispatch_through_a_deep_tree_scales_linearly() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body></body>");
        let ms = time(
            &mut page,
            "var leaf = document.createElement('i'); var c = leaf;\
             for (var i = 0; i < 40000; i++) {\
               var p = document.createElement('b'); p.appendChild(c); c = p; }",
            "leaf.dispatchEvent(new Event('x'));\
             leaf.dispatchEvent(new Event('x', {bubbles: true}));\
             leaf.click();",
        );
        assert!(
            ms < 2000.0,
            "three dispatches through 40000 ancestors took {ms} ms"
        );
        // The target is still right at every step of the path.
        check(
            &mut page,
            "var wrong = 0; c.addEventListener('x', function (e) { if (e.target !== leaf) wrong++; }, true);\
             c.addEventListener('x', function (e) { if (e.target !== leaf) wrong++; });\
             leaf.dispatchEvent(new Event('x', {bubbles: true})); String(wrong)",
            "0",
        );
    });
}
