//! Windows backend: Win32 through `cosmo_dlopen` on system DLLs inside an
//! APE, direct linking in a native Windows build. Nothing is embedded or
//! extracted; `user32.dll`/`gdi32.dll` always exist.
//!
//! The message-to-event translation is pure and unit-tested on every
//! platform; the FFI table is filled either from linked symbols (native)
//! or `cosmo_dlsym` (APE), so one code path serves both.

use super::{Error, Event, Framebuffer, Window, WindowOptions};

/// Win32 message ids we translate.
pub mod msg {
    pub const DESTROY: u32 = 0x0002;
    pub const SIZE: u32 = 0x0005;
    pub const CLOSE: u32 = 0x0010;
    pub const KEYDOWN: u32 = 0x0100;
    pub const KEYUP: u32 = 0x0101;
    pub const CHAR: u32 = 0x0102;
    pub const MOUSEMOVE: u32 = 0x0200;
    pub const LBUTTONDOWN: u32 = 0x0201;
    pub const LBUTTONUP: u32 = 0x0202;
    pub const RBUTTONDOWN: u32 = 0x0204;
    pub const RBUTTONUP: u32 = 0x0205;
    pub const MBUTTONDOWN: u32 = 0x0207;
    pub const MBUTTONUP: u32 = 0x0208;
    pub const MOUSEWHEEL: u32 = 0x020A;
    pub const SETFOCUS: u32 = 0x0007;
    pub const KILLFOCUS: u32 = 0x0008;
}

/// Translate one Win32 message to a normalized event. Pure.
/// `wparam`/`lparam` follow Win32 packing (size in lparam halves, mouse
/// position in lparam halves, wheel delta in wparam high half, virtual
/// key in wparam low half, scancode in lparam bits 16..24).
pub fn translate(message: u32, wparam: usize, lparam: isize) -> Option<Event> {
    let lo = |v: isize| (v & 0xffff) as i32;
    let hi = |v: isize| ((v >> 16) & 0xffff) as i32;
    let signed16 = |v: i32| v as i16 as i32;
    match message {
        msg::CLOSE | msg::DESTROY => Some(Event::Close),
        msg::SIZE if wparam == 1 => Some(Event::Resize {
            width: 0,
            height: 0,
        }),
        msg::SIZE => Some(Event::Resize {
            width: lo(lparam) as u32,
            height: hi(lparam) as u32,
        }),
        msg::KEYDOWN | msg::KEYUP => Some(Event::Key {
            code: ((lparam >> 16) & 0xff) as u32,
            pressed: message == msg::KEYDOWN,
        }),
        msg::CHAR => char::from_u32(wparam as u32).map(Event::Text),
        msg::MOUSEMOVE => Some(Event::PointerMotion {
            x: signed16(lo(lparam)),
            y: signed16(hi(lparam)),
        }),
        msg::LBUTTONDOWN
        | msg::LBUTTONUP
        | msg::RBUTTONDOWN
        | msg::RBUTTONUP
        | msg::MBUTTONDOWN
        | msg::MBUTTONUP => {
            let button = match message {
                msg::LBUTTONDOWN | msg::LBUTTONUP => 1,
                msg::MBUTTONDOWN | msg::MBUTTONUP => 2,
                _ => 3,
            };
            Some(Event::PointerButton {
                button,
                pressed: matches!(
                    message,
                    msg::LBUTTONDOWN | msg::RBUTTONDOWN | msg::MBUTTONDOWN
                ),
                x: signed16(lo(lparam)),
                y: signed16(hi(lparam)),
            })
        }
        msg::MOUSEWHEEL => {
            let delta = signed16(((wparam >> 16) & 0xffff) as i32);
            Some(Event::Scroll {
                dx: 0,
                dy: -delta / 120,
            })
        }
        msg::SETFOCUS => Some(Event::Focus(true)),
        msg::KILLFOCUS => Some(Event::Focus(false)),
        _ => None,
    }
}

