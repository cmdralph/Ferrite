//! `MutationObserver` and `MutationRecord` (DOM §4.3): the options matrix,
//! the records every mutating method queues, transient registered
//! observers, delivery order against promises and callbacks, `takeRecords`,
//! `disconnect`, parser insertions, and what a document without observers
//! costs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod js;

use ferrite_engine::HeadlessPage;

/// Helpers every test page defines: `watch(target, init)` observes with a
/// callback that logs one line per record, `nm` names a node.
const PRELUDE: &str = r#"
window.log = [];
window.nm = n => n === null ? 'null'
    : n.nodeType === 1 ? n.localName + (n.id ? '#' + n.id : '')
    : n.nodeType === 3 ? '"' + n.data + '"'
    : n.nodeType === 8 ? '<!--' + n.data + '-->'
    : n.nodeName;
window.nl = l => '[' + Array.from(l, nm).join(',') + ']';
window.desc = r => {
    // Text targets are named by kind: their data has moved on by delivery.
    let s = r.type + ' ' + (r.target.nodeType === 3 ? '#text' : r.target.nodeType === 8 ? '#comment' : nm(r.target));
    if (r.type === 'childList') {
        s += ' +' + nl(r.addedNodes) + ' -' + nl(r.removedNodes)
            + ' p=' + nm(r.previousSibling) + ' n=' + nm(r.nextSibling);
    } else if (r.type === 'attributes') {
        s += ' ' + r.attributeName + ' ns=' + r.attributeNamespace + ' old=' + r.oldValue;
    } else {
        s += ' old=' + r.oldValue;
    }
    return s;
};
window.watch = (target, init) => {
    const mo = new MutationObserver(rs => rs.forEach(r => log.push(desc(r))));
    mo.observe(target, init);
    return mo;
};
window.A = document.getElementById('a');
window.B = document.getElementById('b');
"#;

const DOC: &str =
    "<!doctype html><div id=a class=c><p id=b>x</p><i id=i>y</i></div><span id=s></span>";

fn page(html: &str) -> HeadlessPage {
    let mut page = js::page(html);
    page.evaluate_script(PRELUDE);
    page
}

/// Run `script` on a fresh page (after the prelude) and return the log
/// once its microtask checkpoint has delivered everything.
fn run(html: &str, script: &str) -> Vec<String> {
    let html = html.to_string();
    let script = script.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    js::on_tab_thread(move || {
        let mut page = page(&html);
        js::run_clean(&mut page, &script);
        tx.send(js::eval(&mut page, "log.join('\\n')")).unwrap();
    });
    let text = rx.recv().unwrap();
    if text.is_empty() {
        Vec::new()
    } else {
        text.lines().map(str::to_string).collect()
    }
}

fn lines(expected: &[&str]) -> Vec<String> {
    expected.iter().map(|s| s.to_string()).collect()
}

// ----------------------------------------------------------------------
// The interfaces and observe() validation
// ----------------------------------------------------------------------

#[test]
fn interfaces_and_constructor() {
    js::on_tab_thread(|| {
        let mut p = page(DOC);
        assert_eq!(
            js::eval(
                &mut p,
                "[typeof MutationObserver, typeof MutationRecord, MutationObserver.length, \
                 Object.keys(MutationObserver.prototype).join(), \
                 Object.prototype.toString.call(new MutationObserver(() => {}))].join('|')"
            ),
            "function|function|1|observe,disconnect,takeRecords|[object MutationObserver]"
        );
        let throws = |p: &mut HeadlessPage, src: &str| {
            js::eval(
                p,
                &format!("try {{ {src}; 'no' }} catch (e) {{ e.constructor.name }}"),
            )
        };
        assert_eq!(throws(&mut p, "MutationObserver(() => {})"), "TypeError");
        assert_eq!(throws(&mut p, "new MutationObserver()"), "TypeError");
        assert_eq!(throws(&mut p, "new MutationObserver({})"), "TypeError");
        assert_eq!(throws(&mut p, "new MutationObserver(1)"), "TypeError");
        assert_eq!(throws(&mut p, "new MutationRecord()"), "TypeError");
        // Brand checks.
        assert_eq!(
            throws(
                &mut p,
                "MutationObserver.prototype.observe.call({}, A, {childList: true})"
            ),
            "TypeError"
        );
        assert_eq!(
            throws(&mut p, "MutationObserver.prototype.takeRecords.call({})"),
            "TypeError"
        );
        // Subclasses get their prototype.
        assert_eq!(
            js::eval(
                &mut p,
                "class M extends MutationObserver {}; (new M(() => {})) instanceof M"
            ),
            "true"
        );
    });
}

