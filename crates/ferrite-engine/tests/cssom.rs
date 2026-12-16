//! The CSSOM bindings: `element.style`, `getComputedStyle()`,
//! `matchMedia()` and the `CSS` namespace.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

use ferrite_engine::HeadlessPage;
use ferrite_gfx::Size;

fn eval(page: &mut HeadlessPage, source: &str) -> String {
    js::eval(page, source)
}

/// A scripted page with `body` as its body, in standards mode.
fn page(body: &str) -> HeadlessPage {
    js::page(&format!("<!doctype html><body>{body}</body>"))
}

// ----------------------------------------------------------------------
// element.style
// ----------------------------------------------------------------------

#[test]
fn style_attribute_is_read_through_the_declaration() {
    js::on_tab_thread(|| {
        let mut p =
            page("<div id=a style='color: red; margin: 1px 2px; --Gap: 4px; width:10PX'>x</div>");
        assert_eq!(
            eval(
                &mut p,
                "const s = document.getElementById('a').style; \
                 [s.color, s.margin, s.marginLeft, s.width, s.getPropertyValue('--Gap'), \
                  s.getPropertyValue('--gap'), s.length, s.item(0), s[0], s[99], s.item(99) === ''].join('|')"
            ),
            "red|1px 2px|2px|10px|4px||7|color|color||true"
        );
        assert_eq!(
            eval(&mut p, "s.cssText"),
            "color: red; margin: 1px 2px; --Gap: 4px; width: 10px;"
        );
        assert_eq!(
            eval(
                &mut p,
                "[s.parentRule, typeof s.length, s === document.getElementById('a').style].join()"
            ),
            ",number,true"
        );
        assert_eq!(
            eval(&mut p, "Array.from(s).join()"),
            "color,margin-top,margin-right,margin-bottom,margin-left,--Gap,width"
        );
    });
}

#[test]
fn writes_update_the_attribute_and_attribute_writes_are_seen() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a>x</div>");
        eval(
            &mut p,
            "var a = document.getElementById('a'); a.style.color = 'blue'; 1",
        );
        assert_eq!(eval(&mut p, "a.getAttribute('style')"), "color: blue;");
        eval(
            &mut p,
            "a.style.backgroundColor = '#ff0000'; a.style['font-size'] = '12px'; 1",
        );
        assert_eq!(
            eval(&mut p, "a.getAttribute('style')"),
            "color: blue; background-color: rgb(255, 0, 0); font-size: 12px;"
        );
        // The attribute changes underneath the object.
        eval(&mut p, "a.setAttribute('style', 'color: green'); 1");
        assert_eq!(
            eval(
                &mut p,
                "[a.style.color, a.style.fontSize, a.style.length].join()"
            ),
            "green,,1"
        );
        eval(&mut p, "a.removeAttribute('style'); 1");
        assert_eq!(
            eval(
                &mut p,
                "[a.style.color, a.style.cssText, a.style.length].join('|')"
            ),
            "||0"
        );
        // cssText replaces everything; an invalid declaration is dropped.
        eval(
            &mut p,
            "a.style.cssText = 'width: 5px; bogus: 1; height: nope; top: 1px'; 1",
        );
        assert_eq!(
            eval(&mut p, "a.getAttribute('style')"),
            "width: 5px; top: 1px;"
        );
        // PutForwards=cssText.
        eval(&mut p, "a.style = 'margin: 0'; 1");
        assert_eq!(eval(&mut p, "a.getAttribute('style')"), "margin: 0px;");
        assert_eq!(eval(&mut p, "a.style.marginTop"), "0px");
        // null is the empty string for property attributes and cssText.
        eval(&mut p, "a.style.margin = null; 1");
        assert_eq!(eval(&mut p, "a.getAttribute('style')"), "");
        eval(&mut p, "a.style.cssText = null; 1");
        assert_eq!(eval(&mut p, "a.style.length"), "0");
    });
}

#[test]
fn nothing_is_written_when_nothing_changed() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a style='color: red'>x</div>");
        eval(
            &mut p,
            "var a = document.getElementById('a'); a.style.color; 1",
        );
        let generation = p.document().generation();
        // Reads, equal values, rejected values and removing what is absent
        // leave the document alone.
        eval(
            &mut p,
            "a.style.color = 'red'; a.style.setProperty('color', 'red'); \
             a.style.setProperty('nonsense', '1'); a.style.color = 'not a color'; \
             a.style.removeProperty('width');
             a.style.getPropertyValue('color'); a.style.length; a.style.cssText; 1",
        );
        assert_eq!(p.document().generation(), generation);
        assert_eq!(eval(&mut p, "a.getAttribute('style')"), "color: red");
        // A real change writes the attribute (and normalizes it).
        eval(&mut p, "a.style.color = 'blue'; 1");
        assert!(p.document().generation() > generation);
        assert_eq!(eval(&mut p, "a.getAttribute('style')"), "color: blue;");
        // So does the attribute's own setter, which the declaration sees.
        let generation = p.document().generation();
        eval(
            &mut p,
            "a.setAttribute('style', 'color: red'); a.style.color; 1",
        );
        assert!(p.document().generation() > generation);
    });
}

#[test]
fn important_priority() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a>x</div>");
        eval(
            &mut p,
            "var s = document.getElementById('a').style; s.setProperty('color', 'red', 'IMPORTANT'); 1",
        );
        assert_eq!(
            eval(
                &mut p,
                "[s.getPropertyPriority('color'), s.getPropertyPriority('width'), s.cssText].join('|')"
            ),
            "important||color: red !important;"
        );
        // Another priority ignores the call; the property attribute clears it.
        eval(&mut p, "s.setProperty('color', 'blue', 'bogus'); 1");
        assert_eq!(
            eval(&mut p, "s.color + s.getPropertyPriority('color')"),
            "redimportant"
        );
        eval(&mut p, "s.setProperty('margin', '1px', 'important'); 1");
        assert_eq!(
            eval(
                &mut p,
                "s.getPropertyPriority('margin-top') + s.getPropertyPriority('margin')"
            ),
            "importantimportant"
        );
        eval(&mut p, "s.color = 'blue'; 1");
        assert_eq!(eval(&mut p, "s.getPropertyPriority('color')"), "");
        // `!important` in an attribute, and an earlier important wins when parsed.
        eval(
            &mut p,
            "s.cssText = 'width: 1px !important; width: 2px; height: 3px'; 1",
        );
        assert_eq!(
            eval(
                &mut p,
                "s.width + ' ' + s.getPropertyPriority('width') + ' ' + s.height"
            ),
            "1px important 3px"
        );
        // Important declarations win in the cascade.
        eval(
            &mut p,
            "s.cssText = 'color: red !important'; document.getElementById('a').setAttribute('style', 'color: red !important'); 1",
        );
        assert_eq!(
            eval(
                &mut p,
                "getComputedStyle(document.getElementById('a')).color"
            ),
            "rgb(255, 0, 0)"
        );
    });
}