#[cfg(all(feature = "std", any(windows, cosmo, test)))]
fn dib_pixels(
    pixels: &[u32],
    width: u32,
    height: u32,
    stride: u32,
) -> Option<std::borrow::Cow<'_, [u32]>> {
    use std::borrow::Cow;
    let (w, h, stride) = (width as usize, height as usize, stride as usize);
    if w == 0 || h == 0 || stride < w {
        return None;
    }
    let end = (h - 1).checked_mul(stride)?.checked_add(w)?;
    let pixels = pixels.get(..end)?;
    // Little-endian ARGB already has BI_RGB byte order. GDI infers the
    // stride from the header, so only padded or cropped rows need packing.
    if stride == w {
        return Some(Cow::Borrowed(pixels));
    }
    let mut packed = Vec::with_capacity(w * h);
    for row in pixels.chunks(stride) {
        packed.extend_from_slice(&row[..w]);
    }
    Some(Cow::Owned(packed))
}

#[cfg(all(feature = "std", any(windows, cosmo)))]
mod imp {
    use super::*;
    use core::ffi::c_void;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::OnceLock;

    type Hwnd = *mut c_void;

    type WndProc = DefWindowProcW;

    #[repr(C)]
    struct WndClassW {
        style: u32,
        wnd_proc: WndProc,
        cls_extra: i32,
        wnd_extra: i32,
        instance: *mut c_void,
        icon: *mut c_void,
        cursor: *mut c_void,
        background: *mut c_void,
        menu_name: *const u16,
        class_name: *const u16,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
        private: u32,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        size: u32,
        width: i32,
        height: i32,
        planes: u16,
        bit_count: u16,
        compression: u32,
        size_image: u32,
        x_pels: i32,
        y_pels: i32,
        clr_used: u32,
        clr_important: u32,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = {
        use core::mem::{offset_of, size_of};
        assert!(size_of::<WndClassW>() == 72);
        assert!(offset_of!(WndClassW, wnd_proc) == 8);
        assert!(offset_of!(WndClassW, class_name) == 64);
        assert!(size_of::<Msg>() == 48);
        assert!(offset_of!(Msg, wparam) == 16);
        assert!(offset_of!(Msg, pt_x) == 36);
        assert!(size_of::<BitmapInfoHeader>() == 40);
    };

    // The APE target is Linux. On x86-64 its "system" ABI is SysV, but
    // cosmo_dlsym returns the unwrapped address from GetProcAddress.
    macro_rules! win32_api {
        ($($dll:literal { $($field:ident: $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)+ })+) => {
            $($(
                #[cfg(all(cosmo, target_arch = "x86_64", not(windows)))]
                type $name = unsafe extern "win64" fn($($ty),*) -> $ret;
                #[cfg(not(all(cosmo, target_arch = "x86_64", not(windows))))]
                type $name = unsafe extern "system" fn($($ty),*) -> $ret;
            )+)+

            struct Api {
                $($($field: $name,)+)+
            }

            #[cfg(windows)]
            fn load_api() -> Option<Api> {
                $(
                    #[link(name = $dll)]
                    unsafe extern "system" {
                        $(fn $name($($arg: $ty),*) -> $ret;)+
                    }
                )+
                Some(Api { $($($field: $name,)+)+ })
            }

            #[cfg(not(windows))]
            fn load_api() -> Option<Api> {
                use core::ffi::CStr;
                $(
                    let dll = crate::sys::dlopen(CStr::from_bytes_with_nul(
                        concat!($dll, ".dll\0").as_bytes()
                    ).ok()?);
                    if dll.is_null() {
                        return None;
                    }
                    $(
                        let name = CStr::from_bytes_with_nul(
                            concat!(stringify!($name), "\0").as_bytes()
                        ).ok()?;
                        // SAFETY: Each export shares its signature with the native
                        // declaration. The DLL stays loaded for the process lifetime.
                        let ptr = unsafe { crate::sys::dlsym(dll, name) };
                        if ptr.is_null() {
                            return None;
                        }
                        let $field = unsafe { core::mem::transmute::<*mut c_void, $name>(ptr) };
                    )+
                )+
                Some(Api { $($($field,)+)+ })
            }
        };
    }

