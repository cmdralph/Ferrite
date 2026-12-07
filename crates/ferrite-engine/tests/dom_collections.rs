//! `NodeList`, `HTMLCollection` (DOM §4.2.10), `DOMTokenList` (DOM §7.1)
//! and `DOMStringMap` (HTML §3.2.6.6) as WebIDL legacy platform objects,
//! driven from JavaScript.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

use ferrite_engine::HeadlessPage;

/// Reaches the page's Document and the global object even where the
/// `Window` bindings (`window.document`, `window.window`) are not
/// installed: a node's `ownerDocument` is the page's Document. Where they
/// are, this changes nothing.
const PRELUDE: &str = "if (typeof document === 'undefined') \
    globalThis.document = new Text('').ownerDocument; \
    if (typeof window === 'undefined') globalThis.window = globalThis;";

/// A scripted page with `html` loaded, and [`PRELUDE`] run.
fn load(html: &str) -> HeadlessPage {
    let mut page = js::page(html);
    js::run_clean(&mut page, PRELUDE);
    page
}

/// Evaluate `src` and compare its completion value.
fn check(page: &mut HeadlessPage, src: &str, expected: &str) {
    assert_eq!(js::eval(page, src), expected, "--- script ---\n{src}");
}

/// Whether the page's elements have the members the `DOMTokenList` and
/// `DOMStringMap` tests reach those objects through (`classList`,
/// `dataset`, attribute access), which the `Element` and `HTMLElement`
/// bindings define.
fn has_element_members(page: &mut HeadlessPage) -> bool {
    let present = js::eval(
        page,
        "['classList', 'getAttribute', 'setAttribute'].every(m => m in Element.prototype) && \
         'dataset' in HTMLElement.prototype",
    );
    if present != "true" {
        eprintln!("Element.classList / HTMLElement.dataset are not installed: not reached");
    }
    present == "true"
}

#[test]
fn child_nodes_is_live_and_cached() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body><p>a<b></b><!--c--></p></body>");
        js::run_clean(
            &mut page,
            "var p = document.body.firstChild; var list = p.childNodes;",
        );
        check(
            &mut page,
            "[list === p.childNodes, Object.prototype.toString.call(list), list.length, \
              list[0].data, list.item(1).nodeName, list[2].nodeType, list[3], list.item(3), \
              list.item(-1), list.item(4294967297) === list[1]].join()",
            "true,[object NodeList],3,a,B,8,,,,true",
        );
        check(
            &mut page,
            "p.appendChild(document.createElement('i')); p.removeChild(p.firstChild); \
             [list.length, list[0].nodeName, list[2].nodeName].join()",
            "3,B,I",
        );
        check(
            &mut page,
            "var names = []; for (const n of list) names.push(n.nodeName); \
             list.forEach((n, i) => names.push(i)); \
             [names.join(), [...list.keys()].join(), [...list.entries()].length, \
              Array.from(list).length, Object.keys(list).join(), '1' in list, '3' in list, \
              typeof list[Symbol.iterator], list.values === Array.prototype.values].join(' ')",
            "B,#comment,I,0,1,2 0,1,2 3 3 0,1,2 true false function true",
        );
        check(
            &mut page,
            "var r = [Reflect.defineProperty(list, '0', { value: 1 }), \
                      Reflect.defineProperty(list, '9', { value: 1 }), delete list[0], delete list[7]]; \
             list[0] = 'x'; list.expando = 5; \
             r.concat(list[0].nodeName, list.expando, list.length).join()",
            "false,false,false,true,B,5,3",
        );
        check(
            &mut page,
            "'use strict'; var e = []; try { list[0] = 1; } catch (x) { e.push(x.name); } \
             try { list.length = 0; } catch (x) { e.push(x.name); } \
             try { Object.defineProperty(list, '1', { get() {} }); } catch (x) { e.push(x.name); } e.join()",
            "TypeError,TypeError,TypeError",
        );
        check(
            &mut page,
            "var e = []; try { NodeList.prototype.item.call(document.getElementsByTagName('p'), 0); } \
             catch (x) { e.push(x.name); } try { list.item(); } catch (x) { e.push(x.name); } \
             try { new NodeList(); } catch (x) { e.push(x.name); } e.join()",
            "TypeError,TypeError,TypeError",
        );
    });
}

