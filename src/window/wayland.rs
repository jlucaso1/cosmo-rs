//! Wayland backend: the wire protocol over a socket, no host libraries.
//!
//! Uses xdg-shell, shared memory, seat input and optional compositor
//! decorations and fractional scaling.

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
    let data = words.get(word + 1..)?.get(..data_words)?;
    let mut bytes = Vec::with_capacity(len);
    for value in data {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    if bytes[len - 1] != 0 {
        return None;
    }
    bytes.truncate(len - 1);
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
    let mut messages = Vec::new();
    let mut consumed = 0;
    while let Some((msg, size)) = decode_one(&buf[consumed..]) {
        messages.push(msg);
        consumed += size;
    }
    buf.drain(..consumed);
    messages
}

fn decode_one(buf: &[u8]) -> Option<(Message, usize)> {
    let header = buf.first_chunk::<8>()?;
    let object = u32::from_le_bytes(header[..4].try_into().ok()?);
    let opcode = u16::from_le_bytes([header[4], header[5]]);
    let size = u16::from_le_bytes([header[6], header[7]]) as usize;
    if size < 8 || !size.is_multiple_of(4) {
        return None;
    }
    let args = buf
        .get(8..size)?
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect();
    Some((
        Message {
            object,
            opcode,
            args,
        },
        size,
    ))
}

#[cfg(all(feature = "std", any(target_os = "linux", cosmo)))]
mod imp {
    #[cfg(all(cosmo, feature = "vulkan"))]
    mod client;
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

    #[derive(Clone, Copy)]
    struct Scale {
        viewport: u32,
        fractional: u32,
        units: u32,
    }

    fn scaled(value: u32, numerator: u32, denominator: u32) -> Result<u32, Error> {
        let rounded = (u64::from(value) * u64::from(numerator) + u64::from(denominator / 2))
            / u64::from(denominator);
        i32::try_from(rounded.max(1))
            .map(|v| v as u32)
            .map_err(|_| Error::ConnectFailed)
    }

    struct Pointer {
        id: u32,
        cursor: Option<u32>,
        position: Option<(i32, i32)>,
    }

    impl Pointer {
        fn event(&mut self, opcode: u16, args: &[u32], scale: u32) -> Option<Event> {
            let coord =
                |v: u32| (i64::from(v as i32) * i64::from(scale)).div_euclid(256 * 120) as i32;
            match (opcode, args) {
                (0, [_, SURFACE, x, y]) | (2, [_, x, y]) => {
                    let (x, y) = (coord(*x), coord(*y));
                    self.position = Some((x, y));
                    Some(Event::PointerMotion { x, y })
                }
                (1, [_, SURFACE]) => {
                    self.position = None;
                    None
                }
                (3, [_, _, button, state @ 0..=1]) => {
                    let (x, y) = self.position?;
                    let button = match button {
                        0x110 => 1,
                        0x112 => 2,
                        0x111 => 3,
                        _ => return None,
                    };
                    Some(Event::PointerButton {
                        button,
                        pressed: *state == 1,
                        x,
                        y,
                    })
                }
                (4, [_, axis @ 0..=1, value]) => {
                    let delta = (*value as i32) / 256;
                    let (dx, dy) = if *axis == 0 { (0, delta) } else { (delta, 0) };
                    Some(Event::Scroll { dx, dy })
                }
                _ => None,
            }
        }
    }

    fn keyboard_event(opcode: u16, args: &[u32]) -> Option<Event> {
        match (opcode, args) {
            (1, [_, SURFACE, ..]) => Some(Event::Focus(true)),
            (2, [_, SURFACE]) => Some(Event::Focus(false)),
            (3, [_, _, code, state @ 0..=1]) => Some(Event::Key {
                code: *code,
                pressed: *state == 1,
            }),
            _ => None,
        }
    }