#[test]
fn shorthands_expand_and_collapse() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a>x</div>");
        eval(
            &mut p,
            "var s = document.getElementById('a').style; s.margin = '1px 2px 3px'; 1",
        );
        assert_eq!(
            eval(
                &mut p,
                "[s.marginTop, s.marginRight, s.marginBottom, s.marginLeft, s.margin, s.length].join('|')"
            ),
            "1px|2px|3px|2px|1px 2px 3px|4"
        );
        eval(&mut p, "s.marginLeft = '9px'; 1");
        assert_eq!(eval(&mut p, "s.margin"), "1px 2px 3px 9px");
        assert_eq!(eval(&mut p, "s.cssText"), "margin: 1px 2px 3px 9px;");
        eval(&mut p, "s.border = '2px solid red'; 1");
        assert_eq!(
            eval(
                &mut p,
                "[s.borderTopWidth, s.borderLeftStyle, s.borderBottomColor, s.border].join('|')"
            ),
            "2px|solid|red|2px solid red"
        );
        // A shorthand resets the longhands it leaves out.
        eval(&mut p, "s.background = 'url(x.png) no-repeat'; 1");
        assert_eq!(
            eval(&mut p, "s.backgroundColor + '|' + s.backgroundRepeat"),
            "rgba(0, 0, 0, 0)|no-repeat"
        );
        assert_eq!(
            eval(&mut p, "s.removeProperty('margin')"),
            "1px 2px 3px 9px"
        );
        assert_eq!(
            eval(
                &mut p,
                "[s.marginTop, s.getPropertyValue('margin-left'), s.cssText.includes('margin')].join('|')"
            ),
            "||false"
        );
        // A partly removed shorthand has no value.
        eval(
            &mut p,
            "s.padding = '1px'; s.removeProperty('padding-top'); 1",
        );
        assert_eq!(
            eval(
                &mut p,
                "s.padding + '|' + s.paddingLeft + '|' + s.cssText.includes('padding:')"
            ),
            "|1px|false"
        );
        eval(&mut p, "s.cssText = ''; s.font = '12px/20px Ahem'; 1");
        assert_eq!(
            eval(&mut p, "[s.fontSize, s.lineHeight, s.fontFamily].join('|')"),
            "12px|20px|Ahem"
        );
    });
}

#[test]
fn custom_properties() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a>x</div>");
        eval(
            &mut p,
            "var s = document.getElementById('a').style; s.setProperty('--Main-Color', '  tomato '); s.setProperty('--other', '1px'); 1",
        );
        assert_eq!(
            eval(
                &mut p,
                "[s.getPropertyValue('--Main-Color'), s.getPropertyValue('--main-color'), s.length, s.item(0)].join('|')"
            ),
            "tomato||2|--Main-Color"
        );
        assert_eq!(
            eval(&mut p, "s.cssText"),
            "--Main-Color: tomato; --other: 1px;"
        );
        assert_eq!(eval(&mut p, "s.removeProperty('--other')"), "1px");
        assert_eq!(eval(&mut p, "s.removeProperty('--missing')"), "");
        assert_eq!(eval(&mut p, "s.length"), "1");
        // They cascade and are read back computed.
        eval(&mut p, "s.setProperty('color', 'var(--Main-Color)'); 1");
        assert_eq!(
            eval(
                &mut p,
                "getComputedStyle(document.getElementById('a')).color"
            ),
            "rgb(255, 99, 71)"
        );
        assert_eq!(
            eval(
                &mut p,
                "getComputedStyle(document.getElementById('a')).getPropertyValue('--Main-Color')"
            ),
            "tomato"
        );
        // var() values are kept as written and read back.
        assert_eq!(eval(&mut p, "s.color"), "var(--Main-Color)");
    });
}

#[test]
fn invalid_values_are_ignored() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a style='color: red; width: 10px'>x</div>");
        eval(
            &mut p,
            "var s = document.getElementById('a').style; \
             s.color = 'definitely not a color'; s.width = '10 px'; s.height = '1px 2px'; \
             s.setProperty('no-such-property', 'x'); s.setProperty('color', 'red; width: 1px'); \
             s.display = 'inline-flexx'; s.zzz = 'q'; 1",
        );
        assert_eq!(eval(&mut p, "s.cssText"), "color: red; width: 10px;");
        // An expando is not a property.
        assert_eq!(
            eval(&mut p, "s.zzz + '|' + s.getPropertyValue('zzz')"),
            "q|"
        );
        // Empty value removes.
        eval(&mut p, "s.setProperty('color', ''); s.width = ''; 1");
        assert_eq!(eval(&mut p, "s.length"), "0");
        // Wrong receivers and missing arguments.
        assert_eq!(
            eval(
                &mut p,
                "try { s.setProperty('color'); 'no' } catch (e) { e.constructor.name }"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut p,
                "try { CSSStyleDeclaration.prototype.getPropertyValue.call({}, 'color'); 'no' } catch (e) { e.constructor.name }"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut p,
                "try { Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype, 'color').get.call(document); 'no' } catch (e) { e.constructor.name }"
            ),
            "TypeError"
        );
    });
}

#[test]
fn property_attributes_are_on_the_prototype() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a>x</div>");
        assert_eq!(
            eval(
                &mut p,
                "const proto = CSSStyleDeclaration.prototype; \
                 ['color', 'backgroundColor', 'background-color', 'webkitTransform', 'WebkitTransform', \
                  '-webkit-transform', 'cssFloat', 'float', 'cssText', 'length', 'parentRule', 'borderTopLeftRadius', 'zIndex'] \
                  .map(n => { const d = Object.getOwnPropertyDescriptor(proto, n); \
                  return d && typeof d.get + typeof d.set }).join()"
            ),
            "functionfunction,functionfunction,functionfunction,functionfunction,functionfunction,\
             functionfunction,functionfunction,functionfunction,functionfunction,functionundefined,\
             functionundefined,functionfunction,functionfunction"
        );
        assert_eq!(
            eval(
                &mut p,
                "const s = document.getElementById('a').style; s.cssFloat = 'left'; \
                 [s.float, s.cssFloat, s.getPropertyValue('float'), 'color' in s, 'colour' in s, \
                  Object.getOwnPropertyDescriptor(proto, 'color').get.name, \
                  Object.keys(s).join(), Object.prototype.toString.call(s)].join('|')"
            ),
            "left|left|left|true|false|get color|0|[object CSSStyleDeclaration]"
        );
        assert_eq!(
            eval(
                &mut p,
                "s['-webkit-transform'] = 'none'; s.webkitUserSelect = 'none'; \
                 [s.WebkitTransform, s.webkitTransform, s.getPropertyValue('transform')].join('|')"
            ),
            "none|none|none"
        );
        // The alias and the standard property are the same declaration.
        eval(&mut p, "s.cssText = ''; s.wordWrap = 'break-word'; 1");
        assert_eq!(
            eval(&mut p, "s.overflowWrap + '|' + s.cssText"),
            "break-word|overflow-wrap: break-word;"
        );
    });
}

#[test]
fn interface_surface_and_unimplemented_parts() {
    js::on_tab_thread(|| {
        let mut p = page("<style id=st>p{}</style><svg id=v></svg><math id=m></math>");
        assert_eq!(
            eval(
                &mut p,
                "[typeof CSSStyleDeclaration, typeof MediaQueryList, typeof MediaQueryListEvent, typeof CSS, \
                  typeof CSSStyleSheet, typeof document.styleSheets, typeof document.adoptedStyleSheets, \
                  typeof document.getElementById('st').sheet, typeof insertRule].join()"
            ),
            "function,function,function,object,undefined,undefined,undefined,undefined,undefined"
        );
        assert_eq!(
            eval(
                &mut p,
                "['v', 'm'].map(id => { const e = document.getElementById(id); \
                   e.style.color = 'red'; return e.getAttribute('style') + e.style.color }).join()"
            ),
            "color: red;red,color: red;red"
        );
        assert_eq!(
            eval(
                &mut p,
                "try { new CSSStyleDeclaration() } catch (e) { e.constructor.name }"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut p,
                "document.createTextNode('x').style === undefined && document.style === undefined"
            ),
            "true"
        );
        assert_eq!(
            eval(
                &mut p,
                "try { Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'style').get.call(document); 'no' } \
                 catch (e) { e.constructor.name }"
            ),
            "TypeError"
        );
    });
}

