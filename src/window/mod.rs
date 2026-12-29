//! Window, input and software present.
//!
//! One contract, one backend per OS, picked at runtime inside an APE:
//! - Linux: X11 and Wayland wire protocols over sockets. No host libraries,
//!   no `dlopen`, nothing to install.
//! - Windows: Win32 through `cosmo_dlopen` on system DLLs, which always
//!   exist; nothing is embedded or extracted.
//!
//! Present is a CPU framebuffer. That is deliberate: GPU access from an APE
//! means loading host drivers, which is a separate, later feature. A CPU
//! renderer (for example a SIMD software rasterizer) plugs in by writing
//! pixels and calling [`Window::present`].
//!
//! Status: the contract below is the stable surface backends implement.
//! Backend implementations are in progress; [`open`] currently reports
//! [`Error::Unsupported`] until the first backend lands.

/// A CPU framebuffer handed to the window for presentation.
/// Pixels are `0xAARRGGBB`, rows are `stride` pixels apart.
pub struct Framebuffer<'a> {
    pub pixels: &'a mut [u32],
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

impl Framebuffer<'_> {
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
/// numbering on Windows, so application code sees one table.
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
    /// No backend for this OS/display yet, or the feature was not enabled.
    Unsupported,
    /// The display server or Win32 refused the connection/window.
    ConnectFailed,
    /// The window was closed by the user or the display went away.
    Closed,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Error::Unsupported => "no window backend for this platform yet",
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
    /// Drain pending events without blocking. Returns how many were
    /// delivered to `sink`.
    fn poll(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error>;
}

/// Open a window with the backend for the current OS.
///
/// Inside an APE the backend is chosen by runtime OS detection; the
/// `x11`/`wayland`/`win32` features decide which backends are compiled in,
/// so an application that only ships Linux+Windows pays for nothing else.
pub fn open(_options: WindowOptions<'_>) -> Result<impl Window, Error> {
    Err::<StubWindow, _>(Error::Unsupported)
}

struct StubWindow;

impl Window for StubWindow {
    fn size(&self) -> (u32, u32) {
        (0, 0)
    }
    fn present(&mut self, _frame: &Framebuffer<'_>) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
    fn poll(&mut self, _sink: &mut dyn FnMut(Event)) -> Result<usize, Error> {
        Err(Error::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn open_is_honestly_unsupported_until_backends_land() {
        assert!(matches!(
            open(WindowOptions::default()),
            Err(Error::Unsupported)
        ));
    }
}