    struct Seat {
        global: u32,
        id: u32,
        pointer: Option<Pointer>,
        keyboard: Option<u32>,
    }

    #[derive(Default)]
    struct Ids {
        next: u32,
        retired: Vec<u32>,
        free: Vec<u32>,
    }

    impl Ids {
        fn alloc(&mut self) -> u32 {
            self.free.pop().unwrap_or_else(|| {
                self.next += 1;
                TOPLEVEL + self.next
            })
        }

        fn deleted(&mut self, id: u32) {
            if let Some(i) = self.retired.iter().position(|&v| v == id) {
                self.free.push(self.retired.swap_remove(i));
            }
        }
    }

    enum Transport {
        Wire(UnixStream),
        #[cfg(all(cosmo, feature = "vulkan"))]
        Host(Box<client::Client>),
    }

    impl Transport {
        fn wire(&mut self) -> Result<&mut UnixStream, Error> {
            match self {
                Self::Wire(stream) => Ok(stream),
                #[cfg(all(cosmo, feature = "vulkan"))]
                Self::Host(_) => Err(Error::Unsupported),
            }
        }
    }

    #[derive(Default)]
    struct Configure {
        size: Option<(u32, u32)>,
        suspended: bool,
    }
    impl Configure {
        fn parse(args: &[u32]) -> Result<Self, Error> {
            let [w, h, len, states @ ..] = args else {
                return Err(Error::Closed);
            };
            if *len as usize != std::mem::size_of_val(states) {
                return Err(Error::Closed);
            }
            Ok(Self {
                size: (*w > 0 && *h > 0).then_some((*w, *h)),
                suspended: states.contains(&9),
            })
        }
    }

    pub struct WaylandWindow {
        stream: Transport,
        ids: Ids,
        width: u32,
        height: u32,
        inbox: Vec<u8>,
        events: Vec<Event>,
        buffers: Vec<Buffer>,
        logical_size: Option<(u32, u32)>,
        pending: Option<Configure>,
        suspended: bool,
        scale: Option<Scale>,
        seat: Option<Seat>,
        cursor_manager: Option<u32>,
        decoration: Option<u32>,
        pub(crate) decorated: bool,
    }

    struct Buffer {
        id: u32,
        ptr: *mut u8,
        len: usize,
        size: (u32, u32),
        busy: bool,
    }

    // A mapping is only written through &mut self after wl_buffer.release.
    unsafe impl Send for Buffer {}

    impl Drop for Buffer {
        fn drop(&mut self) {
            unsafe { munmap(self.ptr.cast(), self.len) };
        }
    }

    unsafe extern "C" {
        fn memfd_create(name: *const core::ffi::c_char, flags: u32) -> i32;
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
        if sent <= 0 {
            return Err(Error::Closed);
        }
        (&*stream)
            .write_all(&bytes[sent as usize..])
            .map_err(|_| Error::Closed)
    }

    impl WaylandWindow {
        fn request(&mut self, object: u32, opcode: u16, args: &[u32]) -> Result<(), Error> {
            match &mut self.stream {
                Transport::Wire(stream) => stream
                    .write_all(&encode(object, opcode, args))
                    .map_err(|_| Error::Closed),
                #[cfg(all(cosmo, feature = "vulkan"))]
                Transport::Host(client) => client.request(object, opcode, args),
            }
        }

        #[cfg(all(cosmo, feature = "vulkan"))]
        pub(crate) fn handles(
            &self,
        ) -> Result<(*mut core::ffi::c_void, *mut core::ffi::c_void), Error> {
            match &self.stream {
                Transport::Host(client) => client.handles(),
                _ => Err(Error::Unsupported),
            }
        }

        fn destroy(&mut self, id: u32, opcode: u16) -> Result<(), Error> {
            self.request(id, opcode, &[])?;
            self.ids.retired.push(id);
            #[cfg(all(cosmo, feature = "vulkan"))]
            if let Transport::Host(client) = &mut self.stream {
                client.retire(id);
                self.ids.deleted(id);
            }
            Ok(())
        }

