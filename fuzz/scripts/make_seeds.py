#!/usr/bin/env python3
"""Regenerates the seed corpora in fuzz/corpus/<target>/.

Seeds come from the vendored conformance suites (html5lib tokenizer,
tree-construction and encoding tests; WPT data: URL and MIME type vectors)
plus hand-written inputs, wrapped in each harness's input format (see the
doc comments in fuzz/src/*.rs). Output is deterministic.

Usage: python3 fuzz/scripts/make_seeds.py   (from anywhere)
"""

import hashlib
import json
import os
import random
import re
import shutil
import struct
import sys

FUZZ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ROOT = os.path.dirname(FUZZ)
H5 = os.path.join(ROOT, "tests", "data", "html5lib-tests")
NET_DATA = os.path.join(ROOT, "crates", "ferrite-net", "data")
CORPUS = os.path.join(FUZZ, "corpus")

# Must match CONTEXTS in fuzz/src/html.rs (namespace code, local name).
CONTEXTS = [
    (0, "body"), (0, "html"), (0, "head"), (0, "table"), (0, "tbody"), (0, "thead"),
    (0, "tfoot"), (0, "tr"), (0, "td"), (0, "th"), (0, "caption"), (0, "colgroup"),
    (0, "col"), (0, "select"), (0, "option"), (0, "optgroup"), (0, "template"),
    (0, "textarea"), (0, "title"), (0, "style"), (0, "script"), (0, "xmp"),
    (0, "iframe"), (0, "noembed"), (0, "noframes"), (0, "noscript"), (0, "plaintext"),
    (0, "frameset"), (0, "frame"), (0, "form"), (0, "p"), (0, "div"), (0, "a"),
    (0, "button"), (0, "li"), (0, "dd"), (0, "pre"), (0, "listing"), (0, "ul"),
    (0, "h1"), (0, "object"), (0, "marquee"), (0, "ruby"), (0, "rt"),
    (0, "selectedcontent"), (0, "input"), (0, "br"), (0, "nobr"), (0, "applet"),
    (0, "dialog"), (0, "label"), (0, "fieldset"), (0, "datalist"), (0, "image"),
    (0, "menu"), (0, "svg"), (0, "math"), (0, "xyz"), (1, "svg"), (1, "foreignObject"),
    (1, "desc"), (1, "title"), (1, "path"), (1, "g"), (1, "script"), (1, "style"),
    (2, "math"), (2, "mi"), (2, "mo"), (2, "mn"), (2, "ms"), (2, "mtext"),
    (2, "annotation-xml"), (2, "malignmark"), (2, "mglyph"),
]


def context_index(spec):
    spec = spec.strip()
    ns = 0
    if spec.startswith("svg "):
        ns, spec = 1, spec[4:]
    elif spec.startswith("math "):
        ns, spec = 2, spec[5:]
    try:
        return CONTEXTS.index((ns, spec))
    except ValueError:
        return 0


def write(target, payload):
    d = os.path.join(CORPUS, target)
    os.makedirs(d, exist_ok=True)
    name = hashlib.sha1(payload).hexdigest()[:16]
    with open(os.path.join(d, name), "wb") as f:
        f.write(payload)


def dat_cases(path):
    """(data, fragment-context-or-None, scripting) for each case of a .dat file."""
    with open(path, encoding="utf-8", errors="surrogateescape") as f:
        text = f.read()
    cases = []
    for block in re.split(r"\n\n(?=#data\n)", "\n" + text):
        block = block.lstrip("\n")
        if not block.startswith("#data\n"):
            continue
        sections = {}
        current = None
        for line in block.split("\n"):
            if line.startswith("#") and line[1:].replace("-", "").isalpha():
                current = line[1:]
                sections[current] = []
            elif current is not None:
                sections[current].append(line)
        data = "\n".join(sections.get("data", []))
        frag = sections.get("document-fragment")
        ctx = frag[0] if frag else None
        scripting = 0 if "script-off" in sections else 1
        cases.append((data, ctx, scripting))
    return cases