#[test]
fn get_elements_by_name_is_a_live_node_list() {
    js::on_tab_thread(|| {
        let mut page = load(
            "<!doctype html><body><input name=n><p name=n></p><p name=N></p>\
             <svg><g name=n /></svg></body>",
        );
        check(
            &mut page,
            "var list = document.getElementsByName('n'); \
             [Object.prototype.toString.call(list), list.length, list[0].nodeName, list[1].nodeName, \
              document.getElementsByName('N').length, document.getElementsByName('').length].join()",
            "[object NodeList],2,INPUT,P,1,0",
        );
        check(
            &mut page,
            "document.body.removeChild(list[0]); list.length + ' ' + list[0].nodeName",
            "1 P",
        );
    });
}

#[test]
fn html_collections_by_tag_and_class() {
    js::on_tab_thread(|| {
        let mut page = load(
            "<!doctype html><body><div class='a b'><p class=b>1</p><P>2</P></div>\
             <svg><foreignObject class=b></foreignObject></svg></body>",
        );
        check(
            &mut page,
            "var ps = document.getElementsByTagName('P'); \
             [Object.prototype.toString.call(ps), ps.length, ps === document.getElementsByTagName('P'), \
              ps !== document.getElementsByTagName('p'), document.getElementsByTagName('*').length, \
              document.getElementsByTagName('foreignObject').length, \
              document.getElementsByTagName('foreignobject').length, \
              document.getElementsByTagNameNS('http://www.w3.org/2000/svg', '*').length, \
              document.getElementsByTagNameNS('*', 'p').length, \
              document.getElementsByTagNameNS('', 'p').length].join()",
            "[object HTMLCollection],2,true,true,8,1,0,2,2,0",
        );
        check(
            &mut page,
            "var bs = document.getElementsByClassName('b'); \
             [bs.length, document.getElementsByClassName(' b  a ').length, \
              document.getElementsByClassName('B').length, document.getElementsByClassName('').length, \
              bs === document.getElementsByClassName('b')].join()",
            "3,1,0,0,true",
        );
        check(
            &mut page,
            "var div = document.body.firstChild; div.appendChild(document.createElement('p')); \
             var n = ps.length; div.removeChild(div.firstChild); [n, ps.length, bs.length].join()",
            "3,2,2",
        );
        let mut quirks = load("<div class=Foo></div>");
        check(
            &mut quirks,
            "document.getElementsByClassName('fOO').length",
            "1",
        );
    });
}

#[test]
fn html_collection_items_and_names() {
    js::on_tab_thread(|| {
        let mut page = load(
            "<!doctype html><body><form id=one name=first></form><form name=second></form>\
             <form id=length></form><form id=item></form><form name=''></form></body>",
        );
        js::run_clean(&mut page, "var forms = document.forms;");
        check(
            &mut page,
            "[forms.length, forms === document.forms, forms.item(0) === forms[0], \
              forms.namedItem('one') === forms[0], forms.namedItem('first') === forms[0], \
              forms.namedItem('second') === forms[1], forms.namedItem('') , forms.namedItem('nope'), \
              forms.one === forms[0], forms.second === forms[1], typeof forms.length, \
              typeof forms.item, forms.namedItem('length') === forms[2]].join()",
            "5,true,true,true,true,true,,,true,true,number,function,true",
        );
        check(
            &mut page,
            "[Object.keys(forms).join('/'), Object.getOwnPropertyNames(forms).join('/'), \
              'one' in forms, 'nope' in forms, \
              Object.getOwnPropertyDescriptor(forms, 'one').enumerable, \
              Object.getOwnPropertyDescriptor(forms, '0').enumerable].join(' ')",
            "0/1/2/3/4 0/1/2/3/4/one/first/second true false false true",
        );
        check(
            &mut page,
            "var seen = []; for (const f of forms) seen.push(f.nodeName); \
             [seen.length, typeof forms.forEach, typeof forms[Symbol.iterator], \
              forms[Symbol.iterator] === Array.prototype.values, forms.item(-1), forms.item(9)].join()",
            "5,undefined,function,true,,",
        );
        check(
            &mut page,
            "'use strict'; var e = []; for (const f of [() => { forms[0] = 1; }, () => { forms.one = 1; }, \
               () => { forms[7] = 1; }, () => Object.defineProperty(forms, 'one', { value: 1 })]) \
               { try { f(); e.push('ok'); } catch (x) { e.push(x.name); } } \
             e.concat(forms.one === forms[0], forms[7]).join()",
            "TypeError,TypeError,TypeError,TypeError,true,",
        );
        check(
            &mut page,
            "var e = []; try { HTMLCollection.prototype.namedItem.call(document.body.childNodes, 'x'); } \
             catch (x) { e.push(x.name); } try { forms.namedItem(); } catch (x) { e.push(x.name); } e.join()",
            "TypeError,TypeError",
        );
    });
}

