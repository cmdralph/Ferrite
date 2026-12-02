# css_cascade findings

Input layout: see `fuzz/src/css_cascade.rs` (flags, viewport width, two
length-prefixed sheets, then operations). The harness checks that the
incremental styles after a sequence of DOM changes and restyles equal a
full restyle by a fresh `Stylist`.

| Reproducer | Status | Finding |
|---|---|---|
| `quirks-margin-hints-after-sibling-insert` (hand-minimized, 18 bytes: quirks document, no author CSS; insert a `p` as the first child of `body`, restyle, insert a `div` before it) | fixed | In quirks mode the margin-collapsing hints of HTML §15.3.9 (`html_rules::hints`, "no substantial previous sibling" → `margin-block-start: 0`) depend on an element's siblings, but `Stylist::invalidate_children_change` restyled the children of a changed parent only when a structural *selector* could match them (made precise in the same milestone). The `p` kept its collapsed top margin after a sibling was inserted before it. Fix: in quirks mode a child-list change of `body`, `td` or `th` restyles every element child. Regression test: `crates/ferrite-css/tests/stylist.rs` `quirks_margin_hints_follow_sibling_changes`; the invalidation oracle (`tests/invalidation.rs`) now also runs in quirks mode. |
| `quirks-margin-hints-fuzzer-original` | fixed (same bug) | The fuzzer's original 757-byte input (print media, quirks, about 200 operations). |
