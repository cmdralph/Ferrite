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

const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAGQAAABkCAYAAABw4pVUAAAAPklEQVR42u3BMQEAAADCoPVPbQsvoAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgKcBnKQAAdh7HF4AAAAASUVORK5CYII=";

/// Render until `done` (a script expression) is true, or give up.
fn settle(page: &mut ferrite_engine::HeadlessPage, done: &str) {
    for _ in 0..400 {
        page.render();
        if js::eval(page, done) == "true" {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Render a few more times, so that anything that is going to happen has.
fn settle_more(page: &mut ferrite_engine::HeadlessPage) {
    for _ in 0..30 {
        page.render();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// HTML §4.8.4.3: an `<img>` whose request finished fires `load`, one
/// whose request failed fires `error`, and a request replaced before it
/// finished fires nothing. The window's `load` event comes after the last
/// of them: an image delays it until its own event task has run. Each
/// request starts from the previous one's handler, so the order is fixed.
#[test]
fn image_elements_fire_load_and_error() {
    js::on_tab_thread(|| {
        let mut page = js::page(&format!(
            "<!doctype html><img id=ok><img id=bad><img id=sw><script>\
             globalThis.log = [];\
             const bad = 'data:image/png;base64,AAAA';\
             const [ok, b, sw] = ['ok', 'bad', 'sw'].map(id => document.getElementById(id));\
             ok.onload = () => {{ log.push('ok:load'); b.src = bad; sw.src = '{PNG}'; sw.src = bad; }};\
             b.onerror = () => log.push('bad:error');\
             sw.onload = () => log.push('sw:load');\
             sw.onerror = () => log.push('sw:error');\
             addEventListener('load', () => log.push('window:load'));\
             ok.src = '{PNG}';\
             </script>"
        ));
        settle(&mut page, "log.length == 4");
        settle_more(&mut page);
        assert_eq!(
            js::eval(&mut page, "log.join()"),
            "ok:load,bad:error,sw:error,window:load"
        );
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

/// A headless load returns only after the window's `load` event: the event
/// tasks of images, including the one a handler's new `src` (already
/// decoded) queues at once, delay it. Nothing here pumps the page again
/// after the load returns.
#[test]
fn headless_load_waits_for_the_window_load_event() {
    js::on_tab_thread(|| {
        let page = js::page(&format!(
            "<!doctype html><img id=a><img id=b><script>\
             const [a, b] = ['a', 'b'].map(id => document.getElementById(id));\
             a.onload = () => {{ b.src = '{PNG}'; }};\
             addEventListener('load', () => {{\
               document.body.append(document.createElement('hr'));\
             }});\
             a.src = '{PNG}';\
             </script>"
        ));
        assert_eq!(
            page.ready_state(),
            ferrite_engine::DocumentReadyState::Complete
        );
        assert!(page.dump_dom().contains("<hr>"), "{}", page.dump_dom());
    });
}

/// After the window's `load` event an `<img>` event is an ordinary task: a
/// page that keeps switching an image must not keep the load from ending.
#[test]
fn headless_load_ends_while_a_page_keeps_switching_an_image() {
    js::on_tab_thread(|| {
        // The same picture under another URL.
        let other = PNG.replace("image/png", "image/png;v=2");
        let mut page = js::page(&format!(
            "<!doctype html><img id=a src='{PNG}'><img src='{other}'><script>\
             const a = document.getElementById('a');\
             globalThis.n = 0;\
             addEventListener('load', () => {{\
               a.onload = () => {{ a.src = ++n % 2 ? '{PNG}' : '{other}'; }};\
               a.src = '{other}';\
             }});\
             </script>"
        ));
        assert!(!page.timed_out());
        assert_eq!(js::eval(&mut page, "document.readyState"), "complete");
        settle(&mut page, "n > 3");
        check(&mut page, &[("n > 3", "true")]);
        assert!(!page.timed_out());
    });
}

/// HTML §4.8.4.3: leaving the document is not a relevant mutation, so the
/// request of a removed `<img>` goes on and fires its event, and inserting
/// the element again with the same source makes no new request.
#[test]
fn image_requests_survive_removal() {
    js::on_tab_thread(|| {
        // Removed before the response arrives.
        let mut page = js::page(&format!(
            "<!doctype html><img id=i src='{PNG}'><script>\
             globalThis.log = [];\
             const i = document.getElementById('i');\
             i.onload = () => log.push('load');\
             i.remove();\
             </script>"
        ));
        settle(&mut page, "log.length == 1");
        settle_more(&mut page);
        assert_eq!(js::eval(&mut page, "log.join()"), "load");
        // Inserted again: no second event, and the image is shown.
        js::run_clean(&mut page, "document.body.append(i);");
        settle_more(&mut page);
        assert_eq!(js::eval(&mut page, "log.join()"), "load");
        assert_eq!(
            js::eval(&mut page, "i.getBoundingClientRect().width"),
            "100"
        );
        // Another source is another request.
        js::run_clean(
            &mut page,
            "i.remove(); i.src = 'data:image/png;base64,AAAA'; document.body.append(i); i.onerror = () => log.push('error');",
        );
        settle(&mut page, "log.length == 2");
        assert_eq!(js::eval(&mut page, "log.join()"), "load,error");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

/// A new `src` replaces the request of an `<img>` that is outside the
/// document: the old request fires nothing, the new one fires its event
/// once, and inserting the element makes no further request or event.
#[test]
fn detached_image_with_a_new_src_fires_only_for_it() {
    js::on_tab_thread(|| {
        let mut page = js::page(&format!(
            "<!doctype html><img id=i src='{PNG}'><script>\
             globalThis.log = [];\
             const i = document.getElementById('i');\
             i.onload = () => log.push('load:' + i.src.slice(0, 15));\
             i.onerror = () => log.push('error');\
             i.remove();\
             i.src = 'data:image/png;base64,AAAA';\
             </script>"
        ));
        settle(&mut page, "log.length >= 1");
        settle_more(&mut page);
        assert_eq!(js::eval(&mut page, "log.join()"), "error");
        js::run_clean(&mut page, "document.body.append(i);");
        settle_more(&mut page);
        assert_eq!(js::eval(&mut page, "log.join()"), "error");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

/// The same for the `<source>` of a detached `<picture>`'s image.
#[test]
fn detached_picture_source_change_replaces_the_request() {
    js::on_tab_thread(|| {
        let mut page = js::page(&format!(
            "<!doctype html><picture id=p><source id=s srcset='{PNG}'><img id=i></picture>\
             <script>\
             globalThis.log = [];\
             const [p, s, i] = ['p', 's', 'i'].map(id => document.getElementById(id));\
             i.onload = () => log.push('load');\
             i.onerror = () => log.push('error');\
             p.remove();\
             s.srcset = 'data:image/png;base64,AAAA';\
             </script>"
        ));
        settle(&mut page, "log.length >= 1");
        settle_more(&mut page);
        assert_eq!(js::eval(&mut page, "log.join()"), "error");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

/// An `<img>` outside the document whose request finished reports its
/// image: in its own `load` event it is `complete` and has its natural
/// size, and `decode()` settles.
#[test]
fn detached_image_reports_its_loaded_image() {
    js::on_tab_thread(|| {
        let mut page = js::page(&format!(
            "<!doctype html><img id=i src='{PNG}'><script>\
             globalThis.log = [];\
             const i = document.getElementById('i');\
             i.onload = async () => {{\
               log.push([i.complete, i.naturalWidth, i.naturalHeight].join());\
               await i.decode();\
               log.push('decoded');\
             }};\
             i.remove();\
             </script>"
        ));
        settle(&mut page, "log.length == 2");
        settle_more(&mut page);
        assert_eq!(js::eval(&mut page, "log.join(';')"), "true,100,100;decoded");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

/// A load handler that takes the element out and puts it back later (the
/// usual way of recycling images) gets one event, not one per insertion.
#[test]
fn image_events_do_not_repeat_when_the_element_moves() {
    js::on_tab_thread(|| {
        let mut page = js::page(&format!(
            "<!doctype html><img id=i src='{PNG}'><script>\
             globalThis.log = []; globalThis.back = false;\
             const i = document.getElementById('i');\
             i.onload = () => {{\
               log.push('load'); i.remove();\
               setTimeout(() => {{ document.body.append(i); back = true; }}, 0);\
             }};\
             </script>"
        ));
        settle(&mut page, "back");
        settle_more(&mut page);
        assert_eq!(js::eval(&mut page, "log.join()"), "load");
        assert_eq!(js::eval(&mut page, "document.body.contains(i)"), "true");
    });
}

/// HTML §4.8.4.3 "update the image data": an `error` event for a `src`
/// that is empty or does not parse, so that its handler can fall back to
/// another image; none for an `<img>` without any source.
#[test]
fn image_without_a_usable_source_fires_error() {
    js::on_tab_thread(|| {
        let mut page = js::page(&format!(
            "<!doctype html><img id=a src=''><img id=b src='http://[bad'><img id=c>\
             <script>\
             globalThis.log = [];\
             const [a, b, c] = ['a', 'b', 'c'].map(id => document.getElementById(id));\
             for (const i of [a, b, c]) {{\
               i.onerror = () => log.push(i.id + ':error');\
               i.onload = () => log.push(i.id + ':load');\
             }}\
             a.addEventListener('error', () => {{ a.src = '{PNG}'; }});\
             addEventListener('load', () => log.push('window:load'));\
             </script>"
        ));
        settle(&mut page, "log.length == 4");
        settle_more(&mut page);
        assert_eq!(
            js::eval(&mut page, "log.join()"),
            "a:error,b:error,a:load,window:load"
        );
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

/// More images than the per-document limit: the ones refused get `error`.
/// And more `load` events than one batch used to hold: every image sharing
/// a URL hears of it.
#[test]
fn image_events_are_not_dropped() {
    js::on_tab_thread(|| {
        let mut page = js::page(&format!(
            "<!doctype html><body><script>\
             globalThis.n = 0; globalThis.errors = 0;\
             for (let k = 0; k < 5000; k++) {{\
               const i = document.createElement('img');\
               i.onload = () => n++;\
               i.src = '{PNG}';\
               document.body.append(i);\
             }}\
             for (let k = 0; k < 4100; k++) {{\
               const i = document.createElement('img');\
               i.onerror = () => errors++;\
               i.src = 'data:,' + k;\
               document.body.append(i);\
             }}\
             </script>"
        ));
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
        settle(&mut page, "n == 5000 && errors == 4100");
        assert_eq!(js::eval(&mut page, "n + ',' + errors"), "5000,4100");
    });
}

/// HTML §4.2.6 `HTMLStyleElement.disabled` is the disabled flag of the
/// element's sheet (CSSOM §6.1.1): set for a titled sheet outside the
/// preferred set (so a theme switcher can clear it), kept when `media`
/// changes, and set on the sheet the script's own earlier changes made.
#[test]
fn style_disabled_is_the_flag_of_the_current_sheet() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><style id=s>p { color: rgb(255, 0, 0) }</style>\
             <style id=a title=A>#p { padding-left: 10px }</style>\
             <style id=b title=B>#p { padding-top: 20px }</style><p id=p>x</p>",
        );
        let top = "getComputedStyle(document.getElementById('p')).paddingTop";
        let color = "getComputedStyle(document.getElementById('p')).color";
        // Titled sheets outside the preferred set start disabled.
        check(
            &mut page,
            &[
                ("[s, a, b].map(e => e.disabled).join()", "false,false,true"),
                (top, "0px"),
            ],
        );
        js::run_clean(&mut page, "b.disabled = false;");
        check(&mut page, &[("b.disabled", "false"), (top, "20px")]);
        js::run_clean(&mut page, "b.disabled = true;");
        check(&mut page, &[("b.disabled", "true"), (top, "0px")]);
        // A new `title` or `media` is the same sheet: it stays as it was.
        js::run_clean(&mut page, "a.title = 'Z';");
        check(
            &mut page,
            &[
                ("a.disabled", "false"),
                (
                    "getComputedStyle(document.getElementById('p')).paddingLeft",
                    "10px",
                ),
            ],
        );
        check(&mut page, &[(color, "rgb(255, 0, 0)")]);
        js::run_clean(
            &mut page,
            "s.disabled = true; s.media = 'screen'; b.title = 'C';",
        );
        check(
            &mut page,
            &[
                ("s.disabled", "true"),
                ("b.disabled", "true"),
                (color, "rgb(0, 0, 0)"),
            ],
        );
        // Script's own earlier changes to the element come first.
        js::run_clean(
            &mut page,
            "const t = document.createElement('style');\
             t.textContent = 'p { color: rgb(0, 0, 255) }';\
             document.head.append(t);\
             t.firstChild.data = 'p { color: rgb(0, 128, 0) }';\
             globalThis.t = t; t.disabled = true;",
        );
        check(
            &mut page,
            &[("t.disabled", "true"), (color, "rgb(0, 0, 0)")],
        );
        js::run_clean(&mut page, "t.disabled = false;");
        check(
            &mut page,
            &[("t.disabled", "false"), (color, "rgb(0, 128, 0)")],
        );
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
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

#[test]
fn inner_text_of_a_very_deep_tree_does_not_overflow_the_stack() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><div id=root></div>");
        js::run_clean(
            &mut page,
            "let e = document.createTextNode('leaf'); \
             for (let i = 0; i < 200000; i++) { const d = document.createElement('span'); d.appendChild(e); e = d; } \
             root.appendChild(e);",
        );
        assert_eq!(js::eval(&mut page, "root.innerText"), "leaf");
        // Block boxes, select contents and table separators keep their
        // breaks on the iterative walk.
        let mut page = js::page(
            "<!doctype html><div id=d><p>a</p><select><option>x<option>y</select><table>\
             <tr><td>1<td>2<tr><td>3</table>b<br>c</div>",
        );
        assert_eq!(
            js::eval(&mut page, "JSON.stringify(d.innerText)"),
            "\"a\\n\\nx\\ny\\n1\\t2\\n3\\nb\\nc\""
        );
    });
}

#[test]
fn form_property_access_and_control_loops_scale_linearly() {
    use std::time::{Duration, Instant};
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><form id=f></form>");
        js::run_clean(
            &mut page,
            "for (let i = 0; i < 4000; i++) { const x = document.createElement('input'); x.name = 'n' + i; f.appendChild(x); }",
        );
        let t = Instant::now();
        let out = js::eval(
            &mut page,
            "let v = 0; for (let i = 0; i < f.elements.length; i++) v += f.elements[i].value.length + 1; \
             for (let i = 0; i < 1000; i++) v += f.action.length > 0; v",
        );
        let elapsed = t.elapsed();
        assert_eq!(out, "5000");
        assert!(
            elapsed < Duration::from_millis(400),
            "f.elements loop took {elapsed:?}"
        );
        // Named properties still come from the index.
        check(
            &mut page,
            &[
                ("f.n7.name", "n7"),
                ("f.elements.namedItem('n9').name", "n9"),
                ("f.n4000 === undefined", "true"),
            ],
        );

        // Controls associated through the form attribute, before their form.
        let mut page = js::page("<!doctype html><div id=d></div><form id=f></form>");
        js::run_clean(
            &mut page,
            "for (let i = 0; i < 8000; i++) { const x = document.createElement('input'); x.setAttribute('form', 'f'); d.appendChild(x); }",
        );
        let t = Instant::now();
        let out = js::eval(
            &mut page,
            "document.body.append(document.createElement('b')); f.length",
        );
        let elapsed = t.elapsed();
        assert_eq!(out, "8000");
        assert!(
            elapsed < Duration::from_millis(100),
            "one f.length took {elapsed:?}"
        );
    });
}

#[test]
fn form_named_properties_follow_controls_then_images() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><form id=f><input id=a name=b><img name=b><img id=pic>\
             <input name=r type=radio><input id=r type=radio></form>\
             <input form=f id=late><div id=f2></div>",
        );
        check(
            &mut page,
            &[
                ("f.a.localName + f.b.localName", "inputinput"),
                ("f.pic.localName", "img"),
                ("f.r instanceof RadioNodeList", "true"),
                ("f.r.length", "2"),
                ("f.late === late", "true"),
                (
                    "Object.getOwnPropertyNames(f).join()",
                    "0,1,2,3,a,b,r,late,pic",
                ),
                // The first element with the id in tree order owns the
                // controls that name it.
                (
                    "f2.id = 'f'; const g = document.createElement('form'); g.id = 'f'; \
                     document.body.prepend(g); [late.form === g, g.length].join()",
                    "true,1",
                ),
            ],
        );
    });
}

#[test]
fn radio_node_list_value_uses_its_own_nodes() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><form id=f><input type=radio name=a value=1><input type=radio name=a value=2></form>\
             <input type=radio name=z value=other checked id=other>",
        );
        js::run_clean(
            &mut page,
            "Object.defineProperty(NodeList.prototype, '2', { get() { return other; }, configurable: true });",
        );
        assert_eq!(js::eval(&mut page, "f.a.length"), "2");
        assert_eq!(js::eval(&mut page, "JSON.stringify(f.a.value)"), "\"\"");
        js::run_clean(&mut page, "f.a.value = '2';");
        assert_eq!(js::eval(&mut page, "f.a.value"), "2");
        assert_eq!(
            throws(&mut page, "Object.create(RadioNodeList.prototype).value"),
            "TypeError"
        );
        // A proxy that claims the prototype is not a RadioNodeList, and
        // its traps never run.
        assert_eq!(
            js::eval(
                &mut page,
                "(() => { const desc = Object.getOwnPropertyDescriptor(RadioNodeList.prototype, 'value'); \
                 let gets = 0; \
                 const p = new Proxy({}, { getPrototypeOf() { return RadioNodeList.prototype; }, get() { gets++; return document.body; } }); \
                 try { desc.get.call(p); return 'none' } catch (e) { return e.name + gets } })()"
            ),
            "TypeError0"
        );
        // Neither is a querySelectorAll list given its prototype.
        assert_eq!(
            throws(
                &mut page,
                "Object.setPrototypeOf(document.querySelectorAll('input'), RadioNodeList.prototype).value"
            ),
            "TypeError"
        );
    });
}

#[test]
fn radio_group_stays_exclusive_when_parsed_renamed_or_inserted() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><form><input type=radio name=r id=r1 checked><input type=radio name=r id=r2 checked>\
             <input type=radio name=q id=r3 checked></form>",
        );
        check(
            &mut page,
            &[
                (
                    "[r1.checked, r2.checked, document.querySelectorAll('[name=r]:checked').length].join()",
                    "false,true,1",
                ),
                (
                    "r3.name = 'r'; [r1.checked, r2.checked, r3.checked].join()",
                    "false,false,true",
                ),
                (
                    "const x = document.createElement('input'); x.type = 'radio'; x.name = 'r'; x.defaultChecked = true; \
                     document.forms[0].appendChild(x); [r1.checked, r2.checked, r3.checked, x.checked].join()",
                    "false,false,false,true",
                ),
                // A type change is signalled: a checked checkbox becoming a
                // radio button joins the group.
                (
                    "const c = document.createElement('input'); c.type = 'checkbox'; c.name = 'r'; c.checked = true; \
                     document.forms[0].appendChild(c); c.type = 'radio'; [x.checked, c.checked].join()",
                    "false,true",
                ),
                ("document.querySelectorAll(':checked').length", "1"),
                // Another tree is another group; a clone keeps its
                // checkedness.
                (
                    "const y = x.cloneNode(); y.checked = true; [y.checked, c.checked, c.cloneNode().checked].join()",
                    "true,true,true",
                ),
                // The dirty checkedness survives changes of the attribute,
                // which a clean control follows.
                (
                    "r1.checked = true; r1.removeAttribute('checked'); r1.setAttribute('checked', ''); \
                     r1.removeAttribute('checked'); [r1.checked, c.checked].join()",
                    "true,false",
                ),
                (
                    "r2.setAttribute('checked', ''); [r1.checked, r2.checked].join()",
                    "false,true",
                ),
                (
                    "r2.removeAttribute('checked'); [r1.checked, r2.checked].join()",
                    "false,false",
                ),
            ],
        );
    });
}

#[test]
fn checking_radios_in_a_large_group_scales_linearly() {
    use std::time::{Duration, Instant};
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><form id=f></form>");
        js::run_clean(
            &mut page,
            "for (let i = 0; i < 4000; i++) { const x = document.createElement('input'); x.type = 'radio'; x.name = 'r'; f.appendChild(x); }",
        );
        let t = Instant::now();
        js::run_clean(
            &mut page,
            "for (const r of f.querySelectorAll('input')) r.checked = true;",
        );
        let elapsed = t.elapsed();
        check(
            &mut page,
            &[
                ("f.querySelectorAll(':checked').length", "1"),
                ("f.lastChild.checked", "true"),
            ],
        );
        assert!(
            elapsed < Duration::from_millis(400),
            "checking 4000 radios took {elapsed:?}"
        );

        let mut page = js::page("<!doctype html><div id=d></div><form id=f></form>");
        js::run_clean(
            &mut page,
            "for (let i = 0; i < 4000; i++) { const x = document.createElement('input'); x.type = 'radio'; x.name = 'r'; x.setAttribute('form', 'f'); d.appendChild(x); }",
        );
        let t = Instant::now();
        js::run_clean(&mut page, "d.firstChild.checked = true;");
        let elapsed = t.elapsed();
        assert!(
            elapsed < Duration::from_millis(30),
            "one check took {elapsed:?}"
        );

        // Parsing many checked radios of one group stays linear too.
        let html = format!(
            "<!doctype html><form>{}</form>",
            "<input type=radio name=p checked>".repeat(4000)
        );
        let t = Instant::now();
        let mut page = js::page(&html);
        assert_eq!(
            js::eval(&mut page, "document.querySelectorAll(':checked').length"),
            "1"
        );
        let elapsed = t.elapsed();
        assert!(
            elapsed < Duration::from_millis(1500),
            "parsing 4000 checked radios took {elapsed:?}"
        );
    });
}

#[test]
fn iterating_a_large_select_scales_linearly() {
    use std::time::{Duration, Instant};
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><select id=s></select>");
        js::run_clean(&mut page, "s.length = 5000;");
        let t = Instant::now();
        let out = js::eval(
            &mut page,
            "let k = 0; for (const o of s.options) if (o.selected) k++; let m = 0; \
             for (let i = 0; i < s.length; i++) if (s[i] && s[i].index === i) m++; k + ',' + m",
        );
        let elapsed = t.elapsed();
        assert_eq!(out, "1,5000");
        assert!(
            elapsed < Duration::from_millis(300),
            "select loops took {elapsed:?}"
        );
        // The memoized selection follows script changes.
        check(
            &mut page,
            &[
                (
                    "s[3].selected = true; [s.selectedIndex, s[0].selected].join()",
                    "3,false",
                ),
                ("s.selectedIndex = -1; s.selectedIndex", "-1"),
                ("s[4].setAttribute('selected', ''); s.selectedIndex", "4"),
                ("s.remove(4); s.selectedIndex", "0"),
            ],
        );
    });
}

#[test]
fn inserting_a_selected_option_deselects_the_others() {
    js::on_tab_thread(|| {
        let mut page =
            js::page("<!doctype html><select id=s><option>a</option><option>b</option></select>");
        check(
            &mut page,
            &[
                (
                    "s.selectedIndex = 1; s.add(new Option('x', 'x', false, true), 0); [s.selectedIndex, s.value].join()",
                    "0,x",
                ),
                (
                    "const o = document.createElement('option'); o.defaultSelected = true; o.text = 'y'; \
                     s.insertBefore(o, s.firstChild); [s.selectedIndex, s.value, s.options[1].selected].join()",
                    "0,y,false",
                ),
                (
                    "const g = document.createElement('optgroup'); g.append(new Option('z', 'z', true, true)); \
                     s.append(g); [s.selectedIndex, s.value].join()",
                    "4,z",
                ),
                // An unselected option inserted later changes nothing.
                ("s.add(new Option('w'), 0); s.value", "z"),
            ],
        );
        // A multiple select keeps every selected option.
        let mut page = js::page(
            "<!doctype html><select id=s multiple><option selected>a</option><option>b</option></select>",
        );
        assert_eq!(
            js::eval(
                &mut page,
                "s.add(new Option('x', 'x', false, true)); [s.options[0].selected, s.options[2].selected].join()"
            ),
            "true,true"
        );
    });
}

#[test]
fn options_add_before_the_select_itself_throws() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><select id=s><option>a</option></select>");
        assert_eq!(
            throws(&mut page, "s.add(new Option('q'), s)"),
            "NotFoundError"
        );
        assert_eq!(
            throws(&mut page, "s.options.add(new Option('q'), s)"),
            "NotFoundError"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "s.length + ' ' + document.body.firstChild.nodeName"
            ),
            "1 SELECT"
        );
    });
}