#[test]
fn observe_validates_its_arguments_and_options() {
    js::on_tab_thread(|| {
        let mut p = page(DOC);
        js::run_clean(&mut p, "window.mo = new MutationObserver(() => {});");
        let result = |p: &mut HeadlessPage, src: &str| {
            js::eval(
                p,
                &format!("try {{ mo.observe({src}); 'ok' }} catch (e) {{ e.constructor.name }}"),
            )
        };
        assert_eq!(result(&mut p, ""), "TypeError");
        assert_eq!(result(&mut p, "A"), "TypeError");
        assert_eq!(result(&mut p, "A, {}"), "TypeError");
        assert_eq!(result(&mut p, "{}, {childList: true}"), "TypeError");
        assert_eq!(result(&mut p, "null, {childList: true}"), "TypeError");
        assert_eq!(result(&mut p, "A, {childList: false}"), "TypeError");
        assert_eq!(result(&mut p, "A, {subtree: true}"), "TypeError");
        assert_eq!(result(&mut p, "A, {childList: true}"), "ok");
        assert_eq!(result(&mut p, "A, {attributes: true}"), "ok");
        assert_eq!(result(&mut p, "A, {characterData: true}"), "ok");
        // attributeOldValue and attributeFilter imply attributes: true.
        assert_eq!(result(&mut p, "A, {attributeOldValue: true}"), "ok");
        assert_eq!(result(&mut p, "A, {attributeFilter: ['x']}"), "ok");
        assert_eq!(result(&mut p, "A, {characterDataOldValue: true}"), "ok");
        // Unless attributes (characterData) is explicitly false.
        assert_eq!(
            result(&mut p, "A, {attributeOldValue: true, attributes: false}"),
            "TypeError"
        );
        assert_eq!(
            result(
                &mut p,
                "A, {attributeFilter: [], attributes: false, childList: true}"
            ),
            "TypeError"
        );
        assert_eq!(
            result(
                &mut p,
                "A, {attributeOldValue: false, attributes: false, childList: true}"
            ),
            "ok"
        );
        assert_eq!(
            result(
                &mut p,
                "A, {characterDataOldValue: true, characterData: false}"
            ),
            "TypeError"
        );
        assert_eq!(
            result(
                &mut p,
                "A, {characterDataOldValue: true, characterData: false, childList: true}"
            ),
            "TypeError"
        );
        // Dictionary conversion: a non-iterable filter, a throwing getter.
        assert_eq!(result(&mut p, "A, {attributeFilter: 1}"), "TypeError");
        assert_eq!(
            result(&mut p, "A, {get childList() { throw new RangeError() }}"),
            "RangeError"
        );
        assert_eq!(result(&mut p, "A, 1"), "TypeError");
        assert_eq!(result(&mut p, "A, undefined"), "TypeError");
        assert_eq!(result(&mut p, "A, null"), "TypeError");
        // Members are read in lexicographic order.
        assert_eq!(
            js::eval(
                &mut p,
                "const seen = []; const init = {}; \
                 for (const k of ['subtree','childList','characterDataOldValue','characterData',\
                                  'attributes','attributeOldValue','attributeFilter']) \
                     Object.defineProperty(init, k, {get() { seen.push(k); }}); \
                 try { mo.observe(A, init) } catch (e) {} seen.join()"
            ),
            "attributeFilter,attributeOldValue,attributes,characterData,characterDataOldValue,\
             childList,subtree"
        );
    });
}

// ----------------------------------------------------------------------
// attributes
// ----------------------------------------------------------------------

#[test]
fn attribute_records_through_every_path() {
    let got = run(
        DOC,
        "watch(A, {attributes: true, attributeOldValue: true}); \
         A.setAttribute('x', '1'); \
         A.setAttribute('x', '2'); \
         A.removeAttribute('x'); \
         A.removeAttribute('x'); \
         A.id = 'a'; \
         A.className = 'd'; \
         A.title = 't'; \
         A.hidden = true; \
         A.setAttributeNS('urn:x', 'p:y', '1'); \
         A.removeAttributeNS('urn:x', 'y'); \
         A.toggleAttribute('z'); \
         A.toggleAttribute('z'); \
         A.toggleAttribute('z', true); \
         A.toggleAttribute('z', true);",
    );
    assert_eq!(
        got,
        lines(&[
            "attributes div#a x ns=null old=null",
            "attributes div#a x ns=null old=1",
            "attributes div#a x ns=null old=2",
            "attributes div#a id ns=null old=a",
            "attributes div#a class ns=null old=c",
            "attributes div#a title ns=null old=null",
            "attributes div#a hidden ns=null old=null",
            "attributes div#a y ns=urn:x old=null",
            "attributes div#a y ns=urn:x old=1",
            "attributes div#a z ns=null old=null",
            "attributes div#a z ns=null old=",
            "attributes div#a z ns=null old=null",
            // A no-op `toggleAttribute('z', true)` still "sets" nothing: the
            // attribute exists, so no record.
        ])
    );
}

#[test]
fn attribute_records_through_classlist_dataset_style_and_attr_nodes() {
    let got = run(
        DOC,
        "watch(A, {attributes: true, attributeOldValue: true}); \
         A.classList.add('e'); \
         A.classList.remove('c'); \
         A.classList.toggle('f'); \
         A.classList.replace('e', 'g'); \
         A.dataset.k = 'v'; \
         delete A.dataset.k; \
         const at = document.createAttribute('q'); at.value = '1'; \
         A.setAttributeNode(at); \
         at.value = '2'; \
         A.attributes.removeNamedItem('q'); \
         A.setAttribute('class', 'z');",
    );
    assert_eq!(
        got,
        lines(&[
            "attributes div#a class ns=null old=c",
            "attributes div#a class ns=null old=c e",
            "attributes div#a class ns=null old=e",
            "attributes div#a class ns=null old=e f",
            "attributes div#a data-k ns=null old=null",
            "attributes div#a data-k ns=null old=v",
            "attributes div#a q ns=null old=null",
            "attributes div#a q ns=null old=1",
            "attributes div#a q ns=null old=2",
            "attributes div#a class ns=null old=g f",
        ])
    );
}

