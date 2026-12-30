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
//!
//! Note: Cosmopolitan's `IsLinux()`/`IsWindows()`/... are C macros over the
//! `__hostos` bitmask, not functions. This layer reads the bitmask directly
//! and exposes the same predicates as real Rust functions.

#![allow(non_snake_case)]

use core::ffi::c_void;

/// Host OS bits, as Cosmopolitan's `libc/dce.h` defines them.
pub mod hostos {
    pub const LINUX: i32 = 1;
    pub const METAL: i32 = 2;
    pub const WINDOWS: i32 = 4;
    pub const XNU: i32 = 8;
    pub const OPENBSD: i32 = 16;
    pub const FREEBSD: i32 = 32;
    pub const NETBSD: i32 = 64;
}

#[cfg(cosmo)]
unsafe extern "C" {
    static __hostos: i32;

    /// Load a host shared library. On Windows this loads system DLLs, on
    /// macOS system frameworks; on Linux it needs a host helper and is
    /// avoided by design (wire protocols instead of host libraries).
    pub fn cosmo_dlopen(path: *const u8, mode: i32) -> *mut c_void;
    pub fn cosmo_dlsym(handle: *mut c_void, name: *const u8) -> *mut c_void;
    pub fn cosmo_dlclose(handle: *mut c_void) -> i32;
}

// The Linux target bakes its own CLOCK_MONOTONIC number into Instant.
// timespec_mono reads Cosmopolitan's runtime clock ID, including on XNU.
#[cfg(all(cosmo, feature = "window", feature = "std"))]
pub(crate) fn monotonic_time() -> core::time::Duration {
    #[repr(C)]
    struct Timespec {
        seconds: i64,
        nanos: i64,
    }
    unsafe extern "C" {
        fn timespec_mono() -> Timespec;
    }

    // SAFETY: Cosmopolitan returns two signed 64-bit fields by value
    // and guarantees a normalized, nonnegative monotonic timestamp.
    let time = unsafe { timespec_mono() };
    core::time::Duration::new(time.seconds as u64, time.nanos as u32)
}

/// The raw `__hostos` bitmask inside an APE; `0` in a native build, where
/// the host is known at compile time instead.
pub fn hostos_bits() -> i32 {
    #[cfg(cosmo)]
    {
        // SAFETY: `__hostos` is a const int the Cosmopolitan runtime sets
        // before main; reading it is always valid inside an APE.
        unsafe { __hostos }
    }
    #[cfg(not(cosmo))]
    {
        0
    }
}

pub fn is_linux() -> bool {
    hostos_bits() & hostos::LINUX != 0
}
pub fn is_windows() -> bool {
    hostos_bits() & hostos::WINDOWS != 0
}
pub fn is_xnu() -> bool {
    hostos_bits() & hostos::XNU != 0
}
pub fn is_freebsd() -> bool {
    hostos_bits() & hostos::FREEBSD != 0
}
pub fn is_openbsd() -> bool {
    hostos_bits() & hostos::OPENBSD != 0
}
pub fn is_netbsd() -> bool {
    hostos_bits() & hostos::NETBSD != 0
}

/// Load a host library by path inside an APE. Returns null on failure and
/// in native builds, where backends link the host library directly.
pub fn dlopen(path: &core::ffi::CStr) -> *mut c_void {
    #[cfg(cosmo)]
    {
        // SAFETY: path is a valid NUL-terminated string; cosmo_dlopen
        // reports failure as null.
        unsafe { cosmo_dlopen(path.as_ptr().cast(), RTLD_NOW) }
    }
    #[cfg(not(cosmo))]
    {
        let _ = path;
        core::ptr::null_mut()
    }
}

/// Resolve a symbol from a handle returned by [`dlopen`].
///
/// # Safety
/// The caller must transmute the result to the symbol's real signature;
/// calling through a wrong signature is undefined behavior.
pub unsafe fn dlsym(handle: *mut c_void, name: &core::ffi::CStr) -> *mut c_void {
    #[cfg(cosmo)]
    {
        // SAFETY: forwarded contract; name is NUL-terminated.
        unsafe { cosmo_dlsym(handle, name.as_ptr().cast()) }
    }
    #[cfg(not(cosmo))]
    {
        let _ = (handle, name);
        core::ptr::null_mut()
    }
}

/// `RTLD_NOW` as Cosmopolitan spells it; normalized here so callers never
/// bake in a host value.
pub const RTLD_NOW: i32 = 2;
/// `RTLD_LAZY`, same normalization as [`RTLD_NOW`].
pub const RTLD_LAZY: i32 = 1;