#[test]
fn style_accessors_are_branded_by_namespace() {
    js::on_tab_thread(|| {
        let mut p = page("<svg id=v></svg><math id=m></math><div id=d></div>");
        eval(
            &mut p,
            "var get = (proto) => Object.getOwnPropertyDescriptor(proto, 'style').get; \
             var set = (proto) => Object.getOwnPropertyDescriptor(proto, 'style').set; \
             var v = document.getElementById('v'), m = document.getElementById('m'), d = document.getElementById('d'); \
             var kind = (f) => { try { f(); return 'ok' } catch (e) { return e.constructor.name } }; 1",
        );
        assert_eq!(
            eval(
                &mut p,
                "[kind(() => get(HTMLElement.prototype).call(d)), kind(() => get(SVGElement.prototype).call(v)), \
                  kind(() => get(MathMLElement.prototype).call(m)), \
                  kind(() => get(HTMLElement.prototype).call(v)), kind(() => get(SVGElement.prototype).call(d)), \
                  kind(() => get(MathMLElement.prototype).call(v)), \
                  kind(() => get(HTMLElement.prototype).call(document.createElementNS('urn:x', 'y'))), \
                  kind(() => set(HTMLElement.prototype).call(v, 'color: red')), \
                  kind(() => get(HTMLElement.prototype).call(document.body)), \
                  kind(() => get(HTMLElement.prototype).call({}))].join()"
            ),
            "ok,ok,ok,TypeError,TypeError,TypeError,TypeError,TypeError,ok,TypeError"
        );
        // An unknown element in the HTML namespace is an HTMLElement.
        assert_eq!(
            eval(&mut p, "document.createElement('foo').style.length"),
            "0"
        );
    });
}

#[test]
fn setting_style_in_a_loop_is_linear() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a>x</div><div id=b>y</div>");
        let start = std::time::Instant::now();
        eval(
            &mut p,
            "var s = document.getElementById('a').style; \
             for (let i = 0; i < 4000; i++) { s.setProperty('--p' + (i % 400), String(i)); s.width = (i % 50) + 'px'; s.color = i % 2 ? 'red' : 'blue'; } 1",
        );
        assert_eq!(eval(&mut p, "s.length"), "402");
        assert_eq!(eval(&mut p, "s.width + s.color"), "49pxred");
        // One element with many declarations, set repeatedly: each write is
        // linear in the element's declarations at worst.
        eval(
            &mut p,
            "var t = document.getElementById('b').style; \
             for (let i = 0; i < 1500; i++) t.setProperty('--v' + i, 'x'); \
             for (let i = 0; i < 1500; i++) t.setProperty('--v' + i, 'y'); 1",
        );
        assert_eq!(
            eval(&mut p, "t.length + t.getPropertyValue('--v1499')"),
            "1500y"
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(20),
            "took {:?}",
            start.elapsed()
        );
    });
}

#[test]
fn style_writes_restyle_incrementally() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<style>.c { color: green } #b { color: purple }</style>\
             <div id=a>x</div><div id=b>y</div><div id=c>z</div>",
        );
        p.render();
        let before = p.timings().elements_styled_total;
        eval(
            &mut p,
            "document.getElementById('a').style.color = 'red'; 1",
        );
        p.render();
        let styled = p.timings().elements_styled_total - before;
        assert!(styled > 0 && styled <= 3, "restyled {styled} elements");
        assert_eq!(
            eval(
                &mut p,
                "getComputedStyle(document.getElementById('a')).color"
            ),
            "rgb(255, 0, 0)"
        );
        assert_eq!(
            eval(
                &mut p,
                "getComputedStyle(document.getElementById('b')).color"
            ),
            "rgb(128, 0, 128)"
        );
    });
}

// ----------------------------------------------------------------------
// getComputedStyle
// ----------------------------------------------------------------------

#[test]
fn automatic_minimum_size_resolves_to_zero_except_on_flex_and_grid_items() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=b>x</div><div id=f style='display:flex'><i id=i>y</i>\
             <i id=o style='position:absolute'>z</i></div>\
             <div style='display:grid'><i id=g>w</i></div>",
        );
        let min = |id: &str| format!("getComputedStyle(document.getElementById('{id}')).minWidth");
        assert_eq!(eval(&mut p, &min("b")), "0px");
        assert_eq!(eval(&mut p, &min("i")), "auto");
        assert_eq!(eval(&mut p, &min("g")), "auto");
        assert_eq!(eval(&mut p, &min("o")), "0px");
        assert_eq!(eval(&mut p, &min("f")), "0px");
    });
}

#[test]
fn computed_values_follow_the_cascade_live() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<style>.big { font-size: 20px; color: blue; display: flex } p { color: red } \
             #h { display: none } #h span { color: green }</style>\
             <p id=a>x</p><div id=h><span id=s>y</span></div>",
        );
        eval(
            &mut p,
            "var a = document.getElementById('a'); var cs = getComputedStyle(a); 1",
        );
        assert_eq!(
            eval(
                &mut p,
                "[cs.color, cs.fontSize, cs.display, cs.getPropertyValue('font-size'), cs.length > 100].join('|')"
            ),
            "rgb(255, 0, 0)|16px|block|16px|true"
        );
        // Live: the same object sees later changes.
        eval(&mut p, "a.className = 'big'; 1");
        assert_eq!(
            eval(&mut p, "[cs.color, cs.fontSize, cs.display].join('|')"),
            "rgb(0, 0, 255)|20px|flex"
        );
        eval(&mut p, "a.style.color = 'orange'; 1");
        assert_eq!(eval(&mut p, "cs.color"), "rgb(255, 165, 0)");
        eval(
            &mut p,
            "a.removeAttribute('style'); a.removeAttribute('class'); 1",
        );
        assert_eq!(eval(&mut p, "cs.color + cs.display"), "rgb(255, 0, 0)block");
        // A new object each time, and not the element's style.
        assert_eq!(
            eval(&mut p, "getComputedStyle(a) === getComputedStyle(a)"),
            "false"
        );
        // Inside a display: none subtree styles are still computed.
        assert_eq!(
            eval(
                &mut p,
                "const hs = getComputedStyle(document.getElementById('s')); hs.color + '|' + hs.display"
            ),
            "rgb(0, 128, 0)|inline"
        );
        assert_eq!(
            eval(
                &mut p,
                "getComputedStyle(document.getElementById('h')).display"
            ),
            "none"
        );
        // Elements added to the subtree later get styles too.
        assert_eq!(
            eval(
                &mut p,
                "const late = document.createElement('i'); late.style.color = 'purple'; \
                 document.getElementById('h').appendChild(late); \
                 getComputedStyle(late).color + '|' + getComputedStyle(late).fontStyle"
            ),
            "rgb(128, 0, 128)|italic"
        );
        // The legacy aliases and dashed/camel forms agree.
        assert_eq!(
            eval(
                &mut p,
                "[cs.getPropertyValue('font-size'), cs.fontSize, cs['font-size'], cs.getPropertyValue('FONT-SIZE')].join()"
            ),
            "16px,16px,16px,16px"
        );
        assert_eq!(
            eval(
                &mut p,
                "cs.getPropertyValue('no-such-property') + cs.getPropertyPriority('color') + cs.cssText + cs.parentRule"
            ),
            "null"
        );
    });
}

