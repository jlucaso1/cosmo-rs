//! X11 backend: the wire protocol over a socket, no host libraries.
//!
//! Speaks just enough core protocol to open a window, present a CPU
//! framebuffer with `PutImage`, and decode input events. Authentication is
//! `MIT-MAGIC-COOKIE-1` from `$XAUTHORITY`/`~/.Xauthority` when present,
//! unauthenticated otherwise (the common local/Xvfb case).

use super::{Error, Event, Framebuffer, Window, WindowOptions};

/// Decode one 32-byte X11 event/error packet. Pure, so it is unit-tested
/// on every platform. `wm_delete` is the `WM_DELETE_WINDOW` atom.
pub fn decode_event(packet: &[u8; 32], wm_delete: u32) -> Option<Event> {
    let kind = packet[0] & 0x7f;
    let detail = packet[1];
    let i16_at = |o: usize| i16::from_le_bytes([packet[o], packet[o + 1]]) as i32;
    let u16_at = |o: usize| u16::from_le_bytes([packet[o], packet[o + 1]]) as u32;
    let u32_at =
        |o: usize| u32::from_le_bytes([packet[o], packet[o + 1], packet[o + 2], packet[o + 3]]);
    match kind {
        // The XKB evdev keycode set reserves the first eight codes.
        2 | 3 => Some(Event::Key {
            code: u32::from(detail.checked_sub(8)?),
            pressed: kind == 2,
        }),
        4 | 5 => {
            let (x, y) = (i16_at(24), i16_at(26));
            // Buttons 4-7 are wheel directions in core protocol.
            match detail {
                4 if kind == 4 => Some(Event::Scroll { dx: 0, dy: -1 }),
                5 if kind == 4 => Some(Event::Scroll { dx: 0, dy: 1 }),
                6 if kind == 4 => Some(Event::Scroll { dx: -1, dy: 0 }),
                7 if kind == 4 => Some(Event::Scroll { dx: 1, dy: 0 }),
                4..=7 => None,
                _ => Some(Event::PointerButton {
                    button: detail as u32,
                    pressed: kind == 4,
                    x,
                    y,
                }),
            }
        }
        6 => Some(Event::PointerMotion {
            x: i16_at(24),
            y: i16_at(26),
        }),
        9 => Some(Event::Focus(true)),
        10 => Some(Event::Focus(false)),
        22 => Some(Event::Resize {
            width: u16_at(20),
            height: u16_at(22),
        }),
        33 if u32_at(12) == wm_delete => Some(Event::Close),
        _ => None,
    }
}

/// Encode a `PutImage` request header (ZPixmap). Pure and unit-tested;
/// pixel data follows, padded to 4 bytes.
pub fn put_image_header(
    drawable: u32,
    gc: u32,
    width: u16,
    height: u16,
    depth: u8,
    data_len: usize,
) -> [u8; 24] {
    let mut h = [0u8; 24];
    h[0] = 72; // PutImage opcode
    h[1] = 2; // ZPixmap
    let units = (24 + data_len.div_ceil(4) * 4) / 4;
    h[2..4].copy_from_slice(&(units as u16).to_le_bytes());
    h[4..8].copy_from_slice(&drawable.to_le_bytes());
    h[8..12].copy_from_slice(&gc.to_le_bytes());
    h[12..14].copy_from_slice(&width.to_le_bytes());
    h[14..16].copy_from_slice(&height.to_le_bytes());
    h[21] = depth;
    h
}

#[cfg(all(feature = "std", any(unix, cosmo)))]
mod imp {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    pub struct X11Window {
        stream: UnixStream,
        window: u32,
        gc: u32,
        depth: u8,
        width: u32,
        height: u32,
        max_request_bytes: usize,
        wm_delete: u32,
        inbox: Vec<u8>,
        seq: u16,
        unmapped: bool,
    }

    fn pad4(n: usize) -> usize {
        n.div_ceil(4) * 4
    }

