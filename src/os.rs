//! Runtime OS detection and normalized constants.
//!
//! An APE decides which OS it is on at load time, so anything the program
//! needs to branch on must be a runtime query, never a `cfg`. This module
//! is the single decision point for that.

/// Operating system the process is running on, decided at runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Os {
    Linux,
    Windows,
    MacOs,
    FreeBsd,
    OpenBsd,
    NetBsd,
    Unknown,
}

impl Os {
    /// The current OS. Inside an APE this asks the Cosmopolitan runtime;
    /// in a native build it is the host the binary was compiled for.
    pub fn current() -> Self {
        #[cfg(cosmo)]
        {
            // SAFETY: the Is* queries are pure runtime checks in
            // Cosmopolitan; they take no arguments and cannot fail.
            unsafe {
                if crate::sys::IsWindows() != 0 {
                    return Os::Windows;
                }
                if crate::sys::IsLinux() != 0 {
                    return Os::Linux;
                }
                if crate::sys::IsXnu() != 0 {
                    return Os::MacOs;
                }
                if crate::sys::IsFreebsd() != 0 {
                    return Os::FreeBsd;
                }
                if crate::sys::IsOpenbsd() != 0 {
                    return Os::OpenBsd;
                }
                if crate::sys::IsNetbsd() != 0 {
                    return Os::NetBsd;
                }
            }
            Os::Unknown
        }
        #[cfg(not(cosmo))]
        {
            if cfg!(target_os = "windows") {
                Os::Windows
            } else if cfg!(target_os = "macos") {
                Os::MacOs
            } else if cfg!(target_os = "freebsd") {
                Os::FreeBsd
            } else if cfg!(target_os = "openbsd") {
                Os::OpenBsd
            } else if cfg!(target_os = "netbsd") {
                Os::NetBsd
            } else if cfg!(target_os = "linux") {
                Os::Linux
            } else {
                Os::Unknown
            }
        }
    }

    pub fn is_windows(self) -> bool {
        self == Os::Windows
    }

    pub fn is_unix(self) -> bool {
        matches!(
            self,
            Os::Linux | Os::MacOs | Os::FreeBsd | Os::OpenBsd | Os::NetBsd
        )
    }
}

/// Normalized `errno` values.
///
/// Rust and the `libc` crate bake the build host's numbers in at compile
/// time; Cosmopolitan normalizes to one set at runtime. Code that compares
/// raw OS errors across an APE boundary must compare against these, not
/// against host constants. Values follow Cosmopolitan's normalization
/// (Linux numbering).
pub mod errno {
    pub const EPERM: i32 = 1;
    pub const ENOENT: i32 = 2;
    pub const EINTR: i32 = 4;
    pub const EIO: i32 = 5;
    pub const EBADF: i32 = 9;
    pub const EAGAIN: i32 = 11;
    pub const ENOMEM: i32 = 12;
    pub const EACCES: i32 = 13;
    pub const EEXIST: i32 = 17;
    pub const EINVAL: i32 = 22;
    pub const EPIPE: i32 = 32;
    pub const ENOSYS: i32 = 38;
    pub const ECONNRESET: i32 = 104;
    pub const ETIMEDOUT: i32 = 110;
    pub const ECONNREFUSED: i32 = 111;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_is_known_on_supported_hosts() {
        assert_ne!(Os::current(), Os::Unknown);
    }

    #[test]
    fn unix_and_windows_are_disjoint() {
        for os in [
            Os::Linux,
            Os::Windows,
            Os::MacOs,
            Os::FreeBsd,
            Os::OpenBsd,
            Os::NetBsd,
            Os::Unknown,
        ] {
            assert!(!(os.is_windows() && os.is_unix()));
        }
    }
}
