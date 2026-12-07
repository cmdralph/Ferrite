//! The HTML element interfaces end to end: real pages running Boa, the
//! interface objects and prototype chains, reflection, the legacy factory
//! functions, and the members that cooperate with the other binding areas
//! (`document`, collections, `DOMTokenList`, `DOMStringMap`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

fn check(page: &mut ferrite_engine::HeadlessPage, cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(js::eval(page, source), *expected, "{source}");
    }
}

/// The name of what `source` throws, or "none".
fn throws(page: &mut ferrite_engine::HeadlessPage, source: &str) -> String {
    js::eval(
        page,
        &format!(
            "(() => {{ try {{ {source}; return 'none'; }} catch (e) {{ return e.name; }} }})()"
        ),
    )
}

#[test]
fn interface_objects_and_prototype_chains() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><p>x</p>");
        check(
            &mut page,
            &[
                (
                    "Object.getPrototypeOf(HTMLElement.prototype) === Element.prototype",
                    "true",
                ),
                (
                    "Object.getPrototypeOf(HTMLAnchorElement.prototype) === HTMLElement.prototype",
                    "true",
                ),
                (
                    "Object.getPrototypeOf(HTMLVideoElement.prototype) === HTMLMediaElement.prototype",
                    "true",
                ),
                (
                    "Object.getPrototypeOf(HTMLAudioElement) === HTMLMediaElement",
                    "true",
                ),
                (
                    "Object.getPrototypeOf(SVGElement.prototype) === Element.prototype",
                    "true",
                ),
                ("HTMLElement.length", "0"),
                ("HTMLElement.name", "HTMLElement"),
                (
                    "Object.prototype.toString.call(HTMLTableCellElement.prototype)",
                    "[object HTMLTableCellElement]",
                ),
                ("typeof HTMLUnknownElement", "function"),
                ("typeof HTMLMarqueeElement", "function"),
                ("typeof HTMLFrameSetElement", "function"),
                ("typeof HTMLDirectoryElement", "function"),
                ("typeof HTMLFontElement", "function"),
                ("typeof HTMLParamElement", "function"),
                ("typeof MathMLElement", "function"),
                ("HTMLMediaElement.HAVE_NOTHING", "0"),
                ("HTMLMediaElement.prototype.NETWORK_LOADING", "2"),
                ("HTMLTrackElement.ERROR", "3"),
                ("HTMLScriptElement.supports('classic')", "true"),
                ("HTMLScriptElement.supports('module')", "false"),
                ("HTMLScriptElement.supports('speculationrules')", "false"),
                (
                    "['tabIndex','dataset','nonce','autofocus'].every(n => n in SVGElement.prototype)",
                    "true",
                ),
            ],
        );
        // Interface objects of elements cannot be constructed directly
        // (no custom element registry), and members check their receiver.
        assert_eq!(throws(&mut page, "new HTMLDivElement()"), "TypeError");
        assert_eq!(throws(&mut page, "HTMLElement()"), "TypeError");
        assert_eq!(
            throws(
                &mut page,
                "Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'lang').set.call({}, 'x')"
            ),
            "TypeError"
        );
        assert_eq!(
            throws(
                &mut page,
                "HTMLImageElement.prototype.decode.call(new Audio())"
            ),
            "TypeError"
        );
    });
}

#[test]
fn legacy_factory_functions() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><p>x</p>");
        check(
            &mut page,
            &[
                ("new Image() instanceof HTMLImageElement", "true"),
                ("Image.length", "0"),
                ("Image.name", "Image"),
                ("new Image(4, 5).width", "0"),
                ("new Image().complete", "true"),
                ("new Image().naturalWidth", "0"),
                ("new Audio() instanceof HTMLAudioElement", "true"),
                ("new Audio().preload", "auto"),
                ("new Audio('a.ogg').src", "https://example.test/dir/a.ogg"),
                ("new Option() instanceof HTMLOptionElement", "true"),
                ("Option.length", "0"),
                ("new Option('t').text", "t"),
                ("new Option('t').value", "t"),
                ("new Option('t', 'v').value", "v"),
                ("new Option('t', 'v', true).defaultSelected", "true"),
                // Selectedness comes from `selected` only, even with
                // `defaultSelected`.
                ("new Option('t', 'v', true).selected", "false"),
                ("new Option('t', 'v', false, true).selected", "true"),
                ("new Option('t', 'v', false, true).defaultSelected", "false"),
                ("new Option().index", "0"),
                ("new Option().form", "null"),
            ],
        );
        // The factories need `new`.
        assert_eq!(throws(&mut page, "Image()"), "TypeError");
        assert_eq!(throws(&mut page, "Option()"), "TypeError");
    });
}

