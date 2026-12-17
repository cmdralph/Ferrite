//! Honest pages as HTML, in the shapes real sites take: app shells with a
//! `min-height` wrapper, card grids with photos, modals over cards,
//! spinners beside rounded shells, heroes, sticky headers, avatars,
//! opacity fades, grayscale logos, rounded tables, code blocks, carousels,
//! dark themes with rounded panels within panels. Every page is drawn in
//! full by any backend that can: nothing may be simplified for them.
#![allow(dead_code)]

use super::html::png_url;

pub struct Page {
    pub name: &'static str,
    pub html: fn(f32, f32) -> String,
}

fn doc(css: &str, body: &str) -> String {
    format!(
        "<!doctype html><meta charset=utf-8><style>\
         *{{box-sizing:border-box}}body{{margin:0;font:16px Ahem;color:#222;background:#fff}}\
         {css}</style><body>{body}</body>"
    )
}

fn rows(n: usize, class: &str) -> String {
    (0..n)
        .map(|i| format!("<div class={class}><b>Row {i}</b> lorem ipsum dolor sit amet</div>"))
        .collect()
}

fn app_shell(_w: f32, _h: f32) -> String {
    doc(
        "#app{border-radius:12px;overflow:hidden;border:1px solid #ccd}\
         .wrap{min-height:100vh;background:#f4f6fa}\
         header{height:56px;background:#2b3a67;color:#fff;padding:16px}\
         nav{height:40px;background:#e3e8f5;padding:10px}\
         main{padding:16px}section{background:#fff;border-radius:8px;padding:8px}\
         .r{height:40px;padding:10px;border-bottom:1px solid #eee}",
        &format!(
            "<div id=app><div class=wrap><header>Header</header><nav>Nav</nav>\
             <main><section>{}</section></main></div></div>",
            rows(14, "r")
        ),
    )
}

fn app_shell_no_wrapper(_w: f32, _h: f32) -> String {
    doc(
        "#app{border-radius:12px;overflow:hidden;background:#f4f6fa}\
         header{height:56px;background:#2b3a67;color:#fff;padding:16px}\
         main{padding:16px}section{background:#fff;border-radius:8px;padding:8px}\
         .r{height:40px;padding:10px;border-bottom:1px solid #eee}",
        &format!(
            "<div id=app><header>Header</header><main><section>{}</section></main></div>",
            rows(14, "r")
        ),
    )
}

fn card(img: &str, i: usize) -> String {
    format!(
        "<div class=card><img src='{img}'><div class=body><h3>Card {i}</h3>\
         <p>Some text about the card</p></div></div>"
    )
}

const CARD_CSS: &str = ".grid{display:grid;grid-template-columns:repeat(4,1fr);gap:16px;padding:16px;background:#eef}\
    .card{border-radius:12px;overflow:hidden;background:#fff;border:1px solid #ddd}\
    .card img{display:block;width:100%;height:160px;object-fit:cover}\
    .body{padding:12px}h3{margin:0 0 8px}p{margin:0}";

fn cards_1200(_w: f32, _h: f32) -> String {
    let img = png_url(1200, 800);
    let cards: String = (0..12).map(|i| card(&img, i)).collect();
    doc(CARD_CSS, &format!("<div class=grid>{cards}</div>"))
}

fn cards_4000(_w: f32, _h: f32) -> String {
    let img = png_url(4000, 3000);
    let cards: String = (0..6).map(|i| card(&img, i)).collect();
    doc(CARD_CSS, &format!("<div class=grid>{cards}</div>"))
}

fn one_big_photo(_w: f32, _h: f32) -> String {
    let img = png_url(4000, 3000);
    doc(
        ".c{width:400px;margin:20px;border-radius:12px;overflow:hidden;background:#ff0}\
         img{display:block;width:400px;height:300px}p{margin:8px}",
        &format!("<div class=c><img src='{img}'><p>caption</p></div>"),
    )
}