#[test]
fn document_collections() {
    js::on_tab_thread(|| {
        let mut page = load(
            "<!doctype html><body><img><img><embed><a href=x>l</a><a name=n>n</a>\
             <map><area href=y></map><a>none</a><script>1</script><form></form>\
             <svg><a href=z /></svg></body>",
        );
        check(
            &mut page,
            "[document.images.length, document.embeds.length, document.plugins === document.embeds, \
              document.links.length, document.anchors.length, document.scripts.length, \
              document.forms.length, document.applets.length, \
              Object.prototype.toString.call(document.applets)].join()",
            "2,1,true,2,1,1,1,0,[object HTMLCollection]",
        );
        check(
            &mut page,
            "var images = document.images; document.body.appendChild(document.createElement('img')); \
             document.body.removeChild(document.body.firstChild); \
             [images.length, images === document.images].join()",
            "2,true",
        );
        check(
            &mut page,
            "var d = document.implementation.createHTMLDocument(''); \
             d.body.appendChild(d.createElement('img')); \
             [d.images.length, d.images !== document.images, d.getElementsByTagName('*').length, \
              d.getElementsByTagName('IMG').length].join()",
            "1,true,5,1",
        );
    });
}

#[test]
fn hostile_collection_use() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body><p>x</p></body>");
        // Distinct queries are cached in a bounded table and stay correct.
        check(
            &mut page,
            "var ok = true; for (var i = 0; i < 3000; i++) { \
               var c = document.getElementsByTagName('p' + (i % 2 ? '' : i)); \
               if (c.length !== (i % 2 ? 1 : 0)) ok = false; } \
             ok && document.getElementsByTagName('p') === document.getElementsByTagName('p')",
            "true",
        );
        check(
            &mut page,
            "var long = 'x'.repeat(100000); var a = document.getElementsByClassName(long); \
             [a.length, a.namedItem(long), document.getElementsByTagName(long).length].join()",
            "0,,0",
        );
        check(
            &mut page,
            "var list = document.body.childNodes; \
             [list[4294967294], list[4294967295], list[-0] === list[0], list['00'], list[1.5], \
              list['-1'], Reflect.ownKeys(list).length, Object.getOwnPropertyNames(list).join()].join()",
            ",,true,,,,1,0",
        );
        // Proxies around collections are not collections.
        check(
            &mut page,
            "var e; try { NodeList.prototype.item.call(new Proxy(document.body.childNodes, {}), 0); } \
             catch (x) { e = x.name; } e",
            "TypeError",
        );
        // Collections over trees that change during iteration.
        check(
            &mut page,
            "var all = document.getElementsByTagName('*'); var n = 0; \
             for (const el of all) { if (n++ > 50) break; document.body.appendChild(document.createElement('i')); } n",
            "52",
        );
    });
}

