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

#[cfg(all(feature = "std", any(windows, cosmo)))]
mod imp {
    use super::*;
    use core::ffi::c_void;
    use std::cell::RefCell;

    type Hwnd = *mut c_void;
    type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

    #[repr(C)]
    struct WndClassW {
        style: u32,
        wnd_proc: Option<WndProc>,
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

    /// Function table: linked symbols natively, `cosmo_dlsym` in an APE.
    struct Api {
        register_class: unsafe extern "system" fn(*const WndClassW) -> u16,
        create_window: unsafe extern "system" fn(
            u32,
            *const u16,
            *const u16,
            u32,
            i32,
            i32,
            i32,
            i32,
            Hwnd,
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) -> Hwnd,
        def_window_proc: unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize,
        peek_message: unsafe extern "system" fn(*mut Msg, Hwnd, u32, u32, u32) -> i32,
        translate_message: unsafe extern "system" fn(*const Msg) -> i32,
        dispatch_message: unsafe extern "system" fn(*const Msg) -> isize,
        get_dc: unsafe extern "system" fn(Hwnd) -> *mut c_void,
        release_dc: unsafe extern "system" fn(Hwnd, *mut c_void) -> i32,
        stretch_dibits: unsafe extern "system" fn(
            *mut c_void,
            i32,
            i32,
            i32,
            i32,
            i32,
            i32,
            i32,
            i32,
            *const c_void,
            *const BitmapInfoHeader,
            u32,
            u32,
        ) -> i32,
        destroy_window: unsafe extern "system" fn(Hwnd) -> i32,
        get_module_handle: unsafe extern "system" fn(*const u16) -> *mut c_void,
        load_cursor: unsafe extern "system" fn(*mut c_void, *const u16) -> *mut c_void,
    }

    #[cfg(windows)]
    fn load_api() -> Option<Api> {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn RegisterClassW(c: *const WndClassW) -> u16;
            fn CreateWindowExW(
                ex: u32,
                class: *const u16,
                title: *const u16,
                style: u32,
                x: i32,
                y: i32,
                w: i32,
                h: i32,
                parent: Hwnd,
                menu: *mut c_void,
                inst: *mut c_void,
                param: *mut c_void,
            ) -> Hwnd;
            fn DefWindowProcW(h: Hwnd, m: u32, w: usize, l: isize) -> isize;
            fn PeekMessageW(m: *mut Msg, h: Hwnd, min: u32, max: u32, remove: u32) -> i32;
            fn TranslateMessage(m: *const Msg) -> i32;
            fn DispatchMessageW(m: *const Msg) -> isize;
            fn GetDC(h: Hwnd) -> *mut c_void;
            fn ReleaseDC(h: Hwnd, dc: *mut c_void) -> i32;
            fn DestroyWindow(h: Hwnd) -> i32;
            fn LoadCursorW(inst: *mut c_void, name: *const u16) -> *mut c_void;
        }
        #[link(name = "gdi32")]
        unsafe extern "system" {
            fn StretchDIBits(
                dc: *mut c_void,
                dx: i32,
                dy: i32,
                dw: i32,
                dh: i32,
                sx: i32,
                sy: i32,
                sw: i32,
                sh: i32,
                bits: *const c_void,
                info: *const BitmapInfoHeader,
                usage: u32,
                rop: u32,
            ) -> i32;
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        }
        Some(Api {
            register_class: RegisterClassW,
            create_window: CreateWindowExW,
            def_window_proc: DefWindowProcW,
            peek_message: PeekMessageW,
            translate_message: TranslateMessage,
            dispatch_message: DispatchMessageW,
            get_dc: GetDC,
            release_dc: ReleaseDC,
            stretch_dibits: StretchDIBits,
            destroy_window: DestroyWindow,
            get_module_handle: GetModuleHandleW,
            load_cursor: LoadCursorW,
        })
    }