        fn bind(&mut self, global: u32, iface: &str, version: u32, id: u32) -> Result<(), Error> {
            let mut args = vec![global];
            args.extend(encode_string(iface));
            args.extend([version, id]);
            self.request(REGISTRY, 0, &args)
        }

        fn extension(&mut self, name: u32, iface: &str, parent: u32) -> Result<u32, Error> {
            let manager = self.ids.alloc();
            self.bind(name, iface, 1, manager)?;
            let id = self.ids.alloc();
            self.request(manager, 1, &[id, parent])?;
            self.destroy(manager, 0)?;
            Ok(id)
        }

        fn add_seat(&mut self, global: u32, version: u32) -> Result<(), Error> {
            if self.seat.is_none() && version >= 5 {
                let id = self.ids.alloc();
                self.bind(global, "wl_seat", 5, id)?;
                self.seat = Some(Seat {
                    global,
                    id,
                    pointer: None,
                    keyboard: None,
                });
            }
            Ok(())
        }

        fn capabilities(&mut self, flags: u32) -> Result<(), Error> {
            let Some(mut seat) = self.seat.take() else {
                return Ok(());
            };
            if flags & 1 == 0 {
                if let Some(pointer) = seat.pointer.take() {
                    if let Some(cursor) = pointer.cursor {
                        self.destroy(cursor, 0)?;
                    }
                    self.destroy(pointer.id, 1)?;
                }
            } else if seat.pointer.is_none() {
                let id = self.ids.alloc();
                self.request(seat.id, 0, &[id])?;
                let cursor = if let Some(manager) = self.cursor_manager {
                    let device = self.ids.alloc();
                    self.request(manager, 1, &[device, id])?;
                    Some(device)
                } else {
                    None
                };
                seat.pointer = Some(Pointer {
                    id,
                    cursor,
                    position: None,
                });
            }
            if flags & 2 == 0 {
                if let Some(keyboard) = seat.keyboard.take() {
                    self.destroy(keyboard, 0)?;
                    self.events.push(Event::Focus(false));
                }
            } else if seat.keyboard.is_none() {
                let id = self.ids.alloc();
                self.request(seat.id, 1, &[id])?;
                seat.keyboard = Some(id);
            }
            self.seat = Some(seat);
            Ok(())
        }

        fn resize(&mut self, w: u32, h: u32) -> Result<(), Error> {
            let units = self.scale.map_or(120, |s| s.units);
            let width = scaled(w, units, 120)?;
            let height = scaled(h, units, 120)?;
            buffer_len(width, height)?;
            self.logical_size = Some((w, h));
            self.update_viewport()?;
            if (width, height) != self.size() {
                self.width = width;
                self.height = height;
                self.events.push(Event::Resize { width, height });
            }
            Ok(())
        }

        fn update_viewport(&mut self) -> Result<(), Error> {
            if let (Some(scale), Some((w, h))) = (self.scale, self.logical_size) {
                self.request(scale.viewport, 2, &[w, h])?;
            }
            Ok(())
        }

