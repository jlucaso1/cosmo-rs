# cosmo-rs

Rust abstraction over [Cosmopolitan Libc](https://github.com/jart/cosmopolitan):
one Actually Portable Executable (APE) that runs on Linux, Windows, macOS and
the BSDs, GUI included. No SDL, no Qt, no host libraries on Linux, zero
runtime dependencies.

Consumed as a git dependency, not published on crates.io:

```toml
[dependencies]
cosmo-rs = { git = "https://github.com/jlucaso1/cosmo-rs", features = ["window", "x11", "wayland", "win32", "macos"] }
```

The library crate is named `cosmo`, so code writes `cosmo::os::Os::current()`.

## Design

- `sys` — raw FFI to the Cosmopolitan runtime; the only unsafe boundary.
  `IsLinux()` and friends are C macros over `__hostos`, so this layer reads
  the bitmask directly.
- `os` — runtime OS detection and normalized constants. Rust bakes OS
  constants in at compile time, Cosmopolitan resolves them at load time;
  this layer closes that gap in one place.
- `window` (feature) — window, input and software present, one backend per
  OS behind features, picked at runtime inside an APE:
  - `x11` — X11 wire protocol over a socket, `PutImage` present.
  - `wayland` uses xdg-shell, seat input, shared buffers and compositor decorations.
  - `win32` — Win32 via `cosmo_dlopen` on system DLLs in an APE, direct
    linking natively. Nothing embedded or extracted.
  - `macos` — AppKit via the Objective-C runtime, `cosmo_dlopen` in an
    APE, direct linking natively. No Objective-C source.
- Present is a CPU framebuffer by design. GPU from an APE means loading
  host drivers; that is a later, separate feature.

## Status

| Platform | Native build+test | Window open+present | APE run |
|---|---|---|---|
| Linux x86-64 | CI | CI (X11 under Xvfb) | CI (`sh hello.com`, X11 under Xvfb) |
| Windows x86-64 | CI | CI (real window on runner) | CI (Wine under Xvfb, open, present and poll) |
| macOS arm64 | CI | CI (real window on runner) | not yet (needs arm64/fat APE) |
| Wayland | protocol unit tests | headless Weston | CI (Weston) |
| BSDs | compile via cosmo cfg check | untested | untested |

Wine 11.23 runs the x86-64 APE. Ubuntu 26.04's Wine 10 repeatedly fails
to map shared memory during Cosmopolitan startup, before `main`.

The APE `hello` example is ~0.87 MB single-arch x86-64 with all backends.
Known gaps include macOS text input/IME and
fat x86-64+arm64 APE via `apelink` (doubles size, opt-in later).

Window dimensions are drawable pixels. On Wayland, fractional scaling
uses the compositor's preferred scale for both the viewport and pointer
coordinates. If the compositor declines server decorations and X11 is
available, the default window uses X11 for managed borders and controls.

## Use it in your crate

No shell scripts, no manual toolchain setup:

```sh
cargo binstall --git https://github.com/jlucaso1/cosmo-rs cargo-cosmo   # precompiled from GitHub Releases
# or from source:
cargo install --git https://github.com/jlucaso1/cosmo-rs cargo-cosmo
# in your crate, with cosmo-rs as a git dependency (above):
cargo cosmo init
cargo cosmo build            # -> target/cosmo/<name>.com, size printed
cargo cosmo run
cargo cosmo build --fat      # x86-64 + arm64 in one file (doubles size)
cargo cosmo build --example hello --features window,x11,wayland,win32,macos
```

`cargo cosmo` downloads the pinned cosmocc once (checksum-verified, cached
under `~/.cache/cosmo-rs`), handles `build-std` and the target spec, and
acts as the linker itself. Native builds stay plain `cargo build`.

## Build

Native check (what CI runs on Linux/macOS/Windows):

```sh
cargo test --all-features
COSMO_EXPECT_OS=Linux COSMO_OPEN_WINDOW=1 \
  cargo run --example hello --features window,x11,wayland,win32,macos
```

APE route (verified end to end):

```sh
./tools/build-ape.sh hello   # -> target/hello.com, size printed
sh target/hello.com
```

Requires the pinned nightly in `rust-toolchain.toml` (edition 2024,
`rust-src` for `build-std` on the APE route). cosmocc is pinned by
`tools/fetch-cosmocc.sh` and cached in CI.

## License

MIT OR Apache-2.0.