#[test]
fn computed_declarations_are_read_only() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a>x</div>");
        eval(
            &mut p,
            "var cs = getComputedStyle(document.getElementById('a')); 1",
        );
        for stmt in [
            "cs.color = 'red'",
            "cs.setProperty('color', 'red')",
            "cs.setProperty('--x', '')",
            "cs.removeProperty('color')",
            "cs.cssText = 'color: red'",
            "cs.cssFloat = 'left'",
            "cs['background-color'] = 'red'",
        ] {
            assert_eq!(
                eval(
                    &mut p,
                    &format!(
                        "try {{ {stmt}; 'no error' }} catch (e) {{ e.name + ':' + (e instanceof DOMException) }}"
                    )
                ),
                "NoModificationAllowedError:true",
                "{stmt}"
            );
        }
        assert_eq!(eval(&mut p, "cs.color"), "rgb(0, 0, 0)");
    });
}

#[test]
fn computed_style_of_things_without_style() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a>x</div>");
        assert_eq!(
            eval(
                &mut p,
                "const d = document.createElement('div'); const cs = getComputedStyle(d); \
                 [cs.color === '', cs.width === '', cs.length, cs.item(0) === '', String(cs[0])].join('|')"
            ),
            "true|true|0|true|undefined"
        );
        // It starts computing once connected.
        assert_eq!(
            eval(
                &mut p,
                "document.body.appendChild(d); cs.display + '|' + (cs.length > 0)"
            ),
            "block|true"
        );
        eval(&mut p, "d.remove(); 1");
        assert_eq!(eval(&mut p, "cs.display + '|' + cs.length"), "|0");
        for call in [
            "getComputedStyle()",
            "getComputedStyle(null)",
            "getComputedStyle(document)",
            "getComputedStyle({})",
            "getComputedStyle(document.createTextNode('x'))",
        ] {
            assert_eq!(
                eval(
                    &mut p,
                    &format!("try {{ {call}; 'no error' }} catch (e) {{ e.constructor.name }}")
                ),
                "TypeError",
                "{call}"
            );
        }
        // Custom properties inherit.
        eval(
            &mut p,
            "document.body.style.setProperty('--theme', 'dark'); 1",
        );
        assert_eq!(
            eval(
                &mut p,
                "getComputedStyle(document.getElementById('a')).getPropertyValue('--theme')"
            ),
            "dark"
        );
        assert_eq!(
            eval(
                &mut p,
                "getComputedStyle(document.getElementById('a')).getPropertyValue('--nope')"
            ),
            ""
        );
    });
}

#[test]
fn computed_pseudo_elements() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<style>#a::before { content: 'ab'; color: red; display: block } \
             #a:after { content: 'cd'; color: blue } li::marker { color: green } \
             #n::before { color: red }</style>\
             <div id=a style='color: black'>x</div><ul><li id=l>i</li></ul><div id=n></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "var a = document.getElementById('a'); \
                 [getComputedStyle(a, '::before').color, getComputedStyle(a, ':before').color, \
                  getComputedStyle(a, '::AFTER').color, getComputedStyle(a, ':after').content, \
                  getComputedStyle(a, '::before').display, getComputedStyle(a).color].join('|')"
            ),
            "rgb(255, 0, 0)|rgb(255, 0, 0)|rgb(0, 0, 255)|\"cd\"|block|rgb(0, 0, 0)"
        );
        assert_eq!(
            eval(
                &mut p,
                "getComputedStyle(document.getElementById('l'), '::marker').color"
            ),
            "rgb(0, 128, 0)"
        );
        // Not a pseudo-element the element generates, not a pseudo-element
        // selector, or not even starting with a colon.
        assert_eq!(
            eval(
                &mut p,
                "[getComputedStyle(a, '::first-line').color === '', getComputedStyle(a, '::foo').color, \
                  getComputedStyle(a, ':hover').color, getComputedStyle(a, '::before:hover').color, \
                  getComputedStyle(a, '::slotted(x)').color, getComputedStyle(a, '::part(x)').length, \
                  getComputedStyle(a, 'before').color, getComputedStyle(a, '').color, \
                  getComputedStyle(a, null).color, getComputedStyle(a, undefined).color, \
                  getComputedStyle(document.getElementById('n'), '::after').color].join('|')"
            ),
            "true|||||0|rgb(0, 0, 0)|rgb(0, 0, 0)|rgb(0, 0, 0)|rgb(0, 0, 0)|"
        );
    });
}

#[test]
fn computed_sizes_are_used_values() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<style>body { margin: 0; font: 20px/20px Ahem } \
             #a { width: 100px; padding: 5px 7px; border: 3px solid; margin: 4px auto } \
             #b { box-sizing: border-box; width: 50%; padding: 10px; height: auto } \
             #c { width: auto } #t { font-size: 10px } span { padding: 0 6px } \
             #d { display: none; width: 5px }\
             #e { width: calc(10px + 5%) ; margin-left: 10% }</style>\
             <div id=a>xx</div><div id=b>xxx</div><div id=c>xxxx</div>\
             <p id=p><span id=s>ab</span></p><div id=d>q</div>\
             <div id=e>r</div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "const g = id => getComputedStyle(document.getElementById(id)); \
                 [g('a').width, g('a').height, g('a').paddingTop, g('a').paddingLeft, g('a').marginLeft, \
                  g('a').marginRight, g('a').marginTop, g('a').borderTopWidth].join('|')"
            ),
            // 800px viewport: (800 - 100 - 14 - 6) / 2 = 340 on each side.
            "100px|20px|5px|7px|340px|340px|4px|3px"
        );
        // border-box: width includes padding; auto height is the content's.
        assert_eq!(
            eval(
                &mut p,
                "[g('b').width, g('b').height, g('b').paddingBottom].join('|')"
            ),
            "400px|40px|10px"
        );
        assert_eq!(
            eval(&mut p, "[g('c').width, g('c').height].join('|')"),
            "800px|20px"
        );
        // An inline box has no used width; its padding is used.
        assert_eq!(
            eval(
                &mut p,
                "[g('s').width, g('s').height, g('s').paddingLeft, g('s').display].join('|')"
            ),
            "auto|auto|6px|inline"
        );
        // No box: the computed value.
        assert_eq!(
            eval(&mut p, "[g('d').width, g('d').display].join('|')"),
            "5px|none"
        );
        // Percentages and calc() resolve against the containing block.
        assert_eq!(
            eval(&mut p, "[g('e').width, g('e').marginLeft].join('|')"),
            "50px|80px"
        );
        // Layout is flushed by each read: changes are seen at once.
        eval(
            &mut p,
            "document.getElementById('a').style.width = '30px'; 1",
        );
        assert_eq!(
            eval(&mut p, "g('a').width + '|' + g('a').marginLeft"),
            "30px|375px"
        );
        eval(
            &mut p,
            "document.getElementById('c').style.fontSize = '40px'; 1",
        );
        assert_eq!(eval(&mut p, "g('c').height"), "20px");
        eval(
            &mut p,
            "document.getElementById('c').style.lineHeight = '60px'; 1",
        );
        assert_eq!(eval(&mut p, "g('c').height"), "60px");
        // Shorthands are built from the used longhands.
        assert_eq!(eval(&mut p, "g('a').padding"), "5px 7px");
        assert_eq!(
            eval(&mut p, "g('a').getPropertyValue('margin')"),
            "4px 375px"
        );
    });
}

