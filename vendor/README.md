# Vendored crates

`boa_engine` and `boa_string` 0.22.0, from crates.io, patched in through
`[patch.crates-io]` (root `Cargo.toml` and `fuzz/Cargo.toml`). Boa is
licensed "Unlicense OR MIT" (the `license` field of each `Cargo.toml`); the
published packages contain no separate licence files. Its authors and
repository are named in the same files.

Left out of the copies: `benches/`, `tests/` (integration tests), the
`[[test]]`, `[[bench]]` and `[dev-dependencies]` tables that went with them,
`Cargo.lock`, `Cargo.toml.orig`, `.cargo_vcs_info.json` and `.cargo-ok`.
