//! `Element`, `Attr`, `NamedNodeMap`, the node mixins and markup
//! insertion (DOM §4.9, §4.2.4–§4.2.8; HTML "DOM parsing and
//! serialization APIs"), through real JavaScript.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

use ferrite_engine::HeadlessPage;

/// Assertion helpers every test script starts with.
const PRELUDE: &str = r#"
function eq(actual, expected, what) {
  if (actual !== expected) {
    throw new Error((what || 'value') + ': expected ' + String(expected) + ', got ' + String(actual));
  }
}
function throwsDom(f, name, what) {
  try { f(); } catch (e) {
    if (!(e instanceof DOMException) || e.name !== name) {
      throw new Error((what || '') + ' expected ' + name + ', got ' + e);
    }
    return;
  }
  throw new Error((what || '') + ' expected ' + name + ', nothing thrown');
}
function throwsType(f, what) {
  try { f(); } catch (e) {
    if (!(e instanceof TypeError)) throw new Error((what || '') + ' expected TypeError, got ' + e);
    return;
  }
  throw new Error((what || '') + ' expected TypeError, nothing thrown');
}
"#;

/// Run `body` after the prelude; it must not throw.
fn check(page: &mut HeadlessPage, body: &str) {
    js::run_clean(page, &format!("{PRELUDE}\n{body}"));
}

#[test]
fn names_and_reflected_attributes() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><div id=a class='x y' slot=s></div>\
             <svg><circle/><foreignObject/></svg>",
        );
        check(
            &mut page,
            r#"
            const d = document.getElementById('a');
            eq(d.tagName, 'DIV', 'tagName');
            eq(d.localName, 'div', 'localName');
            eq(d.namespaceURI, 'http://www.w3.org/1999/xhtml', 'namespaceURI');
            eq(d.prefix, null, 'prefix');
            const c = document.querySelector('circle');
            eq(c.tagName, 'circle', 'svg tagName keeps case');
            eq(c.namespaceURI, 'http://www.w3.org/2000/svg', 'svg namespace');
            eq(document.querySelector('foreignObject').tagName, 'foreignObject');
            eq(d.id, 'a');
            eq(d.className, 'x y');
            eq(d.slot, 's');
            d.id = 'b';
            eq(d.getAttribute('id'), 'b', 'id reflects');
            eq(document.getElementById('b'), d, 'getElementById sees the new id');
            eq(document.getElementById('a'), null, 'old id is gone');
            d.className = 'z';
            eq(d.getAttribute('class'), 'z');
            d.slot = 7;
            eq(d.getAttribute('slot'), '7');
            eq(c.id, '', 'missing reflected attribute is empty');
            "#,
        );
        assert_eq!(js::eval(&mut page, "document.getElementById('b').id"), "b");
    });
}

#[test]
fn brand_checks_throw_illegal_invocation() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><p id=p>t</p>");
        check(
            &mut page,
            r#"
            const p = document.getElementById('p');
            throwsType(() => Element.prototype.getAttribute.call({}, 'x'), 'plain object');
            throwsType(() => Element.prototype.getAttribute.call(document, 'x'), 'document');
            throwsType(() => Element.prototype.getAttribute.call(p.firstChild, 'x'), 'text');
            const tagName = Object.getOwnPropertyDescriptor(Element.prototype, 'tagName').get;
            throwsType(() => tagName.call(document), 'tagName on a document');
            const fec = Object.getOwnPropertyDescriptor(Element.prototype, 'firstElementChild').get;
            throwsType(() => fec.call(p.firstChild), 'ParentNode member on a text node');
            throwsType(() => document.getElementById.call(p, 'p'), 'getElementById on an element');
            throwsType(() => p.getAttribute(), 'missing argument');
            throwsType(() => p.setAttribute('a'), 'missing second argument');
            throwsType(() => p.setAttribute(Symbol('s'), ''), 'symbol name');
            "#,
        );
    });
}

