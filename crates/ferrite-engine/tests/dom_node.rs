//! `Node`, `Document`, `DOMImplementation` and the other node interfaces
//! (DOM §4.4–§4.14), documents script creates, and named access on the
//! Document and Window (HTML §3.1.6, §7.2.2.3), driven from JavaScript.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

use ferrite_dom::{Document, NodeId, QualName};

/// Reaches the page's Document and the global object even where the
/// `Window` bindings (`window.document`, `window.window`) are not
/// installed: a node's `ownerDocument` is the page's Document. Where they
/// are, this changes nothing.
const PRELUDE: &str = "if (typeof document === 'undefined') \
    globalThis.document = new Text('').ownerDocument; \
    if (typeof window === 'undefined') globalThis.window = globalThis;";

/// A scripted page with `html` loaded, and [`PRELUDE`] run.
fn load(html: &str) -> ferrite_engine::HeadlessPage {
    let mut page = js::page(html);
    js::run_clean(&mut page, PRELUDE);
    page
}

/// Evaluate `src` and compare its completion value.
fn check(page: &mut ferrite_engine::HeadlessPage, src: &str, expected: &str) {
    assert_eq!(js::eval(page, src), expected, "--- script ---\n{src}");
}

const PAGE: &str = "<!doctype html><html><head><title> A \n b </title></head>\
<body><p id=a>x<b>y</b>z</p><!--c--></body></html>";

#[test]
fn tree_accessors() {
    js::on_tab_thread(|| {
        let mut page = load(PAGE);
        js::run_clean(&mut page, "var p = document.body.firstChild;");
        check(&mut page, "p.nodeType + ' ' + p.nodeName", "1 P");
        check(
            &mut page,
            "[p.firstChild.nodeName, p.lastChild.nodeValue, p.nextSibling.nodeName, \
             p.nextSibling.nodeValue, document.nodeName, document.doctype.nodeName].join()",
            "#text,z,#comment,c,#document,html",
        );
        check(
            &mut page,
            "p.parentNode === document.body && p.parentElement === document.body && \
             document.documentElement.parentElement === null && \
             document.documentElement.parentNode === document",
            "true",
        );
        check(
            &mut page,
            "p.firstChild.nextSibling.previousSibling === p.firstChild && \
             p.lastChild.nextSibling === null && p.firstChild.previousSibling === null",
            "true",
        );
        check(
            &mut page,
            "[p.hasChildNodes(), p.firstChild.hasChildNodes(), p.ownerDocument === document, \
             document.ownerDocument, p.isConnected, p.getRootNode() === document].join()",
            "true,false,true,,true,true",
        );
        check(
            &mut page,
            "p.textContent + '|' + document.textContent",
            "xyz|null",
        );
        check(
            &mut page,
            "p.nodeValue === null && document.doctype.textContent === null",
            "true",
        );
        check(&mut page, "p.firstChild === p.firstChild", "true");
        check(&mut page, "p.baseURI === document.URL", "true");
        check(&mut page, "document.URL", js::URL);
    });
}

#[test]
fn interfaces_constants_and_constructors() {
    js::on_tab_thread(|| {
        let mut page = load(PAGE);
        check(
            &mut page,
            "[Node.ELEMENT_NODE, Node.TEXT_NODE, Node.DOCUMENT_FRAGMENT_NODE, \
              Node.prototype.DOCUMENT_POSITION_CONTAINED_BY, document.COMMENT_NODE].join()",
            "1,3,11,16,8",
        );
        check(
            &mut page,
            "Object.prototype.toString.call(document) + ' ' + (document instanceof Document) + \
             ' ' + (document instanceof HTMLDocument)",
            "[object HTMLDocument] true true",
        );
        check(
            &mut page,
            "var d = new Document(); [d instanceof Document, d instanceof XMLDocument, \
              d instanceof HTMLDocument, d.contentType, d.URL, d.nodeType].join()",
            "true,false,false,application/xml,about:blank,9",
        );
        check(
            &mut page,
            "var t = new Text('hi'); var c = new Comment(); var f = new DocumentFragment(); \
             [t.data, t.nodeName, c.data, c.nodeName, f.nodeName, t.ownerDocument === document, \
              f.ownerDocument === document].join()",
            "hi,#text,,#comment,#document-fragment,true,true",
        );
        check(
            &mut page,
            "class T extends Text { hello() { return 'T:' + this.data; } } \
             var x = new T('q'); document.body.appendChild(x); \
             [x instanceof T, document.body.lastChild === x, document.body.lastChild.hello()].join()",
            "true,true,T:q",
        );
        check(
            &mut page,
            "var e = []; \
             try { Node(); } catch (err) { e.push(err.name); } \
             try { new Node(); } catch (err) { e.push(err.name); } \
             try { new HTMLDocument(); } catch (err) { e.push(err.name); } \
             try { Text('x'); } catch (err) { e.push(err.name); } e.join()",
            "TypeError,TypeError,TypeError,TypeError",
        );
        check(
            &mut page,
            "Object.getPrototypeOf(CDATASection.prototype) === Text.prototype && \
             Object.getPrototypeOf(Text.prototype) === CharacterData.prototype && \
             Object.getPrototypeOf(Node.prototype) === EventTarget.prototype",
            "true",
        );
    });
}

