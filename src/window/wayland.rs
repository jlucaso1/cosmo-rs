//! Wayland backend: the wire protocol over a socket, no host libraries.
//!
//! Binds `wl_compositor`, `wl_shm` and `xdg_wm_base`, presents a CPU
//! framebuffer through an shm buffer, and reports close/resize. Seat input
//! (keyboard/pointer) is the remaining piece; the protocol encode/decode
//! layer below is pure and unit-tested on every platform.

use super::{Error, Event, Framebuffer, Window, WindowOptions};

/// Encode one Wayland request/event: object id, opcode+size, args.
/// Args are already-encoded 32-bit words (ints, uints, object ids, fixed).
pub fn encode(object: u32, opcode: u16, args: &[u32]) -> Vec<u8> {
    let size = 8 + args.len() * 4;
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&object.to_le_bytes());
    out.extend_from_slice(&(((size as u32) << 16) | opcode as u32).to_le_bytes());
    for a in args {
        out.extend_from_slice(&a.to_le_bytes());
    }
    out
}

/// Encode a Wayland string argument (length including NUL, padded to 4).
pub fn encode_string(s: &str) -> Vec<u32> {
    let bytes = s.as_bytes();
    let mut out = vec![(bytes.len() + 1) as u32];
    let mut chunk = [0u8; 4];
    for (i, b) in bytes.iter().enumerate() {
        chunk[i % 4] = *b;
        if i % 4 == 3 {
            out.push(u32::from_le_bytes(chunk));
            chunk = [0; 4];
        }
    }
    if bytes.len() % 4 != 0 || bytes.is_empty() {
        out.push(u32::from_le_bytes(chunk));
    } else {
        out.push(0);
    }
    out
}

/// Decode a string argument from message words at `word` offset.
/// Returns the string and words consumed.
pub fn decode_string(words: &[u32], word: usize) -> Option<(String, usize)> {
    let len = *words.get(word)? as usize;
    if len == 0 {
        return Some((String::new(), 1));
    }
    let data_words = len.div_ceil(4);
    let mut bytes = Vec::with_capacity(len);
    for i in 0..data_words {
        bytes.extend_from_slice(&words.get(word + 1 + i)?.to_le_bytes());
    }
    bytes.truncate(len - 1); // drop NUL
    Some((String::from_utf8_lossy(&bytes).into_owned(), 1 + data_words))
}

/// One decoded Wayland message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub object: u32,
    pub opcode: u16,
    pub args: Vec<u32>,
}