#[test]
fn attribute_options_select_records() {
    // Without attributeOldValue the old value is null; the filter keeps
    // only the listed local names in the null namespace.
    let got = run(
        DOC,
        "watch(A, {attributeFilter: ['x', 'y']}); \
         A.setAttribute('x', '1'); \
         A.setAttribute('w', '1'); \
         A.setAttribute('y', '1'); \
         A.setAttributeNS('urn:q', 'y', '1');",
    );
    assert_eq!(
        got,
        lines(&[
            "attributes div#a x ns=null old=null",
            "attributes div#a y ns=null old=null",
        ])
    );
    // Other kinds of mutation do not reach an attributes-only observer.
    let got = run(
        DOC,
        "watch(A, {attributes: true}); A.appendChild(document.createElement('u')); \
         B.firstChild.data = 'z'; B.setAttribute('k', 'v'); A.setAttribute('k', 'v');",
    );
    assert_eq!(got, lines(&["attributes div#a k ns=null old=null"]));
}

#[test]
fn subtree_selects_descendants() {
    let got = run(
        DOC,
        "watch(A, {attributes: true}); B.setAttribute('k', 'v'); A.setAttribute('k', 'v');",
    );
    assert_eq!(got, lines(&["attributes div#a k ns=null old=null"]));
    let got = run(
        DOC,
        "watch(A, {attributes: true, subtree: true}); B.setAttribute('k', 'v'); \
         document.getElementById('s').setAttribute('k', 'v'); A.setAttribute('k', 'v');",
    );
    assert_eq!(
        got,
        lines(&[
            "attributes p#b k ns=null old=null",
            "attributes div#a k ns=null old=null",
        ])
    );
}

// ----------------------------------------------------------------------
// characterData
// ----------------------------------------------------------------------

#[test]
fn character_data_records_one_per_change() {
    let got = run(
        DOC,
        "const t = B.firstChild; \
         watch(t, {characterData: true, characterDataOldValue: true}); \
         t.data = 'ab'; \
         t.appendData('c'); \
         t.appendData('d'); \
         t.insertData(1, '-'); \
         t.deleteData(0, 1); \
         t.replaceData(0, 1, 'ZZ'); \
         t.nodeValue = 'n'; \
         t.textContent = 'tc'; \
         t.data = 'tc';",
    );
    assert_eq!(
        got,
        lines(&[
            "characterData #text old=x",
            "characterData #text old=ab",
            "characterData #text old=abc",
            "characterData #text old=abcd",
            "characterData #text old=a-bcd",
            "characterData #text old=-bcd",
            "characterData #text old=ZZbcd",
            "characterData #text old=n",
            "characterData #text old=tc",
        ])
    );
}

#[test]
fn character_data_without_old_value_and_for_comments() {
    let got = run(
        DOC,
        "const c = document.createComment('c1'); B.appendChild(c); \
         watch(B, {characterData: true, subtree: true}); \
         c.data = 'c2'; B.firstChild.data = 'q'; A.setAttribute('x', 'y');",
    );
    assert_eq!(
        got,
        lines(&[
            "characterData #comment old=null",
            "characterData #text old=null"
        ])
    );
}

#[test]
fn split_text_and_normalize() {
    let got = run(
        DOC,
        "const t = B.firstChild; t.data = 'abcd'; \
         watch(B, {childList: true, subtree: true, characterData: true, characterDataOldValue: true}); \
         const u = t.splitText(2); \
         B.normalize();",
    );
    assert_eq!(
        got,
        lines(&[
            // Printed when delivered, after `normalize()` merged the halves.
            "childList p#b +[\"cd\"] -[] p=\"abcd\" n=null",
            "characterData #text old=abcd",
            "characterData #text old=ab",
            "childList p#b +[] -[\"cd\"] p=\"abcd\" n=null",
        ])
    );
}

#[test]
fn normalize_removes_empty_text_nodes() {
    let got = run(
        DOC,
        "B.appendChild(document.createTextNode('')); \
         watch(B, {childList: true}); B.normalize();",
    );
    assert_eq!(got, lines(&["childList p#b +[] -[\"\"] p=\"x\" n=null"]));
}

// ----------------------------------------------------------------------
// childList
// ----------------------------------------------------------------------

#[test]
fn child_list_records_of_the_tree_methods() {
    let got = run(
        DOC,
        "watch(A, {childList: true}); \
         const u = document.createElement('u'); u.id = 'u'; \
         const v = document.createElement('v'); v.id = 'v'; \
         A.appendChild(u); \
         A.insertBefore(v, B); \
         A.removeChild(u); \
         A.replaceChild(u, v); \
         A.insertBefore(u, null); \
         B.remove();",
    );
    assert_eq!(
        got,
        lines(&[
            "childList div#a +[u#u] -[] p=i#i n=null",
            "childList div#a +[v#v] -[] p=null n=p#b",
            "childList div#a +[] -[u#u] p=i#i n=null",
            "childList div#a +[u#u] -[v#v] p=null n=p#b",
            // Moving u: removed from its old position, then added.
            "childList div#a +[] -[u#u] p=null n=p#b",
            "childList div#a +[u#u] -[] p=i#i n=null",
            "childList div#a +[] -[p#b] p=null n=i#i",
        ])
    );
}