#[test]
fn mutation_methods_and_their_errors() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body><div></div></body>");
        js::run_clean(
            &mut page,
            "var div = document.body.firstChild; \
             var a = document.createElement('a'), b = document.createElement('b');",
        );
        check(
            &mut page,
            "div.appendChild(a) === a && div.insertBefore(b, a) === b && \
             div.firstChild === b && div.lastChild === a",
            "true",
        );
        check(
            &mut page,
            "var f = document.createDocumentFragment(); \
             f.appendChild(document.createTextNode('1')); f.appendChild(document.createTextNode('2')); \
             div.insertBefore(f, a); [f.childNodes.length, div.childNodes.length, div.textContent].join()",
            "0,4,12",
        );
        check(
            &mut page,
            "var i = document.createElement('i'); \
             div.replaceChild(i, b) === b && b.parentNode === null && div.firstChild === i",
            "true",
        );
        check(
            &mut page,
            "div.removeChild(a) === a && a.parentNode === null && div.lastChild.nodeName",
            "#text",
        );
        check(
            &mut page,
            "var names = []; function t(f) { try { f(); names.push('ok'); } catch (e) { names.push(e.name); } } \
             t(() => div.appendChild(document.body)); \
             t(() => div.insertBefore(a, b)); \
             t(() => div.removeChild(b)); \
             t(() => div.replaceChild(a, b)); \
             t(() => div.appendChild('text')); \
             t(() => div.appendChild()); \
             t(() => div.insertBefore(a)); \
             t(() => document.appendChild(document.createElement('x'))); \
             t(() => document.appendChild(document.createTextNode('x'))); \
             t(() => div.appendChild(document)); \
             t(() => a.appendChild(a)); \
             t(() => div.appendChild(document.doctype)); \
             names.join()",
            "HierarchyRequestError,NotFoundError,NotFoundError,NotFoundError,TypeError,TypeError,\
             TypeError,HierarchyRequestError,HierarchyRequestError,HierarchyRequestError,\
             HierarchyRequestError,HierarchyRequestError",
        );
        check(
            &mut page,
            "var e; try { div.appendChild({}); } catch (x) { e = x; } \
             e instanceof TypeError && /Node/.test(e.message)",
            "true",
        );
        check(
            &mut page,
            "var d = document.body.removeChild(div); \
             document.body.appendChild(d) === d && d.isConnected",
            "true",
        );
    });
}

#[test]
fn text_content_and_character_data() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body><p>a<b>b</b>c</p></body>");
        js::run_clean(&mut page, "var p = document.body.firstChild;");
        check(
            &mut page,
            "p.textContent = 'new'; [p.childNodes.length, p.firstChild.data].join()",
            "1,new",
        );
        check(
            &mut page,
            "p.textContent = ''; p.childNodes.length + ' ' + (p.firstChild === null)",
            "0 true",
        );
        check(
            &mut page,
            "p.textContent = null; p.textContent = 'x'; p.textContent += 'y'; p.textContent",
            "xy",
        );
        check(
            &mut page,
            "var t = document.createTextNode('a\u{1F600}b'); \
             [t.length, t.substringData(1, 2) === '\u{1F600}', t.data.length].join()",
            "4,true,4",
        );
        check(
            &mut page,
            "t.data = 'hello'; t.appendData(' world'); t.insertData(0, '>'); \
             t.deleteData(1, 1); t.replaceData(0, 1, '<'); t.data",
            "<ello world",
        );
        check(
            &mut page,
            "var e = []; for (const f of [() => t.substringData(99, 1), () => t.insertData(99, 'x'), \
               () => t.deleteData(99, 1), () => t.replaceData(99, 0, ''), () => t.substringData()]) \
               { try { f(); e.push('ok'); } catch (x) { e.push(x.name); } } e.join()",
            "IndexSizeError,IndexSizeError,IndexSizeError,IndexSizeError,TypeError",
        );
        check(
            &mut page,
            "t.data = null; t.data === '' && t.nodeValue === ''",
            "true",
        );
        check(
            &mut page,
            "p.textContent = 'abcdef'; var first = p.firstChild; var second = first.splitText(2); \
             [first.data, second.data, p.childNodes.length, first.nextSibling === second, \
              second.wholeText, first.wholeText].join()",
            "ab,cdef,2,true,abcdef,abcdef",
        );
        check(
            &mut page,
            "var lone = new Text('xyz'); var rest = lone.splitText(1); \
             [lone.data, rest.data, rest.parentNode, rest.ownerDocument === document].join()",
            "x,yz,,true",
        );
        check(
            &mut page,
            "p.appendChild(document.createTextNode('')); p.appendChild(document.createComment('k')); \
             p.appendChild(document.createTextNode('g')); p.normalize(); \
             [p.childNodes.length, p.firstChild.data, p.lastChild.data].join()",
            "3,abcdef,g",
        );
        check(
            &mut page,
            "var c = document.createComment('x'); c.nodeValue = 'y'; c.textContent = 'z'; \
             var pi = document.createProcessingInstruction('xml-stylesheet', 'href=\"a\"'); \
             [c.data, pi.target, pi.data, pi.nodeName, pi.nodeType].join()",
            "z,xml-stylesheet,href=\"a\",xml-stylesheet,7",
        );
        check(
            &mut page,
            "var e; try { CharacterData.prototype.appendData.call(p, 'x'); } catch (x) { e = x; } \
             e instanceof TypeError",
            "true",
        );
    });
}