fn modal_over_cards(_w: f32, _h: f32) -> String {
    let img = png_url(1200, 800);
    let cards: String = (0..12).map(|i| card(&img, i)).collect();
    doc(
        &format!(
            "{CARD_CSS}.backdrop{{position:fixed;left:0;top:0;width:100vw;height:100vh;\
             background:#000;opacity:.5}}\
             .dialog{{position:fixed;left:30vw;top:20vh;width:40vw;height:40vh;background:#fff;\
             border-radius:12px;padding:20px;box-shadow:0 10px 40px rgba(0,0,0,.4)}}"
        ),
        &format!(
            "<div class=grid>{cards}</div><div class=backdrop></div>\
             <div class=dialog><h3>Dialog</h3><p>Are you sure?</p></div>"
        ),
    )
}

fn click_catcher(_w: f32, _h: f32) -> String {
    doc(
        "main{padding:20px;background:#fafafa;min-height:100vh}\
         .catch{position:fixed;left:0;top:0;width:100vw;height:100vh;background:#000;opacity:.02}\
         .card{width:300px;height:120px;border-radius:12px;background:#fff;margin:10px;padding:12px}",
        &format!(
            "<main>{}</main><div class=catch></div>",
            (0..6)
                .map(|_| "<div class=card>menu</div>")
                .collect::<String>()
        ),
    )
}

fn spinner_beside_shell(_w: f32, _h: f32) -> String {
    doc(
        ".sp{position:absolute;left:12px;top:12px;width:20px;height:20px;background:#333;\
         transform:rotate(30deg)}\
         #app{margin-left:48px;border-radius:16px;overflow:hidden;background:#f1f3f9;min-height:90vh}\
         header{background:#4056a1;height:56px;padding:16px;color:#fff}\
         .r{height:44px;padding:12px;background:#fff;margin:8px;border-radius:6px}",
        &format!(
            "<div class=sp></div><div id=app><header>Loading</header>{}</div>",
            rows(10, "r")
        ),
    )
}

fn hero_radial(_w: f32, _h: f32) -> String {
    doc(
        ".hero{height:70vh;background:radial-gradient(circle at 50% 40%,#7aa2ff,#2b3a67 60%,#0e1530);\
         color:#fff;padding:80px 40px}\
         h1{font-size:48px;margin:0 0 16px}.cta{display:inline-block;padding:14px 28px;\
         border-radius:28px;background:#fff;color:#2b3a67}\
         .feat{display:flex;gap:16px;padding:24px}.f{flex:1;height:120px;border-radius:12px;background:#eef}",
        "<div class=hero><h1>Welcome</h1><p>Build things quickly</p><span class=cta>Start</span></div>\
         <div class=feat><div class=f></div><div class=f></div><div class=f></div></div>",
    )
}

fn sticky_header(_w: f32, _h: f32) -> String {
    doc(
        "header{position:sticky;top:0;height:64px;background:#fff;padding:20px;\
         box-shadow:0 2px 12px rgba(0,0,0,.25)}\
         .r{height:60px;padding:20px;border-bottom:1px solid #eee}",
        &format!("<header>Site</header>{}", rows(30, "r")),
    )
}

fn avatars(_w: f32, _h: f32) -> String {
    let img = png_url(256, 256);
    let one = |i: usize| {
        format!("<div class=u><img src='{img}'><div><b>User {i}</b><br>online</div></div>")
    };
    doc(
        ".u{display:flex;gap:12px;align-items:center;padding:10px;border-bottom:1px solid #eee}\
         img{width:48px;height:48px;border-radius:50%;object-fit:cover}\
         .list{width:360px;margin:20px;border-radius:12px;overflow:hidden;background:#fff;\
         box-shadow:0 2px 8px rgba(0,0,0,.2)}",
        &format!(
            "<div class=list>{}</div>",
            (0..14).map(one).collect::<String>()
        ),
    )
}

fn opacity_fades(_w: f32, _h: f32) -> String {
    let img = png_url(600, 400);
    doc(
        ".row{display:flex;gap:16px;padding:16px;flex-wrap:wrap}\
         .t{width:240px;height:200px;background:#e8eefc;border-radius:10px;padding:10px}\
         img{width:100%;height:120px;display:block}",
        &format!(
            "<div class=row>\
             <div class=t style='opacity:.5'>half<img src='{img}'></div>\
             <div class=t style='opacity:.8'>fade<img src='{img}'></div>\
             <div class=t style='opacity:.25'>quarter text</div>\
             <div class=t style='opacity:.9;background:#fde'>almost</div>\
             <div class=t style='opacity:.6'><div class=t style='opacity:.5'>nested</div></div>\
             </div>"
        ),
    )
}