#[test]
fn child_list_records_of_the_parent_node_and_child_node_mixins() {
    let got = run(
        DOC,
        "watch(A, {childList: true}); \
         A.append('t1', document.createElement('e1'), 't2'); \
         A.prepend(document.createElement('e2'), 't3'); \
         B.before('bf'); \
         B.after(document.createElement('af')); \
         B.replaceWith('rw1', 'rw2'); \
         A.append();",
    );
    assert_eq!(
        got,
        lines(&[
            "childList div#a +[\"t1\",e1,\"t2\"] -[] p=i#i n=null",
            "childList div#a +[e2,\"t3\"] -[] p=null n=p#b",
            "childList div#a +[\"bf\"] -[] p=\"t3\" n=p#b",
            "childList div#a +[af] -[] p=p#b n=i#i",
            "childList div#a +[\"rw1\",\"rw2\"] -[p#b] p=\"bf\" n=af",
        ])
    );
}

#[test]
fn replace_children_inner_html_and_text_content_make_one_record() {
    let got = run(
        DOC,
        "watch(A, {childList: true}); \
         const old = Array.from(A.childNodes, nm).join(); log.push('was ' + old); \
         A.replaceChildren(document.createElement('r1'), 'r2'); \
         A.innerHTML = '<m1></m1><m2></m2>text'; \
         A.textContent = 'plain'; \
         A.textContent = ''; \
         A.textContent = ''; \
         A.innerHTML = '';",
    );
    assert_eq!(
        got,
        lines(&[
            "was p#b,i#i",
            "childList div#a +[r1,\"r2\"] -[p#b,i#i] p=null n=null",
            "childList div#a +[m1,m2,\"text\"] -[r1,\"r2\"] p=null n=null",
            "childList div#a +[\"plain\"] -[m1,m2,\"text\"] p=null n=null",
            "childList div#a +[] -[\"plain\"] p=null n=null",
        ])
    );
}

#[test]
fn insert_adjacent_and_fragments() {
    let got = run(
        DOC,
        "watch(A, {childList: true, subtree: true}); \
         B.insertAdjacentHTML('beforebegin', '<h1></h1><h2></h2>'); \
         B.insertAdjacentElement('afterend', document.createElement('h3')); \
         B.insertAdjacentText('afterbegin', 'T'); \
         B.insertAdjacentHTML('beforeend', '<h4></h4>'); \
         const f = document.createDocumentFragment(); \
         f.append(document.createElement('f1'), document.createElement('f2')); \
         A.appendChild(f);",
    );
    assert_eq!(
        got,
        lines(&[
            "childList div#a +[h1,h2] -[] p=null n=p#b",
            "childList div#a +[h3] -[] p=p#b n=i#i",
            "childList p#b +[\"T\"] -[] p=null n=\"x\"",
            "childList p#b +[h4] -[] p=\"x\" n=null",
            "childList div#a +[f1,f2] -[] p=i#i n=null",
        ])
    );
}

#[test]
fn fragment_children_are_removed_from_the_fragment_first() {
    let got = run(
        DOC,
        "const f = document.createDocumentFragment(); \
         f.append(document.createElement('f1'), document.createElement('f2')); \
         watch(f, {childList: true}); watch(A, {childList: true}); \
         A.insertBefore(f, B);",
    );
    assert_eq!(
        got,
        lines(&[
            "childList #document-fragment +[] -[f1,f2] p=null n=null",
            "childList div#a +[f1,f2] -[] p=null n=p#b",
        ])
    );
}

#[test]
fn moving_a_node_records_its_removal_from_the_old_parent() {
    let got = run(
        DOC,
        "const s = document.getElementById('s'); \
         watch(A, {childList: true}); watch(s, {childList: true}); \
         s.appendChild(B); \
         A.appendChild(s.firstChild);",
    );
    // Observers are notified in creation order: A's observer first.
    assert_eq!(
        got,
        lines(&[
            "childList div#a +[] -[p#b] p=null n=i#i",
            "childList div#a +[p#b] -[] p=i#i n=null",
            "childList span#s +[p#b] -[] p=null n=null",
            "childList span#s +[] -[p#b] p=null n=null",
        ])
    );
}

#[test]
fn adopt_node_and_node_replacement_across_documents() {
    let got = run(
        DOC,
        "const d2 = document.implementation.createHTMLDocument(''); \
         watch(A, {childList: true}); \
         d2.adoptNode(B); \
         A.appendChild(d2.createElement('n')); \
         A.append(d2.importNode(document.getElementById('i'), true));",
    );
    assert_eq!(
        got,
        lines(&[
            "childList div#a +[] -[p#b] p=null n=i#i",
            "childList div#a +[n] -[] p=i#i n=null",
            "childList div#a +[i#i] -[] p=n n=null",
        ])
    );
}

#[test]
fn child_list_without_subtree_ignores_deeper_changes() {
    let got = run(
        DOC,
        "watch(A, {childList: true}); B.appendChild(document.createElement('deep')); \
         A.appendChild(document.createElement('shallow'));",
    );
    assert_eq!(got, lines(&["childList div#a +[shallow] -[] p=i#i n=null"]));
}