#[test]
fn tab_index_default_follows_the_html_list() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><details><summary id=sm>s</summary><summary id=s2>t</summary></details>",
        );
        check(
            &mut page,
            &[
                (
                    "['a','area','button','frame','iframe','input','object','select','textarea','div','span','summary','audio']\
                     .map(n => n + '=' + document.createElement(n).tabIndex).join()",
                    "a=0,area=0,button=0,frame=0,iframe=0,input=0,object=0,select=0,textarea=0,div=-1,span=-1,summary=-1,audio=-1",
                ),
                (
                    "(() => { const i = document.createElement('input'); i.type = 'hidden'; return i.tabIndex })()",
                    "0",
                ),
                (
                    "document.createElementNS('http://www.w3.org/2000/svg', 'a').tabIndex",
                    "0",
                ),
                ("[sm.tabIndex, s2.tabIndex].join()", "0,-1"),
                (
                    "(() => { const d = document.createElement('div'); d.tabIndex = 3; return d.tabIndex })()",
                    "3",
                ),
            ],
        );
    });
}

#[test]
fn range_value_is_step_aligned_and_serialized_as_javascript_numbers() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html>");
        let mut range = |setup: &str| {
            js::eval(
                &mut page,
                &format!(
                    "(() => {{ const i = document.createElement('input'); i.type = 'range'; {setup}; return i.value }})()"
                ),
            )
        };
        assert_eq!(range("i.value = '5.5'"), "6");
        assert_eq!(range("i.value = '5.4'"), "5");
        assert_eq!(range("i.step = 'any'; i.value = '5.5'"), "5.5");
        assert_eq!(range("i.min = '0'; i.max = '1e-7'"), "0");
        assert_eq!(range("i.max = '1e21'; i.value = '1e21'"), "1e+21");
        assert_eq!(range("i.step = '0.1'; i.value = '0.33'"), "0.3");
        assert_eq!(range("i.min = '1'; i.step = '4'; i.value = '100'"), "97");
        assert_eq!(range("i.step = '0'; i.value = '2.6'"), "3");
        assert_eq!(range("i.value = 'x'"), "50");
    });
}

#[test]
fn progress_with_an_unparseable_value_is_determinate() {
    js::on_tab_thread(|| {
        let mut page = js::page(
            "<!doctype html><progress id=p value=abc></progress><progress id=q></progress>\
             <progress id=r value=3 max=4></progress>",
        );
        assert_eq!(
            js::eval(&mut page, "[p.position, q.position, r.position].join()"),
            "0,-1,0.75"
        );
    });
}