def html_seeds(rng):
    tree_dir = os.path.join(H5, "tree-construction")
    files = sorted(f for f in os.listdir(tree_dir) if f.endswith(".dat"))
    tree_inputs = []
    for name in files:
        cases = dat_cases(os.path.join(tree_dir, name))
        # A few cases from every file, spread across it.
        step = max(1, len(cases) // 4)
        tree_inputs.extend(cases[::step][:5])
    for data, ctx, scripting in tree_inputs:
        body = data.encode("utf-8", errors="surrogateescape")
        if ctx is not None:
            flags, ctx_i, mode = scripting, context_index(ctx), 2
            if ctx.strip() == "math annotation-xml":
                flags |= 0x10
        else:
            flags, ctx_i, mode = scripting | 2, 0, 1
        lengths = bytes(rng.randrange(1, 40) for _ in range(4))
        write("html_tree_builder", bytes([flags, ctx_i, mode]) + lengths + body)
        if ctx is None and rng.random() < 0.15:
            # document.write simulation and fragment parsing too.
            write("html_tree_builder", bytes([flags, rng.randrange(len(CONTEXTS)), 7]) + lengths + body)

    tok_dir = os.path.join(H5, "tokenizer")
    tok_inputs = []
    for name in sorted(os.listdir(tok_dir)):
        if not name.endswith(".test"):
            continue
        with open(os.path.join(tok_dir, name), encoding="utf-8") as f:
            try:
                tests = json.load(f).get("tests", [])
            except ValueError:
                continue
        step = max(1, len(tests) // 6)
        for t in tests[::step][:8]:
            s = t.get("input", "")
            if t.get("doubleEscaped"):
                try:
                    s = s.encode("utf-16", "surrogatepass").decode("utf-16")
                    s = s.encode("latin-1", "backslashreplace").decode("unicode_escape")
                except (UnicodeError, ValueError):
                    pass
            tok_inputs.append(s.encode("utf-8", errors="replace"))
    tok_inputs.extend(d.encode("utf-8", errors="surrogateescape") for d, _, _ in tree_inputs[::3])
    for body in tok_inputs:
        if rng.random() < 0.5:
            ctrl = b""
        else:
            ctrl = bytes(rng.randrange(256) for _ in range(rng.randrange(1, 12)))
        write("html_tokenizer", bytes([len(ctrl)]) + ctrl + body)

    enc_dir = os.path.join(H5, "encoding")
    for name in ["tests1.dat", "tests2.dat", "test-yahoo-jp.dat", os.path.join("scripted", "tests1.dat")]:
        path = os.path.join(enc_dir, name)
        if not os.path.exists(path):
            continue
        with open(path, "rb") as f:
            raw = f.read()
        for i, block in enumerate(raw.split(b"#data\n")[1:]):
            data = block.split(b"\n#encoding")[0]
            if i % 3 == 0 or len(data) > 1000:
                write("html_encoding", bytes([0, rng.randrange(1, 64)]) + data)
    extra = [
        b"\xef\xbb\xbf<meta charset=shift_jis>caf\xc3\xa9",
        b"\xff\xfe<\x00h\x00>\x00",
        b"\xfe\xff\x00<\x00h\x00>",
        b"<\x00?\x00x\x00m\x00l\x00",
        b"<?xml version='1.0' encoding='EUC-JP'?><p>\xa4\xa2",
        b"<!-- <meta charset=utf-8> --><meta http-equiv=Content-Type content='text/html; charset=\"koi8-r\"'>\xc1",
        b"<meta charset=x-user-defined>\x80\xff",
        b"<meta charset=utf-16le>",
        b"<meta charset=iso-2022-kr>\x1b$)C",
        "あい".encode("shift_jis"),
        "été".encode("utf-8"),
    ]
    for i, data in enumerate(extra):
        write("html_encoding", bytes([i % 14, 1 + i]) + data)
    write("html_encoding", bytes([200, 3]) + b"\x07sjis-ok" + "あ".encode("shift_jis"))


def net_seeds(rng):
    with open(os.path.join(NET_DATA, "data-urls.json"), encoding="utf-8") as f:
        vectors = json.load(f)
    for v in vectors[::2]:
        if isinstance(v, list) and v and isinstance(v[0], str):
            write("net_data_url", b"\x01" + v[0].encode("utf-8"))
    with open(os.path.join(NET_DATA, "mime-types.json"), encoding="utf-8") as f:
        mimes = json.load(f)
    for v in mimes[::3]:
        if isinstance(v, dict):
            write("net_data_url", b"\x00" + v["input"].encode("utf-8"))
    for s in [b"YWJj", b" ab cd ==", b"text/html\ntext/plain;charset=gbk\n*/*", b";base64,SGVsbG8="]:
        write("net_data_url", b"\x02" + s)

    urls = [
        "https://user:pw@www.Example.COM:443/a/../b?q=%41#f",
        "/relative/path?x=1",
        "//evil.example/",
        "  https://xn--bcher-kva.example/  ",
        "http://[2001:db8::1]:8080/",
        "http://0x7f.1/",
        "https://a.b.c.d.e.co.uk.",
        "file:///etc/passwd",
        "blob:https://example.com/uuid",
        "javascript:alert(1)",
        "../../../../x",
        "https://foo.city.kawasaki.jp/",
        "https://www.ck/",
        "https://sub.foo.github.io",
        "ws://localhost:1/",
        "about:blank",
        "data:text/html,<p>",
        "http://münchen.de/",
        "?only-query",
        "#only-fragment",
        "no-referrer, unsafe-url, bogus",
        "strict-origin-when-cross-origin",
        "Wed, 21 Oct 2015 07:28:00 GMT",
        "Sunday, 06-Nov-94 08:49:37 GMT",
        "Sun Nov  6 08:49:37 1994",
        "1 jan 1601 00:00:00",
        "31 dec 9999 23:59:59",
        "Thu, 01 Jan 1970 00:00:00 GMT",
        "Feb 29 2001 12:00:00",
        "// ===BEGIN ICANN DOMAINS===\ncom\n*.ck\n!www.ck\nuk\nco.uk\n// ===BEGIN PRIVATE DOMAINS===\ngithub.io",
    ]
    for i, u in enumerate(urls):
        write("net_url", bytes([i % 10, i % 4]) + u.encode("utf-8"))

    # Cookie-jar op sequences (see `cookies` in fuzz/src/net.rs): a
    # third-party-blocking byte, then ops of the form
    # [op, url (unless op >> 4 == 15 and a custom URL is set), top, top-index
    # (if top % 4 != 0), op-specific arguments].
    def op(code, url_i=0, top=None, args=b"", custom=False):
        out = bytes([code])
        if not custom:
            out += bytes([url_i])
        if top is None:
            out += b"\x00"
        else:
            out += bytes([1, top])
        return out + args

    def cookie_set(url_i, top, template, text, custom=False):
        t = text.encode("utf-8")
        return op(0xF0 if custom else 0, url_i, top, bytes([template, len(t)]) + t, custom)

    sequences = [
        b"\x00" + cookie_set(0, None, 1, "1") + op(5) + op(3),
        b"\x00" + cookie_set(0, None, 2, "v") + cookie_set(0, None, 3, "w") + op(5) + op(7, args=b"\x00"),
        b"\x00" + cookie_set(4, None, 4, "x") + cookie_set(8, None, 6, "y") + op(9, args=b"\x02") + op(5),
        b"\x00" + cookie_set(7, 7, 7, "gh") + op(8) + op(10),
        b"\x00" + cookie_set(0, None, 0, "a=b; Max-Age=1") + op(9, args=b"\x00\x05") + op(5),
        b"\x00" + cookie_set(2, 2, 0, "n=v; Domain=example.com; Path=/x; Secure; HttpOnly; SameSite=Strict")
        + op(6, args=b"\x0bexample.com") + op(5),
        b"\x01" + cookie_set(3, 9, 1, "3p") + op(3, 0, 9) + op(4, 3),
        b"\x00" + op(11, args=b"\x14https://custom.test/\x00") + cookie_set(0, None, 1, "c", custom=True) + op(5),
    ]
    for s in sequences:
        write("net_cookies", s)
    for _ in range(4):
        write("net_cookies", bytes(rng.randrange(256) for _ in range(rng.randrange(16, 200))))


def compositor_seeds(rng):
    for n in range(24):
        length = rng.choice([16, 64, 256, 1024, 3000])
        body = bytearray(rng.randrange(256) for _ in range(length))
        # Header: mostly balanced lists on a sane viewport; vary scale.
        body[0] = rng.choice([0x01, 0x03, 0x00, 0x81])
        body[1] = n % 10
        write("compositor_display_list", bytes(body))


def main():
    rng = random.Random(0xFE77)
    if os.path.isdir(CORPUS):
        shutil.rmtree(CORPUS)
    html_seeds(rng)
    net_seeds(rng)
    compositor_seeds(rng)
    for target in sorted(os.listdir(CORPUS)):
        print(f"{target}: {len(os.listdir(os.path.join(CORPUS, target)))} seeds")


if __name__ == "__main__":
    sys.exit(main())