#[test]
fn records_are_snapshots_with_static_node_lists() {
    js::on_tab_thread(|| {
        let mut p = page(DOC);
        js::run_clean(
            &mut p,
            "window.saved = []; \
             const mo = new MutationObserver(rs => saved.push(...rs)); \
             mo.observe(A, {childList: true}); \
             A.appendChild(document.createElement('u')); \
             A.appendChild(document.createElement('v'));",
        );
        assert_eq!(
            js::eval(
                &mut p,
                "const r = saved[0]; \
                 [saved.length, r.addedNodes === r.addedNodes, r.removedNodes === r.removedNodes, \
                  r.addedNodes.length, r.addedNodes[0].localName, r.target === A, \
                  r.addedNodes instanceof NodeList, r instanceof MutationRecord, \
                  String(r.attributeName), String(r.attributeNamespace), String(r.oldValue), \
                  Object.prototype.toString.call(r), \
                  A.childNodes.length].join()"
            ),
            "2,true,true,1,u,true,true,true,null,null,null,[object MutationRecord],4"
        );
        // The attributes are read-only accessors on the prototype.
        assert_eq!(
            js::eval(
                &mut p,
                "const d = Object.getOwnPropertyDescriptor(MutationRecord.prototype, 'type'); \
                 [typeof d.get, d.set, Object.keys(MutationRecord.prototype).join()].join('|')"
            ),
            "function||type,target,addedNodes,removedNodes,previousSibling,nextSibling,\
             attributeName,attributeNamespace,oldValue"
        );
        assert_eq!(
            js::eval(
                &mut p,
                "try { MutationRecord.prototype.type } catch (e) { e.constructor.name }"
            ),
            "TypeError"
        );
    });
}

// ----------------------------------------------------------------------
// Registration semantics
// ----------------------------------------------------------------------

#[test]
fn reobserving_replaces_the_options() {
    let got = run(
        DOC,
        "const mo = watch(A, {attributes: true}); \
         mo.observe(A, {childList: true}); \
         A.setAttribute('k', 'v'); A.appendChild(document.createElement('u'));",
    );
    assert_eq!(got, lines(&["childList div#a +[u] -[] p=i#i n=null"]));
}

#[test]
fn one_observer_on_nested_nodes_gets_one_record() {
    let got = run(
        DOC,
        "const mo = new MutationObserver(rs => rs.forEach(r => log.push(desc(r)))); \
         mo.observe(A, {attributes: true, subtree: true}); \
         mo.observe(B, {attributes: true, attributeOldValue: true}); \
         B.setAttribute('k', 'v'); B.setAttribute('k', 'w');",
    );
    // Both registrations select the record: one record, old value because
    // one of them asked.
    assert_eq!(
        got,
        lines(&[
            "attributes p#b k ns=null old=null",
            "attributes p#b k ns=null old=v",
        ])
    );
}

#[test]
fn old_values_only_for_observers_that_asked() {
    let got = run(
        DOC,
        "const m1 = new MutationObserver(rs => log.push('1:' + desc(rs[1]))); \
         const m2 = new MutationObserver(rs => log.push('2:' + desc(rs[1]))); \
         m1.observe(A, {attributes: true}); m2.observe(A, {attributes: true, attributeOldValue: true}); \
         A.setAttribute('k', 'v'); A.setAttribute('k', 'w');",
    );
    assert_eq!(
        got,
        lines(&[
            "1:attributes div#a k ns=null old=null",
            "2:attributes div#a k ns=null old=v",
        ])
    );
}

#[test]
fn observers_are_notified_in_creation_order() {
    let got = run(
        DOC,
        "const m1 = new MutationObserver(() => log.push('m1')); \
         const m2 = new MutationObserver(() => log.push('m2')); \
         const m3 = new MutationObserver(() => log.push('m3')); \
         m3.observe(A, {attributes: true}); m1.observe(A, {attributes: true}); \
         m2.observe(A, {attributes: true}); \
         A.setAttribute('k', 'v');",
    );
    assert_eq!(got, lines(&["m1", "m2", "m3"]));
}

#[test]
fn callback_gets_the_records_and_the_observer() {
    let got = run(
        DOC,
        "const mo = new MutationObserver(function (rs, o) { \
             log.push([this === mo, o === mo, Array.isArray(rs), rs.length, arguments.length].join()); }); \
         mo.observe(A, {attributes: true}); A.setAttribute('a', '1'); A.setAttribute('b', '2');",
    );
    assert_eq!(got, lines(&["true,true,true,2,2"]));
}

// ----------------------------------------------------------------------
// Transient registered observers
// ----------------------------------------------------------------------

#[test]
fn removed_subtrees_stay_observed_until_the_notification() {
    let got = run(
        DOC,
        "watch(A, {attributes: true, subtree: true, childList: true}); \
         A.removeChild(B); \
         B.setAttribute('k', 'gone'); \
         B.appendChild(document.createElement('deep')); \
         Promise.resolve().then(() => { B.setAttribute('k', 'late'); log.push('after'); });",
    );
    // The change made before the notification reaches the transient
    // observer; the one after does not. (The promise job runs after the
    // notification microtask, which was queued first.)
    assert_eq!(
        got,
        lines(&[
            "childList div#a +[] -[p#b] p=null n=i#i",
            "attributes p#b k ns=null old=null",
            "childList p#b +[deep] -[] p=\"x\" n=null",
            "after",
        ])
    );
}

#[test]
fn transient_observers_cover_descendants_of_the_removed_node() {
    let got = run(
        "<!doctype html><div id=a><div id=b><p id=c></p></div></div>",
        "const C = document.getElementById('c'); \
         watch(A, {attributes: true, subtree: true}); \
         B.remove(); C.setAttribute('k', 'v');",
    );
    assert_eq!(got, lines(&["attributes p#c k ns=null old=null"]));
}