#[test]
fn cloning_comparison_and_namespaces() {
    js::on_tab_thread(|| {
        let mut page = load(
            "<!doctype html><body><div id=d><span>s</span>t</div>\
             <svg><g/></svg></body>",
        );
        js::run_clean(&mut page, "var d = document.body.firstChild;");
        check(
            &mut page,
            "var shallow = d.cloneNode(); var deep = d.cloneNode(true); \
             [shallow.childNodes.length, deep.childNodes.length, deep.textContent, \
              deep.parentNode, deep.isEqualNode(d), shallow.isEqualNode(d), d.isEqualNode(null), \
              d.isSameNode(d), d.isSameNode(deep)].join()",
            "0,2,st,,true,false,false,true,false",
        );
        check(
            &mut page,
            "var s = d.firstChild; \
             [d.compareDocumentPosition(s), s.compareDocumentPosition(d), \
              s.compareDocumentPosition(s.nextSibling), d.compareDocumentPosition(d)].join()",
            "20,10,4,0",
        );
        check(
            &mut page,
            "var lone = document.createElement('x'); var r = d.compareDocumentPosition(lone); \
             (r & Node.DOCUMENT_POSITION_DISCONNECTED) !== 0 && \
             (r & Node.DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC) !== 0",
            "true",
        );
        check(
            &mut page,
            "[document.contains(d), d.contains(d), d.contains(document), d.contains(null)].join()",
            "true,true,false,false",
        );
        check(
            &mut page,
            "var svg = document.body.lastChild; var x = document.createElementNS('urn:x', 'x:el'); \
             svg.appendChild(x); \
             [document.documentElement.lookupNamespaceURI(null), svg.lookupNamespaceURI(null), \
              x.lookupNamespaceURI('x'), x.lookupPrefix('urn:x'), x.lookupPrefix(''), \
              svg.lookupNamespaceURI('x'), svg.isDefaultNamespace('http://www.w3.org/2000/svg'), \
              d.isDefaultNamespace(''), document.lookupNamespaceURI(null)].join()",
            "http://www.w3.org/1999/xhtml,http://www.w3.org/2000/svg,urn:x,x,,,true,false,\
             http://www.w3.org/1999/xhtml",
        );
        check(
            &mut page,
            "var e = []; try { d.compareDocumentPosition(null); } catch (x) { e.push(x.name); } \
             try { d.lookupPrefix(); } catch (x) { e.push(x.name); } e.join()",
            "TypeError,TypeError",
        );
    });
}