    fn cookie() -> Option<Vec<u8>> {
        let path = std::env::var_os("XAUTHORITY")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".Xauthority"))
            })?;
        let data = std::fs::read(path).ok()?;
        // Xauth records: family u16, then length-prefixed address, number,
        // name, data (all big-endian lengths). Take the first cookie.
        let mut off = 0usize;
        let take = |data: &[u8], off: &mut usize| -> Option<Vec<u8>> {
            let len = u16::from_be_bytes([*data.get(*off)?, *data.get(*off + 1)?]) as usize;
            *off += 2;
            let out = data.get(*off..*off + len)?.to_vec();
            *off += len;
            Some(out)
        };
        while off + 2 <= data.len() {
            off += 2; // family
            let _addr = take(&data, &mut off)?;
            let _num = take(&data, &mut off)?;
            let name = take(&data, &mut off)?;
            let value = take(&data, &mut off)?;
            if name == b"MIT-MAGIC-COOKIE-1" {
                return Some(value);
            }
        }
        None
    }

    fn connect() -> Result<UnixStream, Error> {
        let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
        let num: String = display
            .rsplit(':')
            .next()
            .unwrap_or("0")
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let num = if num.is_empty() { "0" } else { &num };
        UnixStream::connect(format!("/tmp/.X11-unix/X{num}")).map_err(|_| Error::ConnectFailed)
    }

    impl X11Window {
        fn send(&mut self, bytes: &[u8]) -> Result<(), Error> {
            self.stream.write_all(bytes).map_err(|_| Error::Closed)?;
            self.seq = self.seq.wrapping_add(1);
            Ok(())
        }

        fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), Error> {
            self.stream.read_exact(buf).map_err(|_| Error::Closed)
        }

        fn intern_atom(&mut self, name: &str) -> Result<u32, Error> {
            let mut req = Vec::with_capacity(8 + pad4(name.len()));
            req.push(16); // InternAtom
            req.push(0); // only_if_exists = false
            req.extend_from_slice(&(((8 + pad4(name.len())) / 4) as u16).to_le_bytes());
            req.extend_from_slice(&(name.len() as u16).to_le_bytes());
            req.extend_from_slice(&[0, 0]);
            req.extend_from_slice(name.as_bytes());
            req.resize(8 + pad4(name.len()), 0);
            self.send(&req)?;
            loop {
                let mut packet = [0u8; 32];
                self.read_exact(&mut packet)?;
                match packet[0] {
                    1 => {
                        return Ok(u32::from_le_bytes([
                            packet[8], packet[9], packet[10], packet[11],
                        ]));
                    }
                    0 => return Err(Error::ConnectFailed),
                    _ => self.inbox.extend_from_slice(&packet),
                }
            }
        }
    }

    pub fn open(options: WindowOptions<'_>) -> Result<X11Window, Error> {
        let mut stream = connect()?;
        let cookie = cookie();
        let (auth_name, auth_data): (&[u8], &[u8]) = match &cookie {
            Some(c) => (b"MIT-MAGIC-COOKIE-1", c.as_slice()),
            None => (b"", b""),
        };
        let mut hello = Vec::new();
        hello.push(b'l');
        hello.push(0);
        hello.extend_from_slice(&11u16.to_le_bytes());
        hello.extend_from_slice(&0u16.to_le_bytes());
        hello.extend_from_slice(&(auth_name.len() as u16).to_le_bytes());
        hello.extend_from_slice(&(auth_data.len() as u16).to_le_bytes());
        hello.extend_from_slice(&[0, 0]);
        hello.extend_from_slice(auth_name);
        hello.resize(12 + pad4(auth_name.len()), 0);
        hello.extend_from_slice(auth_data);
        hello.resize(12 + pad4(auth_name.len()) + pad4(auth_data.len()), 0);
        stream.write_all(&hello).map_err(|_| Error::ConnectFailed)?;

        let mut head = [0u8; 8];
        stream
            .read_exact(&mut head)
            .map_err(|_| Error::ConnectFailed)?;
        if head[0] != 1 {
            return Err(Error::ConnectFailed);
        }
        let extra = u16::from_le_bytes([head[6], head[7]]) as usize * 4;
        let mut setup = vec![0u8; extra];
        stream
            .read_exact(&mut setup)
            .map_err(|_| Error::ConnectFailed)?;
        // Setup body after the 8-byte head: release(4) rid_base(4)
        // rid_mask(4) motion_buffer(4) vendor_len(2) max_req_len(2)
        // screens(1) formats(1) image_order(1) bitmap_order(1)
        // scanline_unit(1) scanline_pad(1) min_keycode(1) max_keycode(1)
        // unused(4), then vendor, then formats (8 bytes each), then screens.
        if setup.len() < 32 {
            return Err(Error::ConnectFailed);
        }
        let u32_at =
            |o: usize| u32::from_le_bytes([setup[o], setup[o + 1], setup[o + 2], setup[o + 3]]);
        let rid_base = u32_at(4);
        let vendor_len = u16::from_le_bytes([setup[16], setup[17]]) as usize;
        let max_req = u16::from_le_bytes([setup[18], setup[19]]) as usize;
        let formats = setup[21] as usize;
        let screen_off = 32 + pad4(vendor_len) + formats * 8;
        if setup.len() < screen_off + 40 {
            return Err(Error::ConnectFailed);
        }
        let s = &setup[screen_off..];
        let root = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        let root_visual = u32::from_le_bytes([s[32], s[33], s[34], s[35]]);
        let root_depth = s[38];

        let mut win = X11Window {
            stream,
            window: rid_base,
            gc: rid_base + 1,
            depth: root_depth,
            width: options.width.max(1),
            height: options.height.max(1),
            max_request_bytes: if max_req == 0 {
                256 * 1024
            } else {
                max_req * 4
            },
            wm_delete: 0,
            inbox: Vec::new(),
            seq: 0,
            unmapped: false,
        };
        let wm_protocols = win.intern_atom("WM_PROTOCOLS")?;
        win.wm_delete = win.intern_atom("WM_DELETE_WINDOW")?;

        // CreateWindow: depth, wid, parent, x, y, w, h, border, class,
        // visual, valuemask, values (back pixel + event mask).
        let event_mask: u32 = (1 << 0)   // KeyPress
            | (1 << 1)                   // KeyRelease
            | (1 << 2)                   // ButtonPress
            | (1 << 3)                   // ButtonRelease
            | (1 << 6)                   // PointerMotion
            | (1 << 15)                  // Exposure
            | (1 << 17)                  // StructureNotify
            | (1 << 21); // FocusChange
        let mut req = Vec::with_capacity(40);
        req.push(1);
        req.push(root_depth);
        req.extend_from_slice(&10u16.to_le_bytes());
        req.extend_from_slice(&win.window.to_le_bytes());
        req.extend_from_slice(&root.to_le_bytes());
        req.extend_from_slice(&0i16.to_le_bytes());
        req.extend_from_slice(&0i16.to_le_bytes());
        req.extend_from_slice(&(win.width as u16).to_le_bytes());
        req.extend_from_slice(&(win.height as u16).to_le_bytes());
        req.extend_from_slice(&0u16.to_le_bytes());
        req.extend_from_slice(&1u16.to_le_bytes()); // InputOutput
        req.extend_from_slice(&root_visual.to_le_bytes());
        req.extend_from_slice(&((1u32 << 1) | (1u32 << 11)).to_le_bytes());
        req.extend_from_slice(&0u32.to_le_bytes()); // back pixel: black
        req.extend_from_slice(&event_mask.to_le_bytes());
        win.send(&req)?;

        // ChangeProperty WM_PROTOCOLS = [WM_DELETE_WINDOW], and title.
        let mut prop = Vec::new();
        prop.push(18);
        prop.push(0); // Replace
        prop.extend_from_slice(&7u16.to_le_bytes());
        prop.extend_from_slice(&win.window.to_le_bytes());
        prop.extend_from_slice(&wm_protocols.to_le_bytes());
        prop.extend_from_slice(&4u32.to_le_bytes()); // ATOM
        prop.push(32);
        prop.extend_from_slice(&[0, 0, 0]);
        prop.extend_from_slice(&1u32.to_le_bytes());
        prop.extend_from_slice(&win.wm_delete.to_le_bytes());
        win.send(&prop)?;

        let title = options.title.as_bytes();
        let mut prop = Vec::new();
        prop.push(18);
        prop.push(0);
        prop.extend_from_slice(&(((24 + pad4(title.len())) / 4) as u16).to_le_bytes());
        prop.extend_from_slice(&win.window.to_le_bytes());
        prop.extend_from_slice(&39u32.to_le_bytes()); // WM_NAME
        prop.extend_from_slice(&31u32.to_le_bytes()); // STRING
        prop.push(8);
        prop.extend_from_slice(&[0, 0, 0]);
        prop.extend_from_slice(&(title.len() as u32).to_le_bytes());
        prop.extend_from_slice(title);
        prop.resize(24 + pad4(title.len()), 0);
        win.send(&prop)?;

        // CreateGC + MapWindow.
        let mut gc = Vec::with_capacity(16);
        gc.push(55);
        gc.push(0);
        gc.extend_from_slice(&4u16.to_le_bytes());
        gc.extend_from_slice(&win.gc.to_le_bytes());
        gc.extend_from_slice(&win.window.to_le_bytes());
        gc.extend_from_slice(&0u32.to_le_bytes());
        win.send(&gc)?;
        let mut map = Vec::with_capacity(8);
        map.push(8);
        map.push(0);
        map.extend_from_slice(&2u16.to_le_bytes());
        map.extend_from_slice(&win.window.to_le_bytes());
        win.send(&map)?;
        win.stream
            .set_nonblocking(true)
            .map_err(|_| Error::ConnectFailed)?;
        Ok(win)
    }

    impl X11Window {
        #[cfg(all(cosmo, feature = "vulkan"))]
        pub(crate) fn mapped_id(&mut self) -> Result<u32, Error> {
            // Round-trip the wire connection before a second XCB connection
            // uses the XID. Events preceding the reply stay in the inbox.
            self.stream
                .set_nonblocking(false)
                .map_err(|_| Error::Closed)?;
            self.intern_atom("WM_PROTOCOLS")?;
            self.stream
                .set_nonblocking(true)
                .map_err(|_| Error::Closed)?;
            Ok(self.window)
        }

        #[cfg(test)]
        pub(crate) fn read_pixel(&mut self) -> Result<u32, Error> {
            self.stream
                .set_nonblocking(false)
                .map_err(|_| Error::Closed)?;
            let mut req = [0u8; 20];
            req[..4].copy_from_slice(&[73, 2, 5, 0]); // GetImage, ZPixmap
            req[4..8].copy_from_slice(&self.window.to_le_bytes());
            req[12..16].copy_from_slice(&[1, 0, 1, 0]);
            req[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
            self.send(&req)?;
            loop {
                let mut packet = [0; 32];
                self.read_exact(&mut packet)?;
                match packet[0] {
                    0 => return Err(Error::ConnectFailed),
                    1 => {
                        assert_eq!(&packet[4..8], &1u32.to_le_bytes());
                        let mut pixel = [0; 4];
                        self.read_exact(&mut pixel)?;
                        self.stream
                            .set_nonblocking(true)
                            .map_err(|_| Error::Closed)?;
                        return Ok(u32::from_le_bytes(pixel));
                    }
                    _ => self.inbox.extend_from_slice(&packet),
                }
            }
        }
        fn present_inner(&mut self, frame: &Framebuffer<'_>) -> Result<(), Error> {
            let w = frame.width.min(self.width);
            let h = frame.height.min(self.height);
            if w == 0 || h == 0 {
                return Ok(());
            }
            let stride = frame.stride as usize;
            let end = (h as usize - 1)
                .checked_mul(stride)
                .and_then(|o| o.checked_add(w as usize));
            if stride < w as usize || end.is_none_or(|n| n > frame.pixels.len()) {
                return Err(Error::ConnectFailed);
            }
            // Rows per request so header + data fits the server limit.
            let row_bytes = w as usize * 4;
            let rows = ((self.max_request_bytes.saturating_sub(24)) / row_bytes).max(1);
            let mut y = 0u32;
            while y < h {
                let chunk = rows.min((h - y) as usize) as u32;
                let data_len = row_bytes * chunk as usize;
                let mut header = put_image_header(
                    self.window,
                    self.gc,
                    w as u16,
                    chunk as u16,
                    self.depth,
                    data_len,
                );
                header[16..18].copy_from_slice(&0i16.to_le_bytes());
                header[18..20].copy_from_slice(&(y as i16).to_le_bytes());
                self.stream.write_all(&header).map_err(|_| Error::Closed)?;
                let first = y as usize * stride;
                let count = if stride == w as usize {
                    chunk as usize
                } else {
                    1
                };
                for i in (0..chunk as usize).step_by(count) {
                    let start = first + i * stride;
                    let pixels = &frame.pixels[start..start + count * w as usize];
                    // X11 setup requests little-endian ZPixmap. On our
                    // little-endian targets ARGB words are BGRA in memory.
                    let data = unsafe {
                        std::slice::from_raw_parts(
                            pixels.as_ptr().cast::<u8>(),
                            std::mem::size_of_val(pixels),
                        )
                    };
                    self.stream.write_all(data).map_err(|_| Error::Closed)?;
                }
                y += chunk;
            }
            Ok(())
        }
    }

    impl Window for X11Window {
        fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }
        fn present(&mut self, frame: &Framebuffer<'_>) -> Result<(), Error> {
            self.stream
                .set_nonblocking(false)
                .map_err(|_| Error::Closed)?;
            let result = self.present_inner(frame);
            self.stream
                .set_nonblocking(true)
                .map_err(|_| Error::Closed)?;
            result
        }
        fn suspended(&self) -> bool {
            self.unmapped
        }

        fn wait(&mut self) -> Result<(), Error> {
            if self.inbox.len() < 32 {
                let mut packet = [0; 32];
                let rest = &mut packet[self.inbox.len()..];
                self.stream
                    .set_nonblocking(false)
                    .map_err(|_| Error::Closed)?;
                let read = self.read_exact(rest);
                self.stream
                    .set_nonblocking(true)
                    .map_err(|_| Error::Closed)?;
                read?;
                self.inbox.extend_from_slice(rest);
            }
            Ok(())
        }

        fn poll(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error> {
            let mut buf = [0u8; 8192];
            loop {
                match self.stream.read(&mut buf) {
                    Ok(0) => return Err(Error::Closed),
                    Ok(n) => self.inbox.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => return Err(Error::Closed),
                }
            }
            let mut delivered = 0;
            while self.inbox.len() >= 32 {
                let mut packet = [0u8; 32];
                packet.copy_from_slice(&self.inbox[..32]);
                match packet[0] & 0x7f {
                    0 => return Err(Error::ConnectFailed),
                    18 => self.unmapped = true,
                    19 => self.unmapped = false,
                    _ => {}
                }
                self.inbox.drain(..32);
                if let Some(ev) = decode_event(&packet, self.wm_delete) {
                    if let Event::Resize { width, height } = ev {
                        self.width = width;
                        self.height = height;
                    }
                    sink(ev);
                    delivered += 1;
                }
            }
            Ok(delivered)
        }
    }
}