#[test]
fn transient_observers_require_subtree() {
    let got = run(
        DOC,
        "watch(A, {attributes: true}); A.removeChild(B); B.setAttribute('k', 'v');",
    );
    assert_eq!(got, Vec::<String>::new());
}

#[test]
fn replace_children_and_inner_html_leave_transient_observers() {
    let got = run(
        DOC,
        "watch(A, {attributes: true, subtree: true}); \
         const old = B; A.innerHTML = '<em></em>'; old.setAttribute('k', 'v'); \
         A.replaceChildren(); A.firstChild;",
    );
    assert_eq!(got, lines(&["attributes p#b k ns=null old=null"]));
}

#[test]
fn reinserting_a_removed_node_keeps_one_record_per_change() {
    let got = run(
        DOC,
        "watch(A, {attributes: true, subtree: true}); \
         for (let i = 0; i < 3; i++) { A.removeChild(B); A.appendChild(B); } \
         B.setAttribute('k', 'v');",
    );
    assert_eq!(got, lines(&["attributes p#b k ns=null old=null"]));
}

// ----------------------------------------------------------------------
// takeRecords and disconnect
// ----------------------------------------------------------------------

#[test]
fn take_records_empties_the_queue() {
    let got = run(
        DOC,
        "const mo = watch(A, {attributes: true, attributeOldValue: true}); \
         A.setAttribute('k', 'v'); A.setAttribute('k', 'w'); \
         const taken = mo.takeRecords(); \
         log.push('taken ' + taken.map(desc).join(' ; ')); \
         log.push('again ' + mo.takeRecords().length); \
         A.setAttribute('k', 'x');",
    );
    assert_eq!(
        got,
        lines(&[
            "taken attributes div#a k ns=null old=null ; attributes div#a k ns=null old=v",
            "again 0",
            "attributes div#a k ns=null old=w",
        ])
    );
}

#[test]
fn take_records_does_not_call_the_callback_and_works_unobserved() {
    let got = run(
        DOC,
        "const mo = new MutationObserver(() => log.push('called')); \
         log.push(String(mo.takeRecords().length)); \
         mo.observe(A, {attributes: true}); A.setAttribute('k', 'v'); \
         log.push(String(mo.takeRecords().length));",
    );
    assert_eq!(got, lines(&["0", "1"]));
}

#[test]
fn disconnect_drops_queued_records_and_stops_observing() {
    let got = run(
        DOC,
        "const mo = watch(A, {attributes: true, subtree: true}); \
         A.setAttribute('k', 'v'); mo.disconnect(); \
         A.setAttribute('k', 'w'); \
         log.push('records ' + mo.takeRecords().length); \
         mo.observe(A, {attributes: true}); A.setAttribute('k', 'x');",
    );
    assert_eq!(
        got,
        lines(&["records 0", "attributes div#a k ns=null old=null"])
    );
}

#[test]
fn disconnect_drops_transient_observers() {
    let got = run(
        DOC,
        "const mo = watch(A, {attributes: true, subtree: true}); \
         A.removeChild(B); mo.disconnect(); B.setAttribute('k', 'v'); \
         log.push('records ' + mo.takeRecords().length);",
    );
    assert_eq!(got, lines(&["records 0"]));
}

#[test]
fn disconnect_during_a_callback() {
    // An observer disconnecting another one that is still to be notified:
    // the second gets nothing. Disconnecting itself: records queued by its
    // own callback are dropped.
    let got = run(
        DOC,
        "let m2; \
         const m1 = new MutationObserver(() => { log.push('m1'); m2.disconnect(); }); \
         m2 = new MutationObserver(() => log.push('m2')); \
         const m3 = new MutationObserver(() => { log.push('m3'); A.setAttribute('z', '1'); m3.disconnect(); }); \
         m1.observe(A, {attributes: true}); m2.observe(A, {attributes: true}); \
         m3.observe(A, {attributes: true}); \
         A.setAttribute('k', 'v'); log.push('end');",
    );
    // m3's change queued a record for m1, which is delivered again.
    assert_eq!(got, lines(&["end", "m1", "m3", "m1"]));
}

// ----------------------------------------------------------------------
// Delivery: microtask order, nested notifications, exceptions
// ----------------------------------------------------------------------

#[test]
fn delivery_is_a_microtask_ordered_with_promise_jobs() {
    let got = run(
        DOC,
        "Promise.resolve().then(() => log.push('p1')); \
         watch(A, {attributes: true}).__x = 1; \
         A.setAttribute('k', 'v'); \
         Promise.resolve().then(() => log.push('p2')); \
         queueMicrotask(() => log.push('q')); \
         log.push('sync');",
    );
    // The observer microtask is queued by the first record, after `p1`
    // and before `p2`.
    assert_eq!(
        got,
        lines(&[
            "sync",
            "p1",
            "attributes div#a k ns=null old=null",
            "p2",
            "q"
        ])
    );
}

#[test]
fn delivery_waits_for_the_script_and_batches_records() {
    js::on_tab_thread(|| {
        let mut p = page(DOC);
        js::run_clean(
            &mut p,
            "window.batches = []; \
             const mo = new MutationObserver(rs => batches.push(rs.length)); \
             mo.observe(A, {attributes: true}); \
             for (let i = 0; i < 5; i++) A.setAttribute('k', i); \
             batches.push('sync');",
        );
        js::run_clean(&mut p, "A.setAttribute('k', 'again');");
        assert_eq!(js::eval(&mut p, "batches.join()"), "sync,5,1");
    });
}

