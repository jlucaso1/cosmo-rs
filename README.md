# cosmo-rs

Rust abstraction over [Cosmopolitan Libc](https://github.com/jart/cosmopolitan):
one Actually Portable Executable (APE) that runs on Linux, Windows, macOS and
the BSDs, GUI included. No SDL, no Qt, no host libraries on Linux, zero
runtime dependencies.

Consumed as a git dependency, not published on crates.io:

```toml
[dependencies]
cosmo-rs = { git = "https://github.com/jlucaso1/cosmo-rs", features = ["window", "x11", "wayland", "win32"] }
```

The library crate is named `cosmo`, so code writes `cosmo::os::Os::current()`.

## Design

- `sys` — raw FFI to the Cosmopolitan runtime; the only unsafe boundary.
- `os` — runtime OS detection and normalized constants. Rust bakes OS
  constants in at compile time, Cosmopolitan resolves them at load time;
  this layer closes that gap in one place.
- `window` (feature) — window, input and software present. Linux speaks the
  X11 and Wayland wire protocols over sockets; Windows calls Win32 through
  `cosmo_dlopen` on system DLLs. Backends are features, picked at runtime
  inside an APE, so applications pay only for what they ship.
- Present is a CPU framebuffer by design. GPU from an APE means loading host
  drivers; that is a later, separate feature.

## Status

Early, honest state:

- Verified: native build, tests, clippy, docs on pinned nightly; OS
  detection; the window contract and framebuffer/event types.
- Stubbed: window backends (`window::open` returns `Unsupported`), the APE
  build route (`targets/` + `tools/build-ape.sh` document the target spec
  and pinned cosmocc; end-to-end APE output is not yet verified).

## Build

Native check (what CI runs):

```sh
cargo test --all-features
cargo run --example hello --features window,x11,wayland,win32
```

APE route (work in progress): `./tools/build-ape.sh hello`, with cosmocc
pinned by `tools/fetch-cosmocc.sh`. Single-arch x86-64 first; a fat
x86-64+arm64 binary via `apelink` doubles size, so it is opt-in.

Requires the pinned nightly in `rust-toolchain.toml` (edition 2024,
`rust-src` for `build-std` on the APE route).

## License

MIT OR Apache-2.0.
