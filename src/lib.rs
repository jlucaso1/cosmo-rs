//! Rust abstraction over [Cosmopolitan Libc](https://github.com/jart/cosmopolitan).
//!
//! One Actually Portable Executable (APE) that runs on Linux, Windows, macOS
//! and the BSDs. CPU windows on Linux use the wire protocols directly.
//! The optional Vulkan surface loads the host graphics libraries at runtime.
//!
//! Layers:
//! - [`sys`]: raw FFI to the Cosmopolitan runtime. The only unsafe boundary.
//! - [`os`]: runtime OS detection and normalized constants. Rust resolves OS
//!   constants at compile time while Cosmopolitan resolves them at load time;
//!   this layer is where that gap is closed, once.
//! - [`window`] (feature `window`): window, input and software present.
//!   Linux speaks the X11 and Wayland wire protocols over sockets; Windows
//!   calls Win32 through `cosmo_dlopen` on system DLLs. Backends are picked
//!   at runtime inside an APE.
//!
//! Consumed as a git dependency, not published on crates.io:
//!
//! ```toml
//! [dependencies]
//! cosmo-rs = { git = "https://github.com/jlucaso1/cosmo-rs", features = ["window", "x11", "wayland", "win32", "macos"] }
//! ```
//!
//! Status: backends for X11, Wayland, Win32 and macOS exist and the APE
//! route is verified end to end. See the README platform matrix for what
//! is executed in CI versus compile-only.

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_op_in_unsafe_fn)]

pub mod os;
pub mod sys;

#[cfg(feature = "window")]
pub mod window;