#[test]
fn dom_token_list() {
    js::on_tab_thread(|| {
        let mut page = load("<!doctype html><body><p class='  a b a '>x</p></body>");
        if !has_element_members(&mut page) {
            return;
        }
        js::run_clean(
            &mut page,
            "var p = document.body.firstChild; var cl = p.classList;",
        );
        check(
            &mut page,
            "[cl === p.classList, Object.prototype.toString.call(cl), cl.length, cl[0], cl[1], cl[2], \
              cl.item(1), cl.item(5), cl.contains('a'), cl.contains(''), cl.value, String(cl), \
              [...cl].join('+'), Object.keys(cl).join('+')].join()",
            "true,[object DOMTokenList],2,a,b,,b,,true,false,  a b a ,  a b a ,a+b,0+1",
        );
        check(
            &mut page,
            "cl.add('c', 'a'); var v1 = p.getAttribute('class'); cl.remove('a'); var v2 = cl.value; \
             [v1, v2, cl.toggle('d'), cl.toggle('d'), cl.toggle('e', false), cl.toggle('b', true), \
              cl.replace('b', 'z'), cl.replace('nope', 'y'), cl.value].join('|')",
            "a b c|b c|true|false|false|true|true|false|z c",
        );
        check(
            &mut page,
            "var e = []; function t(f) { try { f(); e.push('ok'); } catch (x) { e.push(x.name); } } \
             t(() => cl.add('')); t(() => cl.add('a b')); t(() => cl.remove('\\t')); \
             t(() => cl.toggle('')); t(() => cl.replace('', 'x')); t(() => cl.replace('x y', '')); \
             t(() => cl.supports('a')); t(() => cl.toggle()); t(() => cl.add('ok', '')); \
             e.concat(cl.value).join()",
            "SyntaxError,InvalidCharacterError,InvalidCharacterError,SyntaxError,SyntaxError,\
             SyntaxError,TypeError,TypeError,SyntaxError,z c",
        );
        check(
            &mut page,
            "var q = document.createElement('q'); var ql = q.classList; \
             ql.remove('x'); var had = q.getAttribute('class'); ql.add(); var had2 = q.getAttribute('class'); \
             ql.value = ' m  n '; [had, had2, ql.length, q.getAttribute('class'), ql.contains('n')].join('|')",
            "||2| m  n |true",
        );
        check(
            &mut page,
            "p.setAttribute('class', 'live list'); [cl.length, cl[1]].join()",
            "2,list",
        );
    });
}

#[test]
fn dom_string_map() {
    js::on_tab_thread(|| {
        let mut page = load(
            "<!doctype html><body><div data-foo-bar=1 data-x data-Upper=2 data--y=3 data-=4>\
             </div></body>",
        );
        if !has_element_members(&mut page) {
            return;
        }
        js::run_clean(
            &mut page,
            "var div = document.body.firstChild; var ds = div.dataset;",
        );
        check(
            &mut page,
            "[ds === div.dataset, Object.prototype.toString.call(ds), ds.fooBar, ds.x, ds.upper, \
              ds.Y, ds[''], Object.keys(ds).join('/'), 'fooBar' in ds, 'foo-bar' in ds].join()",
            "true,[object DOMStringMap],1,,2,3,4,fooBar/x/upper/Y/,true,false",
        );
        check(
            &mut page,
            "ds.newValue = 5; ds.toString = 'shadow'; delete ds.x; \
             [div.getAttribute('data-new-value'), div.getAttribute('data-to-string'), ds.toString, \
              div.getAttribute('data-x'), delete ds.nothing].join()",
            "5,shadow,shadow,,true",
        );
        check(
            &mut page,
            "var e = []; function t(f) { try { f(); e.push('ok'); } catch (x) { e.push(x.name); } } \
             t(() => { ds['foo-bar'] = 1; }); t(() => { ds['a b'] = 1; }); t(() => { ds['x>'] = 1; }); \
             t(() => { ds.ok = { toString() { throw new RangeError('v'); } }; }); \
             t(() => { ds.Fine = 'F'; }); e.concat(div.getAttribute('data--fine'), 'ok' in ds).join()",
            "SyntaxError,InvalidCharacterError,InvalidCharacterError,RangeError,ok,F,false",
        );
    });
}
