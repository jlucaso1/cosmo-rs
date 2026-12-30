//! Window, input and software present.
//!
//! One contract, one backend per OS, picked at runtime inside an APE:
//! - Linux/BSD: X11 and Wayland wire protocols over sockets. No host
//!   libraries for CPU windows.
//! - Windows: Win32 through `cosmo_dlopen` on system DLLs inside an APE,
//!   direct linking in a native build. Nothing is embedded or extracted.
//! - macOS: AppKit through the Objective-C runtime, loaded with
//!   `cosmo_dlopen` inside an APE, linked directly in a native build.
//!
//! CPU renderers write pixels and call [`Window::present`]. The optional
//! GPU paths own the native surface and leave drawing to the caller.

#[cfg(any(feature = "metal", all(cosmo, feature = "vulkan")))]
pub mod gpu {
    use super::{Error, Event, Window};
    // A Window vtable would keep every CPU presenter and its dependencies
    // linked into an executable that only presents through a GPU surface.
    /// Event and drawable state shared by GPU-backed windows.
    pub trait Events {
        /// Backing pixels per logical point.
        fn scale_factor(&self) -> f64 {
            1.0
        }
        fn wait(&mut self) -> Result<(), Error>;
        fn suspended(&self) -> bool;
        fn size(&self) -> (u32, u32);
        fn poll(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error>;
    }

    impl<W: Window> Events for W {
        fn wait(&mut self) -> Result<(), Error> {
            Window::wait(self)
        }
        fn suspended(&self) -> bool {
            Window::suspended(self)
        }
        fn size(&self) -> (u32, u32) {
            Window::size(self)
        }
        fn poll(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error> {
            Window::poll(self, sink)
        }
    }
}
#[cfg(feature = "macos")]
pub mod macos;
#[cfg(all(cosmo, feature = "vulkan"))]
pub mod vulkan;
#[cfg(feature = "wayland")]
pub mod wayland;
#[cfg(feature = "win32")]
pub mod win32;
#[cfg(feature = "x11")]
pub mod x11;

/// Monotonic time for animation and frame deadlines. Portable binaries
/// use the host clock selected by Cosmopolitan, or the performance
/// counter on Windows for sub-frame resolution.
#[cfg(feature = "std")]
pub struct FrameClock(Clock);

#[cfg(feature = "std")]
enum Clock {
    #[cfg(not(cosmo))]
    Standard(std::time::Instant),
    #[cfg(cosmo)]
    Portable(std::time::Duration),
    #[cfg(all(feature = "win32", any(windows, cosmo)))]
    Windows(win32::PerformanceClock),
}

#[cfg(feature = "std")]
impl FrameClock {
    pub fn start() -> Self {
        #[cfg(all(feature = "win32", any(windows, cosmo)))]
        if crate::os::Os::current().is_windows()
            && let Some(clock) = win32::PerformanceClock::start()
        {
            return Self(Clock::Windows(clock));
        }
        #[cfg(cosmo)]
        return Self(Clock::Portable(crate::sys::monotonic_time()));
        #[cfg(not(cosmo))]
        Self(Clock::Standard(std::time::Instant::now()))
    }

    pub fn elapsed(&self) -> std::time::Duration {
        match &self.0 {
            #[cfg(not(cosmo))]
            Clock::Standard(start) => start.elapsed(),
            #[cfg(cosmo)]
            Clock::Portable(start) => crate::sys::monotonic_time().saturating_sub(*start),
            #[cfg(all(feature = "win32", any(windows, cosmo)))]
            Clock::Windows(clock) => clock.elapsed(),
        }
    }
}

/// A CPU framebuffer handed to the window for presentation.
/// Pixels are `0xAARRGGBB`, rows are `stride` pixels apart.
pub struct Framebuffer<'a> {
    pub pixels: &'a mut [u32],
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

impl Framebuffer<'_> {
    /// Borrow the whole pixel buffer in native byte order, including padding.
    /// On little-endian targets the bytes of each pixel are B, G, R, A.
    /// The frame stride remains measured in pixels.
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: u32 has no padding or invalid bit patterns. The exclusive
        // reborrow spans the same allocation with weaker alignment.
        unsafe {
            core::slice::from_raw_parts_mut(
                self.pixels.as_mut_ptr().cast(),
                core::mem::size_of_val(self.pixels),
            )
        }
    }

    pub fn fill(&mut self, argb: u32) {
        for row in 0..self.height as usize {
            let start = row * self.stride as usize;
            let end = start + self.width as usize;
            if end <= self.pixels.len() {
                self.pixels[start..end].fill(argb);
            }
        }
    }
}

/// Input and lifecycle events, normalized across backends.
/// Key codes are evdev-style scancodes on Linux and mapped to the same
/// numbering on Windows and macOS, so application code sees one table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Close,
    Resize {
        width: u32,
        height: u32,
    },
    Key {
        code: u32,
        pressed: bool,
    },
    Text(char),
    PointerMotion {
        x: i32,
        y: i32,
    },
    PointerButton {
        button: u32,
        pressed: bool,
        x: i32,
        y: i32,
    },
    Scroll {
        dx: i32,
        dy: i32,
    },
    Focus(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// No backend for this OS/display, or the feature was not enabled.
    Unsupported,
    /// The display server or OS refused the connection/window.
    ConnectFailed,
    /// The window was closed by the user or the display went away.
    Closed,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Error::Unsupported => "no window backend for this platform",
            Error::ConnectFailed => "failed to connect to the display",
            Error::Closed => "window closed",
        })
    }
}