fn grayscale_logos(_w: f32, _h: f32) -> String {
    let img = png_url(300, 120);
    doc(
        ".logos{display:flex;gap:32px;padding:32px;background:#f6f6f6}\
         img{width:150px;height:60px;filter:grayscale(1);opacity:.7}",
        &format!(
            "<div class=logos>{}</div>",
            (0..6)
                .map(|_| format!("<img src='{img}'>"))
                .collect::<String>()
        ),
    )
}

fn rounded_table(_w: f32, _h: f32) -> String {
    let body: String = (0..30)
        .map(|i| {
            format!(
                "<tr><td>Name {i}</td><td>value {}</td><td>status</td></tr>",
                i * 7
            )
        })
        .collect();
    doc(
        "table{width:90%;margin:20px;border-collapse:separate;border-spacing:0;\
         border:1px solid #ccd;border-radius:10px;overflow:hidden}\
         th{background:#2b3a67;color:#fff;text-align:left;padding:10px}\
         td{padding:10px;border-top:1px solid #eee}tr:nth-child(even) td{background:#f6f8ff}",
        &format!("<table><tr><th>Name<th>Value<th>State</tr>{body}</table>"),
    )
}

fn code_blocks(_w: f32, _h: f32) -> String {
    let code: String = (0..12)
        .map(|i| format!("let value_{i} = compute({i}); // comment\n"))
        .collect();
    doc(
        "pre{margin:16px;padding:16px;background:#1e1e2e;color:#cdd6f4;border-radius:8px;\
         overflow:auto;font:14px Ahem}h2{margin:16px}",
        &format!("<h2>Example</h2><pre>{code}</pre><h2>Another</h2><pre>{code}</pre>"),
    )
}

fn carousel(_w: f32, _h: f32) -> String {
    let img = png_url(800, 500);
    let slides: String = (0..10)
        .map(|i| format!("<div class=s><img src='{img}'><b>Slide {i}</b></div>"))
        .collect();
    doc(
        ".car{margin:20px;border-radius:16px;overflow:hidden;background:#111}\
         .track{display:flex;width:max-content}\
         .s{width:420px;color:#fff;padding:12px}img{width:100%;height:240px;border-radius:10px;display:block}",
        &format!("<div class=car><div class=track>{slides}</div></div>"),
    )
}

fn dark_panels(_w: f32, _h: f32) -> String {
    doc(
        "body{background:#0f1117;color:#e6e6e6}\
         .p1{margin:16px;padding:16px;background:#171a23;border-radius:16px}\
         .p2{margin:12px;padding:12px;background:#1f2330;border-radius:12px}\
         .p3{margin:8px;padding:12px;background:#282d3d;border-radius:8px;border:1px solid #3a4157}\
         .p4{padding:8px;background:#323850;border-radius:6px}",
        &format!(
            "{}",
            (0..3)
                .map(|i| format!(
                    "<div class=p1>Panel {i}<div class=p2>Inner<div class=p3>Deeper\
                     <div class=p4>Deepest</div></div></div></div>"
                ))
                .collect::<String>()
        ),
    )
}

fn nested_rounded(_w: f32, _h: f32) -> String {
    doc(
        ".a{margin:20px;height:70vh;border-radius:32px;overflow:hidden;background:#cde}\
         .b{margin:30px;height:70%;border-radius:24px;overflow:hidden;background:#bcd}\
         .c{margin:30px;height:70%;border-radius:16px;overflow:hidden;background:#abc}\
         .d{height:100%;background:linear-gradient(#e44,#44e)}",
        "<div class=a><div class=b><div class=c><div class=d>x</div></div></div></div>",
    )
}