        fn dispatch(&mut self, msg: Message) -> Result<(), Error> {
            let args = msg.args.as_slice();
            match (msg.object, msg.opcode, args) {
                (DISPLAY, 0, _) => return Err(Error::Closed),
                (DISPLAY, 1, [id]) => self.ids.deleted(*id),
                (REGISTRY, 0, [name, ..]) => {
                    if let Some((iface, used)) = decode_string(args, 1)
                        && iface == "wl_seat"
                        && let Some(version) = args.get(used + 1)
                    {
                        self.add_seat(*name, *version)?;
                    }
                }
                (REGISTRY, 1, [name]) if self.seat.as_ref().is_some_and(|s| s.global == *name) => {
                    self.capabilities(0)?;
                    if let Some(seat) = self.seat.take() {
                        self.destroy(seat.id, 3)?;
                    }
                }
                (WM_BASE, 0, [serial]) => self.request(WM_BASE, 3, &[*serial])?,
                (TOPLEVEL, 0, args) => self.pending = Some(Configure::parse(args)?),
                (TOPLEVEL, 1, _) => self.events.push(Event::Close),
                (XDG_SURFACE, 0, [serial]) => {
                    self.request(XDG_SURFACE, 4, &[*serial])?;
                    let pending = self.pending.take();
                    if let Some(config) = &pending {
                        self.suspended = config.suspended;
                    }
                    if let Some((w, h)) = pending.and_then(|config| config.size) {
                        self.resize(w, h)?;
                    } else if self.logical_size.is_none() {
                        let units = self.scale.map_or(120, |s| s.units);
                        self.logical_size = Some((
                            scaled(self.width, 120, units)?,
                            scaled(self.height, 120, units)?,
                        ));
                        self.update_viewport()?;
                    }
                }
                (id, 0, [mode]) if Some(id) == self.decoration => self.decorated = *mode == 2,
                (id, 0, [units]) if self.scale.is_some_and(|s| id == s.fractional) => {
                    if *units == 0 {
                        return Err(Error::Closed);
                    }
                    if let Some(scale) = self.scale.as_mut() {
                        scale.units = *units;
                    }
                    if let Some((w, h)) = self.logical_size {
                        self.resize(w, h)?;
                    }
                }
                (id, 0, []) => {
                    if let Some(buffer) = self.buffers.iter_mut().find(|b| b.id == id) {
                        buffer.busy = false;
                    }
                }
                (id, 0, [flags]) if self.seat.as_ref().is_some_and(|s| s.id == id) => {
                    self.capabilities(*flags)?
                }
                (id, op, _) => {
                    let Some(seat) = &mut self.seat else {
                        return Ok(());
                    };
                    if seat.keyboard == Some(id) {
                        if let Some(event) = keyboard_event(op, args) {
                            self.events.push(event);
                        }
                    } else if let Some(pointer) = seat.pointer.as_mut().filter(|p| p.id == id) {
                        if let Some(event) =
                            pointer.event(op, args, self.scale.map_or(120, |s| s.units))
                        {
                            self.events.push(event);
                        }
                        if let (0, [serial, SURFACE, _, _], Some(cursor)) =
                            (op, args, pointer.cursor)
                        {
                            self.request(cursor, 1, &[*serial, 1])?;
                        }
                    }
                }
            }
            Ok(())
        }

        fn read_batch(&mut self, _wait: bool) -> Result<bool, Error> {
            #[cfg(all(cosmo, feature = "vulkan"))]
            if let Transport::Host(client) = &self.stream {
                let messages = client.read(_wait)?;
                let received = !messages.is_empty();
                for msg in messages {
                    self.dispatch(msg)?;
                }
                return Ok(received);
            }
            let mut buf = [0u8; 8192];
            match self.stream.wire()?.read(&mut buf) {
                Ok(0) => return Err(Error::Closed),
                Ok(n) => self.inbox.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Ok(true),
                Err(_) => return Err(Error::Closed),
            }
            let mut consumed = 0;
            while let Some((msg, size)) = decode_one(&self.inbox[consumed..]) {
                self.dispatch(msg)?;
                consumed += size;
            }
            self.inbox.drain(..consumed);
            if self.inbox.len() >= 8 {
                let size = u16::from_le_bytes([self.inbox[6], self.inbox[7]]);
                if size < 8 || !size.is_multiple_of(4) {
                    return Err(Error::Closed);
                }
            }
            Ok(true)
        }