#[cfg(feature = "std")]
impl std::error::Error for Error {}

pub struct WindowOptions<'a> {
    pub title: &'a str,
    pub width: u32,
    pub height: u32,
}

impl Default for WindowOptions<'_> {
    fn default() -> Self {
        Self {
            title: "cosmo",
            width: 960,
            height: 600,
        }
    }
}

/// The backend contract. Implementations own the OS connection; the
/// application owns the frame loop and the pixels.
pub trait Window {
    /// Current drawable size in pixels.
    fn size(&self) -> (u32, u32);
    /// Present one frame. The framebuffer must match [`Window::size`];
    /// backends copy or blit it before returning.
    fn present(&mut self, frame: &Framebuffer<'_>) -> Result<(), Error>;
    /// Paint a complete frame. The callback may receive a different buffer
    /// each time. Backends without writable presentation storage reuse
    /// `scratch`. The callback is skipped if the window closes or resizes
    /// while waiting for a free buffer.
    #[cfg(feature = "std")]
    fn draw(
        &mut self,
        scratch: &mut Vec<u32>,
        paint: &mut dyn FnMut(Framebuffer<'_>),
    ) -> Result<(), Error> {
        let (width, height) = self.size();
        let len = (width as usize)
            .checked_mul(height as usize)
            .ok_or(Error::ConnectFailed)?;
        if len == 0 {
            return Ok(());
        }
        if len > scratch.len() {
            scratch
                .try_reserve_exact(len - scratch.len())
                .map_err(|_| Error::ConnectFailed)?;
        }
        scratch.resize(len, 0);
        paint(Framebuffer {
            pixels: scratch,
            width,
            height,
            stride: width,
        });
        self.present(&Framebuffer {
            pixels: scratch,
            width,
            height,
            stride: width,
        })
    }

    /// Block until the next poll can make progress, leaving events queued.
    /// A wakeup may only require repainting, without an input event.
    fn wait(&mut self) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    /// Whether the window system has requested a break in presentation.
    fn suspended(&self) -> bool {
        false
    }

    /// Drain pending events without blocking. Returns how many were
    /// delivered to `sink`.
    fn poll(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error>;
}

/// Open a window with the backend for the current OS.
///
/// Inside an APE the backend is chosen by runtime OS detection; the
/// `x11`/`wayland`/`win32`/`macos` features decide which backends are
/// compiled in, so an application that only ships Linux+Windows pays for
/// nothing else. On Linux, Wayland is preferred when `WAYLAND_DISPLAY` is
/// set, X11 otherwise.
#[cfg(feature = "std")]
pub fn open(options: WindowOptions<'_>) -> Result<Box<dyn Window>, Error> {
    use crate::os::Os;
    match Os::current() {
        Os::Windows => {
            #[cfg(feature = "win32")]
            {
                win32::open(options).map(|w| Box::new(w) as Box<dyn Window>)
            }
            #[cfg(not(feature = "win32"))]
            {
                let _ = options;
                Err(Error::Unsupported)
            }
        }
        Os::MacOs => {
            #[cfg(feature = "macos")]
            {
                macos::open(options).map(|w| Box::new(w) as Box<dyn Window>)
            }
            #[cfg(not(feature = "macos"))]
            {
                let _ = options;
                Err(Error::Unsupported)
            }
        }
        Os::Linux | Os::FreeBsd | Os::OpenBsd | Os::NetBsd => {
            #[cfg(feature = "wayland")]
            {
                if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                    let window = wayland::open(WindowOptions { ..options })?;
                    // Without server decorations a bare xdg_toplevel has no
                    // title bar. Prefer a managed X11 window when available.
                    #[cfg(all(feature = "x11", any(target_os = "linux", cosmo)))]
                    if !window.decorated
                        && std::env::var_os("DISPLAY").is_some()
                        && let Ok(managed) = x11::open(options)
                    {
                        return Ok(Box::new(managed));
                    }
                    return Ok(Box::new(window));
                }
            }
            #[cfg(feature = "x11")]
            {
                x11::open(options).map(|w| Box::new(w) as Box<dyn Window>)
            }
            #[cfg(not(feature = "x11"))]
            {
                let _ = options;
                Err(Error::Unsupported)
            }
        }
        Os::Unknown => {
            let _ = options;
            Err(Error::Unsupported)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_view_keeps_native_order_and_row_padding() {
        let mut pixels = [0xff112233, 0, 0];
        let mut fb = Framebuffer {
            pixels: &mut pixels,
            width: 1,
            height: 2,
            stride: 2,
        };
        let bytes = fb.as_bytes_mut();
        assert_eq!(&bytes[..4], &0xff112233u32.to_ne_bytes());
        bytes[8..].copy_from_slice(&0xff445566u32.to_ne_bytes());
        assert_eq!(pixels, [0xff112233, 0, 0xff445566]);
    }

    #[test]
    fn fill_respects_stride() {
        let mut pixels = [0u32; 12];
        let mut fb = Framebuffer {
            pixels: &mut pixels,
            width: 2,
            height: 2,
            stride: 4,
        };
        fb.fill(0xFF112233);
        assert_eq!(pixels[0], 0xFF112233);
        assert_eq!(pixels[1], 0xFF112233);
        assert_eq!(pixels[2], 0);
        assert_eq!(pixels[4], 0xFF112233);
    }
}