fn gradient_buttons(_w: f32, _h: f32) -> String {
    doc(
        ".bar{padding:24px;display:flex;gap:16px;flex-wrap:wrap}\
         .btn{padding:12px 24px;border-radius:24px;color:#fff;\
         background:linear-gradient(135deg,#ff7a59,#c2185b);box-shadow:0 4px 12px rgba(0,0,0,.3)}\
         .b2{background:linear-gradient(#4facfe,#00c6ff,#4facfe)}",
        &format!(
            "<div class=bar>{}</div>",
            (0..12)
                .map(|i| format!(
                    "<span class='btn{}'>Button {i}</span>",
                    if i % 2 == 0 { "" } else { " b2" }
                ))
                .collect::<String>()
        ),
    )
}

fn long_article(_w: f32, _h: f32) -> String {
    let para = "Lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor ";
    doc(
        "article{max-width:720px;margin:0 auto;padding:20px}p{margin:0 0 12px}h2{margin:24px 0 8px}",
        &format!(
            "<article>{}</article>",
            (0..60)
                .map(|i| format!("<h2>Section {i}</h2><p>{}</p>", para.repeat(6)))
                .collect::<String>()
        ),
    )
}

fn sidebar_layout(_w: f32, _h: f32) -> String {
    doc(
        ".l{display:flex;gap:16px;padding:16px;background:#eef1f8;min-height:100vh}\
         aside{position:sticky;top:16px;width:220px;height:300px;background:#fff;border-radius:12px;padding:12px}\
         .m{flex:1}.c{background:#fff;border-radius:12px;margin-bottom:12px;padding:16px;height:100px}",
        &format!(
            "<div class=l><aside>Menu</aside><div class=m>{}</div></div>",
            (0..12)
                .map(|i| format!("<div class=c>Item {i}</div>"))
                .collect::<String>()
        ),
    )
}

fn toasts(_w: f32, _h: f32) -> String {
    doc(
        ".toasts{position:fixed;right:16px;bottom:16px;width:300px}\
         .t{margin-top:8px;padding:12px;border-radius:10px;background:#323232;color:#fff;opacity:.92}\
         main{padding:20px;min-height:150vh;background:#fafafa}",
        &format!(
            "<main>{}</main><div class=toasts><div class=t>Saved</div><div class=t>Synced</div>\
             <div class=t>Error</div></div>",
            rows(20, "r")
        ),
    )
}

fn dropdown_menu(_w: f32, _h: f32) -> String {
    doc(
        ".nav{height:56px;background:#2b3a67;color:#fff;padding:16px;position:relative}\
         .menu{position:absolute;left:100px;top:56px;width:240px;background:#fff;color:#222;\
         border-radius:10px;box-shadow:0 8px 24px rgba(0,0,0,.3);padding:8px;z-index:5}\
         .mi{padding:10px;border-radius:6px}.r{height:48px;padding:12px}",
        &format!(
            "<div class=nav>Nav<div class=menu>{}</div></div>{}",
            (0..6)
                .map(|i| format!("<div class=mi>Option {i}</div>"))
                .collect::<String>(),
            rows(20, "r")
        ),
    )
}

fn form_inputs(_w: f32, _h: f32) -> String {
    doc(
        "form{max-width:480px;margin:24px;padding:20px;background:#fff;border-radius:12px;\
         border:1px solid #ddd}\
         input{display:block;width:100%;height:40px;margin:8px 0 16px;border:1px solid #bbb;\
         border-radius:6px;padding:8px}\
         button{height:44px;border:0;border-radius:8px;background:#3b5bdb;color:#fff;padding:0 20px}",
        "<form><label>Name</label><input value='Ada'><label>Email</label><input value='ada@x.test'>\
         <label>City</label><input value='London'><button>Save</button></form>",
    )
}

fn pills(_w: f32, _h: f32) -> String {
    doc(
        ".tags{display:flex;flex-wrap:wrap;gap:6px;padding:16px}\
         .tag{padding:4px 10px;border-radius:999px;background:#e0e7ff;color:#1e3a8a;font-size:13px}",
        &format!(
            "<div class=tags>{}</div>",
            (0..300)
                .map(|i| format!("<span class=tag>tag{i}</span>"))
                .collect::<String>()
        ),
    )
}