#[test]
fn document_attributes() {
    js::on_tab_thread(|| {
        let mut page = load(
            "<!doctype html><html dir=RTL><head><title> A \n b </title>\
             <script>var doc = new Text('').ownerDocument; \
             globalThis.cs = doc.currentScript.nodeName + doc.readyState;</script>\
             </head><body><p>x</p></body></html>",
        );
        check(
            &mut page,
            "[document.compatMode, document.characterSet, document.charset, document.inputEncoding, \
              document.contentType, document.doctype.name, document.documentElement.nodeName, \
              document.head.nodeName, document.body.nodeName, document.documentURI === document.URL].join()",
            "CSS1Compat,UTF-8,UTF-8,UTF-8,text/html,html,HTML,HEAD,BODY,true",
        );
        check(&mut page, "window.cs", "SCRIPTloading");
        check(
            &mut page,
            "[document.currentScript, document.readyState, document.defaultView === window, \
              document.visibilityState, document.hidden, document.referrer === ''].join()",
            ",complete,true,visible,false,true",
        );
        check(
            &mut page,
            "/^\\d\\d\\/\\d\\d\\/\\d{4} \\d\\d:\\d\\d:\\d\\d$/.test(document.lastModified)",
            "true",
        );
        check(&mut page, "document.title", "A b");
        check(
            &mut page,
            "document.title = '  new  title '; [document.title, document.head.firstChild.textContent].join('|')",
            "new title|  new  title ",
        );
        check(&mut page, "document.dir", "rtl");
        check(&mut page, "document.dir = 'LTR'; document.dir", "ltr");
        check(&mut page, "document.dir = 'sideways'; document.dir", "");
        check(&mut page, "document.domain", "example.test");
        check(
            &mut page,
            "var e = []; for (const v of ['example.test', 'EXAMPLE.TEST']) \
               { try { document.domain = v; e.push('ok'); } catch (x) { e.push(x.name); } } \
             for (const v of ['test', 'other.test', '', 'xample.test']) \
               { try { document.domain = v; e.push('ok'); } catch (x) { e.push(x.name); } } \
             e.join() + ' ' + document.domain",
            "ok,ok,SecurityError,SecurityError,SecurityError,SecurityError example.test",
        );
        let mut quirks = load("<p>no doctype</p>");
        check(&mut quirks, "document.compatMode", "BackCompat");
    });
}

#[test]
fn title_and_body_setters_build_missing_elements() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><head></head><body><p>x</p></body>");
        check(&mut page, "document.title", "");
        check(
            &mut page,
            "document.title = 'T'; [document.title, document.head.lastChild.nodeName, \
              document.getElementsByTagName('title').length].join()",
            "T,TITLE,1",
        );
        check(
            &mut page,
            "var b = document.createElement('body'); var old = document.body; \
             document.body = b; [document.body === b, old.parentNode, b.parentNode === document.documentElement, \
              document.getElementsByTagName('body').length].join()",
            "true,,true,1",
        );
        check(
            &mut page,
            "var e = []; for (const v of [document.createElement('div'), null]) \
               { try { document.body = v; e.push('ok'); } catch (x) { e.push(x.name); } } \
             try { document.body = document.createTextNode('x'); } catch (x) { e.push(x.name); } \
             document.body = document.body; e.push(document.body === b); e.join()",
            "HierarchyRequestError,HierarchyRequestError,TypeError,true",
        );
        check(
            &mut page,
            "var f = document.createElement('frameset'); document.body = f; document.body === f",
            "true",
        );
        // Without a document element there is nowhere to put the body.
        check(
            &mut page,
            "var x = new Document(); var e; try { x.body = document.createElement('body'); } \
             catch (err) { e = err.name; } e + ' ' + x.title",
            "HierarchyRequestError ",
        );
    });
}

#[test]
fn creating_nodes() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body></body>");
        check(
            &mut page,
            "[document.createElement('DIV').nodeName, document.createElement('Foo-Bar').nodeName, \
              document.createElementNS('http://www.w3.org/2000/svg', 'svg:Rect').nodeName, \
              document.createElementNS(null, 'Foo').nodeName, document.createElement('p', {is: 'x'}).nodeName, \
              document.createElement('p', 'str').nodeName].join()",
            "DIV,FOO-BAR,svg:Rect,Foo,P,P",
        );
        check(
            &mut page,
            "var e = []; function t(f) { try { f(); e.push('ok'); } catch (x) { e.push(x.name); } } \
             t(() => document.createElement('')); t(() => document.createElement('a b')); \
             t(() => document.createElement('1a')); t(() => document.createElement()); \
             t(() => document.createElementNS(null, 'a:b')); \
             t(() => document.createElementNS('urn:x', 'xmlns:b')); \
             t(() => document.createProcessingInstruction('1x', 'd')); \
             t(() => document.createProcessingInstruction('x', 'a?>b')); \
             t(() => document.createCDATASection('x')); \
             t(() => document.createElement('p', { get is() { throw new RangeError('is'); } })); \
             t(() => document.createElement(Symbol())); e.join()",
            "InvalidCharacterError,InvalidCharacterError,InvalidCharacterError,TypeError,\
             NamespaceError,NamespaceError,InvalidCharacterError,InvalidCharacterError,\
             NotSupportedError,RangeError,TypeError",
        );
        check(
            &mut page,
            "var x = document.implementation.createDocument(null, 'r'); var e = []; \
             try { x.createCDATASection('a]]>b'); } catch (err) { e.push(err.name); } \
             try { x.createCDATASection('ok'); } catch (err) { e.push(err.name); } e.join()",
            "InvalidCharacterError,NotSupportedError",
        );
    });
}