/// Split a byte buffer into complete messages, leaving any partial tail.
pub fn decode_messages(buf: &mut Vec<u8>) -> Vec<Message> {
    let mut out = Vec::new();
    loop {
        if buf.len() < 8 {
            break;
        }
        let object = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let head = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let size = (head >> 16) as usize;
        if size < 8 || buf.len() < size {
            break;
        }
        let mut args = Vec::new();
        for chunk in buf[8..size].as_chunks::<4>().0 {
            args.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
        out.push(Message {
            object,
            opcode: (head & 0xffff) as u16,
            args,
        });
        buf.drain(..size);
    }
    out
}

#[cfg(all(feature = "std", any(target_os = "linux", cosmo)))]
mod imp {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::UnixStream;

    // Object ids allocated by us.
    const DISPLAY: u32 = 1;
    const REGISTRY: u32 = 2;
    const SYNC: u32 = 3;
    const COMPOSITOR: u32 = 4;
    const SHM: u32 = 5;
    const WM_BASE: u32 = 6;
    const SURFACE: u32 = 7;
    const XDG_SURFACE: u32 = 8;
    const TOPLEVEL: u32 = 9;
    const POOL: u32 = 10;
    const BUFFER: u32 = 11;

    pub struct WaylandWindow {
        stream: UnixStream,
        width: u32,
        height: u32,
        inbox: Vec<u8>,
        pool: Option<Pool>,
        configured: bool,
    }

    struct Pool {
        ptr: *mut u8,
        len: usize,
        width: u32,
        height: u32,
    }

    // The pool mapping is owned by this window and only touched through
    // &mut self.
    unsafe impl Send for Pool {}

    impl Drop for Pool {
        fn drop(&mut self) {
            // SAFETY: ptr/len come from our own mmap in create_pool.
            unsafe { libc_munmap(self.ptr.cast(), self.len) };
        }
    }

    unsafe extern "C" {
        fn mmap(
            addr: *mut core::ffi::c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut core::ffi::c_void;
        fn munmap(addr: *mut core::ffi::c_void, len: usize) -> i32;
        fn sendmsg(fd: i32, msg: *const MsgHdr, flags: i32) -> isize;
    }

    unsafe fn libc_munmap(addr: *mut core::ffi::c_void, len: usize) {
        // SAFETY: forwarded contract.
        unsafe { munmap(addr, len) };
    }

    #[repr(C)]
    struct IoVec {
        base: *mut core::ffi::c_void,
        len: usize,
    }
    #[repr(C)]
    struct MsgHdr {
        name: *mut core::ffi::c_void,
        name_len: u32,
        iov: *mut IoVec,
        iov_len: usize,
        control: *mut core::ffi::c_void,
        control_len: usize,
        flags: i32,
    }

    fn send_with_fd(stream: &UnixStream, bytes: &[u8], fd: i32) -> Result<(), Error> {
        // SCM_RIGHTS control message carrying one fd.
        let mut control = [0u8; 32];
        let cmsg_len = 16 + 4; // header (len, level, type) + fd, padded below
        control[0..8].copy_from_slice(&(cmsg_len as usize).to_le_bytes());
        control[8..12].copy_from_slice(&1i32.to_le_bytes()); // SOL_SOCKET
        control[12..16].copy_from_slice(&1i32.to_le_bytes()); // SCM_RIGHTS
        control[16..20].copy_from_slice(&fd.to_le_bytes());
        let mut iov = IoVec {
            base: bytes.as_ptr() as *mut _,
            len: bytes.len(),
        };
        let msg = MsgHdr {
            name: core::ptr::null_mut(),
            name_len: 0,
            iov: &mut iov,
            iov_len: 1,
            control: control.as_mut_ptr().cast(),
            control_len: 24,
            flags: 0,
        };
        // SAFETY: msg/iov/control are valid for the call; fd is open.
        let sent = unsafe { sendmsg(stream.as_raw_fd(), &msg, 0) };
        if sent < 0 {
            return Err(Error::Closed);
        }
        Ok(())
    }

    impl WaylandWindow {
        fn send(&mut self, bytes: &[u8]) -> Result<(), Error> {
            self.stream.write_all(bytes).map_err(|_| Error::Closed)
        }

        fn pump(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error> {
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
            for msg in decode_messages(&mut self.inbox) {
                match (msg.object, msg.opcode) {
                    // xdg_surface.configure(serial): ack it.
                    (XDG_SURFACE, 0) => {
                        if let Some(serial) = msg.args.first() {
                            let ack = encode(XDG_SURFACE, 4, &[*serial]);
                            self.send(&ack)?;
                            self.configured = true;
                        }
                    }
                    // xdg_toplevel.configure(w, h, states)
                    (TOPLEVEL, 0) => {
                        let w = msg.args.first().copied().unwrap_or(0) as i32;
                        let h = msg.args.get(1).copied().unwrap_or(0) as i32;
                        if w > 0 && h > 0 && (w as u32 != self.width || h as u32 != self.height) {
                            self.width = w as u32;
                            self.height = h as u32;
                            sink(Event::Resize {
                                width: self.width,
                                height: self.height,
                            });
                            delivered += 1;
                        }
                    }
                    // xdg_toplevel.close
                    (TOPLEVEL, 1) => {
                        sink(Event::Close);
                        delivered += 1;
                    }
                    // xdg_wm_base.ping(serial): pong.
                    (WM_BASE, 0) => {
                        if let Some(serial) = msg.args.first() {
                            let pong = encode(WM_BASE, 3, &[*serial]);
                            self.send(&pong)?;
                        }
                    }
                    _ => {}
                }
            }
            Ok(delivered)
        }

        fn create_pool(&mut self, width: u32, height: u32) -> Result<(), Error> {
            let len = (width * height * 4) as usize;
            let path = format!("/dev/shm/cosmo-{}", std::process::id());
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .map_err(|_| Error::ConnectFailed)?;
            file.set_len(len as u64).map_err(|_| Error::ConnectFailed)?;
            // SAFETY: fd is open and sized; MAP_SHARED so the compositor
            // sees our writes.
            let ptr = unsafe {
                mmap(
                    core::ptr::null_mut(),
                    len,
                    0x1 | 0x2, // PROT_READ|PROT_WRITE
                    0x1,       // MAP_SHARED
                    file.as_raw_fd(),
                    0,
                )
            };
            if ptr as isize == -1 {
                return Err(Error::ConnectFailed);
            }
            let req = encode(SHM, 0, &[POOL, len as u32]); // wl_shm.create_pool
            send_with_fd(&self.stream, &req, file.as_raw_fd())?;
            let _ = std::fs::remove_file(&path);
            self.pool = Some(Pool {
                ptr: ptr.cast(),
                len,
                width,
                height,
            });
            Ok(())
        }
    }

    pub fn open(options: WindowOptions<'_>) -> Result<WaylandWindow, Error> {
        let display = std::env::var("WAYLAND_DISPLAY").map_err(|_| Error::Unsupported)?;
        let path = if display.starts_with('/') {
            display
        } else {
            let dir = std::env::var("XDG_RUNTIME_DIR").map_err(|_| Error::Unsupported)?;
            format!("{dir}/{display}")
        };
        let stream = UnixStream::connect(&path).map_err(|_| Error::ConnectFailed)?;
        let mut win = WaylandWindow {
            stream,
            width: options.width.max(1),
            height: options.height.max(1),
            inbox: Vec::new(),
            pool: None,
            configured: false,
        };
        // wl_display.get_registry, wl_display.sync
        win.send(&encode(DISPLAY, 1, &[REGISTRY]))?;
        win.send(&encode(DISPLAY, 0, &[SYNC]))?;

        // Read globals until the sync callback fires.
        let mut globals: Vec<(u32, String, u32)> = Vec::new();
        win.stream.set_nonblocking(false).ok();
        loop {
            let mut buf = [0u8; 8192];
            let n = win.stream.read(&mut buf).map_err(|_| Error::Closed)?;
            if n == 0 {
                return Err(Error::Closed);
            }
            win.inbox.extend_from_slice(&buf[..n]);
            let mut done = false;
            for msg in decode_messages(&mut win.inbox) {
                match (msg.object, msg.opcode) {
                    (REGISTRY, 0) => {
                        // global(name, interface, version)
                        if let (Some(name), Some((iface, used))) =
                            (msg.args.first(), decode_string(&msg.args, 1))
                        {
                            let version = msg.args.get(1 + used).copied().unwrap_or(1);
                            globals.push((*name, iface, version));
                        }
                    }
                    (SYNC, 0) => done = true,
                    _ => {}
                }
            }
            if done {
                break;
            }
        }
        let bind =
            |win: &mut WaylandWindow, iface: &str, id: u32, want: u32| -> Result<(), Error> {
                let (name, _, version) = globals
                    .iter()
                    .find(|(_, i, _)| i == iface)
                    .ok_or(Error::Unsupported)?;
                let mut args = vec![*name];
                args.extend(encode_string(iface));
                args.push((*version).min(want));
                args.push(id);
                win.send(&encode(REGISTRY, 0, &args))
            };
        bind(&mut win, "wl_compositor", COMPOSITOR, 4)?;
        bind(&mut win, "wl_shm", SHM, 1)?;
        bind(&mut win, "xdg_wm_base", WM_BASE, 2)?;
        // wl_compositor.create_surface, xdg_wm_base.get_xdg_surface,
        // xdg_surface.get_toplevel, set_title, wl_surface.commit
        win.send(&encode(COMPOSITOR, 0, &[SURFACE]))?;
        win.send(&encode(WM_BASE, 2, &[XDG_SURFACE, SURFACE]))?;
        win.send(&encode(XDG_SURFACE, 1, &[TOPLEVEL]))?;
        let mut args = encode_string(options.title);
        win.send(&encode(TOPLEVEL, 2, &args))?;
        args.clear();
        win.send(&encode(SURFACE, 6, &[]))?;
        win.stream
            .set_nonblocking(true)
            .map_err(|_| Error::ConnectFailed)?;
        Ok(win)
    }

    impl Window for WaylandWindow {
        fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        fn present(&mut self, frame: &Framebuffer<'_>) -> Result<(), Error> {
            let _ = self.pump(&mut |_| {});
            let (w, h) = (self.width, self.height);
            let stale = self
                .pool
                .as_ref()
                .map(|p| p.width != w || p.height != h)
                .unwrap_or(true);
            if stale {
                self.pool = None;
                self.create_pool(w, h)?;
                // wl_shm_pool.create_buffer(id, offset, w, h, stride, format)
                // format 0 = ARGB8888.
                self.send(&encode(POOL, 0, &[BUFFER, 0, w, h, w * 4, 0]))?;
            }
            if let Some(pool) = &self.pool {
                // SAFETY: pool mapping is width*height*4 bytes, owned here.
                let dst = unsafe {
                    std::slice::from_raw_parts_mut(pool.ptr.cast::<u32>(), (w * h) as usize)
                };
                for y in 0..h.min(frame.height) as usize {
                    let src = y * frame.stride as usize;
                    let n = w.min(frame.width) as usize;
                    dst[y * w as usize..y * w as usize + n]
                        .copy_from_slice(&frame.pixels[src..src + n]);
                }
            }
            // wl_surface.attach(buffer, 0, 0), damage_buffer, commit
            self.send(&encode(SURFACE, 1, &[BUFFER, 0, 0]))?;
            self.send(&encode(SURFACE, 9, &[0, 0, w, h]))?;
            self.send(&encode(SURFACE, 6, &[]))
        }

        fn poll(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error> {
            self.pump(sink)
        }
    }
}

#[cfg(all(feature = "std", any(target_os = "linux", cosmo)))]
pub use imp::WaylandWindow;

#[cfg(all(feature = "std", any(target_os = "linux", cosmo)))]
pub fn open(options: WindowOptions<'_>) -> Result<WaylandWindow, Error> {
    imp::open(options)
}

#[cfg(not(all(feature = "std", any(target_os = "linux", cosmo))))]
pub struct WaylandWindow;

#[cfg(not(all(feature = "std", any(target_os = "linux", cosmo))))]
impl Window for WaylandWindow {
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

#[cfg(not(all(feature = "std", any(target_os = "linux", cosmo))))]
pub fn open(_options: WindowOptions<'_>) -> Result<WaylandWindow, Error> {
    Err(Error::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_round_trip() {
        let mut buf = encode(2, 0, &[7, 42]);
        buf.extend(encode(9, 1, &[]));
        let msgs = decode_messages(&mut buf);
        assert_eq!(msgs.len(), 2);
        assert_eq!(
            msgs[0],
            Message {
                object: 2,
                opcode: 0,
                args: vec![7, 42]
            }
        );
        assert_eq!(msgs[1].object, 9);
        assert!(buf.is_empty());
    }

    #[test]
    fn partial_message_is_held() {
        let full = encode(2, 0, &[7]);
        let mut buf = full[..10].to_vec();
        assert!(decode_messages(&mut buf).is_empty());
        buf.extend_from_slice(&full[10..]);
        assert_eq!(decode_messages(&mut buf).len(), 1);
    }

    #[test]
    fn string_round_trip() {
        for s in ["", "wl_shm", "xdg_wm_base", "a"] {
            let words = encode_string(s);
            let (back, used) = decode_string(&words, 0).unwrap();
            assert_eq!(back, s);
            assert_eq!(used, words.len());
        }
    }
}
