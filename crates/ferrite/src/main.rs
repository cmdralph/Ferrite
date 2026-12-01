//! Ferrite browser entry point.

use gpui::{
    App, Bounds, Context, SharedString, Window, WindowBounds, WindowOptions, div, prelude::*, px,
    rgb, size,
};

struct HelloFerrite {
    text: SharedString,
}

impl Render for HelloFerrite {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .justify_center()
            .items_center()
            .bg(rgb(0x1e1e2e))
            .text_xl()
            .text_color(rgb(0xcdd6f4))
            .child(self.text.clone())
    }
}

fn main() {
    tracing_subscriber::fmt::init();
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(800.), px(600.)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| {
                cx.new(|_| HelloFerrite {
                    text: "Hello from Ferrite".into(),
                })
            },
        );
        if let Err(err) = opened {
            tracing::error!("failed to open window: {err:#}");
            cx.quit();
            return;
        }
        cx.activate(true);
    });
}