    #[cfg(all(cosmo, not(windows)))]
    fn load_api() -> Option<Api> {
        let user32 = crate::sys::dlopen(c"user32.dll");
        let gdi32 = crate::sys::dlopen(c"gdi32.dll");
        let kernel32 = crate::sys::dlopen(c"kernel32.dll");
        if user32.is_null() || gdi32.is_null() || kernel32.is_null() {
            return None;
        }
        macro_rules! sym {
            ($lib:expr, $name:literal) => {{
                // SAFETY: signatures in Api match the Win32 declarations.
                let p = unsafe { crate::sys::dlsym($lib, $name) };
                if p.is_null() {
                    return None;
                }
                unsafe { core::mem::transmute_copy(&p) }
            }};
        }
        Some(Api {
            register_class: sym!(user32, c"RegisterClassW"),
            create_window: sym!(user32, c"CreateWindowExW"),
            def_window_proc: sym!(user32, c"DefWindowProcW"),
            peek_message: sym!(user32, c"PeekMessageW"),
            translate_message: sym!(user32, c"TranslateMessage"),
            dispatch_message: sym!(user32, c"DispatchMessageW"),
            get_dc: sym!(user32, c"GetDC"),
            release_dc: sym!(user32, c"ReleaseDC"),
            stretch_dibits: sym!(gdi32, c"StretchDIBits"),
            destroy_window: sym!(user32, c"DestroyWindow"),
            get_module_handle: sym!(kernel32, c"GetModuleHandleW"),
            load_cursor: sym!(user32, c"LoadCursorW"),
        })
    }

    thread_local! {
        static QUEUE: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
        static DEF_PROC: RefCell<Option<unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize>> =
            const { RefCell::new(None) };
    }

    unsafe extern "system" fn wnd_proc(hwnd: Hwnd, message: u32, w: usize, l: isize) -> isize {
        if let Some(ev) = translate(message, w, l) {
            QUEUE.with(|q| q.borrow_mut().push(ev));
        }
        if message == msg::CLOSE {
            return 0; // keep the window; the app decides on Event::Close
        }
        let def = DEF_PROC.with(|d| *d.borrow());
        match def {
            // SAFETY: def is DefWindowProcW from the loaded Api table.
            Some(f) => unsafe { f(hwnd, message, w, l) },
            None => 0,
        }
    }

    pub struct Win32Window {
        api: Api,
        hwnd: Hwnd,
        width: u32,
        height: u32,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    pub fn open(options: WindowOptions<'_>) -> Result<Win32Window, Error> {
        let api = load_api().ok_or(Error::Unsupported)?;
        DEF_PROC.with(|d| *d.borrow_mut() = Some(api.def_window_proc));
        let class = wide("cosmo-window");
        let title = wide(options.title);
        // SAFETY: all pointers are valid for the calls; class/title are
        // NUL-terminated UTF-16 kept alive across creation.
        unsafe {
            let instance = (api.get_module_handle)(core::ptr::null());
            let wc = WndClassW {
                style: 0x0003, // CS_HREDRAW | CS_VREDRAW
                wnd_proc: Some(wnd_proc),
                cls_extra: 0,
                wnd_extra: 0,
                instance,
                icon: core::ptr::null_mut(),
                cursor: (api.load_cursor)(core::ptr::null_mut(), 32512usize as *const u16),
                background: core::ptr::null_mut(),
                menu_name: core::ptr::null(),
                class_name: class.as_ptr(),
            };
            (api.register_class)(&wc);
            let hwnd = (api.create_window)(
                0,
                class.as_ptr(),
                title.as_ptr(),
                0x00CF_0000 | 0x1000_0000, // WS_OVERLAPPEDWINDOW | WS_VISIBLE
                i32::MIN,                  // CW_USEDEFAULT
                i32::MIN,
                options.width.max(1) as i32,
                options.height.max(1) as i32,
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
                width: options.width.max(1),
                height: options.height.max(1),
            })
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
            // Repack to tight BGRA rows for StretchDIBits (top-down).
            let mut bits = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h as usize {
                let start = y * frame.stride as usize;
                for x in 0..w as usize {
                    let px = frame.pixels.get(start + x).copied().unwrap_or(0);
                    bits.extend_from_slice(&[
                        px as u8,
                        (px >> 8) as u8,
                        (px >> 16) as u8,
                        (px >> 24) as u8,
                    ]);
                }
            }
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
                (self.api.stretch_dibits)(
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
                (self.api.release_dc)(self.hwnd, dc);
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
                    (self.api.translate_message)(&m);
                    (self.api.dispatch_message)(&m);
                }
            }
            let events: Vec<Event> = QUEUE.with(|q| core::mem::take(&mut *q.borrow_mut()));
            let mut delivered = 0;
            for ev in events {
                if let Event::Resize { width, height } = ev
                    && width > 0
                    && height > 0
                {
                    self.width = width;
                    self.height = height;
                }
                sink(ev);
                delivered += 1;
            }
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

    #[test]
    fn translate_size_and_key() {
        let lparam = (600isize << 16) | 960;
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
