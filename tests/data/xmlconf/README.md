# W3C XML Conformance Test Suite (well-formedness subset)

`crates/ferrite-xml/tests/xmlconf.rs` runs the well-formedness cases of
the W3C XML Conformance Test Suite against `ferrite-xml` when the suite is
present in this directory, and skips (with a message) when it is not.

**Status: not vendored yet.** Fetching the archive is a download that needs
the repository owner's approval; the Milestone 3 XML work was done without
it. Until then, `crates/ferrite-xml/tests/wellformedness.rs` (cases written
from the XML 1.0 and Namespaces productions and constraints) is the
enforced conformance suite.

## What to vendor

- Source: <https://www.w3.org/XML/Test/>, archive `xmlts20130923.tar.gz`
  (the 2013-09-23 release, the latest), which unpacks to `xmlconf/`.
- Place it so that `tests/data/xmlconf/xmlconf/xmlconf.xml` exists, and
  keep the suite's own license and readme files (`xmlconf/readme.html`,
  `xmlconf/xmlconf.htm` and the per-suite notices; the suite is
  distributed under the W3C Document and Software licenses).
- Keep only what the runner reads: the catalogs listed in `CATALOGS` in
  `crates/ferrite-xml/tests/xmlconf.rs` and the files they reference (the
  XML 1.0 and Namespaces 1.0 tests). The XML 1.1 directories
  (`eduni/xml-1.1`, `ibm/xml-1.1`, `eduni/namespaces/1.1`) and the
  canonical output files (`out/`) can be dropped.
- Record the version here, run
  `cargo test -p ferrite-xml --test xmlconf -- --nocapture`, and set
  `PASS_FLOOR` in the runner to the reported total.

## Selection

The runner takes `not-wf`, `valid` and `invalid` cases of the XML 1.0 and
Namespaces 1.0 recommendations (errata included) that apply to the Fifth
Edition, skips `NAMESPACE="no"` cases (ferrite-xml is always
namespace-aware), and skips `not-wf` cases whose error may be in an
external entity (`ENTITIES` other than `none`): ferrite-xml never reads
external entities, as HTML requires of browsers.