#[test]
fn attribute_methods_follow_html_case_rules() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=d title=t></div><svg id=s></svg>");
        check(
            &mut page,
            r#"
            const d = document.getElementById('d');
            eq(d.hasAttributes(), true);
            eq(d.getAttributeNames().join(), 'id,title');
            d.setAttribute('DATA-X', 'v');
            eq(d.getAttributeNames().join(), 'id,title,data-x', 'lowercased on an HTML element');
            eq(d.getAttribute('Data-X'), 'v', 'case-insensitive get');
            eq(d.hasAttribute('DATA-x'), true);
            d.setAttribute('title', { toString() { return 'u'; } });
            eq(d.getAttribute('title'), 'u', 'value is stringified');
            eq(d.getAttributeNames().join(), 'id,title,data-x', 'existing attribute keeps its place');
            d.removeAttribute('TITLE');
            eq(d.getAttribute('title'), null);
            d.removeAttribute('nope');
            throwsDom(() => d.setAttribute('a b', ''), 'InvalidCharacterError');
            throwsDom(() => d.setAttribute('', ''), 'InvalidCharacterError');
            throwsDom(() => d.setAttribute('a=b', ''), 'InvalidCharacterError');
            d.setAttribute('1:2', 'odd but valid');
            eq(d.getAttribute('1:2'), 'odd but valid');

            const s = document.getElementById('s');
            s.setAttribute('viewBox', '0 0 1 1');
            eq(s.getAttributeNames().join(), 'id,viewBox', 'SVG keeps case');
            eq(s.getAttribute('viewbox'), null, 'and matches case-sensitively');

            eq(d.toggleAttribute('hidden'), true);
            eq(d.getAttribute('hidden'), '');
            eq(d.toggleAttribute('HIDDEN'), false);
            eq(d.hasAttribute('hidden'), false);
            eq(d.toggleAttribute('hidden', false), false);
            eq(d.hasAttribute('hidden'), false);
            eq(d.toggleAttribute('hidden', true), true);
            eq(d.toggleAttribute('hidden', true), true);
            eq(d.hasAttribute('hidden'), true);
            throwsDom(() => d.toggleAttribute('a>b'), 'InvalidCharacterError');
            "#,
        );
    });
}

#[test]
fn elements_of_script_created_xml_documents_keep_case() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><p>");
        check(
            &mut page,
            r#"
            const xml = document.implementation.createDocument(null, 'root');
            const e = xml.createElementNS('http://www.w3.org/1999/xhtml', 'div');
            eq(e.tagName, 'div', 'no uppercasing outside HTML documents');
            e.setAttribute('ABC', '1');
            eq(e.getAttributeNames().join(), 'ABC', 'no lowercasing');
            eq(e.getAttribute('abc'), null, 'case-sensitive');
            eq(xml.createAttribute('XY').name, 'XY');
            xml.documentElement.appendChild(e);
            eq(e.outerHTML, '<div xmlns="http://www.w3.org/1999/xhtml" ABC="1"></div>', 'XML serialization');
            const html = document.implementation.createHTMLDocument('');
            const h = html.createElement('div');
            eq(h.tagName, 'DIV');
            h.setAttribute('ABC', '1');
            eq(h.getAttributeNames().join(), 'abc');
            "#,
        );
    });
}

#[test]
fn namespaced_attribute_methods() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=d></div>");
        check(
            &mut page,
            r#"
            const XLINK = 'http://www.w3.org/1999/xlink';
            const XMLNS = 'http://www.w3.org/2000/xmlns/';
            const d = document.getElementById('d');
            d.setAttributeNS(XLINK, 'xlink:href', 'u');
            eq(d.getAttributeNS(XLINK, 'href'), 'u');
            eq(d.getAttribute('xlink:href'), 'u', 'by qualified name');
            eq(d.hasAttributeNS(XLINK, 'href'), true);
            eq(d.hasAttributeNS(null, 'href'), false);
            d.setAttributeNS(XLINK, 'other:href', 'v');
            eq(d.getAttributeNS(XLINK, 'href'), 'v', 'matched on namespace and local name');
            eq(d.getAttributeNode('xlink:href').prefix, 'xlink', 'existing prefix kept');
            d.removeAttributeNS(XLINK, 'href');
            eq(d.hasAttributeNS(XLINK, 'href'), false);
            d.setAttributeNS('', 'plain', 'p');
            eq(d.getAttributeNS(null, 'plain'), 'p', 'empty namespace is null');
            eq(d.getAttribute('plain'), 'p');
            d.setAttributeNS(XMLNS, 'xmlns:q', 'urn:q');
            eq(d.getAttributeNS(XMLNS, 'q'), 'urn:q');
            throwsDom(() => d.setAttributeNS(null, 'a:b', ''), 'NamespaceError', 'prefix without namespace');
            throwsDom(() => d.setAttributeNS('urn:x', 'xml:a', ''), 'NamespaceError', 'xml prefix');
            throwsDom(() => d.setAttributeNS('urn:x', 'xmlns', ''), 'NamespaceError', 'xmlns name');
            throwsDom(() => d.setAttributeNS(XMLNS, 'a', ''), 'NamespaceError', 'xmlns namespace');
            throwsDom(() => d.setAttributeNS(null, 'a b', ''), 'InvalidCharacterError');
            throwsType(() => d.setAttributeNS(null, 'a'), 'missing value');
            "#,
        );
    });
}