    win32_api! {
        "user32" {
            adjust_window_rect: AdjustWindowRectEx(rect: *mut Rect, style: u32, menu: i32, ex: u32) -> i32;
            system_parameters: SystemParametersInfoW(action: u32, param: u32, data: *mut c_void, flags: u32) -> i32;
            register_class: RegisterClassW(class: *const WndClassW) -> u16;
            create_window: CreateWindowExW(ex: u32, class: *const u16, title: *const u16,
                style: u32, x: i32, y: i32, w: i32, h: i32, parent: Hwnd,
                menu: *mut c_void, inst: *mut c_void, param: *mut c_void) -> Hwnd;
            def_window_proc: DefWindowProcW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
            wait_message: MsgWaitForMultipleObjectsEx(count:u32,handles:*const Hwnd,timeout:u32,mask:u32,flags:u32)->u32;
            peek_message: PeekMessageW(m: *mut Msg, h: Hwnd, min: u32, max: u32, remove: u32) -> i32;
            translate_message: TranslateMessage(m: *const Msg) -> i32;
            dispatch_message: DispatchMessageW(m: *const Msg) -> isize;
            get_dc: GetDC(h: Hwnd) -> *mut c_void;
            release_dc: ReleaseDC(h: Hwnd, dc: *mut c_void) -> i32;
            destroy_window: DestroyWindow(h: Hwnd) -> i32;
            load_cursor: LoadCursorW(inst: *mut c_void, name: *const u16) -> *mut c_void;
        }
        "gdi32" {
            stretch_dibits: StretchDIBits(dc: *mut c_void, dx: i32, dy: i32, dw: i32, dh: i32,
                sx: i32, sy: i32, sw: i32, sh: i32, bits: *const c_void,
                info: *const BitmapInfoHeader, usage: u32, rop: u32) -> i32;
        }
        "kernel32" {
            counter: QueryPerformanceCounter(value: *mut i64) -> i32;
            frequency: QueryPerformanceFrequency(value: *mut i64) -> i32;
            get_module_handle: GetModuleHandleW(name: *const u16) -> *mut c_void;
        }
    }

    #[cfg(all(cosmo, target_arch = "x86_64", not(windows)))]
    unsafe extern "win64" fn wnd_proc(hwnd: Hwnd, message: u32, w: usize, l: isize) -> isize {
        handle_message(hwnd, message, w, l)
    }

    #[cfg(not(all(cosmo, target_arch = "x86_64", not(windows))))]
    unsafe extern "system" fn wnd_proc(hwnd: Hwnd, message: u32, w: usize, l: isize) -> isize {
        handle_message(hwnd, message, w, l)
    }

    static API: OnceLock<Option<Api>> = OnceLock::new();
    pub(crate) struct PerformanceClock {
        counter: QueryPerformanceCounter,
        start: i64,
        frequency: i64,
    }

    impl PerformanceClock {
        pub(crate) fn start() -> Option<Self> {
            let api = API.get_or_init(load_api).as_ref()?;
            let mut frequency = 0;
            let mut start = 0;
            // LARGE_INTEGER has the layout of a signed 64-bit counter.
            unsafe {
                if (api.frequency)(&mut frequency) == 0
                    || frequency <= 0
                    || (api.counter)(&mut start) == 0
                {
                    return None;
                }
            }
            Some(Self {
                counter: api.counter,
                start,
                frequency,
            })
        }

        pub(crate) fn elapsed(&self) -> std::time::Duration {
            let mut now = 0;
            // QPC cannot fail on supported Windows versions with a valid out pointer.
            assert_ne!(unsafe { (self.counter)(&mut now) }, 0);
            let ticks = now.saturating_sub(self.start).max(0);
            std::time::Duration::from_secs_f64(ticks as f64 / self.frequency as f64)
        }
    }

    static CLASS: OnceLock<u16> = OnceLock::new();

    // The only keys are HWNDs allocated by the window manager. Their low
    // bits carry alignment and slot information. Mix the full word so the
    // bucket index and the high-bit fingerprint both vary.
    #[derive(Default)]
    struct HandleHash(u64);