#[test]
fn computed_insets_of_positioned_boxes() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<style>body { margin: 0 } #o { position: relative; width: 300px; height: 200px; margin: 10px } \
             #r { position: relative; top: 5px; left: auto; right: 7px; width: 10px; height: 10px } \
             #r2 { position: relative; top: auto; bottom: 3px; width: 10px; height: 10px } \
             #r3 { position: relative; width: 10px; height: 10px } \
             #x { position: absolute; left: 20px; top: 30px; width: 40px; height: 50px } \
             #y { position: absolute; right: 10px; bottom: 15px; width: 40px; height: 50px } \
             #f { position: fixed; top: 4px; left: 6px; width: 40px; height: 50px } \
             #n { top: 9px; width: 10px; height: 10px }</style>\
             <div id=o><div id=r></div><div id=r2></div><div id=r3></div><div id=n></div>\
             <div id=x></div><div id=y></div></div><div id=f></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "const g = id => getComputedStyle(document.getElementById(id)); \
                 const ins = id => ['top', 'right', 'bottom', 'left'].map(k => g(id)[k]).join(' '); \
                 [ins('r'), ins('r2'), ins('r3'), ins('x'), ins('y'), ins('f'), ins('n')].join('|')"
            ),
            "5px 7px -5px -7px|-3px 0px 3px 0px|0px 0px 0px 0px|30px 240px 120px 20px|\
             135px 10px 15px 250px|4px 754px 546px 6px|9px auto auto auto"
        );
    });
}

/// Used margins of absolutely positioned, flex and grid boxes: `auto`
/// margins are solved by the parent, and the insets follow from them.
#[test]
fn computed_auto_margins_of_abspos_flex_and_grid_boxes() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<style>body { margin: 0 } \
             #d { position: fixed; left: 0; right: 0; top: 0; bottom: 0; width: 100px; height: 20px; margin: auto } \
             #fl { display: flex; width: 500px } \
             #x { margin-left: auto; width: 100px; height: 10px } \
             #y { margin: auto; width: 100px; height: 10px } \
             #fl2 { display: flex; width: 500px; height: 100px } \
             #gr { display: grid; grid-template-columns: 500px; grid-template-rows: 100px; width: 500px } \
             #g { margin: auto; width: 100px; height: 10px } \
             #gs { display: grid; grid-template-columns: 500px; width: 500px } \
             #h { margin-left: auto; width: 100px; height: 10px }</style>\
             <div id=d></div><div id=fl><i id=x></i></div>\
             <div id=fl2><i id=y></i></div>\
             <div id=gr><i id=g></i></div><div id=gs><i id=h></i></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "const g = id => getComputedStyle(document.getElementById(id)); \
                 const m = id => ['Top', 'Right', 'Bottom', 'Left'].map(k => g(id)['margin' + k]).join(' '); \
                 const ins = id => ['top', 'right', 'bottom', 'left'].map(k => g(id)[k]).join(' '); \
                 [m('d'), ins('d'), m('x'), m('y'), m('g'), m('h')].join('|')"
            ),
            "290px 350px 290px 350px|0px 0px 0px 0px|0px 0px 0px 400px|\
             45px 200px 45px 200px|45px 200px 45px 200px|0px 0px 0px 400px"
        );
    });
}

/// An absolutely positioned box without a positioned ancestor is placed
/// against the initial containing block, not the root element's box.
#[test]
fn computed_insets_of_abspos_boxes_use_the_initial_containing_block() {
    js::on_tab_thread(|| {
        let ins = "const g = id => getComputedStyle(document.getElementById(id)); \
                   ['top', 'right', 'bottom', 'left'].map(k => g('m')[k]).join(' ')";
        // 800x600 viewport, a 100px high document.
        let mut p = page(
            "<style>body { margin: 0 } #m { position: absolute; bottom: 10px; width: 40px; height: 50px }</style>\
             <div style='height: 100px'></div><div id=m></div>",
        );
        assert_eq!(eval(&mut p, ins), "540px 760px 10px 0px");
        let mut p = page(
            "<style>body { margin: 0 } #m { position: absolute; top: 20px; width: 40px; height: 50px }</style>\
             <div style='height: 100px'></div><div id=m></div>",
        );
        assert_eq!(eval(&mut p, ins), "20px 760px 530px 0px");
        // A document taller than the viewport.
        let mut p = page(
            "<style>body { margin: 0 } #m { position: absolute; bottom: 10px; width: 40px; height: 50px }</style>\
             <div style='height: 3000px'></div><div id=m></div>",
        );
        assert_eq!(eval(&mut p, ins), "540px 760px 10px 0px");
        // A border on the root element does not shift the insets.
        let mut p = page(
            "<style>html { border: 5px solid } body { margin: 0 } \
             #m { position: absolute; top: 20px; left: 30px; width: 40px; height: 50px }</style>\
             <div id=m></div>",
        );
        assert_eq!(eval(&mut p, ins), "20px 730px 530px 30px");
        // A positioned root element is the containing block.
        let mut p = page(
            "<style>html { position: relative; border: 5px solid } body { margin: 0 } \
             #m { position: absolute; top: 20px; left: 30px; width: 40px; height: 50px }</style>\
             <div id=m></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "const g = id => getComputedStyle(document.getElementById(id)); \
                   [g('m').top, g('m').left].join(' ')"
            ),
            "20px 30px"
        );
    });
}

/// Percentage insets of a relatively positioned box refer to the content
/// box of its containing block; a percentage of an auto height is auto.
#[test]
fn computed_relative_percentage_insets_use_the_content_box() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<style>body { margin: 0 } #o { width: 100px; padding: 0 20px } \
             #r { position: relative; left: 50%; height: 100px } \
             #p { height: 200px; padding: 10px 0 } \
             #q { position: relative; top: 50%; height: 10px } \
             #a { position: relative; top: 50%; height: 10px } \
             #w { position: relative; left: auto; right: 10%; height: 10px }</style>\
             <div id=o><div id=r>x</div></div><div id=p><div id=q></div></div>\
             <div><div id=a></div></div><div style='width: 100px; padding: 0 20px'><div id=w></div></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "const g = id => getComputedStyle(document.getElementById(id)); \
                 [g('r').left, g('r').right, g('q').top, g('q').bottom, g('a').top, g('a').bottom, \
                  g('w').left, g('w').right].join(' ')"
            ),
            "50px -50px 100px -100px 0px 0px -10px 10px"
        );
        // The height of an absolutely positioned parent is definite when it
        // is a percentage or fixed by both insets, not when it is `auto`.
        let mut p = page(
            "<style>.r { position: relative; top: 50%; height: 10px }</style>\
             <div style='position:fixed;top:0;right:0;bottom:0;left:0'><div id=a class=r></div></div>\
             <div style='position:fixed;top:0;left:0;width:100%;height:100%'><div id=b class=r></div></div>\
             <div style='position:absolute;top:0'><div id=c class=r></div></div>\
             <div style='position:fixed;top:0;left:0;width:100%;height:-webkit-fill-available'>\
             <div id=d class=r></div></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "const h = innerHeight / 2; ['a', 'b', 'c', 'd'].map(id => { \
                   const e = document.getElementById(id), c = getComputedStyle(e); \
                   return [parseFloat(c.top) / h, parseFloat(c.bottom) / h, \
                           e.getBoundingClientRect().top / h].join(); }).join(' ')"
            ),
            "1,-1,1 1,-1,1 0,0,0 1,-1,1"
        );
    });
}