#[test]
fn attr_objects_are_cached_and_detach_on_removal() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=d title=t></div><p id=p></p>");
        check(
            &mut page,
            r#"
            const d = document.getElementById('d');
            const p = document.getElementById('p');
            const a = d.getAttributeNode('title');
            eq(a instanceof Attr, true, 'instanceof Attr');
            eq(a instanceof Node, true, 'Attr is a Node');
            eq(a, d.getAttributeNode('TITLE'), 'one Attr per attribute');
            eq(a, d.attributes[1], 'same object through the map');
            eq(a, d.getAttributeNodeNS(null, 'title'));
            eq(a.name, 'title'); eq(a.localName, 'title');
            eq(a.prefix, null); eq(a.namespaceURI, null);
            eq(a.value, 't'); eq(a.specified, true);
            eq(a.ownerElement, d);
            eq(a.nodeType, 2); eq(a.nodeName, 'title');
            eq(a.nodeValue, 't'); eq(a.textContent, 't');
            eq(a.parentNode, null); eq(a.firstChild, null);
            eq(a.childNodes.length, 0);
            eq(a.childNodes, a.childNodes, 'childNodes is the same object');
            eq(a.hasChildNodes(), false);
            eq(a.ownerDocument, document);
            eq(a.isConnected, false);
            eq(a.getRootNode(), a);
            throwsDom(() => a.appendChild(p), 'HierarchyRequestError');

            a.value = 'new';
            eq(d.getAttribute('title'), 'new', 'Attr.value writes through');
            d.setAttribute('title', 'newer');
            eq(a.value, 'newer', 'and reads through');
            a.textContent = null;
            eq(d.getAttribute('title'), '', 'textContent null is empty');

            d.removeAttribute('title');
            eq(a.ownerElement, null, 'removed Attr has no owner');
            eq(a.value, '', 'and keeps its value');
            eq(d.getAttributeNode('title'), null);
            a.value = 'z';
            eq(d.hasAttribute('title'), false, 'detached Attr does not write through');

            eq(d.setAttributeNode(a), null, 'nothing replaced');
            eq(d.getAttribute('title'), 'z');
            eq(a.ownerElement, d);
            eq(d.getAttributeNode('title'), a, 'the inserted Attr is the cached one');
            eq(d.setAttributeNode(a), a, 'setting it again returns it');
            throwsDom(() => p.setAttributeNode(a), 'InUseAttributeError');

            const b = document.createAttribute('TITLE');
            eq(b.name, 'title', 'createAttribute lowercases in HTML documents');
            eq(b.ownerElement, null);
            eq(b.ownerDocument, document);
            b.value = 'q';
            eq(d.setAttributeNode(b), a, 'the replaced Attr is returned');
            eq(a.ownerElement, null); eq(a.value, 'z');
            eq(d.getAttribute('title'), 'q');
            eq(d.getAttributeNames().join(), 'id,title', 'replaced in place');
            throwsDom(() => d.removeAttributeNode(a), 'NotFoundError');
            eq(d.removeAttributeNode(b), b);
            eq(b.ownerElement, null); eq(b.value, 'q');
            throwsType(() => d.setAttributeNode({}), 'not an Attr');
            throwsType(() => d.removeAttributeNode(null), 'null');

            const c = b.cloneNode();
            eq(c === b, false); eq(c.value, 'q'); eq(c.isEqualNode(b), true);
            c.value = 'r';
            eq(c.isEqualNode(b), false);

            const n = document.createAttributeNS('http://www.w3.org/1999/xlink', 'xl:href');
            eq(n.prefix, 'xl'); eq(n.localName, 'href'); eq(n.name, 'xl:href');
            eq(n.namespaceURI, 'http://www.w3.org/1999/xlink');
            throwsDom(() => document.createAttribute('a b'), 'InvalidCharacterError');
            throwsDom(() => document.createAttributeNS(null, 'a:b'), 'NamespaceError');
            eq(d.toggleAttribute('x'), true);
            const x = d.getAttributeNode('x');
            d.toggleAttribute('x');
            eq(x.ownerElement, null, 'toggleAttribute removal detaches');
            "#,
        );
    });
}

#[test]
fn named_node_map_properties() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=d title=t lang=en></div>");
        check(
            &mut page,
            r#"
            const d = document.getElementById('d');
            const m = d.attributes;
            eq(m, d.attributes, '[SameObject]');
            eq(m instanceof NamedNodeMap, true);
            eq(m.length, 3);
            eq(m.item(0).name, 'id');
            eq(m.item(3), null);
            eq(m[3], undefined);
            eq(m.title, d.getAttributeNode('title'), 'named property');
            eq(m['title'].value, 't');
            eq('lang' in m, true);
            eq(Object.keys(m).join(), '0,1,2', 'names are not enumerable');
            eq([...m].map(a => a.name).join(), 'id,title,lang', 'iterable');
            eq(m.getNamedItem('TITLE'), m.title, 'getNamedItem lowercases');
            eq(m.getNamedItemNS(null, 'lang'), m.lang);
            eq(m.getNamedItem('nope'), null);

            d.setAttributeNS(null, 'Mixed', 'm');
            eq(m.length, 4);
            eq(m.Mixed, undefined, 'uppercase names are not supported names on HTML elements');
            eq(m[3].name, 'Mixed', 'but are indexed');
            eq(m.getNamedItem('Mixed'), null, 'and unreachable by the lowercasing getter');

            const removed = m.removeNamedItem('lang');
            eq(removed.name, 'lang'); eq(removed.ownerElement, null);
            eq(d.hasAttribute('lang'), false);
            throwsDom(() => m.removeNamedItem('lang'), 'NotFoundError');
            throwsDom(() => m.removeNamedItemNS(null, 'lang'), 'NotFoundError');
            eq(m.setNamedItem(removed), null);
            eq(d.getAttribute('lang'), 'en');
            eq(m.removeNamedItemNS(null, 'lang'), removed);
            throwsType(() => m.item(), 'missing index');
            throwsType(() => NamedNodeMap.prototype.item.call({}, 0), 'brand check');
            throwsType(() => new NamedNodeMap(), 'no constructor');
            throwsType(() => new Attr(), 'no constructor');
            "#,
        );
    });
}

