//! The bindings are installed in every document realm: the global object
//! is a `Window`, and the interface objects exist with WebIDL's shape.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

#[test]
fn global_is_a_window_and_interfaces_exist() {
    js::on_tab_thread(|| {
        let mut page = js::page("<!doctype html><p>x</p>");
        assert_eq!(
            js::eval(
                &mut page,
                "Object.getPrototypeOf(globalThis) === Window.prototype"
            ),
            "true"
        );
        // WebIDL §3.7.4: the named properties object sits between them.
        assert_eq!(
            js::eval(
                &mut page,
                "Object.getPrototypeOf(Object.getPrototypeOf(Window.prototype)) \
                 === EventTarget.prototype"
            ),
            "true"
        );
        assert_eq!(
            js::eval(&mut page, "Object.prototype.toString.call(Node.prototype)"),
            "[object Node]"
        );
        assert_eq!(js::eval(&mut page, "typeof DOMException"), "function");
        js::run_clean(
            &mut page,
            "if (new DOMException('m', 'NotFoundError').code !== 8) throw new Error('code');",
        );
    });
}