#[test]
fn import_and_adopt() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body><div><i>a</i>b</div></body>");
        js::run_clean(
            &mut page,
            "var div = document.body.firstChild; \
             var other = document.implementation.createHTMLDocument('o');",
        );
        check(
            &mut page,
            "var shallow = other.importNode(div); var deep = other.importNode(div, true); \
             var dict = other.importNode(div, {}); var only = other.importNode(div, { selfOnly: true }); \
             [shallow.childNodes.length, deep.childNodes.length, dict.childNodes.length, \
              only.childNodes.length, other.importNode(div, null).childNodes.length, \
              deep.ownerDocument === other, deep.firstChild.ownerDocument === other, \
              div.parentNode === document.body].join()",
            "0,2,2,0,2,true,true,true",
        );
        check(
            &mut page,
            "var e = []; try { other.importNode(document); } catch (x) { e.push(x.name); } \
             try { other.adoptNode(document); } catch (x) { e.push(x.name); } \
             try { other.importNode({}); } catch (x) { e.push(x.name); } e.join()",
            "NotSupportedError,NotSupportedError,TypeError",
        );
        check(
            &mut page,
            "var i = div.firstChild; other.adoptNode(div) === div && div.parentNode === null && \
             div.ownerDocument === other && i.ownerDocument === other && \
             document.body.childNodes.length === 0",
            "true",
        );
        check(
            &mut page,
            "document.body.appendChild(div); div.ownerDocument === document && i.ownerDocument === document",
            "true",
        );
        check(
            &mut page,
            "var t = other.createTextNode('moved'); other.body.appendChild(t); \
             document.body.appendChild(t); [t.ownerDocument === document, other.body.childNodes.length].join()",
            "true,0",
        );
    });
}

#[test]
fn script_created_documents() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body></body>");
        check(
            &mut page,
            "var d = document.implementation.createHTMLDocument('Hi'); \
             [Object.prototype.toString.call(d), d.title, d.doctype.name, d.documentElement.nodeName, \
              d.head.firstChild.nodeName, d.body.nodeName, d.URL, d.readyState, d.defaultView, \
              d.currentScript, d.visibilityState, d.hidden, d.characterSet, d.contentType, \
              d.compatMode, d.body.ownerDocument === d, d.body.isConnected, d.domain].join()",
            "[object HTMLDocument],Hi,html,HTML,TITLE,BODY,about:blank,complete,,,hidden,true,\
             UTF-8,text/html,CSS1Compat,true,true,example.test",
        );
        check(
            &mut page,
            "var n = document.implementation.createHTMLDocument(); \
             [n.title, n.head.childNodes.length, document.implementation.createHTMLDocument(null).title, \
              document.implementation === document.implementation, d.implementation !== document.implementation, \
              document.implementation.hasFeature()].join()",
            ",0,null,true,true,true",
        );
        check(
            &mut page,
            "var e; try { d.domain = 'example.test'; } catch (x) { e = x.name; } e",
            "SecurityError",
        );
        check(
            &mut page,
            "var dt = document.implementation.createDocumentType('svg', 'pub', 'sys'); \
             var x = document.implementation.createDocument('http://www.w3.org/2000/svg', 'svg', dt); \
             [Object.prototype.toString.call(x), x.contentType, x.doctype === dt, dt.ownerDocument === x, \
              dt.publicId, dt.systemId, x.documentElement.nodeName, \
              document.implementation.createDocument('http://www.w3.org/1999/xhtml', 'html').contentType, \
              document.implementation.createDocument(null, null).documentElement].join()",
            "[object XMLDocument],image/svg+xml,true,true,pub,sys,svg,application/xhtml+xml,",
        );
        check(
            &mut page,
            "var e = []; function t(f) { try { f(); e.push('ok'); } catch (x) { e.push(x.name); } } \
             t(() => document.implementation.createDocumentType('a b', '', '')); \
             t(() => document.implementation.createDocumentType('a>', '', '')); \
             t(() => document.implementation.createDocument(null, 'a', {})); \
             t(() => document.implementation.createDocument(null, 'x:y')); \
             t(() => document.implementation.createDocumentType('', '', '')); \
             t(() => DOMImplementation.prototype.hasFeature.call(document)); e.join()",
            "InvalidCharacterError,InvalidCharacterError,TypeError,NamespaceError,ok,TypeError",
        );
        // XML documents keep the case of names and are not HTML.
        check(
            &mut page,
            "var xd = document.implementation.createDocument(null, 'Root'); \
             var el = xd.createElement('MiXed'); xd.documentElement.appendChild(el); \
             [xd.documentElement.nodeName, el.nodeName, xd.getElementsByTagName('mixed').length, \
              xd.getElementsByTagName('MiXed').length, el.ownerDocument === xd].join()",
            "Root,MiXed,0,1,true",
        );
        check(
            &mut page,
            "var e; try { xd.write('x'); } catch (x) { e = x.name; } d.write('<p>ignored</p>'); \
             [e, d.body.childNodes.length].join()",
            "InvalidStateError,0",
        );
        check(
            &mut page,
            "var c = d.cloneNode(true); var p = new Document(); var pc = p.cloneNode(); \
             [Object.prototype.toString.call(c), c.title, c.body !== d.body, \
              Object.prototype.toString.call(pc), pc.contentType].join()",
            "[object HTMLDocument],Hi,true,[object Document],application/xml",
        );
        check(
            &mut page,
            "var e = []; try { document.appendChild(d); } catch (x) { e.push(x.name); } \
             try { d.body.appendChild(d); } catch (x) { e.push(x.name); } e.join()",
            "HierarchyRequestError,HierarchyRequestError",
        );
    });
}