#[test]
fn named_node_map_in_xml_documents_supports_any_case() {
    js::on_tab_thread(|| {
        let mut page = js::scripted_page();
        page.load_bytes(
            b"<html xmlns='http://www.w3.org/1999/xhtml'><body><div id='d' Mixed='m'/></body></html>",
            "application/xhtml+xml",
            js::URL,
        );
        check(
            &mut page,
            r#"
            const d = document.getElementById('d');
            eq(d.tagName, 'div', 'no uppercasing outside HTML documents');
            eq(d.attributes.Mixed.value, 'm');
            eq(d.getAttribute('mixed'), null, 'no lowercasing');
            eq(document.createAttribute('ABC').name, 'ABC');
            "#,
        );
    });
}

#[test]
fn selectors() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><section class=s><div id=d><p class='a b'>1</p><p>2</p></div></section>",
        );
        check(
            &mut page,
            r#"
            const d = document.getElementById('d');
            const p = d.querySelector('p');
            eq(p.textContent, '1');
            eq(p.matches('.a.b'), true);
            eq(p.webkitMatchesSelector('div > p'), true);
            eq(p.matches('span'), false);
            eq(p.closest('section'), document.querySelector('.s'));
            eq(p.closest('p'), p, 'closest is inclusive');
            eq(p.closest('table'), null);
            eq(d.querySelectorAll('p').length, 2);
            eq(document.querySelectorAll('section p').length, 2);
            eq(d.querySelector('section p'), p, 'combinators may reach outside the scope');
            eq(d.querySelector(':scope > p'), p);
            for (const bad of ['', '[', 'p >', 'a:nope', 'svg|p']) {
              throwsDom(() => d.querySelector(bad), 'SyntaxError', JSON.stringify(bad));
              throwsDom(() => p.matches(bad), 'SyntaxError', JSON.stringify(bad));
              throwsDom(() => p.closest(bad), 'SyntaxError', JSON.stringify(bad));
            }
            try { p.matches('['); } catch (e) { eq(e.code, 12, 'SYNTAX_ERR'); }
            throwsType(() => p.matches(), 'missing selectors');
            // Distinct selectors in a loop must not grow anything without bound.
            for (let i = 0; i < 3000; i++) d.querySelectorAll('p.c' + i);
            "#,
        );
    });
}

#[test]
fn get_elements_by() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><div id=d><p class='a b'>1</p><P class=b>2</P><span class=a></span></div>\
             <svg><circle/></svg>",
        );
        check(
            &mut page,
            r#"
            const d = document.getElementById('d');
            eq(d.getElementsByTagName('p').length, 2);
            eq(d.getElementsByTagName('*').length, 3);
            eq(d.getElementsByClassName('a').length, 2);
            eq(d.getElementsByClassName('a b').length, 1);
            eq(d.getElementsByClassName('a b')[0].textContent, '1');
            eq(d.getElementsByTagNameNS('http://www.w3.org/1999/xhtml', 'span').length, 1);
            eq(d.getElementsByTagNameNS('*', 'p').length, 2);
            const svg = document.querySelector('svg');
            eq(svg.getElementsByTagNameNS('http://www.w3.org/2000/svg', 'circle').length, 1);
            throwsType(() => d.getElementsByTagNameNS('x'), 'missing local name');
            "#,
        );
    });
}