        fn create_buffer(&mut self) -> Result<Buffer, Error> {
            use std::os::fd::FromRawFd;
            let (w, h) = self.size();
            let len = buffer_len(w, h)?;
            let fd = unsafe { memfd_create(c"cosmo".as_ptr(), 1) };
            if fd < 0 {
                return Err(Error::ConnectFailed);
            }
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            file.set_len(len as u64).map_err(|_| Error::ConnectFailed)?;
            let pool = self.ids.alloc();
            send_with_fd(
                self.stream.wire()?,
                &encode(SHM, 0, &[pool, len as u32]),
                fd,
            )?;
            let id = self.ids.alloc();
            self.request(pool, 0, &[id, 0, w, h, w * 4, 0])?;
            self.destroy(pool, 1)?;
            // MAP_SHARED keeps the backing store alive after closing the fd.
            let ptr = unsafe { mmap(core::ptr::null_mut(), len, 3, 1, fd, 0) };
            if ptr as isize == -1 {
                return Err(Error::ConnectFailed);
            }
            Ok(Buffer {
                id,
                ptr: ptr.cast(),
                len,
                size: (w, h),
                busy: false,
            })
        }
    }

    fn commit(id: u32, w: u32, h: u32) -> [u8; 52] {
        let words = [
            SURFACE,
            (20 << 16) | 1,
            id,
            0,
            0, // attach
            SURFACE,
            (24 << 16) | 9,
            0,
            0,
            w,
            h, // damage_buffer
            SURFACE,
            (8 << 16) | 6, // commit
        ];
        let mut bytes = [0; 52];
        for (dst, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            *dst = word.to_le_bytes();
        }
        bytes
    }

    fn buffer_len(w: u32, h: u32) -> Result<usize, Error> {
        w.checked_mul(h)
            .and_then(|n| n.checked_mul(4))
            .filter(|n| (1..=i32::MAX as u32).contains(n))
            .map(|n| n as usize)
            .ok_or(Error::ConnectFailed)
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
        start(options, Transport::Wire(stream))
    }

    #[cfg(all(cosmo, feature = "vulkan"))]
    pub fn open_host(options: WindowOptions<'_>) -> Result<WaylandWindow, Error> {
        start(
            options,
            Transport::Host(Box::new(client::Client::connect()?)),
        )
    }