#[test]
fn scripts_in_script_created_documents_never_run() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body></body>");
        js::run_clean(
            &mut page,
            "window.ran = []; \
             function script(tag) { var s = document.createElement('script'); \
               s.appendChild(document.createTextNode('ran.push(\"' + tag + '\")')); return s; } \
             var d = document.implementation.createHTMLDocument(''); \
             var inDoc = script('doc'); d.body.appendChild(inDoc); \
             var viaFragment = d.createDocumentFragment(); var fs = script('fragment'); \
             viaFragment.appendChild(fs); d.body.appendChild(viaFragment); \
             var detached = d.createElement('div'); var ds = script('detached'); detached.appendChild(ds);",
        );
        check(&mut page, "ran.join()", "");
        // Started in the other document: moving them into the page does
        // not run them; a script that never connected there does run.
        js::run_clean(
            &mut page,
            "document.body.appendChild(inDoc); document.body.appendChild(fs); \
             document.body.appendChild(ds); document.body.appendChild(script('page'));",
        );
        check(&mut page, "ran.join()", "detached,page");
        // An empty script connected in the other document has not started;
        // its text added later in the page runs it.
        js::run_clean(
            &mut page,
            "var empty = document.createElement('script'); d.body.appendChild(empty); \
             document.body.appendChild(empty); empty.textContent = 'ran.push(\"late\")';",
        );
        check(&mut page, "ran.join()", "detached,page,late");
        // Clones of started scripts are started too.
        js::run_clean(
            &mut page,
            "document.body.appendChild(inDoc.cloneNode(true)); \
             document.body.appendChild(document.importNode(fs, true));",
        );
        check(&mut page, "ran.join()", "detached,page,late");
    });
}

/// The Document nodes in the arena other than the page's own.
fn script_documents(doc: &Document) -> Vec<NodeId> {
    (1..=u32::try_from(doc.len()).unwrap())
        .filter_map(NodeId::from_u32)
        .filter(|&n| n != doc.root() && doc.is_document(n))
        .collect()
}

#[test]
fn images_in_script_created_documents_never_load() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body></body>");
        js::run_clean(
            &mut page,
            "window.d = document.implementation.createHTMLDocument('');",
        );
        let other = script_documents(&page.document())[0];
        let before = page.timings().subresources_requested;
        page.mutate(|doc| {
            let img = doc.create_element_in(other, "img").unwrap();
            doc.set_attribute(img, QualName::attr("src".into()), "elsewhere.png".into());
            let body = doc.body_of(other).unwrap();
            doc.append_child(body, img).unwrap();
        });
        assert_eq!(page.timings().subresources_requested, before);
        check(
            &mut page,
            "var img = d.body.firstChild; [img.nodeName, img.ownerDocument === d, d.images.length].join()",
            "IMG,true,1",
        );
        // The same element moved into the page loads.
        js::run_clean(&mut page, "document.body.appendChild(d.body.firstChild);");
        assert!(page.timings().subresources_requested > before);
    });
}