#[test]
fn parent_node_mixin() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=d>t<b>1</b>u<i>2</i>v</div><p id=p></p>");
        check(
            &mut page,
            r#"
            const d = document.getElementById('d');
            eq(d.children.length, 2);
            eq(d.firstElementChild.tagName, 'B');
            eq(d.lastElementChild.tagName, 'I');
            eq(d.childElementCount, 2);
            eq(document.childElementCount, 1);
            eq(document.firstElementChild, document.querySelector("html"));

            const p = document.getElementById('p');
            p.append('a', document.createElement('em'), 'b');
            eq(p.innerHTML, 'a<em></em>b');
            p.prepend('z');
            eq(p.innerHTML, 'za<em></em>b');
            p.prepend();
            p.append();
            eq(p.innerHTML, 'za<em></em>b', 'no arguments: nothing');
            const em = p.querySelector('em');
            p.append(em);
            eq(p.innerHTML, 'zab<em></em>', 'moving a child');
            p.replaceChildren('only');
            eq(p.innerHTML, 'only');
            eq(em.parentNode, null, 'replaced children are removed');
            p.replaceChildren();
            eq(p.innerHTML, '');
            const f = document.createDocumentFragment();
            f.append(document.createElement('u'), 'x');
            eq(f.childElementCount, 1);
            p.append(f);
            eq(p.innerHTML, '<u></u>x');
            eq(f.firstChild, null, 'fragment emptied');

            throwsDom(() => p.append(d.parentNode), 'HierarchyRequestError', 'ancestor');
            throwsDom(() => p.append(p), 'HierarchyRequestError', 'itself');
            throwsDom(() => p.append(document), 'HierarchyRequestError', 'document');
            throwsDom(() => document.append('text'), 'HierarchyRequestError', 'text in document');
            throwsDom(() => document.prepend(document.createElement('x')), 'HierarchyRequestError', 'second root');
            throwsDom(() => p.replaceChildren(document), 'HierarchyRequestError');
            eq(p.innerHTML, '<u></u>x', 'failed replaceChildren changed nothing');
            p.append({ toString() { return 'obj'; } }, 5, null);
            eq(p.innerHTML, '<u></u>xobj5null', 'non-nodes are strings');
            "#,
        );
    });
}

#[test]
fn child_node_mixins() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=d><a></a>t<b></b><i></i></div>");
        check(
            &mut page,
            r#"
            const d = document.getElementById('d');
            const [a, b, i] = ['a', 'b', 'i'].map(n => d.querySelector(n));
            const t = a.nextSibling;
            eq(b.previousElementSibling, a, 'skips text');
            eq(a.nextElementSibling, b);
            eq(i.nextElementSibling, null);
            eq(a.previousElementSibling, null);
            eq(t.nextElementSibling, b, 'on CharacterData');
            eq(t.previousElementSibling, a);

            b.before('x', 'y');
            eq(d.innerHTML, '<a></a>txy<b></b><i></i>');
            b.after(a);
            eq(d.innerHTML, 'txy<b></b><a></a><i></i>');
            b.before(b);
            eq(d.innerHTML, 'txy<b></b><a></a><i></i>', 'before(this) keeps it in place');
            a.after(a, i);
            eq(d.innerHTML, 'txy<b></b><a></a><i></i>', 'viable next sibling skips arguments');
            i.replaceWith('r', i);
            eq(d.innerHTML, 'txy<b></b><a></a>r<i></i>', 'replaceWith including itself');
            a.replaceWith(document.createElement('s'));
            eq(d.innerHTML, 'txy<b></b><s></s>r<i></i>');
            eq(a.parentNode, null);
            a.before('ignored'); a.after('ignored'); a.replaceWith('ignored');
            a.remove();
            eq(a.parentNode, null, 'no parent: no-ops');
            t.remove();
            eq(d.innerHTML, 'xy<b></b><s></s>r<i></i>', 'text node remove');
            d.firstChild.after(document.createElement('hr'));
            eq(d.innerHTML, 'x<hr>y<b></b><s></s>r<i></i>');
            throwsDom(() => b.before(d), 'HierarchyRequestError');
            const doctype = document.firstChild;
            eq(doctype.nodeType, 10);
            throwsDom(() => doctype.after('text'), 'HierarchyRequestError', 'text next to the doctype');
            "#,
        );
    });
}

#[test]
fn get_element_by_id_on_document_and_fragment() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=x><span id=y></span></div><p id=x></p>");
        check(
            &mut page,
            r#"
            eq(document.getElementById('x').tagName, 'DIV', 'first in tree order');
            eq(document.getElementById('y').tagName, 'SPAN');
            eq(document.getElementById(''), null);
            eq(document.getElementById('X'), null, 'case-sensitive');
            const f = document.createDocumentFragment();
            const e = document.createElement('b');
            e.id = 'in-fragment';
            f.append(e);
            eq(f.getElementById('in-fragment'), e);
            eq(document.getElementById('in-fragment'), null, 'not connected');
            throwsType(() => document.getElementById(), 'missing argument');
            "#,
        );
    });
}