    impl std::hash::Hasher for HandleHash {
        fn finish(&self) -> u64 {
            self.0
        }
        fn write_usize(&mut self, handle: usize) {
            self.0 = (handle as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            self.0 ^= self.0 >> 32;
        }
        fn write(&mut self, bytes: &[u8]) {
            for byte in bytes {
                self.write_usize((self.0 as usize).rotate_left(5) ^ usize::from(*byte));
            }
        }
    }

    type Queues = HashMap<Hwnd, Vec<Event>, std::hash::BuildHasherDefault<HandleHash>>;

    thread_local! {
        static QUEUES: RefCell<Queues> = const { RefCell::new(Queues::with_hasher(std::hash::BuildHasherDefault::new())) };
    }

    fn handle_message(hwnd: Hwnd, message: u32, w: usize, l: isize) -> isize {
        const WM_NCCREATE: u32 = 0x0081;
        const WM_NCDESTROY: u32 = 0x0082;
        // Creation sends messages before CreateWindowExW returns. NCDESTROY
        // also runs when creation fails after NCCREATE.
        QUEUES.with_borrow_mut(|queues| match message {
            WM_NCCREATE => {
                queues.insert(hwnd, Vec::new());
            }
            WM_NCDESTROY => {
                queues.remove(&hwnd);
            }
            _ => {
                if let Some(event) = translate(message, w, l)
                    && let Some(queue) = queues.get_mut(&hwnd)
                {
                    queue.push(event);
                }
            }
        });
        if message == msg::CLOSE {
            return 0;
        }
        // DefWindowProcW can synchronously reenter this callback.
        let Some(Some(api)) = API.get() else {
            return 0;
        };
        unsafe { (api.def_window_proc)(hwnd, message, w, l) }
    }

    pub struct Win32Window {
        api: &'static Api,
        hwnd: Hwnd,
        minimized: bool,
        width: u32,
        height: u32,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    pub fn open(options: WindowOptions<'_>) -> Result<Win32Window, Error> {
        if !crate::os::Os::current().is_windows() {
            return Err(Error::Unsupported);
        }
        let api = API
            .get_or_init(load_api)
            .as_ref()
            .ok_or(Error::Unsupported)?;
        let width = i32::try_from(options.width.max(1)).map_err(|_| Error::ConnectFailed)?;
        let height = i32::try_from(options.height.max(1)).map_err(|_| Error::ConnectFailed)?;
        let title = wide(options.title);
        // SAFETY: RegisterClassW copies the class name. The class and its
        // callback remain registered for the lifetime of the process.
        unsafe {
            let instance = (api.get_module_handle)(core::ptr::null());
            if instance.is_null() {
                return Err(Error::ConnectFailed);
            }
            let atom = *CLASS.get_or_init(|| {
                let class = wide("cosmo-window");
                let wc = WndClassW {
                    style: 0x0003, // CS_HREDRAW | CS_VREDRAW
                    wnd_proc,
                    cls_extra: 0,
                    wnd_extra: 0,
                    instance,
                    icon: core::ptr::null_mut(),
                    cursor: (api.load_cursor)(core::ptr::null_mut(), 32512usize as *const u16),
                    background: core::ptr::null_mut(),
                    menu_name: core::ptr::null(),
                    class_name: class.as_ptr(),
                };
                (api.register_class)(&wc)
            });
            if atom == 0 {
                return Err(Error::ConnectFailed);
            }
            const STYLE: u32 = 0x00CF_0000 | 0x1000_0000; // WS_OVERLAPPEDWINDOW | WS_VISIBLE
            const SPI_GETWORKAREA: u32 = 0x0030;
            let mut rect = Rect {
                right: width,
                bottom: height,
                ..Rect::default()
            };
            let mut work = Rect::default();
            if (api.adjust_window_rect)(&mut rect, STYLE, 0, 0) == 0
                || (api.system_parameters)(SPI_GETWORKAREA, 0, (&raw mut work).cast(), 0) == 0
            {
                return Err(Error::ConnectFailed);
            }
            let outer_w = rect
                .right
                .checked_sub(rect.left)
                .filter(|w| *w >= width)
                .ok_or(Error::ConnectFailed)?;
            let outer_h = rect
                .bottom
                .checked_sub(rect.top)
                .filter(|h| *h >= height)
                .ok_or(Error::ConnectFailed)?;
            let hwnd = (api.create_window)(
                0,
                usize::from(atom) as *const u16, // MAKEINTATOM
                title.as_ptr(),
                STYLE,
                work.left + (work.right - work.left - outer_w).max(0) / 2,
                work.top + (work.bottom - work.top - outer_h).max(0) / 2,
                outer_w,
                outer_h,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                instance,
                core::ptr::null_mut(),
            );
            if hwnd.is_null() {
                return Err(Error::ConnectFailed);
            }
            Ok(Win32Window {
                api,
                hwnd,
                minimized: false,
                width: width as u32,
                height: height as u32,
            })
        }
    }