/// A table with a caption has a wrapper box and the table box; the table's
/// padding, border and size come from the latter.
#[test]
fn computed_values_of_a_table_with_a_caption() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<style>body { margin: 0 } table { padding: 10px; border: 5px solid; width: 200px; \
             box-sizing: content-box; margin-left: 30px; border-spacing: 0 } td { padding: 0; height: 20px }</style>\
             <table id=t><caption>Title</caption><tr><td>x</td></tr></table>\
             <table id=u><tr><td>x</td></tr></table>",
        );
        assert_eq!(
            eval(
                &mut p,
                "const g = id => getComputedStyle(document.getElementById(id)); \
                 const v = id => [g(id).paddingTop, g(id).paddingLeft, g(id).borderTopWidth, \
                   g(id).width, g(id).height, g(id).marginLeft].join(' '); \
                 v('t') === v('u') ? v('t') : v('t') + ' != ' + v('u')"
            ),
            "10px 10px 5px 200px 20px 30px"
        );
    });
}

#[test]
fn computed_transform_uses_the_border_box() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<style>#a { width: 100px; height: 40px; transform: translate(10px, 5px) rotate(90deg); \
             transform-origin: 25% 50% }</style><div id=a>x</div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "const c = getComputedStyle(document.getElementById('a')); \
                 [c.transform, c.transformOrigin].join('|')"
            ),
            "matrix(0, 1, -1, 0, 10, 5)|25px 20px"
        );
    });
}

/// CSS Color 4 "serializing <color> values": a keyword color reads back as
/// the keyword in lowercase, other forms as `rgb()`; computed values stay
/// `rgb()`.
#[test]
fn keyword_colors_read_back_as_the_keyword() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a>x</div>");
        assert_eq!(
            eval(
                &mut p,
                "var s = document.getElementById('a').style; var out = []; \
                 for (const v of ['Red', 'TRANSPARENT', 'CurrentColor', 'ButtonFace', '#F00', 'rgb(1 2 3)']) { \
                   s.color = v; out.push(s.color); } \
                 s.border = '1px Solid RED'; out.push(s.border, s.borderTopColor); \
                 s.background = 'linear-gradient(Red, #00f)'; out.push(s.background); \
                 s.boxShadow = '1px 1px Blue'; out.push(s.boxShadow); out.join('|')"
            ),
            "red|transparent|currentcolor|buttonface|rgb(255, 0, 0)|rgb(1, 2, 3)|\
             1px solid red|red|linear-gradient(red, rgb(0, 0, 255))|blue 1px 1px"
        );
        assert_eq!(
            eval(
                &mut p,
                "s.color = 'Red'; getComputedStyle(document.getElementById('a')).color"
            ),
            "rgb(255, 0, 0)"
        );
    });
}

// ----------------------------------------------------------------------
// matchMedia
// ----------------------------------------------------------------------