#[test]
fn inner_html() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><div id=d><b>x</b> &amp; y</div><textarea id=ta></textarea>\
             <table><tbody id=tb></tbody></table><template id=t></template>",
        );
        check(
            &mut page,
            r#"
            const d = document.getElementById('d');
            eq(d.innerHTML, '<b>x</b> &amp; y');
            d.innerHTML = '<p class=a>1<p>2';
            eq(d.innerHTML, '<p class="a">1</p><p>2</p>');
            eq(d.childElementCount, 2);
            d.innerHTML = null;
            eq(d.innerHTML, '', '[LegacyNullToEmptyString]');
            d.innerHTML = undefined;
            eq(d.innerHTML, 'undefined');
            d.innerHTML = '<script>globalThis.ran = true;<\/script>';
            eq(globalThis.ran, undefined, 'scripts from innerHTML never run');
            eq(d.firstElementChild.tagName, 'SCRIPT');
            const s = d.firstElementChild;
            d.innerHTML = '';
            document.querySelector("body").append(s);
            eq(globalThis.ran, undefined, 'not even when moved into the document later');

            const ta = document.getElementById('ta');
            ta.innerHTML = '<b>raw</b>';
            eq(ta.childElementCount, 0, 'RCDATA context');
            eq(ta.textContent, '<b>raw</b>');

            const tb = document.getElementById('tb');
            tb.innerHTML = '<tr><td>1</td></tr>';
            eq(tb.firstElementChild.tagName, 'TR', 'table context');

            const t = document.getElementById('t');
            t.innerHTML = '<b>in template</b>';
            eq(t.childElementCount, 0, 'template children go to its contents');
            eq(t.innerHTML, '<b>in template</b>');

            const html = document.querySelector('html');
            eq(html.innerHTML.startsWith('<head>'), true);
            eq(d.outerHTML, '<div id="d"></div>');
            "#,
        );
        // The parsed nodes are part of the live document and rendered.
        page.evaluate_script(
            "document.getElementById('d').innerHTML = '<span>rendered-text</span>'",
        );
        assert!(page.dump_dom().contains("rendered-text"));
        page.render();
    });
}

#[test]
fn inner_html_hostile_inputs() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=d></div>");
        check(
            &mut page,
            r#"
            const d = document.getElementById('d');
            d.innerHTML = '<div>'.repeat(20000);
            eq(d.innerHTML.length > 0, true, 'deep markup serializes');
            d.innerHTML = 'x'.repeat(1 << 20);
            eq(d.innerHTML.length, 1 << 20);
            d.innerHTML = '\u0000<\u0000a>&#0;&#x110000;</';
            d.innerHTML = '<svg><foreignObject><math><mi><table><td><select><option>';
            for (let i = 0; i < 300; i++) d.innerHTML = '<p>' + i + '</p>';
            eq(d.innerHTML, '<p>299</p>');
            "#,
        );
    });
}

#[test]
fn outer_html() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=w><p id=p>x</p><i></i></div>");
        check(
            &mut page,
            r#"
            const w = document.getElementById('w');
            const p = document.getElementById('p');
            eq(p.outerHTML, '<p id="p">x</p>');
            p.outerHTML = '<b>1</b>two<u>3</u>';
            eq(w.innerHTML, '<b>1</b>two<u>3</u><i></i>');
            eq(p.parentNode, null, 'replaced element is detached');
            p.outerHTML = '<x></x>';
            eq(p.outerHTML, '<p id="p">x</p>', 'no parent: nothing happens');
            const html = document.querySelector('html');
            throwsDom(() => { html.outerHTML = '<html></html>'; }, 'NoModificationAllowedError');
            const f = document.createDocumentFragment();
            const e = document.createElement('div');
            f.append(e);
            e.outerHTML = '<td>cell</td><tr>';
            eq(f.childNodes.length, 1, 'fragment parent parses in a body context');
            eq(f.firstChild.nodeType, 3, 'table tags are ignored in body');
            w.firstElementChild.outerHTML = '<script>globalThis.ran = 1<\/script>';
            eq(globalThis.ran, undefined);
            "#,
        );
    });
}

#[test]
fn insert_adjacent_html() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=w><p id=p>x</p></div>");
        check(
            &mut page,
            r#"
            const w = document.getElementById('w');
            const p = document.getElementById('p');
            p.insertAdjacentHTML('beforebegin', '<a></a>');
            p.insertAdjacentHTML('AfterBegin', '<b></b>');
            p.insertAdjacentHTML('beforeEnd', '<c></c>');
            p.insertAdjacentHTML('afterend', '<d></d>');
            eq(w.innerHTML, '<a></a><p id="p"><b></b>x<c></c></p><d></d>');
            throwsDom(() => p.insertAdjacentHTML('middle', ''), 'SyntaxError');
            throwsType(() => p.insertAdjacentHTML('beforeend'), 'missing argument');
            const html = document.querySelector('html');
            throwsDom(() => html.insertAdjacentHTML('beforebegin', '<p>'), 'NoModificationAllowedError');
            throwsDom(() => html.insertAdjacentHTML('afterend', '<p>'), 'NoModificationAllowedError');
            const lone = document.createElement('div');
            throwsDom(() => lone.insertAdjacentHTML('afterend', 'x'), 'NoModificationAllowedError', 'no parent');
            lone.insertAdjacentHTML('beforeend', '<td>t</td>');
            eq(lone.innerHTML, 't');
            html.insertAdjacentHTML('beforeend', '<p id=end>e</p>');
            eq(html.lastElementChild.id, 'end', 'the html element parses in a body context');
            p.insertAdjacentHTML('beforeend', '<script>globalThis.ran = 1<\/script>');
            eq(globalThis.ran, undefined, 'scripts never run');
            "#,
        );
    });
}