    #[cfg(all(cosmo, feature = "vulkan"))]
    impl Win32Window {
        pub(crate) fn handles(&self) -> (Hwnd, Hwnd) {
            (
                unsafe { (self.api.get_module_handle)(core::ptr::null()) },
                self.hwnd,
            )
        }
    }

    impl Window for Win32Window {
        fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        fn present(&mut self, frame: &Framebuffer<'_>) -> Result<(), Error> {
            let (w, h) = (self.width.min(frame.width), self.height.min(frame.height));
            if w == 0 || h == 0 {
                return Ok(());
            }
            let bits = dib_pixels(frame.pixels, w, h, frame.stride).ok_or(Error::ConnectFailed)?;
            let info = BitmapInfoHeader {
                size: core::mem::size_of::<BitmapInfoHeader>() as u32,
                width: w as i32,
                height: -(h as i32),
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels: 0,
                y_pels: 0,
                clr_used: 0,
                clr_important: 0,
            };
            // SAFETY: hwnd/dc/bits/info are valid for the call.
            unsafe {
                let dc = (self.api.get_dc)(self.hwnd);
                if dc.is_null() {
                    return Err(Error::Closed);
                }
                let copied = (self.api.stretch_dibits)(
                    dc,
                    0,
                    0,
                    w as i32,
                    h as i32,
                    0,
                    0,
                    w as i32,
                    h as i32,
                    bits.as_ptr().cast(),
                    &info,
                    0,
                    0x00CC_0020, // SRCCOPY
                );
                let released = (self.api.release_dc)(self.hwnd, dc);
                // A fully clipped window can copy zero lines.
                if copied == -1 || released == 0 {
                    return Err(Error::Closed);
                }
            }
            Ok(())
        }

        fn suspended(&self) -> bool {
            self.minimized
        }

        fn wait(&mut self) -> Result<(), Error> {
            let ready = QUEUES
                .with_borrow(|queues| queues.get(&self.hwnd).map(|q| !q.is_empty()))
                .ok_or(Error::Closed)?;
            if !ready {
                const QS_ALLINPUT: u32 = 0x1cff;
                const MWMO_INPUTAVAILABLE: u32 = 4;
                // Include messages that were observed but not removed by
                // another message pump on this thread.
                let result = unsafe {
                    (self.api.wait_message)(
                        0,
                        core::ptr::null(),
                        u32::MAX,
                        QS_ALLINPUT,
                        MWMO_INPUTAVAILABLE,
                    )
                };
                if result == u32::MAX {
                    return Err(Error::Closed);
                }
            }
            Ok(())
        }