#[test]
fn records_made_by_a_callback_come_in_a_new_microtask_of_the_same_checkpoint() {
    let got = run(
        DOC,
        "let n = 0; \
         const mo = new MutationObserver(rs => { \
             log.push('cb' + n + ' ' + rs.length); \
             Promise.resolve().then(() => log.push('promise in cb' + n)); \
             if (n++ < 2) A.setAttribute('k', n); }); \
         mo.observe(A, {attributes: true}); \
         A.setAttribute('k', 'v'); \
         Promise.resolve().then(() => log.push('early promise'));",
    );
    assert_eq!(
        got,
        lines(&[
            "cb0 1",
            "early promise",
            "promise in cb1",
            "cb1 1",
            "promise in cb2",
            "cb2 1",
            "promise in cb3",
        ])
    );
}

#[test]
fn exceptions_are_reported_and_other_observers_still_run() {
    js::on_tab_thread(|| {
        let mut p = page(DOC);
        js::run_clean(
            &mut p,
            "window.heard = []; \
             window.onerror = (m) => { heard.push(String(m)); return true; }; \
             const m1 = new MutationObserver(() => { throw new RangeError('boom'); }); \
             const m2 = new MutationObserver(() => log.push('m2')); \
             m1.observe(A, {attributes: true}); m2.observe(A, {attributes: true}); \
             A.setAttribute('k', 'v');",
        );
        assert_eq!(js::eval(&mut p, "log.join()"), "m2");
        assert_eq!(
            js::eval(&mut p, "heard.join()"),
            "Uncaught RangeError: boom"
        );
        // The observer keeps working.
        js::run_clean(&mut p, "A.setAttribute('k', 'w');");
        assert_eq!(js::eval(&mut p, "log.join()"), "m2,m2");
        assert_eq!(js::eval(&mut p, "heard.length"), "2");
    });
}

#[test]
fn mutations_from_event_listeners_and_timers_are_delivered() {
    js::on_tab_thread(|| {
        let mut p = page(DOC);
        p.enable_virtual_time();
        js::run_clean(
            &mut p,
            "watch(A, {attributes: true}); \
             setTimeout(() => A.setAttribute('t', '1'), 10); \
             A.addEventListener('x', () => A.setAttribute('e', '1')); \
             A.dispatchEvent(new Event('x'));",
        );
        assert_eq!(
            js::eval(&mut p, "log.join('|')"),
            "attributes div#a e ns=null old=null"
        );
        p.advance_time(std::time::Duration::from_millis(10));
        assert_eq!(
            js::eval(&mut p, "log.join('|')"),
            "attributes div#a e ns=null old=null|attributes div#a t ns=null old=null"
        );
    });
}

// ----------------------------------------------------------------------
// Parser insertions and other documents
// ----------------------------------------------------------------------

#[test]
fn parser_insertions_are_observed_by_an_earlier_script() {
    js::on_tab_thread(|| {
        let mut p = js::scripted_page();
        p.load_html(
            "<!doctype html><html><body>\
             <script>window.log = []; window.seen = []; \
               new MutationObserver(rs => rs.forEach(r => seen.push(r.type + ':' + \
                 Array.from(r.addedNodes, n => n.nodeName).join('+') + '@' + r.target.nodeName))) \
               .observe(document, {childList: true, subtree: true, characterData: true});</script>\
             <div id=late><b>bold</b></div>text<!--c-->\
             </body></html>",
            js::URL,
        );
        let seen = js::eval(&mut p, "seen.join(' ')");
        assert!(
            seen.contains("childList:DIV@BODY") && seen.contains("childList:B@DIV"),
            "{seen}"
        );
        assert!(seen.contains("childList:#text@B"), "{seen}");
        assert!(seen.contains("childList:#comment@BODY"), "{seen}");
    });
}

/// The log of a page that loaded `html`.
fn parsed_log(html: &str) -> String {
    let html = html.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    js::on_tab_thread(move || {
        let mut p = js::scripted_page();
        p.load_html(&html, js::URL);
        tx.send(js::eval(&mut p, "log.join('|')")).unwrap();
    });
    rx.recv().unwrap()
}

const WATCH_BODY: &str = "window.log = []; \
     new MutationObserver(r => log.push('mo' + r.length)).observe(document.body, {childList: true});";

#[test]
fn parser_insertions_are_delivered_before_the_next_script_runs() {
    // HTML §13.2.6.4.8, `</script>`: a microtask checkpoint comes first
    // (the stack is empty), delivering the div and the script element.
    let got = parsed_log(&format!(
        "<!doctype html><body><script>{WATCH_BODY}</script><div></div>\
         <script>log.push('s2');</script>"
    ));
    assert_eq!(got, "mo2|s2");
}