#[test]
fn insert_adjacent_element_and_text() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=w><p id=p></p></div>");
        check(
            &mut page,
            r#"
            const w = document.getElementById('w');
            const p = document.getElementById('p');
            const e = document.createElement('em');
            eq(p.insertAdjacentElement('beforebegin', e), e);
            eq(w.firstChild, e);
            eq(p.insertAdjacentElement('BEFOREEND', document.createElement('i')).tagName, 'I');
            p.insertAdjacentText('afterbegin', 'start');
            p.insertAdjacentText('afterend', 'after');
            eq(w.innerHTML, '<em></em><p id="p">start<i></i></p>after');
            throwsDom(() => p.insertAdjacentElement('nowhere', e), 'SyntaxError');
            throwsDom(() => p.insertAdjacentText('nowhere', 'x'), 'SyntaxError');
            throwsType(() => p.insertAdjacentElement('beforeend', p.firstChild), 'text is not an Element');
            throwsType(() => p.insertAdjacentElement('beforeend', {}), 'not a node');
            throwsDom(() => p.insertAdjacentElement('beforeend', w), 'HierarchyRequestError');
            const lone = document.createElement('div');
            eq(lone.insertAdjacentElement('beforebegin', e), null, 'no parent');
            eq(e.parentNode, w, 'and nothing moved');
            eq(lone.insertAdjacentText('afterend', 'x'), undefined);
            "#,
        );
    });
}

#[test]
fn xml_documents_use_xml_markup() {
    js::on_tab_thread(|| {
        let mut page = js::scripted_page();
        page.load_bytes(
            b"<html xmlns='http://www.w3.org/1999/xhtml' xmlns:s='http://www.w3.org/2000/svg'>\
              <body><div id='d'><br/></div></body></html>",
            "application/xhtml+xml",
            js::URL,
        );
        check(
            &mut page,
            r#"
            const d = document.getElementById('d');
            eq(d.innerHTML, '<br xmlns="http://www.w3.org/1999/xhtml" />', 'XML serialization (no inherited namespace)');
            d.innerHTML = '<p a="1">x<s:rect/></p>';
            const p = d.firstElementChild;
            eq(p.namespaceURI, 'http://www.w3.org/1999/xhtml', 'default namespace in scope');
            eq(p.getAttribute('a'), '1');
            eq(p.lastElementChild.namespaceURI, 'http://www.w3.org/2000/svg', 'prefix in scope');
            eq(p.lastElementChild.localName, 'rect');
            throwsDom(() => { d.innerHTML = '<p>'; }, 'SyntaxError', 'not well-formed');
            throwsDom(() => { d.innerHTML = '<u:x/>'; }, 'SyntaxError', 'unbound prefix');
            throwsDom(() => { d.innerHTML = '&nbsp;'; }, 'SyntaxError', 'undeclared entity');
            eq(d.firstElementChild, p, 'a failed parse changes nothing');
            d.insertAdjacentHTML('beforeend', '<i/>');
            eq(d.lastElementChild.localName, 'i');
            d.innerHTML = '<script>globalThis.ran = 1</script>';
            eq(globalThis.ran, undefined, 'XML fragment scripts never run');
            "#,
        );
    });
}

#[test]
fn markup_with_a_fragment_parent_in_an_xml_document_parses_as_xml() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body></body>");
        // outerHTML and insertAdjacentHTML parse with "a new body element
        // whose node document is this's node document": XML rules here.
        check(
            &mut page,
            r#"
            function setup() {
              const x = document.implementation.createDocument(null, 'root');
              const f = x.createDocumentFragment();
              const e = x.createElement('a');
              f.appendChild(e);
              return [f, e];
            }
            let [f, e] = setup();
            e.outerHTML = '<B/><c/>';
            eq(f.childNodes.length + ':' + f.firstChild.localName, '2:B', 'outerHTML');
            [f, e] = setup();
            e.insertAdjacentHTML('afterend', '<B/><c/>');
            eq(f.childNodes.length + ':' + f.lastChild.localName, '3:c', 'insertAdjacentHTML');
            [f, e] = setup();
            throwsDom(() => { e.outerHTML = '<B>'; }, 'SyntaxError', 'outerHTML, not well-formed');
            throwsDom(() => { e.insertAdjacentHTML('beforebegin', '<B>'); }, 'SyntaxError',
                      'insertAdjacentHTML, not well-formed');
            "#,
        );
    });
}