#[test]
fn match_media_evaluates_against_the_viewport() {
    js::on_tab_thread(|| {
        let mut p = page("<p>x</p>");
        assert_eq!(
            eval(
                &mut p,
                "const q = s => matchMedia(s); \
                 [q('(min-width: 700px)').matches, q('(max-width: 500px)').matches, \
                  q('(min-width: 700px) and (max-height: 700px)').matches, q('screen').matches, \
                  q('print').matches, q('not print').matches, q('garbage ((').matches, q('').matches, \
                  q('(min-resolution: 2dppx)').matches, q('(prefers-color-scheme: dark)').matches].join()"
            ),
            "true,false,true,true,false,true,false,true,false,false"
        );
        assert_eq!(
            eval(
                &mut p,
                "const m = matchMedia('(min-width: 700px)'); \
                 [m.media, m instanceof MediaQueryList, m instanceof EventTarget, m.onchange === null, \
                  Object.prototype.toString.call(m), matchMedia('screen, print').media].join('|')"
            ),
            "(min-width: 700px)|true|true|true|[object MediaQueryList]|screen, print"
        );
        assert_eq!(
            eval(
                &mut p,
                "try { matchMedia() } catch (e) { e.constructor.name }"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(
                &mut p,
                "try { new MediaQueryList() } catch (e) { e.constructor.name }"
            ),
            "TypeError"
        );
        // `matches` is live.
        p.set_viewport(Size::new(400.0, 600.0));
        assert_eq!(
            eval(
                &mut p,
                "[m.matches, matchMedia('(max-width: 500px)').matches].join()"
            ),
            "false,true"
        );
    });
}

/// HTML §8.1.7.3 "update the rendering": the resize steps, the scroll
/// steps, then "evaluate media queries and report changes", then the
/// animation frame callbacks.
#[test]
fn media_changes_follow_the_resize_event() {
    js::on_tab_thread(|| {
        let setup = "var log = []; \
             addEventListener('resize', () => log.push('resize')); \
             var m = matchMedia('(min-width: 600px)'); m.onchange = () => log.push('change'); 1";
        // With an animation frame callback.
        let mut p = page("<p>x</p>");
        eval(&mut p, setup);
        eval(&mut p, "requestAnimationFrame(() => log.push('raf')); 1");
        p.set_viewport(Size::new(400.0, 600.0));
        p.render();
        assert_eq!(eval(&mut p, "log.join()"), "resize,change,raf");
        // Without one.
        let mut p = page("<p>x</p>");
        eval(&mut p, setup);
        p.set_viewport(Size::new(400.0, 600.0));
        p.render();
        assert_eq!(eval(&mut p, "log.join()"), "resize,change");
        // A scroll listener: the scroll steps come before the report too.
        let mut p = page("<div style='height:3000px'></div>");
        eval(&mut p, setup);
        eval(
            &mut p,
            "addEventListener('scroll', () => log.push('scroll')); 1",
        );
        p.set_viewport(Size::new(400.0, 600.0));
        eval(&mut p, "scrollTo(0, 10); 1");
        p.render();
        assert_eq!(eval(&mut p, "log.join()"), "resize,scroll,change");
        // No resize listener and no animation frame callback: the change is
        // reported when the device changes.
        let mut p = page("<p>x</p>");
        eval(
            &mut p,
            "var log = []; matchMedia('(min-width: 600px)').onchange = () => log.push('change'); 1",
        );
        p.set_viewport(Size::new(400.0, 600.0));
        assert_eq!(eval(&mut p, "log.join()"), "change");
    });
}

/// CSSOM View 4.2: `media` is the serialized media query list, on the list
/// and on its change events.
#[test]
fn match_media_media_is_the_serialized_list() {
    js::on_tab_thread(|| {
        let mut p = page("<p>x</p>");
        assert_eq!(
            eval(
                &mut p,
                "['(min-width:700px)', 'SCREEN and (Min-Width:1px)', 'screen and', '', \
                  '(400px <= width < 700px)', 'not ((color) or (monochrome))', 'ONLY screen', \
                  '(foo:bar), TV', '(aspect-ratio:16/9)', '(min-resolution:2DPPX)', \
                  '(min-width:calc( 500px  +  20em ))', 'all and (color)'] \
                 .map(q => matchMedia(q).media).join('|')"
            ),
            "(min-width: 700px)|screen and (min-width: 1px)|not all||\
             (400px <= width < 700px)|not ((color) or (monochrome))|only screen|\
             (foo:bar), tv|(aspect-ratio: 16 / 9)|(min-resolution: 2dppx)|\
             (min-width: calc(500px + 20em))|(color)"
        );
        // The serialization names the same list.
        assert_eq!(
            eval(
                &mut p,
                "const m = matchMedia('SCREEN and (Min-Width:700px)'); \
                 const n = matchMedia(m.media); \
                 [n.media === m.media, n.matches === m.matches, m.matches].join()"
            ),
            "true,true,true"
        );
        eval(
            &mut p,
            "var log = []; var w = matchMedia('(Min-Width:600px)'); \
             w.addEventListener('change', e => log.push(e.media + ':' + e.matches)); 1",
        );
        p.set_viewport(Size::new(400.0, 600.0));
        assert_eq!(eval(&mut p, "log.join()"), "(min-width: 600px):false");
    });
}

#[test]
fn media_query_lists_report_changes() {
    js::on_tab_thread(|| {
        let mut p = page("<p>x</p>");
        eval(
            &mut p,
            "var log = []; \
             var wide = matchMedia('(min-width: 600px)'); var narrow = matchMedia('(max-width: 500px)'); \
             var always = matchMedia('screen'); var legacy = matchMedia('(min-width: 600px)'); \
             var removed = matchMedia('(min-width: 600px)'); \
             wide.addEventListener('change', e => log.push('wide:' + e.matches + ':' + e.media + ':' + (e instanceof MediaQueryListEvent) + ':' + (e.target === wide) + ':' + e.isTrusted)); \
             narrow.onchange = e => log.push('narrow:' + e.matches + ':' + (e.currentTarget === narrow)); \
             always.addEventListener('change', e => log.push('always')); \
             legacy.addListener(e => log.push('legacy:' + e.matches)); \
             function r() { log.push('removed'); } removed.addListener(r); removed.removeListener(r); 1",
        );
        assert_eq!(eval(&mut p, "log.length"), "0");
        p.set_viewport(Size::new(400.0, 600.0));
        assert_eq!(
            eval(&mut p, "log.join('\\n')"),
            "wide:false:(min-width: 600px):true:true:true\nnarrow:true:true\nlegacy:false"
        );
        eval(&mut p, "log.length = 0; 1");
        // Unchanged results report nothing; a resize back reports again.
        p.set_viewport(Size::new(450.0, 600.0));
        assert_eq!(eval(&mut p, "log.length"), "0");
        p.set_viewport(Size::new(900.0, 600.0));
        assert_eq!(
            eval(&mut p, "log.join('\\n')"),
            "wide:true:(min-width: 600px):true:true:true\nnarrow:false:true\nlegacy:true"
        );
        // A listener added after an earlier change compares against the last
        // evaluation, not the list's creation.
        eval(
            &mut p,
            "log.length = 0; var late = matchMedia('(min-width: 800px)'); 1",
        );
        p.set_viewport(Size::new(700.0, 600.0));
        eval(
            &mut p,
            "late.addEventListener('change', e => log.push('late:' + e.matches)); 1",
        );
        p.set_viewport(Size::new(850.0, 600.0));
        assert_eq!(
            eval(&mut p, "log.filter(x => x.startsWith('late')).join()"),
            "late:true"
        );
        // The pixel ratio is part of the device.
        eval(
            &mut p,
            "log.length = 0; var dpr = matchMedia('(min-resolution: 2dppx)'); dpr.onchange = e => log.push('dpr:' + e.matches); 1",
        );
        p.set_device_pixel_ratio(2.0);
        assert_eq!(
            eval(&mut p, "log.filter(x => x.startsWith('dpr')).join()"),
            "dpr:true"
        );
        // Handlers can be replaced and cleared.
        eval(&mut p, "dpr.onchange = null; log.length = 0; 1");
        p.set_device_pixel_ratio(1.0);
        assert_eq!(
            eval(&mut p, "log.filter(x => x.startsWith('dpr')).length"),
            "0"
        );
        assert_eq!(eval(&mut p, "dpr.matches"), "false");
    });
}

#[test]
fn media_query_lists_without_listeners_are_not_kept_busy() {
    js::on_tab_thread(|| {
        let mut p = page("<p>x</p>");
        eval(
            &mut p,
            "for (let i = 0; i < 2000; i++) matchMedia('(min-width: ' + i + 'px)'); 1",
        );
        // Nothing to run and nothing waiting.
        p.set_viewport(Size::new(500.0, 600.0));
        assert_eq!(
            (
                p.pending_timers(),
                p.pending_tasks(),
                p.pending_animation_frame_callbacks()
            ),
            (0, 0, 0)
        );
    });
}

#[test]
fn media_query_list_events_construct() {
    js::on_tab_thread(|| {
        let mut p = page("<p>x</p>");
        assert_eq!(
            eval(
                &mut p,
                "const e = new MediaQueryListEvent('change', { media: 'screen', matches: true, bubbles: true }); \
                 const d = new MediaQueryListEvent('x'); \
                 [e.type, e.media, e.matches, e.bubbles, e instanceof Event, d.media === '', d.matches].join()"
            ),
            "change,screen,true,true,true,true,false"
        );
        assert_eq!(
            eval(
                &mut p,
                "try { new MediaQueryListEvent() } catch (e) { e.constructor.name }"
            ),
            "TypeError"
        );
        // A handler throwing is reported, the others still run.
        eval(
            &mut p,
            "var ran = 0; var m = matchMedia('(min-width: 600px)'); \
             m.addEventListener('change', () => { throw new Error('boom') }); \
             m.addEventListener('change', () => { ran++ }); 1",
        );
        p.set_viewport(Size::new(300.0, 600.0));
        assert_eq!(eval(&mut p, "ran"), "1");
        assert_eq!(js::errors(&p).len(), 1);
    });
}

// ----------------------------------------------------------------------
// CSS.supports and CSS.escape
// ----------------------------------------------------------------------

#[test]
fn css_supports() {
    js::on_tab_thread(|| {
        let mut p = page("<p>x</p>");
        assert_eq!(
            eval(
                &mut p,
                "[CSS.supports('display', 'grid'), CSS.supports('display', 'nonsense'), \
                  CSS.supports('no-such-property', 'x'), CSS.supports('COLOR', 'red'), \
                  CSS.supports('color', 'notacolor'), CSS.supports('--x', ''), CSS.supports('--x', '1'), \
                  CSS.supports('margin', '1px 2px'), CSS.supports('width', '10'), CSS.supports('width', ''), \
                  CSS.supports('color', 'red !important')].join()"
            ),
            "true,false,false,true,false,true,true,true,false,false,false"
        );
        assert_eq!(
            eval(
                &mut p,
                "[CSS.supports('(display: flex)'), CSS.supports('display: flex'), \
                  CSS.supports('(display: flex) and (color: red)'), CSS.supports('(display: flex) and (foo: bar)'), \
                  CSS.supports('(display: flex) or (foo: bar)'), CSS.supports('not (foo: bar)'), \
                  CSS.supports('selector(a > b)'), CSS.supports('selector(:foo)'), \
                  CSS.supports(''), CSS.supports('garbage'), CSS.supports('(((')].join()"
            ),
            "true,true,true,false,true,true,true,false,false,false,false"
        );
        assert_eq!(
            eval(
                &mut p,
                "[CSS.supports.length, CSS.escape.length, typeof CSS.supports, \
                  Object.prototype.toString.call(CSS), Object.keys(CSS).join()].join('|')"
            ),
            "1|1|function|[object CSS]|supports,escape"
        );
        assert_eq!(
            eval(
                &mut p,
                "try { CSS.supports() } catch (e) { e.constructor.name }"
            ),
            "TypeError"
        );
    });
}

#[test]
fn css_escape() {
    js::on_tab_thread(|| {
        let mut p = page("<p>x</p>");
        // Known difference: CSSOM keeps every code point from U+0080 on, but
        // the style system's tokenizer has a narrower set of identifier
        // characters (CSS Syntax 3), and the result must tokenize back to the
        // same identifier, so U+2603 is escaped.
        assert_eq!(
            eval(
                &mut p,
                "['a b', '0a', '-', '-0', '--x', 'a.b#c', '\\u0000', '\\u0001', 'é☃', '', 'ok_-1'].map(CSS.escape).join('|')"
            ),
            "a\\ b|\\30 a|\\-|-\\30 |--x|a\\.b\\#c|\u{fffd}|\\1 |é\\☃||ok_-1"
        );
        assert_eq!(
            eval(
                &mut p,
                "try { CSS.escape() } catch (e) { e.constructor.name }"
            ),
            "TypeError"
        );
        // The escaped string selects the element it came from.
        eval(
            &mut p,
            "document.body.innerHTML = '<div id=\"1 a.b\">z</div>'; 1",
        );
        assert_eq!(
            eval(
                &mut p,
                "document.querySelector('#' + CSS.escape('1 a.b')).textContent"
            ),
            "z"
        );
    });
}

/// r2-dom-css-1: removing one longhand of a `var()` shorthand leaves the
/// others in effect, and the removed one is rolled back.
#[test]
fn removing_a_longhand_of_a_var_shorthand_keeps_the_others_rendering() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=d style='--p: 10px; --bg: red; padding: var(--p); background: var(--bg)'>x</div>",
        );
        eval(
            &mut p,
            "const d = document.getElementById('d'); d.style.paddingTop = ''; \
             d.style.backgroundImage = '';",
        );
        assert_eq!(
            eval(
                &mut p,
                "const c = getComputedStyle(d); \
                 [c.paddingTop, c.paddingRight, c.paddingBottom, c.paddingLeft, c.backgroundColor].join()"
            ),
            "0px,10px,10px,10px,rgb(255, 0, 0)"
        );
        // Set, then cleared again.
        eval(&mut p, "d.style.paddingLeft = '5px';");
        assert_eq!(
            eval(&mut p, "c.paddingLeft + ',' + c.paddingRight"),
            "5px,10px"
        );
        eval(&mut p, "d.style.paddingLeft = '';");
        assert_eq!(
            eval(
                &mut p,
                "[c.paddingTop, c.paddingLeft, c.paddingBottom].join()"
            ),
            "0px,0px,10px"
        );
    });
}