fn kanban(_w: f32, _h: f32) -> String {
    let col = |n: usize| {
        format!(
            "<div class=col><h3>Column {n}</h3>{}</div>",
            (0..8)
                .map(|i| format!("<div class=k>Task {i}</div>"))
                .collect::<String>()
        )
    };
    doc(
        ".board{display:flex;gap:12px;padding:16px;background:#dfe3ee;min-height:100vh}\
         .col{width:260px;background:#f1f3f9;border-radius:10px;padding:10px;max-height:80vh;overflow:auto}\
         .k{background:#fff;border-radius:8px;padding:10px;margin-bottom:8px;height:60px;\
         box-shadow:0 1px 3px rgba(0,0,0,.2)}h3{margin:0 0 8px}",
        &format!(
            "<div class=board>{}</div>",
            (0..5).map(col).collect::<String>()
        ),
    )
}

fn gallery(_w: f32, _h: f32) -> String {
    let img = png_url(1200, 800);
    doc(
        ".g{column-count:4;column-gap:12px;padding:12px}\
         img{width:100%;display:block;margin-bottom:12px;border-radius:12px}",
        &format!(
            "<div class=g>{}</div>",
            (0..24)
                .map(|_| format!("<img src='{img}'>"))
                .collect::<String>()
        ),
    )
}

fn modal_blurred_page(_w: f32, _h: f32) -> String {
    doc(
        ".page{filter:blur(3px);min-height:100vh;background:#f2f4fa}\
         .card{height:100px;margin:12px;border-radius:12px;background:#fff;padding:12px}\
         .dlg{position:fixed;left:35vw;top:25vh;width:30vw;height:30vh;background:#fff;\
         border-radius:14px;padding:16px;box-shadow:0 12px 40px rgba(0,0,0,.35)}",
        &format!(
            "<div class=page>{}</div><div class=dlg>Settings</div>",
            (0..8)
                .map(|i| format!("<div class=card>Card {i}</div>"))
                .collect::<String>()
        ),
    )
}

fn pie_charts(_w: f32, _h: f32) -> String {
    doc(
        ".row{display:flex;gap:24px;padding:24px}\
         .pie{width:160px;height:160px;border-radius:50%;\
         background:conic-gradient(#e44 0 30%,#4a4 30% 60%,#44e 60% 100%)}\
         .donut{width:160px;height:160px;border-radius:50%;\
         background:radial-gradient(circle,#fff 40%,#4a8 41%)}",
        "<div class=row><div class=pie></div><div class=donut></div><div class=pie></div></div>",
    )
}

fn skeleton(_w: f32, _h: f32) -> String {
    doc(
        ".sk{height:18px;border-radius:6px;margin:10px 0;\
         background:linear-gradient(90deg,#eee 25%,#f8f8f8 50%,#eee 75%)}\
         .card{width:360px;margin:20px;padding:16px;border-radius:12px;background:#fff;\
         box-shadow:0 1px 6px rgba(0,0,0,.2)}",
        &format!(
            "{}",
            (0..4)
                .map(|_| "<div class=card><div class=sk></div><div class=sk></div><div class=sk style='width:60%'></div></div>")
                .collect::<String>()
        ),
    )
}

fn mix_of_shadows(_w: f32, _h: f32) -> String {
    doc(
        ".g{display:grid;grid-template-columns:repeat(3,1fr);gap:24px;padding:24px;background:#f5f6fa}\
         .c{height:140px;border-radius:14px;background:#fff;padding:14px;\
         box-shadow:0 6px 20px rgba(0,0,0,.18),0 1px 3px rgba(0,0,0,.2)}",
        &format!(
            "<div class=g>{}</div>",
            (0..9)
                .map(|i| format!("<div class=c>Card {i}</div>"))
                .collect::<String>()
        ),
    )
}

fn video_overlay(_w: f32, _h: f32) -> String {
    let img = png_url(1600, 900);
    doc(
        ".v{position:relative;margin:20px;width:70%;border-radius:14px;overflow:hidden;background:#000}\
         .v img{display:block;width:100%}\
         .bar{position:absolute;left:0;right:0;bottom:0;height:56px;padding:18px;color:#fff;\
         background:linear-gradient(transparent,rgba(0,0,0,.8))}\
         .play{position:absolute;left:45%;top:40%;width:72px;height:72px;border-radius:50%;\
         background:rgba(255,255,255,.85)}",
        &format!(
            "<div class=v><img src='{img}'><div class=play></div><div class=bar>0:42</div></div>"
        ),
    )
}