        fn poll(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error> {
            // SAFETY: msg is a valid out-pointer; hwnd is ours.
            unsafe {
                let mut m = Msg {
                    hwnd: core::ptr::null_mut(),
                    message: 0,
                    wparam: 0,
                    lparam: 0,
                    time: 0,
                    pt_x: 0,
                    pt_y: 0,
                    private: 0,
                };
                while (self.api.peek_message)(&mut m, core::ptr::null_mut(), 0, 0, 1) != 0 {
                    const WM_QUIT: u32 = 0x0012;
                    if m.message == WM_QUIT {
                        QUEUES.with_borrow_mut(|queues| {
                            for queue in queues.values_mut() {
                                queue.push(Event::Close);
                            }
                        });
                        break;
                    }
                    (self.api.translate_message)(&m);
                    (self.api.dispatch_message)(&m);
                }
            }
            let mut events = QUEUES
                .with_borrow_mut(|queues| {
                    queues.get_mut(&self.hwnd).map(|q| {
                        if q.is_empty() {
                            Vec::new()
                        } else {
                            core::mem::take(q)
                        }
                    })
                })
                .ok_or(Error::Closed)?;
            let delivered = events.len();
            if delivered == 0 {
                return Ok(0);
            }
            for ev in events.drain(..) {
                if let Event::Resize { width, height } = ev {
                    self.minimized = width == 0 || height == 0;
                    if !self.minimized {
                        self.width = width;
                        self.height = height;
                    }
                }
                sink(ev);
            }
            // A sink may synchronously dispatch more messages. Recycle the
            // allocation only when no new events arrived during delivery.
            QUEUES.with_borrow_mut(|queues| {
                if let Some(queue) = queues.get_mut(&self.hwnd)
                    && queue.is_empty()
                    && queue.capacity() < events.capacity()
                {
                    *queue = events;
                }
            });
            Ok(delivered)
        }
    }

    impl Drop for Win32Window {
        fn drop(&mut self) {
            // SAFETY: hwnd was created by us and not yet destroyed.
            unsafe { (self.api.destroy_window)(self.hwnd) };
        }
    }
}

#[cfg(all(feature = "std", any(windows, cosmo)))]
pub(crate) use imp::PerformanceClock;
#[cfg(all(feature = "std", any(windows, cosmo)))]
pub use imp::Win32Window;

#[cfg(all(feature = "std", any(windows, cosmo)))]
pub fn open(options: WindowOptions<'_>) -> Result<Win32Window, Error> {
    imp::open(options)
}

#[cfg(not(all(feature = "std", any(windows, cosmo))))]
pub struct Win32Window;

#[cfg(not(all(feature = "std", any(windows, cosmo))))]
impl Window for Win32Window {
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

#[cfg(not(all(feature = "std", any(windows, cosmo))))]
pub fn open(_options: WindowOptions<'_>) -> Result<Win32Window, Error> {
    Err(Error::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "std")]
    #[test]
    fn dib_checks_the_last_row_and_skips_padding() {
        let pixels = [1, 2, 0, 3, 4];
        let tight = dib_pixels(&pixels, 2, 2, 2).unwrap();
        assert_eq!(tight.as_ptr(), pixels.as_ptr());
        assert_eq!(&*dib_pixels(&pixels, 2, 2, 3).unwrap(), &[1, 2, 3, 4]);
        assert!(dib_pixels(&pixels[..4], 2, 2, 3).is_none());
        assert!(dib_pixels(&pixels, 2, 2, 1).is_none());
        assert!(dib_pixels(&pixels, 1, u32::MAX, u32::MAX).is_none());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a Windows desktop"]
    fn windows_keep_separate_event_queues() {
        let mut first = open(WindowOptions::default()).unwrap();
        let mut second = open(WindowOptions::default()).unwrap();
        first.poll(&mut |_| {}).unwrap();
        drop(first);

        let mut resized = false;
        second
            .poll(&mut |event| {
                assert_ne!(event, Event::Close);
                resized |= matches!(event, Event::Resize { .. });
            })
            .unwrap();
        assert!(resized);
        assert_eq!(second.size(), (960, 600));
    }

    #[test]
    fn translate_size_and_key() {
        let lparam = (600isize << 16) | 960;
        assert_eq!(
            translate(msg::SIZE, 1, lparam),
            Some(Event::Resize {
                width: 0,
                height: 0
            })
        );
        assert_eq!(
            translate(msg::SIZE, 0, lparam),
            Some(Event::Resize {
                width: 960,
                height: 600
            })
        );
        let lparam = 38isize << 16;
        assert_eq!(
            translate(msg::KEYDOWN, 0x41, lparam),
            Some(Event::Key {
                code: 38,
                pressed: true
            })
        );
    }

    #[test]
    fn translate_wheel_and_close() {
        assert_eq!(
            translate(msg::MOUSEWHEEL, 120usize << 16, 0),
            Some(Event::Scroll { dx: 0, dy: -1 })
        );
        assert_eq!(translate(msg::CLOSE, 0, 0), Some(Event::Close));
    }
}