/// Removing a longhand of a `var()` shorthand uncovers the logical or
/// physical counterpart the block declares before the shorthand.
#[test]
fn removing_a_longhand_of_a_var_shorthand_uncovers_an_earlier_counterpart() {
    js::on_tab_thread(|| {
        for (style, removed, read, expected) in [
            (
                "--p: 10px; padding-inline-start: 3px; padding: var(--p)",
                "paddingLeft",
                "[c.paddingTop, c.paddingRight, c.paddingBottom, c.paddingLeft]",
                "10px,10px,10px,3px",
            ),
            (
                "--p: 10px; padding: var(--p); padding-inline-start: 3px",
                "paddingLeft",
                "[c.paddingTop, c.paddingRight, c.paddingBottom, c.paddingLeft]",
                "10px,10px,10px,3px",
            ),
            (
                "--v: 8px; margin: 5px; margin-block: var(--v)",
                "marginBlockStart",
                "[c.marginTop, c.marginRight, c.marginBottom, c.marginLeft]",
                "5px,5px,8px,5px",
            ),
            // Declared after the shorthand, but written before it as a
            // part of `margin`.
            (
                "--v: 8px; margin: 5px; margin-block: var(--v); margin-bottom: 12px",
                "marginBlockEnd",
                "[c.marginTop, c.marginRight, c.marginBottom, c.marginLeft]",
                "8px,5px,12px,5px",
            ),
        ] {
            let mut p = page(&format!("<div id=d style='{style}'>x</div>"));
            assert_eq!(
                eval(
                    &mut p,
                    &format!(
                        "const d = document.getElementById('d'); d.style.{removed} = ''; \
                         const c = getComputedStyle(d); {read}.join() + d.style.{removed}"
                    )
                ),
                expected,
                "{style}"
            );
        }
    });
}

/// r2-dom-css-6: a `var()` `border` set after a logical border wins.
#[test]
fn a_var_border_written_after_a_logical_border_still_wins() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=d>x</div>");
        eval(
            &mut p,
            "const d = document.getElementById('d'); \
             d.style.cssText = '--b: 5px solid blue; border-image: none; border-inline-start: 1px solid red; border: var(--b)';",
        );
        assert_eq!(eval(&mut p, "getComputedStyle(d).borderLeftWidth"), "5px");
    });
}

/// Grid 2 §7.2.6: the resolved value of `grid-template-columns` / `-rows`
/// on a grid container is its used track list: implicit tracks included,
/// `repeat()` expanded (collapsed `auto-fit` tracks are `0px`), a subgrid
/// axis `subgrid` with the names of its lines.
#[test]
fn grid_template_resolves_to_the_used_track_list() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<style>body { margin: 0 } \
             #fill { display: grid; width: 100px; grid-auto-rows: 10px; \
                     grid-template-columns: [a] repeat(auto-fill, [b] 30px) [c] } \
             #fit { display: grid; width: 100px; grid-template-columns: repeat(auto-fit, 20px) minmax(0, auto) } \
             #sub { display: grid; grid-template-columns: [a] 10px 10px 10px 10px; width: 100px } \
             #s { display: grid; grid-column: 2 / span 2; grid-template-columns: subgrid [x] } \
             #plain { display: block }</style>\
             <div id=fill><i></i><i></i><i></i><i></i></div>\
             <div id=fit><i></i><i></i></div>\
             <div id=sub><div id=s></div></div><div id=plain></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "const g = id => getComputedStyle(document.getElementById(id)); \
                 [g('fill').gridTemplateColumns, g('fill').gridTemplateRows, \
                  g('fit').gridTemplateColumns, g('sub').gridTemplateColumns, \
                  g('s').gridTemplateColumns, g('plain').gridTemplateColumns].join('|')"
            ),
            "[a b] 30px [b] 30px [b] 30px [c]|10px 10px|\
             20px 20px 0px 0px 0px 60px|[a] 10px 10px 10px 10px|\
             subgrid [x] [] []|none"
        );
        // The list follows the layout after a change.
        eval(
            &mut p,
            "document.getElementById('fill').style.width = '70px'",
        );
        assert_eq!(
            eval(&mut p, "g('fill').gridTemplateColumns"),
            "[a b] 30px [b] 30px [c]"
        );
    });
}
