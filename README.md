# cosmo-rs

Rust abstraction over [Cosmopolitan Libc](https://github.com/jart/cosmopolitan):
one Actually Portable Executable (APE) that runs on Linux, Windows, macOS and
the BSDs. The CPU path uses no third-party libraries on Linux. GPU windows use the host Vulkan or Metal runtime.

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
- CPU presentation uses a framebuffer. The optional `vulkan` feature
  exposes a host-owned instance and surface in APE builds. It never
  links a Vulkan loader or bundles a driver.
- The optional `metal` feature exposes an AppKit window and its
  `CAMetalLayer` to a renderer on macOS.

## Status

| Platform | Native build+test | Window open+present | APE run |
|---|---|---|---|
| Linux x86-64 | CI | CI (X11 under Xvfb) | CI (`sh hello.com`, X11 under Xvfb) |
| Windows x86-64 | CI | CI (real window on runner) | CI (Wine under Xvfb, open, present and poll) |
| macOS arm64 | CI | CI (real window on runner) | `--fat` with the Apple silicon loader |
| Wayland | protocol unit tests | headless Weston | CI (Weston) |
| BSDs | compile via cosmo cfg check | untested | untested |

Wine 11.23 runs the x86-64 APE. Ubuntu 26.04's Wine 10 repeatedly fails
to map shared memory during Cosmopolitan startup, before `main`.

The APE `hello` example is ~0.87 MB single-arch x86-64 with all backends.
macOS text composition and IME remain outside the window API.

Window dimensions are drawable pixels. On Wayland, fractional scaling
uses the compositor's preferred scale for both the viewport and pointer
coordinates. If the compositor declines server decorations and X11 is
available, the default window uses X11 for managed borders and controls.

AppKit CPU windows convert the requested display pixels to points when
opening. `Window::size()`, resize events and pointer positions use backing
pixels. The window can change backing scale without changing its size in
points. On a fractionally scaled desktop the backing bitmap can be larger
than the final image on the display.

## Frame storage and idle windows

Use `Window::draw` to repaint an entire CPU frame. Pass an initially empty
`Vec<u32>` as reusable scratch space. On Wayland the callback writes into
a released shared buffer. Its previous contents are unspecified. Keep
`Window::present` when the application already owns the finished pixels.

For byte-oriented renderers, `Framebuffer::as_bytes_mut()` borrows the
pixel storage including row padding. On little-endian targets each pixel
has BGRA byte order. Multiply the pixel stride by four for a byte stride.

After a pause or when `suspended()` is true, use `wait()` before polling
again. A wakeup can require repainting even without input. Wayland
suspension depends on xdg-shell version 6 and compositor support.

## Metal on macOS

Enable `metal` and call `cosmo::window::macos::open_metal` on the main
thread. Pass `layer()` and `resolve()` to the renderer. The window retains
the layer. Drop the renderer and its target before releasing the window.

Use `cosmo::window::gpu::Events` to poll input and read `size()` and
`scale_factor()` after each poll. Dimensions and pointer coordinates are in
backing pixels. Native builds link the Apple frameworks. The Apple silicon
APE loads them at runtime. No Vulkan loader is needed for Metal.

## Vulkan in an APE

Enable `vulkan` and call `cosmo::window::vulkan::open`. Keep the returned
window alive until all device and swapchain resources have dropped.
Use `instance()`, `surface()` and `resolve()` with a renderer that accepts
host handles. A Windows x64 export needs the Win64 ABI. Linux functions
use Cosmopolitan's host TLS trampoline. Poll events on the window thread
and pass the current drawable size to the renderer.

| Host | Surface | Runtime requirements |
|---|---|---|
| Linux X11 | XCB | libvulkan.so.1 and libxcb.so.1 |
| Linux Wayland | Wayland | libvulkan.so.1 and libwayland-client.so.0 with wl_display_dispatch_timeout |
| Windows x64 | Win32 | vulkan-1.dll and a Vulkan driver |
| macOS | Metal | Vulkan loader or MoltenVK and QuartzCore, unverified in an APE |

The CPU path requires none of these libraries. GPU startup fails if the
loader, platform support or a required entry point is unavailable.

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
cargo cosmo build --fat      # x86-64 and arm64 in one file
cargo cosmo build --example hello --features window,x11,wayland,win32,macos
```

`cargo cosmo` downloads the pinned cosmocc once (checksum-verified, cached
under `~/.cache/cosmo-rs`), handles `build-std` and the target spec, and
acts as the linker itself. Native builds stay plain `cargo build`.

Run `cargo cosmo init` again after upgrading an older ARM target spec.
The fat executable includes the Apple silicon loader source. On a Mac,
run it with `sh` and install the Xcode command line tools for the first
launch. Cosmopolitan 4.0.2 cannot load AppKit dynamically on Intel macOS.
The [GUI example](https://github.com/jlucaso1/cosmo-gui-example) can
also bundle a native Intel executable for Darling.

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