#[test]
fn inner_html_follows_the_context_documents_mode_and_scripting() {
    js::on_tab_thread(|| {
        // A quirks page; createHTMLDocument makes a no-quirks document
        // without a browsing context (HTML §13.4: the fragment parser
        // takes the context's node document's mode and scripting flag).
        let mut page = js::page("<html><body></body></html>");
        check(
            &mut page,
            r#"
            eq(document.compatMode, 'BackCompat');
            const d = document.implementation.createHTMLDocument('');
            eq(d.compatMode, 'CSS1Compat');
            d.body.innerHTML = '<p><table></table>';
            eq(d.body.children.length + ' ' + d.body.firstChild.childNodes.length, '2 0',
               'a table closes the p in no-quirks mode');
            document.body.innerHTML = '<p><table></table>';
            eq(document.body.children.length, 1, 'but not in quirks mode');
            d.body.innerHTML = '<noscript><b>x</b></noscript>';
            eq(d.body.firstChild.firstChild.nodeType, 1, 'noscript holds markup without scripting');
            document.body.innerHTML = '<noscript><b>x</b></noscript>';
            eq(document.body.firstChild.firstChild.nodeType, 3, 'and text with scripting');
            "#,
        );
    });
}

#[test]
fn failed_before_leaves_arguments_in_their_document() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body></body>");
        // DOM §4.2.8: the arguments are converted into a fragment of this's
        // node document, so a refused insertion leaves them there.
        check(
            &mut page,
            r#"
            const x = document.implementation.createHTMLDocument('');
            const e1 = x.createElement('a'), e2 = x.createElement('b');
            throwsDom(() => x.documentElement.before(e1, e2), 'HierarchyRequestError');
            eq(e1.ownerDocument, x, 'first argument');
            eq(e2.ownerDocument, x, 'second argument');
            throwsDom(() => x.documentElement.after(e1, 'text'), 'HierarchyRequestError');
            eq(e1.ownerDocument, x, 'after()');
            x.body.append(e1, 'text');
            eq(x.body.lastChild.ownerDocument, x, 'text from a string');
            "#,
        );
    });
}

#[test]
fn attr_owner_document_follows_adoption() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><body></body>");
        // DOM §4.5 "adopt" step 3.1.1: the element's attributes move with
        // it.
        check(
            &mut page,
            r#"
            const doc2 = document.implementation.createHTMLDocument('');
            const el = document.createElement('div');
            el.setAttribute('x', '1');
            const a = el.getAttributeNode('x');
            eq(a.ownerDocument, document);
            doc2.adoptNode(el);
            eq(el.ownerDocument, doc2, 'element');
            eq(a.ownerDocument, doc2, 'attribute');
            el.removeAttribute('x');
            eq(a.ownerDocument, doc2, 'a removed attribute keeps its last document');
            "#,
        );
    });
}

#[test]
fn id_and_attribute_lookups_scale_linearly() {
    js::on_tab_thread(|| {
        let time = |page: &mut HeadlessPage, src: &str| {
            let started = std::time::Instant::now();
            let out = js::eval(page, src);
            (started.elapsed(), out)
        };
        // getElementById answers from the id index, not a tree walk: the
        // same number of lookups costs about the same for the first
        // element as for every element in turn.
        let n = 20_000;
        let mut page = js::page("<!doctype html><body></body>");
        let html: String = (0..n).map(|i| format!("<div id=e{i}></div>")).collect();
        js::run_clean(&mut page, &format!("document.body.innerHTML = '{html}';"));
        let (first, out) = time(
            &mut page,
            &format!(
                "var c = 0; for (var i = 0; i < {n}; i++) \
                 if (document.getElementById('e' + (i % 1))) c++; c"
            ),
        );
        assert_eq!(out, n.to_string());
        let (all, out) = time(
            &mut page,
            &format!(
                "var c = 0; for (var i = 0; i < {n}; i++) \
                 if (document.getElementById('e' + i)) c++; c"
            ),
        );
        assert_eq!(out, n.to_string());
        assert!(all < first * 4, "first: {first:?}, all: {all:?}");
        // Object.keys(el.attributes) looks each name up once: about as
        // costly as reading every attribute through item().
        let attrs: String = (0..4000).map(|i| format!(" data-a{i}=x")).collect();
        let mut page = js::page(&format!(
            "<!doctype html><body><div id=t{attrs}></div></body>"
        ));
        let (keys, out) = time(
            &mut page,
            "Object.keys(document.getElementById('t').attributes).length",
        );
        assert_eq!(out, "4001");
        let (items, out) = time(
            &mut page,
            "var m = document.getElementById('t').attributes; var c = 0; \
             for (var i = 0; i < m.length; i++) if (m.item(i).name) c++; c",
        );
        assert_eq!(out, "4001");
        assert!(
            keys < items * 8,
            "item(): {items:?}, Object.keys(): {keys:?}"
        );
    });
}