#[cfg(all(feature = "std", any(unix, cosmo)))]
pub use imp::X11Window;

#[cfg(all(feature = "std", any(unix, cosmo)))]
pub fn open(options: WindowOptions<'_>) -> Result<X11Window, Error> {
    imp::open(options)
}

#[cfg(not(all(feature = "std", any(unix, cosmo))))]
pub struct X11Window;

#[cfg(not(all(feature = "std", any(unix, cosmo))))]
impl Window for X11Window {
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

#[cfg(not(all(feature = "std", any(unix, cosmo))))]
pub fn open(_options: WindowOptions<'_>) -> Result<X11Window, Error> {
    Err(Error::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_key_and_close() {
        let mut p = [0u8; 32];
        p[0] = 2;
        p[1] = 9;
        assert_eq!(
            decode_event(&p, 99),
            Some(Event::Key {
                code: 1,
                pressed: true
            })
        );
        p[0] = 3;
        p[1] = 24;
        assert_eq!(
            decode_event(&p, 99),
            Some(Event::Key {
                code: 16,
                pressed: false
            })
        );
        p[1] = 7;
        assert_eq!(decode_event(&p, 99), None);
        let mut p = [0u8; 32];
        p[0] = 33;
        p[12..16].copy_from_slice(&99u32.to_le_bytes());
        assert_eq!(decode_event(&p, 99), Some(Event::Close));
        assert_eq!(decode_event(&p, 100), None);
    }

    #[test]
    fn put_image_header_layout() {
        let h = put_image_header(0x100, 0x101, 4, 2, 24, 32);
        assert_eq!(h[0], 72);
        assert_eq!(u16::from_le_bytes([h[2], h[3]]), (24 + 32) / 4);
        assert_eq!(u16::from_le_bytes([h[12], h[13]]), 4);
        assert_eq!(&h[20..], &[0, 24, 0, 0]);
    }

    #[cfg(all(feature = "std", any(unix, cosmo)))]
    /// Real server round-trip when a display exists (CI runs Xvfb);
    /// skipped silently on headless hosts.
    #[test]
    fn opens_and_presents_when_display_present() {
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let mut win = open(WindowOptions {
            title: "cosmo test",
            width: 64,
            height: 48,
        })
        .expect("open X11 window");
        assert_eq!(win.size(), (64, 48));
        let mut pixels = vec![0xFF336699u32; 64 * 48];
        let fb = Framebuffer {
            pixels: &mut pixels,
            width: 64,
            height: 48,
            stride: 64,
        };
        win.present(&fb).expect("present");
        assert_eq!(win.read_pixel().unwrap() & 0x00ff_ffff, 0x00336699);
        let mut events = Vec::new();
        win.poll(&mut |e| events.push(e)).expect("poll");
    }
}