#[test]
fn reflection_on_created_elements() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><p>x</p>");
        check(
            &mut page,
            &[
                (
                    "const i = new Image(); i.crossOrigin = 'bogus'; i.crossOrigin",
                    "anonymous",
                ),
                ("i.crossOrigin = null; i.crossOrigin", "null"),
                ("i.loading", "eager"),
                ("i.loading = 'LAZY'; i.loading", "lazy"),
                ("i.decoding", "auto"),
                ("i.fetchPriority", "auto"),
                ("i.referrerPolicy = 'origin'; i.referrerPolicy", "origin"),
                ("i.referrerPolicy = 'nope'; i.referrerPolicy", ""),
                ("i.src = 'p.png'; i.src", "https://example.test/dir/p.png"),
                ("i.isMap", "false"),
                ("i.isMap = 'yes'; i.isMap", "true"),
                ("i.hspace = -1; i.hspace", "0"),
                ("i.border", ""),
                ("i.lowsrc = 'x'; i.lowsrc", "https://example.test/dir/x"),
                ("i.title = 7; i.title", "7"),
                ("i.lang = null; i.lang", "null"),
                ("i.dir = 'AuTo'; i.dir", "auto"),
                ("i.hidden", "false"),
                ("i.tabIndex", "-1"),
                ("i.tabIndex = '12abc'; i.tabIndex", "0"),
                ("i.tabIndex = ' 12'; i.tabIndex", "12"),
                ("i.tabIndex = -(2 ** 31) - 1; i.tabIndex", "2147483647"),
                ("i.innerText", ""),
                ("const o = new Option(' a  b '); o.label", "a b"),
                ("o.text", "a b"),
                ("o.label = 'L'; o.label", "L"),
                ("o.disabled = true; o.disabled", "true"),
                (
                    "const a = new Audio(); a.controls = true; a.controls",
                    "true",
                ),
                ("a.crossOrigin", "null"),
                ("a.preload = 'NONE'; a.preload", "none"),
                ("a.preload = 'bogus'; a.preload", "metadata"),
                ("a.canPlayType('audio/ogg')", ""),
                ("a.currentSrc", ""),
            ],
        );
        // Hostile values: huge strings and symbols.
        assert_eq!(
            js::eval(&mut page, "i.alt = 'x'.repeat(1 << 20); i.alt.length"),
            "1048576"
        );
        assert_eq!(throws(&mut page, "i.alt = Symbol()"), "TypeError");
        assert_eq!(throws(&mut page, "i.tabIndex = Symbol()"), "TypeError");
        assert_eq!(throws(&mut page, "i.width = 1n"), "TypeError");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

#[test]
fn image_decode_rejects_without_an_image() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><p>x</p>");
        js::run_clean(
            &mut page,
            "globalThis.result = 'pending'; \
             new Image().decode().then(() => result = 'resolved', e => result = e.name);",
        );
        assert_eq!(js::eval(&mut page, "result"), "EncodingError");
    });
}

// ----------------------------------------------------------------------
// With the `Document`, `Node` and `Element` bindings.
// ----------------------------------------------------------------------

#[test]
fn elements_from_the_document_have_their_interfaces() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><a id=a href=x>l</a><x-el id=c></x-el><blink id=b></blink>\
             <form id=f><input id=i name=n></form><select id=s><option>o</select>",
        );
        check(
            &mut page,
            &[
                (
                    "document.getElementById('a') instanceof HTMLAnchorElement",
                    "true",
                ),
                (
                    "Object.getPrototypeOf(document.getElementById('c')) === HTMLElement.prototype",
                    "true",
                ),
                (
                    "document.getElementById('b') instanceof HTMLUnknownElement",
                    "true",
                ),
                (
                    "document.createElement('marquee') instanceof HTMLMarqueeElement",
                    "true",
                ),
                (
                    "document.createElementNS('http://www.w3.org/2000/svg', 'g') instanceof SVGElement",
                    "true",
                ),
                (
                    "document.getElementById('a').href",
                    "https://example.test/dir/x",
                ),
                (
                    "document.getElementById('f') instanceof HTMLFormElement",
                    "true",
                ),
                ("document.getElementById('f').length", "1"),
                ("document.getElementById('f')[0].id", "i"),
                ("document.getElementById('f').n.id", "i"),
                ("document.getElementById('f').elements.length", "1"),
                ("document.getElementById('s').length", "1"),
                ("document.getElementById('s')[0].text", "o"),
                ("document.getElementById('s').options.length", "1"),
            ],
        );
    });
}

#[test]
fn reflection_round_trips_through_attributes() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><div id=d data-foo-bar=1></div><a id=a rel='noopener x'></a>\
             <input id=c type=checkbox><iframe id=f sandbox></iframe>",
        );
        js::run_clean(
            &mut page,
            r#"
            const d = document.getElementById('d');
            const check = (got, want, what) => {
                if (got !== want) throw new Error(`${what}: ${got} !== ${want}`);
            };
            d.title = 'T';
            check(d.getAttribute('title'), 'T', 'title');
            d.setAttribute('dir', 'LTR');
            check(d.dir, 'ltr', 'dir');
            check(d.dataset.fooBar, '1', 'dataset get');
            d.dataset.someValue = 'v';
            check(d.getAttribute('data-some-value'), 'v', 'dataset set');
            const a = document.getElementById('a');
            check(a.relList.length, 2, 'relList');
            check(a.relList.supports('noopener'), true, 'supports');
            a.relList.add('noreferrer');
            check(a.rel, 'noopener x noreferrer', 'rel');
            const f = document.getElementById('f');
            f.sandbox = 'allow-scripts';
            check(f.getAttribute('sandbox'), 'allow-scripts', 'sandbox');
            const c = document.getElementById('c');
            c.setAttribute('checked', '');
            check(c.checked, true, 'checked attribute');
            c.checked = false;
            c.removeAttribute('checked');
            c.setAttribute('checked', '');
            check(c.checked, false, 'dirty checkedness');
            "#,
        );
    });
}

#[test]
fn inner_text_on_a_document() {
    js::on_tab_thread(|| {
        let mut page =
            js::page("<!doctype html><div id=d>a <b>b</b><p>c</p><span hidden>no</span></div>");
        assert_eq!(
            js::eval(&mut page, "document.getElementById('d').innerText"),
            "a b\n\nc"
        );
        js::run_clean(
            &mut page,
            "const d = document.getElementById('d'); d.innerText = 'x\\ny'; \
             if (d.childNodes.length !== 3 || d.childNodes[1].localName !== 'br') \
               throw new Error('fragment');",
        );
    });
}