#[test]
fn named_access_on_document_and_window() {
    js::on_tab_thread(|| {
        let mut page = load(
            "<!doctype html><body><form name=f></form><img name=pic id=im>\
             <div id=d name=dn></div><iframe name=fr></iframe><object id=ob></object>\
             <form name=dup></form><form name=dup></form><svg><g id=sv /></svg></body>",
        );
        check(
            &mut page,
            "[document.f.nodeName, document.pic.nodeName, document.im === document.pic, \
              document.d, document.dn, document.fr.nodeName, document.ob.nodeName, \
              document.dup.length, document.sv].join()",
            "FORM,IMG,true,,,IFRAME,OBJECT,2,",
        );
        check(
            &mut page,
            "[window.f.nodeName, window.d.nodeName, window.dn, window.fr, window.im.nodeName, \
              window.dup.length, Object.prototype.toString.call(window.dup), window.sv].join()",
            "FORM,DIV,,,IMG,2,[object HTMLCollection],",
        );
        check(
            &mut page,
            "['f' in document, 'nope' in document, 'd' in window, \
              Object.getOwnPropertyNames(document).join('/'), \
              Object.keys(document).includes('f'), \
              Object.getOwnPropertyDescriptor(document, 'f').enumerable].join()",
            // `location` is `[LegacyUnforgeable]`: an own property of the
            // document with a browsing context.
            "true,false,true,f/im/pic/fr/ob/dup/location,true,true",
        );
        check(
            &mut page,
            "var proto = Object.getPrototypeOf(Window.prototype); \
             [proto !== EventTarget.prototype, Object.getPrototypeOf(proto) === EventTarget.prototype, \
              typeof window.addEventListener === typeof EventTarget.prototype.addEventListener, \
              Object.getOwnPropertyNames(proto).includes('d'), Object.keys(proto).length].join()",
            "true,true,true,true,0",
        );
        // Named properties follow the tree.
        check(
            &mut page,
            "(() => { const f = document.f; document.body.removeChild(f); \
             const r = [document.f, window.f]; document.body.appendChild(f); \
             return r.concat(document.f === f).join(); })()",
            ",,true",
        );
        // Declared globals shadow named properties.
        check(&mut page, "var d = 5; window.d", "5");
        // Every lookup on the document consults the named properties:
        // they override built-ins.
        let mut clobbered =
            load("<!doctype html><body><form name=createElement></form><img name=body></body>");
        check(
            &mut clobbered,
            "[document.createElement.nodeName, document.body.nodeName, \
              Document.prototype.createElement.call(document, 'p').nodeName].join()",
            "FORM,IMG,P",
        );
        // Other documents have their own named properties, but no
        // Window ones; XML documents have none.
        check(
            &mut page,
            "var other = document.implementation.createHTMLDocument(''); \
             other.body.appendChild(other.importNode(document.f)); \
             var x = document.implementation.createDocument(null, 'r'); \
             x.documentElement.appendChild(x.importNode(document.f)); \
             [other.f.nodeName, typeof x.f, document.f === other.f].join()",
            "FORM,undefined,false",
        );
    });
}

#[test]
fn brand_checks_and_hostile_input() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body><p>x</p></body>");
        check(
            &mut page,
            "var e = []; function t(f) { try { f(); e.push('ok'); } catch (x) { e.push(x.name + ':' + x.message); } } \
             t(() => Node.prototype.nodeType); \
             t(() => Object.getOwnPropertyDescriptor(Node.prototype, 'firstChild').get.call({})); \
             t(() => Node.prototype.appendChild.call(new Proxy(document.body, {}), document.createElement('a'))); \
             t(() => Document.prototype.createElement.call(document.body, 'a')); \
             t(() => Text.prototype.splitText.call(document.createComment('c'), 0)); \
             t(() => Object.getOwnPropertyDescriptor(Document.prototype, 'title').get.call(document.body)); \
             e.map(s => s.split(':')[0] + (s.includes('Illegal invocation') ? '!' : '')).join()",
            "TypeError!,TypeError!,TypeError!,TypeError!,TypeError!,TypeError!",
        );
        check(
            &mut page,
            "var e = []; try { document.createTextNode({ toString() { throw new RangeError('x'); } }); } \
             catch (x) { e.push(x.name); } \
             try { document.body.firstChild.firstChild.data = Symbol(); } catch (x) { e.push(x.name); } \
             try { document.body.textContent = { toString() { throw new SyntaxError('y'); } }; } \
             catch (x) { e.push(x.name); } \
             e.push(document.body.textContent); e.join()",
            "RangeError,TypeError,SyntaxError,x",
        );
        // A deep tree: every tree algorithm is iterative.
        check(
            &mut page,
            "var root = document.createElement('div'); var cur = root; \
             for (var i = 0; i < 10000; i++) { var c = document.createElement('div'); cur.appendChild(c); cur = c; } \
             cur.appendChild(document.createTextNode('leaf')); \
             var copy = root.cloneNode(true); \
             [root.textContent, copy.isEqualNode(root), root.contains(cur), \
              root.compareDocumentPosition(cur), cur.getRootNode() === root, copy.textContent].join()",
            "leaf,true,true,20,true,leaf",
        );
        check(
            &mut page,
            "document.body.appendChild(root); var r = [cur.isConnected, cur.ownerDocument === document]; \
             document.body.removeChild(root); r.concat(cur.isConnected).join()",
            "true,true,false",
        );
        // Many documents and lookups stay bounded and fast.
        check(
            &mut page,
            "var docs = []; for (var i = 0; i < 300; i++) docs.push(document.implementation.createHTMLDocument('t' + i)); \
             docs[299].title + ' ' + docs.every(d => d.body.ownerDocument === d)",
            "t299 true",
        );
        check(
            &mut page,
            "var n = 0; for (var i = 0; i < 5000; i++) { if (document['missing' + i] === undefined) n++; } n",
            "5000",
        );
    });
}

