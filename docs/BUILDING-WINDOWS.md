# Building Ferrite on Windows

Windows is Ferrite's first-priority platform. This page covers how to build
on Windows, how to type-check for Windows from macOS or Linux, and the
Windows-specific caveats known so far.

## Verification status (2026-12-01)

All development so far has happened on a macOS arm64 host. **Nothing has been
built, linked or run on a Windows machine yet.**

| What | Status | How |
|---|---|---|
| Every workspace crate type-checks for `x86_64-pc-windows-msvc`, all targets (lib, bins, tests, examples, benches) | **Verified** (dev profile) | `cargo check --workspace --all-targets` from macOS with the check-only stubs below |
| Same for `aarch64-pc-windows-msvc` | **Verified** (dev profile) | same |
| Clippy for both Windows targets reports nothing the macOS host does not | **Verified** | `cargo clippy --workspace --all-targets` diagnostics diffed against the host's: identical. An earlier snapshot was fully clean with `-D warnings` on both targets. |
| `ferrite --features gpui-capture` (GPUI `test-support`) type-checks for x64 Windows | **Verified** | same |
| The GPUI Windows backend (`gpui_windows`, DirectX 11 + DirectWrite) type-checks | **Verified** (dev profile) | it is part of the graph above |
| Release-profile check from a non-Windows host | **Impossible** | see [Shaders](#shaders-debug-and-release-differ) |
| C code (ring) compiles for Windows | **Not verified** | the stubs write empty objects |
| Linking `ferrite.exe` | **Not verified** | needs the MSVC CRT and Windows SDK (see [cargo-xwin](#cross-linking-with-cargo-xwin-not-done)) |
| Running: window, DirectX rendering, DirectWrite text, DPI, input | **Not verified** | needs a Windows machine |
| `cargo test` on Windows | **Not run**, and some tests will fail (see [Caveats](#known-caveats)) | |

## Prerequisites

- **Windows 10 or 11**, x64 or ARM64. GPUI's application manifest declares
  Windows 10 compatibility. Some window effects need newer builds: GPUI skips
  them below build 17763 (backdrop composition) or 22621 (system backdrop).
- **A Direct3D 11 adapter at feature level 10.1 or better.** GPUI tries
  11.1, then 11.0, then 10.1.
- **Visual Studio 2022 Build Tools** (or Visual Studio 2022) with the
  *Desktop development with C++* workload. It must include:
  - MSVC v143 build tools for your architecture (x64/x86, and ARM64 for
    ARM64 builds). These provide `cl.exe`, `link.exe`, `lib.exe` and the
    CRT. ring compiles C code with them.
  - A **Windows 10/11 SDK**. This provides the system headers and libraries,
    `rc.exe` (used by `embed-resource` to embed GPUI's application manifest),
    and **`fxc.exe`**, the HLSL compiler that GPUI's release build needs.
  - For **ARM64** only: *C++ Clang Compiler for Windows*, or LLVM on `PATH`.
    ring's build script requires `clang` for `aarch64-pc-windows-msvc` and
    switches to it on its own.
- **rustup** with the MSVC host toolchain (`stable-x86_64-pc-windows-msvc`,
  or `stable-aarch64-pc-windows-msvc`). `rust-toolchain.toml` pins Rust
  1.99.1, which rustup installs on first use.
- **Git for Windows.** Clone with LF line endings (see
  [Line endings](#line-endings)):

  ```powershell
  git clone <repo-url> ferrite
  ```

- Recommended as a precaution: enable long paths. Cargo checks out the whole
  Zed repository under `%USERPROFILE%\.cargo\git\checkouts\zed-<hash>\610ea4b\`.

  ```powershell
  git config --global core.longpaths true
  # Admin PowerShell, once per machine:
  New-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Control\FileSystem" -Name LongPathsEnabled -Value 1 -PropertyType DWORD -Force
  ```

cc-rs and embed-resource find MSVC and the SDK on their own through
`vswhere` and the registry. A *Developer PowerShell for VS 2022* is not
required, but it is the quickest fix when a tool is not found.

## Build and run

```powershell
cargo run -p ferrite                          # debug build, opens the demo window
cargo build -p ferrite --release              # release build (needs fxc.exe)
cargo test --workspace                        # see Known caveats: some tests fail on Windows today
cargo clippy --workspace --all-targets -- -D warnings
```

ARM64: build natively on an ARM64 machine, or add
`--target aarch64-pc-windows-msvc` on x64 after
`rustup target add aarch64-pc-windows-msvc`. This needs the ARM64 MSVC tools
and clang.

### Shaders: debug and release differ

GPUI's DirectX renderer (`gpui_windows`, Zed v1.30.2) loads its HLSL shaders
differently depending on the dependency's `debug_assertions`:

- **Debug** (`cargo build`, and our dev profile, which keeps debug assertions
  on for dependencies): shaders are compiled **at run time** with
  `D3DCompileFromFile` from
  `env!("CARGO_MANIFEST_DIR")\src\shaders.hlsl`. That path is the
  `gpui_windows` source directory **on the machine that built the binary**,
  baked in at compile time. A debug `ferrite.exe` therefore works only on the
  machine that built it, and only while the cargo git checkout exists. Do not
  copy debug builds to other machines. A debug build cross-compiled from
  macOS carries a macOS path and fails to create its renderer on Windows.
- **Release**: `gpui_windows/build.rs` runs `fxc.exe` and embeds the
  bytecode (`OUT_DIR/shaders_bytes.rs`). It looks for `fxc.exe` in this order:
  1. `GPUI_FXC_PATH`
  2. `where.exe fxc.exe`
  3. the newest Windows SDK under
     `HKLM\SOFTWARE\WOW6432Node\Microsoft\Microsoft SDKs\Windows\v10.0`

  If none is found, the build script panics with "Failed to find fxc.exe".
  The build script gates this on the **host** OS (`#[cfg(target_os =
  "windows")]` inside `build.rs`). On a macOS or Linux host the file is never
  generated, and even `cargo check --release --target x86_64-pc-windows-msvc`
  fails:

  ```
  error: couldn't find file `.../release/build/gpui_windows-*/out/shaders_bytes.rs`
     --> .../gpui_windows/src/directx_renderer.rs:1881:5
  ```

  This pin has **no `GPUI_SHADERS_BYTES` override** (the GPUI source contains
  no such variable), so release builds for Windows must be made **on Windows**.

### Application manifest (DPI awareness)

`gpui_platform` turns on GPUI's `windows-manifest` feature for Windows
targets. GPUI's `build.rs` then compiles `resources/windows/gpui.rc` with
`rc.exe` through `embed-resource` and links it into the binary. The manifest
declares:

- **PerMonitorV2** DPI awareness
- Common Controls v6
- Windows 10 compatibility
- the segment heap

GPUI does **not** call `SetProcessDpiAwarenessContext` itself. It relies on
this manifest and handles `WM_DPICHANGED`. Without the manifest, Windows
bitmap-scales the window: it looks blurry and the scale factor reads as 1.0.
Our compositor takes `window.scale_factor()` every frame, snaps to device
pixels, is unit-tested at fractional scales (1.25, 1.5, 1.75), and keys its
layer cache by scale, so a correct manifest is all it needs.

## Type-checking for Windows from macOS or Linux

`rustup target add x86_64-pc-windows-msvc aarch64-pc-windows-msvc` alone is
not enough. A plain
`cargo check --workspace --target x86_64-pc-windows-msvc --all-targets`
fails in two build scripts. Both failures come from the host's
cross-toolchain, not from Ferrite or GPUI code:

| Failure | Cause | Classification |
|---|---|---|
| `ring` build script: `fatal error: 'assert.h' file not found` | ring compiles C. Apple clang can target `*-pc-windows-msvc` but has no MSVC CRT or Windows SDK headers. | Host cross-toolchain limitation |
| `gpui` build script (embed-resource): no resource compiler | GPUI embeds its manifest with `llvm-rc`/`rc.exe`. Neither exists on the host. | Host cross-toolchain limitation |
| (ARM64 only) `ring` ignores `CC_aarch64_pc_windows_msvc` and runs `clang` from `PATH` | ring's build script forces `clang` on `aarch64-pc-windows-msvc` | Host limitation, worked around through `PATH` |

To type-check anyway, point cc-rs and embed-resource at **check-only stubs**
through environment variables. Repository files and dependency features stay
unchanged. The stubs make the build scripts "succeed" with **empty**
objects, archives and resources. `cargo check` never links, so the Rust code
of every crate, GPUI's Windows backend included, is fully type-checked. The C
code is not compiled, and nothing produced this way can be linked.

Save these three files in a directory outside the repository, for example
`~/winstub` (`clang` goes in a `bin/` subdirectory), and `chmod +x` them:

`~/winstub/bin/clang`:

```sh
#!/bin/sh
# CHECK-ONLY stand-in for a Windows C compiler (cc-rs CC_<target>).
# Preprocessing (-E: cc-rs compiler detection, embed-resource's .rc
# preprocessing) runs the real clang. Compilation writes an EMPTY object:
# C code is NOT compiled. Fine for `cargo check`, useless for linking.
# cc-rs drives every compiler for an *-msvc target with cl.exe-style flags.
mode=""
for a in "$@"; do
  case "$a" in -nologo) mode="--driver-mode=cl";; esac
done
for a in "$@"; do
  if [ "$a" = "-E" ]; then exec "${REAL_CLANG:-/usr/bin/clang}" $mode "$@"; fi
done
out=""; prev=""
for a in "$@"; do
  if [ "$prev" = "-o" ]; then out="$a"; fi
  case "$a" in -Fo*) out="${a#-Fo}";; esac
  prev="$a"
done
if [ -n "$out" ]; then : > "$out"; fi
exit 0
```

`~/winstub/win-ar`:

```sh
#!/bin/sh
# CHECK-ONLY archiver (cc-rs AR_<target>): writes an empty archive.
out=""
for a in "$@"; do
  case "$a" in -out:*|/OUT:*|-OUT:*|/out:*) out="${a#*:}";; esac
done
if [ -z "$out" ] && [ "$#" -ge 2 ]; then out="$2"; fi   # ar-style: <ops> <archive> ...
if [ -n "$out" ] && [ ! -s "$out" ]; then printf '!<arch>\n' > "$out"; fi
exit 0
```

`~/winstub/win-rc`:

```sh
#!/bin/sh
# CHECK-ONLY resource compiler (embed-resource RC_<target>). Answers
# embed-resource's probe as llvm-rc would and writes an EMPTY output, so the
# GPUI manifest (PerMonitorV2 DPI awareness, Common Controls v6) is NOT embedded.
for a in "$@"; do
  if [ "$a" = "/?" ]; then echo "OVERVIEW: Resource Converter (check-only stub)"; echo "/no-preprocess"; exit 0; fi
done
out=""; prev=""
for a in "$@"; do
  if [ "$prev" = "/fo" ]; then out="$a"; fi
  prev="$a"
done
if [ -n "$out" ]; then : > "$out"; fi
exit 0
```

On Linux, set `REAL_CLANG` to your clang binary. Then:

```sh
W=~/winstub
export CARGO_TARGET_DIR=target/win-check      # keep the stubbed build scripts' outputs apart
export PATH="$W/bin:$PATH"                     # only needed for aarch64 (ring runs `clang` from PATH)
for t in x86_64-pc-windows-msvc aarch64-pc-windows-msvc; do
  v=$(echo "$t" | tr - _)
  env "CC_$v=$W/bin/clang" "AR_$v=$W/win-ar" "RC_$v=$W/win-rc" \
    cargo clippy --workspace --target "$t" --all-targets -- -D warnings
done
```

Notes:

- Use a separate `CARGO_TARGET_DIR`. The stubbed build-script outputs are
  empty and must never be reused for a real build.
- The `PATH` entry shadows `clang` for every build script in that shell. Only
  ring needs it, and only for ARM64. Host-side C builds use `cc` by default.
- The fuzz crate (`fuzz/`) is its own workspace and is not covered.

## Cross-linking with cargo-xwin (not done)

[`cargo-xwin`](https://github.com/rust-cross/cargo-xwin) can link MSVC-target
binaries from macOS or Linux. It downloads the MSVC CRT and Windows SDK from
Microsoft, and its README says that using it means accepting Microsoft's
license terms for those packages. Nobody has accepted that license on the
project's behalf, so this route **has not been tried**. cargo-xwin was not
installed. A developer who
accepts the license can run:

```sh
cargo install cargo-xwin --locked
brew install llvm          # clang-cl, lld-link, llvm-lib, llvm-rc
cargo xwin build -p ferrite --target x86_64-pc-windows-msvc
```

Even if this succeeds, it would only prove that **linking** works:

- A cross-built **debug** `ferrite.exe` cannot render on Windows, because its
  shader path points at the macOS checkout (see
  [Shaders](#shaders-debug-and-release-differ)).
- A cross-built **release** is impossible with this GPUI pin.

The reliable way to verify Windows is a real Windows machine or a Windows CI
runner, such as GitHub Actions `windows-latest`. That image ships Visual
Studio Build Tools and the Windows SDK, `fxc.exe` included.

## Known caveats

Found by reviewing the code for Windows. None of these has been observed on
Windows yet.

### `file:` URLs (ferrite-net, `src/file.rs`): fixed, untested on Windows

`url::Url::to_file_path` behaves differently on Windows (url 2.5.9,
`file_url_segments_to_pathbuf_windows`). `file.rs::local_file_path` now
guards every difference the review found, on every platform:

- **Any host is refused.** On Windows `file://server/share/x` would become
  the UNC path `\\server\share\x`, which makes Windows connect over SMB and
  can offer the user's NTLM credentials (`<img src="file://attacker/x">` in a
  local HTML file, or `\\127.0.0.1\C$`). `file://./` and `file://?/` (device
  namespaces) are refused the same way.
- **`file:///C:`** (no trailing slash) is treated as the drive root `C:/`
  instead of the drive-relative path `C:`, which tripped url's
  `debug_assert!(path.is_absolute())` in debug builds. Non-absolute results
  are refused.
- **Encoded separators** (`%5C`, `%2F`) inside a segment are refused, so
  `file:///C:/a%5C..%5Cb` cannot normalize to `C:\b`.
- **Win32 quirks** (only checked on Windows): reserved device names (`CON`,
  `NUL`, `COM1`…, `LPT1`…, `CONIN$`, with any extension), NTFS alternate
  data streams (`x.txt:Zone.Identifier`), and names with trailing dots or
  spaces (which Win32 strips, confusing MIME detection) are refused.
- Still open: case-insensitive and 8.3 short-name aliases of the same file
  (only matters once `file:` gets per-directory policy). A path containing
  non-UTF-8 (WTF-16) cannot be represented, so directory listings skip such
  entries.

### Tests on Windows

- `crates/ferrite-net/tests/http.rs`, `file_scheme`, uses a file name
  without `<`/`>` on Windows.
- `crates/ferrite/tests/compare_backends.rs` checks for a display on Linux
  and macOS only. On Windows it relies on the binary's own "unavailable" exit
  code (3), for example in a non-interactive service session.

### Line endings

`.gitattributes` forces LF and marks test data (`tests/data`, crate `data/`
directories, fuzz corpora) as `-text`, so a Git for Windows checkout with
`core.autocrlf=true` no longer breaks the html5lib suites (which split `.dat`
files on `'\n'` and match `#data` exactly).

### UI (ferrite-ui)

- **Key bindings** use `ctrl` off macOS (`cfg!(target_os = "macos")` in
  `actions.rs`): `ctrl-l`, `ctrl-r`, `ctrl-t`, `ctrl-w`, `ctrl-q`, and
  `alt-left`/`alt-right` for history.
  - Missing Windows conventions: `F5` / `ctrl-F5` (reload), `alt-d` / `F6`
    (address bar), `ctrl-F4` (close tab), `ctrl-tab` / `ctrl-shift-tab`, and
    the mouse back/forward buttons.
  - `ctrl-q` is not a Windows browser convention and quits on a single
    keystroke. On Windows, `alt-F4` closes the window natively, and closing
    the last window quits.
  - GPUI's `secondary-` modifier (cmd on macOS, ctrl elsewhere) could replace
    the two lists.
- **Title bar:** off macOS the native title bar is kept
  (`appears_transparent: false`) and the tab strip sits below it. With the
  always-dark theme, the native caption may not match. Tabs in the title bar
  (as in Edge and Chrome) need GPUI's custom-titlebar path with app-drawn
  caption buttons.
- `.SystemUIFont` resolves on Windows to the icon-title font from
  `SystemParametersInfoW(SPI_GETICONTITLELOGFONT)`. That is usually Segoe UI;
  on CJK systems it is the locale's UI font.

### `ferrite.exe` is a console-subsystem program

There is no `#![windows_subsystem = "windows"]` attribute, so launching
`ferrite.exe` from Explorer opens a console window next to the browser
window. That is useful while logs go to stdout. For release builds consider
`#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]`.
Headless modes (`--screenshot`, `--compare-backends`) would then need
`AttachConsole` or a log file to report.

### Fonts (ferrite-compositor, `gpui_backend/text.rs`)

The Windows generic-family table matches what mainstream Windows browsers use:

| Generic | Families, in order |
|---|---|
| serif | Times New Roman, Georgia, Cambria |
| sans-serif | Arial, Segoe UI, Verdana |
| monospace | Consolas, Cascadia Mono, Courier New |
| cursive | Comic Sans MS, Segoe Script |
| fantasy | Impact, Gabriola |
| system-ui | Segoe UI, .SystemUIFont |
| math | Cambria Math, Times New Roman |
| emoji | Segoe UI Emoji |

- GPUI resolves a family with `IDWriteFontSet::GetMatchingFonts` and returns
  an error when no face matches. It does not substitute a default font, so
  `font-family` fallback order works as written. (This comes from reading the
  GPUI code; it has not been run.)
- One Windows-specific cost: GPUI's DirectWrite `font_id` handles **every
  missing family** by re-enumerating the system font collection
  (`GetSystemFontCollection(.., checkForUpdates = true)`), and GPUI does not
  cache misses. Our adapter does cache misses, but its face cache is cleared
  wholesale at 4,096 entries. A page with thousands of distinct missing
  family names can therefore force thousands of collection refreshes. This
  has not been measured. Consider a per-document cap on distinct named-family
  lookups, or evicting entries one at a time instead of clearing the cache.

### Other checks

- No `std::os::unix`, `cfg(unix)` or Unix-only paths in our crates. The only
  platform gates are `cfg!(target_os = ...)` in the UI, the user-agent string
  and the font table, and all of them have a Windows or "elsewhere" arm.
- The user agent on Windows is `Windows NT 10.0; Win64; x64`, ARM64
  included. This is the platform token of Chromium's reduced user agent.