fn tooltip_stack(_w: f32, _h: f32) -> String {
    doc(
        ".w{padding:80px 40px;position:relative}\
         .tip{position:absolute;left:60px;top:20px;padding:8px 12px;border-radius:8px;\
         background:#111;color:#fff;opacity:.9}\
         .btn{display:inline-block;padding:10px 16px;border-radius:8px;background:#3b5bdb;color:#fff}",
        "<div class=w><span class=btn>Hover me</span><div class=tip>Helpful tip</div></div>\
         <div class=w><span class=btn>Another</span><div class=tip style='opacity:.5'>Faint</div></div>",
    )
}

fn chat(_w: f32, _h: f32) -> String {
    doc(
        ".chat{width:420px;margin:20px auto;padding:12px;background:#e9edf5;border-radius:16px}\
         .m{max-width:75%;padding:10px 14px;border-radius:18px;margin:6px 0;background:#fff}\
         .me{margin-left:auto;background:#3b82f6;color:#fff}",
        &format!(
            "<div class=chat>{}</div>",
            (0..16)
                .map(|i| format!(
                    "<div class='m{}'>message number {i}</div>",
                    if i % 3 == 0 { " me" } else { "" }
                ))
                .collect::<String>()
        ),
    )
}

pub const PAGES: &[Page] = &[
    Page {
        name: "app_shell",
        html: app_shell,
    },
    Page {
        name: "app_shell_no_wrapper",
        html: app_shell_no_wrapper,
    },
    Page {
        name: "cards_1200",
        html: cards_1200,
    },
    Page {
        name: "cards_4000",
        html: cards_4000,
    },
    Page {
        name: "one_big_photo",
        html: one_big_photo,
    },
    Page {
        name: "modal_over_cards",
        html: modal_over_cards,
    },
    Page {
        name: "click_catcher",
        html: click_catcher,
    },
    Page {
        name: "spinner_beside_shell",
        html: spinner_beside_shell,
    },
    Page {
        name: "hero_radial",
        html: hero_radial,
    },
    Page {
        name: "sticky_header",
        html: sticky_header,
    },
    Page {
        name: "avatars",
        html: avatars,
    },
    Page {
        name: "opacity_fades",
        html: opacity_fades,
    },
    Page {
        name: "grayscale_logos",
        html: grayscale_logos,
    },
    Page {
        name: "rounded_table",
        html: rounded_table,
    },
    Page {
        name: "code_blocks",
        html: code_blocks,
    },
    Page {
        name: "carousel",
        html: carousel,
    },
    Page {
        name: "dark_panels",
        html: dark_panels,
    },
    Page {
        name: "nested_rounded",
        html: nested_rounded,
    },
    Page {
        name: "gradient_buttons",
        html: gradient_buttons,
    },
    Page {
        name: "long_article",
        html: long_article,
    },
    Page {
        name: "sidebar_layout",
        html: sidebar_layout,
    },
    Page {
        name: "toasts",
        html: toasts,
    },
    Page {
        name: "dropdown_menu",
        html: dropdown_menu,
    },
    Page {
        name: "form_inputs",
        html: form_inputs,
    },
    Page {
        name: "pills",
        html: pills,
    },
    Page {
        name: "kanban",
        html: kanban,
    },
    Page {
        name: "gallery",
        html: gallery,
    },
    Page {
        name: "modal_blurred_page",
        html: modal_blurred_page,
    },
    Page {
        name: "pie_charts",
        html: pie_charts,
    },
    Page {
        name: "skeleton",
        html: skeleton,
    },
    Page {
        name: "mix_of_shadows",
        html: mix_of_shadows,
    },
    Page {
        name: "video_overlay",
        html: video_overlay,
    },
    Page {
        name: "tooltip_stack",
        html: tooltip_stack,
    },
    Page {
        name: "chat",
        html: chat,
    },
];
