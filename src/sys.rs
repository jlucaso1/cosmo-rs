//! Raw Cosmopolitan FFI.
//!
//! Everything unsafe in this crate starts here. Safe wrappers live in the
//! modules above; callers should rarely need this layer directly.
//!
//! The symbols below are provided by Cosmopolitan Libc when the final binary
//! is linked as an APE. On a native (non-APE) build they do not exist, so
//! the declarations are only emitted under `cfg(cosmo)`, which the APE build
//! route sets. Native builds get the same API backed by host detection, so
//! application code does not change between the two.

#![allow(non_snake_case)]

#[cfg(cosmo)]
use core::ffi::c_void;

#[cfg(cosmo)]
extern "C" {
    pub fn IsLinux() -> i32;
    pub fn IsWindows() -> i32;
    pub fn IsXnu() -> i32;
    pub fn IsFreebsd() -> i32;
    pub fn IsOpenbsd() -> i32;
    pub fn IsNetbsd() -> i32;

    /// Load a host shared library. On Windows this loads system DLLs; on
    /// Linux it needs a host helper and is avoided by design (wire
    /// protocols instead of host libraries).
    pub fn cosmo_dlopen(path: *const u8, mode: i32) -> *mut c_void;
    pub fn cosmo_dlsym(handle: *mut c_void, name: *const u8) -> *mut c_void;
    pub fn cosmo_dlclose(handle: *mut c_void) -> i32;
}

/// `RTLD_NOW` as Cosmopolitan spells it; normalized here so callers never
/// bake in a host value.
pub const RTLD_NOW: i32 = 2;
/// `RTLD_LAZY`, same normalization as [`RTLD_NOW`].
pub const RTLD_LAZY: i32 = 1;