    fn start(options: WindowOptions<'_>, stream: Transport) -> Result<WaylandWindow, Error> {
        let mut win = WaylandWindow {
            stream,
            width: options.width.max(1),
            height: options.height.max(1),
            inbox: Vec::new(),
            ids: Ids::default(),
            events: Vec::new(),
            buffers: Vec::new(),
            logical_size: None,
            pending: None,
            suspended: false,
            scale: None,
            seat: None,
            cursor_manager: None,
            decoration: None,
            decorated: false,
        };
        // wl_display.get_registry, wl_display.sync
        win.request(DISPLAY, 1, &[REGISTRY])?;
        win.request(DISPLAY, 0, &[SYNC])?;

        // Read globals until the sync callback fires.
        let mut globals: Vec<(u32, String, u32)> = Vec::new();
        buffer_len(win.width, win.height)?;
        loop {
            let messages = match &mut win.stream {
                Transport::Wire(stream) => {
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).map_err(|_| Error::Closed)?;
                    if n == 0 {
                        return Err(Error::Closed);
                    }
                    win.inbox.extend_from_slice(&buf[..n]);
                    decode_messages(&mut win.inbox)
                }
                #[cfg(all(cosmo, feature = "vulkan"))]
                Transport::Host(client) => client.read(true)?,
            };
            let mut done = false;
            for msg in messages {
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
        let global = |iface: &str| {
            globals
                .iter()
                .find(|(_, i, _)| i == iface)
                .map(|(name, _, version)| (*name, *version))
        };
        for (iface, id, version) in [
            ("wl_compositor", COMPOSITOR, 4),
            ("wl_shm", SHM, 1),
            ("xdg_wm_base", WM_BASE, 1),
        ] {
            let (name, offered) = global(iface).ok_or(Error::Unsupported)?;
            if offered < version {
                return Err(Error::Unsupported);
            }
            let version = if id == WM_BASE {
                offered.min(6)
            } else {
                version
            };
            win.bind(name, iface, version, id)?;
        }
        win.request(COMPOSITOR, 0, &[SURFACE])?;
        win.request(WM_BASE, 2, &[XDG_SURFACE, SURFACE])?;
        win.request(XDG_SURFACE, 1, &[TOPLEVEL])?;
        win.request(TOPLEVEL, 2, &encode_string(options.title))?;
        if let Some((name, _)) = global("zxdg_decoration_manager_v1") {
            win.decoration = Some(win.extension(name, "zxdg_decoration_manager_v1", TOPLEVEL)?);
        }
        if let (Some((vp, _)), Some((fs, _))) = (
            global("wp_viewporter"),
            global("wp_fractional_scale_manager_v1"),
        ) {
            win.scale = Some(Scale {
                viewport: win.extension(vp, "wp_viewporter", SURFACE)?,
                fractional: win.extension(fs, "wp_fractional_scale_manager_v1", SURFACE)?,
                units: 120,
            });
        }
        if let Some(id) = win.decoration {
            win.request(id, 1, &[2])?;
        }
        if let Some((name, _)) = global("wp_cursor_shape_manager_v1") {
            let id = win.ids.alloc();
            win.bind(name, "wp_cursor_shape_manager_v1", 1, id)?;
            win.cursor_manager = Some(id);
        }
        if let Some((name, version)) = global("wl_seat") {
            win.add_seat(name, version)?;
        }
        // The initial commit must be empty. No buffer may be attached
        // until the compositor's matching xdg_surface.configure is acked.
        win.request(SURFACE, 6, &[])?;
        while win.logical_size.is_none() {
            win.read_batch(true)?;
        }
        Ok(win)
    }

    impl WaylandWindow {
        fn paint(
            &mut self,
            paint: &mut dyn FnMut(Framebuffer<'_>) -> Result<(), Error>,
        ) -> Result<(), Error> {
            let (w, h) = self.size();
            // Keep at most three buffers in flight. Waiting for release can
            // also read input, so dispatch always queues events for poll.
            let index = loop {
                if let Some(i) = self.buffers.iter().position(|b| !b.busy) {
                    if self.buffers[i].size == self.size() {
                        break i;
                    }
                    let old = self.buffers.swap_remove(i);
                    self.destroy(old.id, 0)?;
                } else if self.buffers.len() < 3 {
                    let buffer = self.create_buffer()?;
                    self.buffers.push(buffer);
                    break self.buffers.len() - 1;
                } else {
                    self.read_batch(true)?;
                    if self.suspended
                        || self.size() != (w, h)
                        || self.events.contains(&Event::Close)
                    {
                        return Ok(());
                    }
                }
            };

            let buffer = &mut self.buffers[index];
            let id = buffer.id;
            // The mapping has exactly w*h pixels and the compositor released it.
            let dst =
                unsafe { std::slice::from_raw_parts_mut(buffer.ptr.cast::<u32>(), buffer.len / 4) };
            paint(Framebuffer {
                pixels: dst,
                width: w,
                height: h,
                stride: w,
            })?;
            buffer.busy = true;
            self.stream
                .wire()?
                .write_all(&commit(id, w, h))
                .map_err(|_| Error::Closed)
        }
    }

    impl Window for WaylandWindow {
        fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        fn present(&mut self, frame: &Framebuffer<'_>) -> Result<(), Error> {
            if (frame.width, frame.height) != self.size() {
                return Ok(());
            }
            self.paint(&mut |dst| {
                let width = dst.width as usize;
                let stride = frame.stride as usize;
                if stride < width {
                    return Err(Error::ConnectFailed);
                }
                for (y, row) in dst.pixels.chunks_exact_mut(width).enumerate() {
                    let start = y.checked_mul(stride).ok_or(Error::ConnectFailed)?;
                    let end = start.checked_add(width).ok_or(Error::ConnectFailed)?;
                    row.copy_from_slice(frame.pixels.get(start..end).ok_or(Error::ConnectFailed)?);
                }
                Ok(())
            })
        }

        fn draw(
            &mut self,
            _scratch: &mut Vec<u32>,
            paint: &mut dyn FnMut(Framebuffer<'_>),
        ) -> Result<(), Error> {
            self.paint(&mut |frame| {
                paint(frame);
                Ok(())
            })
        }

        fn suspended(&self) -> bool {
            self.suspended
        }

        fn wait(&mut self) -> Result<(), Error> {
            let suspended = self.suspended;
            // Buffer releases and ping replies alone do not require repaint.
            while self.events.is_empty() && self.suspended == suspended {
                self.read_batch(true)?;
            }
            Ok(())
        }

        fn poll(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error> {
            match &mut self.stream {
                Transport::Wire(stream) => {
                    stream.set_nonblocking(true).map_err(|_| Error::Closed)?;
                    while self.read_batch(false)? {}
                    self.stream
                        .wire()?
                        .set_nonblocking(false)
                        .map_err(|_| Error::Closed)?;
                }
                #[cfg(all(cosmo, feature = "vulkan"))]
                Transport::Host(_) => {
                    self.read_batch(false)?;
                }
            }
            let n = self.events.len();
            for event in self.events.drain(..) {
                sink(event);
            }
            Ok(n)
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;

        fn wire_window() -> (WaylandWindow, UnixStream) {
            let (stream, server) = UnixStream::pair().unwrap();
            server
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let window = WaylandWindow {
                stream: Transport::Wire(stream),
                ids: Ids::default(),
                width: 4,
                height: 3,
                inbox: Vec::new(),
                events: Vec::new(),
                buffers: Vec::new(),
                logical_size: Some((4, 3)),
                pending: None,
                suspended: false,
                scale: None,
                seat: None,
                cursor_manager: None,
                decoration: None,
                decorated: false,
            };
            (window, server)
        }

        #[test]
        fn wait_acknowledges_configure_and_preserves_the_resize() {
            let (mut window, mut server) = wire_window();
            server
                .write_all(&encode(TOPLEVEL, 0, &[0, 0, 4, 9]))
                .unwrap();
            server.write_all(&encode(XDG_SURFACE, 0, &[2])).unwrap();
            window.wait().unwrap();
            assert!(window.suspended());
            server
                .write_all(&encode(TOPLEVEL, 0, &[20, 10, 0]))
                .unwrap();
            server.write_all(&encode(XDG_SURFACE, 0, &[3])).unwrap();
            window.wait().unwrap();
            assert!(!window.suspended());
            let mut events = Vec::new();
            window.poll(&mut |e| events.push(e)).unwrap();
            assert_eq!(
                events,
                [Event::Resize {
                    width: 20,
                    height: 10
                }]
            );
            let mut acks = [0u8; 24];
            server.read_exact(&mut acks).unwrap();
            assert_eq!(acks[..12], encode(XDG_SURFACE, 4, &[2]));
            assert_eq!(acks[12..], encode(XDG_SURFACE, 4, &[3]));
        }

        #[test]
        fn drawing_reuses_only_released_storage() {
            let (mut window, mut server) = wire_window();
            let mut scratch = Vec::new();
            let mut addresses = Vec::new();
            let mut draw = |mut frame: Framebuffer<'_>| {
                addresses.push(frame.pixels.as_ptr());
                frame.fill(0xff33_5566);
            };
            for _ in 0..3 {
                window.draw(&mut scratch, &mut draw).unwrap();
            }
            let id = window.buffers[1].id;
            server.write_all(&encode(id, 0, &[])).unwrap();
            window.draw(&mut scratch, &mut draw).unwrap();
            assert_eq!(scratch.capacity(), 0);
            assert_ne!(addresses[0], addresses[1]);
            assert_ne!(addresses[1], addresses[2]);
            assert_eq!(addresses[1], addresses[3]);
            assert!(window.buffers.iter().all(|b| b.busy));
        }

        #[test]
        fn configure_tracks_suspension_and_validates_the_state_array() {
            assert!(Configure::parse(&[960, 600, 8, 4, 9]).unwrap().suspended);
            assert!(!Configure::parse(&[0, 0, 0]).unwrap().suspended);
            assert!(Configure::parse(&[0, 0, 8, 9]).is_err());
        }

        #[test]
        fn keyboard_codes_are_already_evdev() {
            assert_eq!(
                keyboard_event(1, &[8, SURFACE, 0]),
                Some(Event::Focus(true))
            );
            for code in [1, 16, 57] {
                for state in [0, 1] {
                    assert_eq!(
                        keyboard_event(3, &[8, 10, code, state]),
                        Some(Event::Key {
                            code,
                            pressed: state == 1
                        })
                    );
                }
            }
            assert_eq!(keyboard_event(3, &[8, 10, 1]), None);
            assert_eq!(keyboard_event(2, &[8, SURFACE]), Some(Event::Focus(false)));
        }

        #[test]
        fn pointer_and_viewport_use_the_same_scale() {
            assert_eq!(scaled(960, 120, 180), Ok(640));
            assert_eq!(scaled(400, 180, 120), Ok(600));
            let mut pointer = Pointer {
                id: 20,
                cursor: None,
                position: None,
            };
            assert_eq!(
                pointer.event(0, &[3, SURFACE, 320 * 256, 200 * 256], 180),
                Some(Event::PointerMotion { x: 480, y: 300 })
            );
            assert_eq!(
                pointer.event(2, &[4, 384, (-128i32) as u32], 180),
                Some(Event::PointerMotion { x: 2, y: -1 })
            );
            for (raw, button) in [(0x110, 1), (0x111, 3), (0x112, 2)] {
                assert_eq!(
                    pointer.event(3, &[1, 2, raw, 1], 180),
                    Some(Event::PointerButton {
                        button,
                        pressed: true,
                        x: 2,
                        y: -1
                    })
                );
            }
            pointer.event(1, &[9, SURFACE], 180);
            assert_eq!(pointer.event(3, &[1, 2, 0x110, 0], 180), None);
        }

        #[test]
        fn only_acknowledged_ids_are_reused() {
            let mut ids = Ids::default();
            let first = ids.alloc();
            ids.retired.push(first);
            let live = ids.alloc();
            assert_ne!(first, live);
            ids.deleted(live);
            ids.deleted(first);
            ids.deleted(first);
            assert_eq!(ids.alloc(), first);
            assert_eq!(ids.alloc(), live + 1);
        }

        #[test]
        fn frame_transaction_matches_the_protocol() {
            let mut expected = encode(SURFACE, 1, &[42, 0, 0]);
            expected.extend(encode(SURFACE, 9, &[0, 0, 960, 600]));
            expected.extend(encode(SURFACE, 6, &[]));
            assert_eq!(commit(42, 960, 600).as_slice(), expected);
        }

        #[test]
        fn shm_size_fits_a_signed_protocol_word() {
            assert_eq!(buffer_len(960, 600), Ok(2_304_000));
            assert!(buffer_len(0, 600).is_err());
            assert!(buffer_len(32768, 16384).is_err());
            assert!(buffer_len(u32::MAX, 2).is_err());
        }
    }
}

#[cfg(all(feature = "std", any(target_os = "linux", cosmo)))]
pub use imp::WaylandWindow;
#[cfg(all(cosmo, feature = "vulkan"))]
pub(crate) use imp::open_host;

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