#[test]
fn parser_insertions_are_delivered_before_a_blocking_external_script_is_fetched() {
    let server = common::Server::start(|req| match req.path.as_str() {
        "/" => common::Resp::html(&format!(
            "<!doctype html><body><script>{WATCH_BODY}</script><div></div>\
             <script src=/slow.js></script>"
        )),
        "/slow.js" => common::Resp::new(200, "text/javascript", "log.push('slow');")
            .delay(std::time::Duration::from_millis(300)),
        _ => common::Resp::not_found(),
    });
    let url = server.url("/");
    let (tx, rx) = std::sync::mpsc::channel();
    js::on_tab_thread(move || {
        let mut p = ferrite_engine::HeadlessPage::new(
            std::sync::Arc::new(ferrite_gfx::test_font::AhemFont),
            Some(common::net()),
            ferrite_gfx::Size::new(800.0, 600.0),
        );
        p.set_script_engine(Some(std::sync::Arc::new(ferrite_script::BoaEngine)));
        p.load_url(&url).unwrap();
        tx.send(js::eval(&mut p, "log.join('|')")).unwrap();
    });
    assert_eq!(rx.recv().unwrap(), "mo2|slow");
}

#[test]
fn document_write_from_a_script_does_not_run_microtasks_early() {
    // The nested script is prepared while the writer is still running: the
    // stack is not empty, so no checkpoint.
    let got = parsed_log(
        "<!doctype html><body><script>window.log = []; \
         Promise.resolve().then(() => log.push('promise')); \
         document.write('<script>log.push(\"written\")<\\/script>'); \
         log.push('end');</script>",
    );
    assert_eq!(got, "written|end|promise");
}

#[test]
fn document_write_insertions_are_delivered_before_later_microtasks() {
    let got = parsed_log(&format!(
        "<!doctype html><body><script>{WATCH_BODY} \
         document.write('<p></p>'); \
         Promise.resolve().then(() => log.push('promise'));</script>"
    ));
    assert_eq!(got, "mo1|promise");
}

/// r2-dom-css-4: a script inside written markup runs after the observer
/// microtask that the insertions before it queued.
#[test]
fn document_write_insertions_are_delivered_before_a_nested_script_queues_microtasks() {
    let got = parsed_log(&format!(
        "<!doctype html><body><script>{WATCH_BODY} \
         document.write('<p></p><script>Promise.resolve().then(() => log.push(\"promise\"))<\\/script>');\
         </script>"
    ));
    assert_eq!(got, "mo2|promise");
}

#[test]
fn observers_in_other_documents() {
    let got = run(
        DOC,
        "const d2 = document.implementation.createHTMLDocument('t'); \
         watch(d2, {childList: true, subtree: true}); \
         d2.body.appendChild(d2.createElement('q')); \
         A.appendChild(document.createElement('ignored'));",
    );
    assert_eq!(got, lines(&["childList body +[q] -[] p=null n=null"]));
}

#[test]
fn document_wide_observation() {
    let got = run(
        DOC,
        "watch(document, {childList: true, attributes: true, characterData: true, subtree: true}); \
         B.firstChild.data = 'z'; A.setAttribute('k', 'v'); document.body.append('t');",
    );
    assert_eq!(
        got,
        lines(&[
            "characterData #text old=null",
            "attributes div#a k ns=null old=null",
            "childList body +[\"t\"] -[] p=span#s n=null",
        ])
    );
}

// ----------------------------------------------------------------------
// Cost
// ----------------------------------------------------------------------

/// A document with no observer pays nothing: no ancestor walks, nothing
/// pending, however it is built. With one registered, the same work walks.
#[test]
fn a_document_without_observers_queues_nothing() {
    js::on_tab_thread(|| {
        let mut p = page(DOC);
        let build = "(() => { const root = document.createElement('div'); \
             let html = ''; for (let i = 0; i < 2000; i++) \
               html += '<p class=r' + i + '><b>t' + i + '</b><i></i></p>'; \
             root.innerHTML = html; A.appendChild(root); \
             for (const e of root.querySelectorAll('p')) e.setAttribute('x', '1'); \
             root.textContent = 'gone'; })();";
        js::run_clean(&mut p, build);
        assert_eq!(p.document().observer_ancestor_walks(), 0);
        assert!(!p.document().has_observers());

        // The same work with an observer far away still has to look at
        // every mutation, and only then.
        js::run_clean(
            &mut p,
            "window.far = watch(document.getElementById('s'), {attributes: true});",
        );
        js::run_clean(&mut p, build);
        assert!(p.document().observer_ancestor_walks() > 2000);
        assert_eq!(js::eval(&mut p, "log.length"), "0");
    });
}

#[test]
fn queues_are_bounded() {
    js::on_tab_thread(|| {
        let mut p = page(DOC);
        // appendData on a 16 MiB text node: each record holds the old value,
        // so the queue stops growing at the 64 MiB bound.
        js::run_clean(
            &mut p,
            "window.mo = new MutationObserver(() => {}); \
             const t = B.firstChild; t.data = 'x'.repeat(16 << 20); \
             mo.observe(t, {characterData: true, characterDataOldValue: true}); \
             for (let i = 0; i < 8; i++) t.appendData('y'.repeat(1 << 20)); \
             window.kept = mo.takeRecords().length;",
        );
        let kept: usize = js::eval(&mut p, "kept").parse().unwrap();
        assert!((2..8).contains(&kept), "{kept}");
        assert!(
            p.compat()
                .entries()
                .iter()
                .any(|e| e.feature.contains("MutationObserver")),
            "{:?}",
            p.compat().entries()
        );
        // Reading the queue makes room again.
        js::run_clean(
            &mut p,
            "B.firstChild.appendData('z'); window.again = mo.takeRecords().length;",
        );
        assert_eq!(js::eval(&mut p, "again"), "1");
    });
}