#[test]
fn clones_keep_already_started() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body></body>");
        // Scripts the fragment parser created are already started (HTML
        // §13.2.6.4.4), and the cloning steps copy the flag (§4.12.1),
        // template contents included.
        check(
            &mut page,
            "window.ran = 0; \
             var d = document.createElement('div'); \
             d.innerHTML = '<script>window.ran++<\\/script>'; \
             document.body.appendChild(d.firstChild.cloneNode(true)); \
             document.body.appendChild(document.importNode(d.firstChild, true)); \
             var t = document.createElement('div'); \
             t.innerHTML = '<template><script>window.ran++<\\/script></template>'; \
             document.body.appendChild(t.firstChild.content.cloneNode(true)); \
             document.body.appendChild(t.firstChild.cloneNode(true).content); \
             String(window.ran)",
            "0",
        );
        // A script that ran and was removed: its copy does not run again.
        check(
            &mut page,
            "window.ran = 0; \
             var s = document.createElement('script'); \
             s.text = 'window.ran++'; \
             document.body.appendChild(s); \
             s.remove(); \
             document.body.appendChild(s.cloneNode(true)); \
             String(window.ran)",
            "1",
        );
        // A script that never started: its copy runs.
        check(
            &mut page,
            "window.ran = 0; \
             var s = document.createElement('script'); \
             s.text = 'window.ran++'; \
             var wrapper = document.createElement('div'); \
             wrapper.appendChild(s); \
             document.body.appendChild(wrapper.cloneNode(true)); \
             String(window.ran)",
            "1",
        );
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

#[test]
fn deep_append_child_scales_linearly() {
    js::on_tab_thread(|| {
        let n = 5_000;
        let mut page = load("<!doctype html><body></body>");
        let mut time = |src: &str| {
            let started = std::time::Instant::now();
            assert_eq!(js::eval(&mut page, src), "ok");
            started.elapsed()
        };
        // The same number of insertions: into one parent, and each into
        // the previous (a chain n deep), detached and in a document
        // script created. Each insertion used to walk every ancestor.
        let flat = time(&format!(
            "var r = document.createElement('div'); \
             for (var i = 0; i < {n}; i++) r.appendChild(document.createElement('div')); 'ok'"
        ));
        let deep = time(&format!(
            "var c = document.createElement('div'); \
             for (var i = 0; i < {n}; i++) {{ var e = document.createElement('div'); c.appendChild(e); c = e; }} 'ok'"
        ));
        let foreign = time(&format!(
            "var x = document.implementation.createHTMLDocument(''); var c = x.body; \
             for (var i = 0; i < {n}; i++) {{ var e = x.createElement('div'); c.appendChild(e); c = e; }} 'ok'"
        ));
        assert!(deep < flat * 4, "flat: {flat:?}, deep: {deep:?}");
        assert!(foreign < flat * 4, "flat: {flat:?}, foreign: {foreign:?}");
    });
}

#[test]
fn template_contents_belong_to_an_inert_document() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body></body>");
        // HTML §4.12.3: the contents' node document is the template's
        // document's template contents owner document, a Document without
        // a browsing context, the same for every template of a document.
        check(
            &mut page,
            "var t = document.createElement('template'); var d = t.content.ownerDocument; \
             [d === document, d.defaultView === null, d.nodeType, \
              document.createElement('template').content.ownerDocument === d, \
              d.createElement('template').content.ownerDocument === d].join()",
            "false,true,9,true,true",
        );
        // Parsed contents too; moving nodes out adopts them; adopting the
        // template adopts the contents into the new document's own.
        check(
            &mut page,
            "var t = document.createElement('div'); t.innerHTML = '<template><b>x</b></template>'; \
             var tpl = t.firstChild, b = tpl.content.firstChild; \
             var r = [b.ownerDocument === tpl.content.ownerDocument, b.ownerDocument !== document]; \
             var x = document.implementation.createHTMLDocument(''); x.adoptNode(tpl); \
             r.push(tpl.ownerDocument === x, b.ownerDocument !== x, \
                    b.ownerDocument === x.createElement('template').content.ownerDocument); \
             document.body.appendChild(b); r.push(b.ownerDocument === document); r.join()",
            "true,true,true,true,true,true",
        );
        // The inert document is not fully active: event handler content
        // attributes in template contents stay null (HTML §8.1.8.1), and
        // its scripts never run.
        check(
            &mut page,
            "window.x = 0; var t = document.createElement('template'); \
             t.innerHTML = '<button onclick=\"window.x++\"></button>'; \
             var b = t.content.firstChild; b.click(); window.x + ' ' + b.onclick",
            "0 null",
        );
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}
