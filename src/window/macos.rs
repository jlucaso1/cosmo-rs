//! macOS backend: AppKit through the Objective-C runtime.
//!
//! Inside an APE the runtime and AppKit are loaded with `cosmo_dlopen`;
//! in a native macOS build they are linked directly. Either way the same
//! function-pointer table drives `objc_msgSend`, so there is one code
//! path and no Objective-C source anywhere.
//!
//! Present copies the framebuffer into an `NSBitmapImageRep` shown by an
//! `NSImageView`. Events are pulled from `NSApplication`'s queue and
//! translated; the translation and keycode table are pure and unit-tested
//! on every platform.

use super::{Error, Event, Framebuffer, Window, WindowOptions};

/// NSEvent types we translate.
pub mod event_type {
    pub const LEFT_MOUSE_DOWN: u64 = 1;
    pub const LEFT_MOUSE_UP: u64 = 2;
    pub const RIGHT_MOUSE_DOWN: u64 = 3;
    pub const RIGHT_MOUSE_UP: u64 = 4;
    pub const MOUSE_MOVED: u64 = 5;
    pub const KEY_DOWN: u64 = 10;
    pub const KEY_UP: u64 = 11;
    pub const FLAGS_CHANGED: u64 = 12;
    pub const SCROLL_WHEEL: u64 = 22;
    pub const OTHER_MOUSE_DOWN: u64 = 25;
    pub const OTHER_MOUSE_UP: u64 = 26;
}

/// Map a macOS virtual keycode to the evdev-style numbering the other
/// backends report. Unknown keys pass through offset so they stay unique.
pub fn keycode(mac: u16) -> u32 {
    // ANSI layout subset; values are evdev KEY_* codes.
    match mac {
        0x00 => 30,  // A
        0x01 => 31,  // S
        0x02 => 32,  // D
        0x03 => 33,  // F
        0x04 => 35,  // H
        0x05 => 34,  // G
        0x06 => 44,  // Z
        0x07 => 45,  // X
        0x08 => 46,  // C
        0x09 => 47,  // V
        0x0B => 48,  // B
        0x0C => 16,  // Q
        0x0D => 17,  // W
        0x0E => 18,  // E
        0x0F => 19,  // R
        0x10 => 21,  // Y
        0x11 => 20,  // T
        0x12 => 2,   // 1
        0x13 => 3,   // 2
        0x14 => 4,   // 3
        0x15 => 5,   // 4
        0x16 => 7,   // 6
        0x17 => 6,   // 5
        0x18 => 13,  // =
        0x19 => 10,  // 9
        0x1A => 8,   // 7
        0x1B => 12,  // -
        0x1C => 9,   // 8
        0x1D => 11,  // 0
        0x1E => 27,  // ]
        0x1F => 24,  // O
        0x20 => 22,  // U
        0x21 => 26,  // [
        0x22 => 23,  // I
        0x23 => 25,  // P
        0x24 => 28,  // Return
        0x25 => 38,  // L
        0x26 => 36,  // J
        0x27 => 40,  // '
        0x28 => 37,  // K
        0x29 => 39,  // ;
        0x2A => 43,  // backslash
        0x2B => 51,  // ,
        0x2C => 53,  // /
        0x2D => 49,  // N
        0x2E => 50,  // M
        0x2F => 52,  // .
        0x30 => 15,  // Tab
        0x31 => 57,  // Space
        0x32 => 41,  // `
        0x33 => 14,  // Delete (backspace)
        0x35 => 1,   // Escape
        0x7B => 105, // Left
        0x7C => 106, // Right
        0x7D => 108, // Down
        0x7E => 103, // Up
        _ => 0x1000 + mac as u32,
    }
}

/// Translate one NSEvent's extracted fields to a normalized event. Pure.
/// Coordinates are window-local with a top-left origin (the caller flips
/// AppKit's bottom-left origin).
pub fn translate(kind: u64, key_code: u16, x: i32, y: i32, scroll_dy: i32) -> Option<Event> {
    read_event(kind, || key_code, || (x, y), || scroll_dy)
}

fn read_event(
    kind: u64,
    key: impl FnOnce() -> u16,
    location: impl FnOnce() -> (i32, i32),
    delta: impl FnOnce() -> i32,
) -> Option<Event> {
    use event_type::*;
    let event = match kind {
        KEY_DOWN | KEY_UP => Event::Key {
            code: keycode(key()),
            pressed: kind == KEY_DOWN,
        },
        MOUSE_MOVED => {
            let (x, y) = location();
            Event::PointerMotion { x, y }
        }
        LEFT_MOUSE_DOWN | LEFT_MOUSE_UP | OTHER_MOUSE_DOWN | OTHER_MOUSE_UP | RIGHT_MOUSE_DOWN
        | RIGHT_MOUSE_UP => {
            let (x, y) = location();
            Event::PointerButton {
                button: match kind {
                    LEFT_MOUSE_DOWN | LEFT_MOUSE_UP => 1,
                    OTHER_MOUSE_DOWN | OTHER_MOUSE_UP => 2,
                    _ => 3,
                },
                pressed: matches!(kind, LEFT_MOUSE_DOWN | OTHER_MOUSE_DOWN | RIGHT_MOUSE_DOWN),
                x,
                y,
            }
        }
        SCROLL_WHEEL => Event::Scroll { dx: 0, dy: delta() },
        _ => return None,
    };
    Some(event)
}

#[cfg(any(test, all(feature = "std", any(target_os = "macos", cosmo))))]
fn scaled_size((w, h): (u32, u32), factor: f64) -> (u32, u32) {
    let scale = |n| ((f64::from(n) * factor).round() as u32).max(1);
    (scale(w), scale(h))
}

#[cfg(any(test, all(feature = "std", any(target_os = "macos", cosmo))))]
fn display_scale(points: (f64, f64), pixels: (usize, usize), fallback: f64) -> f64 {
    // Compare the long edges so rotation and integer rounding of the
    // shorter edge do not skew the initial size.
    if !points.0.is_finite()
        || !points.1.is_finite()
        || points.0.min(points.1) <= 0.0
        || pixels.0.min(pixels.1) == 0
    {
        return fallback;
    }
    pixels.0.max(pixels.1) as f64 / points.0.max(points.1)
}

#[cfg(any(test, all(feature = "std", any(target_os = "macos", cosmo))))]
fn pointer_pixels(x: f64, y: f64, height: u32, scale: f64) -> (i32, i32) {
    (
        (x * scale).floor() as i32,
        ((f64::from(height) - y) * scale).floor() as i32,
    )
}

#[cfg(any(test, all(feature = "std", any(target_os = "macos", cosmo))))]
fn copy_rgba(dst: &mut [u32], src: &[u32]) {
    for (out, pixel) in dst.iter_mut().zip(src) {
        let [a, r, g, b] = pixel.to_be_bytes();
        *out = u32::from_ne_bytes([r, g, b, a]);
    }
}

#[cfg(all(feature = "std", any(target_os = "macos", cosmo)))]
mod imp {
    use super::*;
    use core::ffi::c_void;

    // Darwin defines BOOL as C bool on arm64 and signed char on Intel.
    #[cfg(target_arch = "aarch64")]
    type ObjBool = bool;
    #[cfg(not(target_arch = "aarch64"))]
    type ObjBool = i8;
    const YES: ObjBool = true as ObjBool;
    const NO: ObjBool = false as ObjBool;

    type Id = *mut c_void;
    type Sel = *mut c_void;
    type Class = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        origin: Point,
        size: Size,
    }

    /// Objective-C runtime entry points: linked natively, `cosmo_dlsym`
    /// inside an APE. `msg_send` is transmuted per call signature, which
    /// is how the runtime is meant to be used from C-like languages.
    struct Runtime {
        get_class: unsafe extern "C" fn(*const u8) -> Class,
        sel: unsafe extern "C" fn(*const u8) -> Sel,
        msg_send: *mut c_void,
        #[cfg(target_arch = "x86_64")]
        msg_stret: *mut c_void,
        pool_push: unsafe extern "C" fn() -> Id,
        pool_pop: unsafe extern "C" fn(Id),
    }

    #[cfg(target_os = "macos")]
    fn load_runtime() -> Option<Runtime> {
        #[link(name = "objc")]
        unsafe extern "C" {
            fn objc_getClass(name: *const u8) -> Class;
            fn sel_registerName(name: *const u8) -> Sel;
            fn objc_msgSend();
            #[cfg(target_arch = "x86_64")]
            fn objc_msgSend_stret();
            fn objc_autoreleasePoolPush() -> Id;
            fn objc_autoreleasePoolPop(pool: Id);
        }
        // Force AppKit to load so its classes register.
        #[link(name = "AppKit", kind = "framework")]
        unsafe extern "C" {
            static NSApp: Id;
        }
        let _ = unsafe { NSApp };
        Some(Runtime {
            get_class: objc_getClass,
            sel: sel_registerName,
            msg_send: objc_msgSend as *mut c_void,
            #[cfg(target_arch = "x86_64")]
            msg_stret: objc_msgSend_stret as *mut c_void,
            pool_push: objc_autoreleasePoolPush,
            pool_pop: objc_autoreleasePoolPop,
        })
    }

    #[cfg(all(cosmo, not(target_os = "macos")))]
    fn load_runtime() -> Option<Runtime> {
        let objc = crate::sys::dlopen(c"/usr/lib/libobjc.A.dylib");
        let appkit = crate::sys::dlopen(c"/System/Library/Frameworks/AppKit.framework/AppKit");
        if objc.is_null() || appkit.is_null() {
            return None;
        }
        // SAFETY: signatures match the Objective-C runtime declarations.
        unsafe {
            let get_class = crate::sys::dlsym(objc, c"objc_getClass");
            let sel = crate::sys::dlsym(objc, c"sel_registerName");
            let msg_send = crate::sys::dlsym(objc, c"objc_msgSend");
            if get_class.is_null() || sel.is_null() || msg_send.is_null() {
                return None;
            }
            let push = crate::sys::dlsym(objc, c"objc_autoreleasePoolPush");
            let pop = crate::sys::dlsym(objc, c"objc_autoreleasePoolPop");
            if push.is_null() || pop.is_null() {
                return None;
            }
            #[cfg(target_arch = "x86_64")]
            let msg_stret = crate::sys::dlsym(objc, c"objc_msgSend_stret");
            #[cfg(target_arch = "x86_64")]
            if msg_stret.is_null() {
                return None;
            }
            Some(Runtime {
                get_class: core::mem::transmute_copy(&get_class),
                sel: core::mem::transmute_copy(&sel),
                msg_send,
                #[cfg(target_arch = "x86_64")]
                msg_stret,
                pool_push: core::mem::transmute_copy(&push),
                pool_pop: core::mem::transmute_copy(&pop),
            })
        }
    }

    struct Pool {
        token: Id,
        pop: unsafe extern "C" fn(Id),
    }
    impl Drop for Pool {
        fn drop(&mut self) {
            unsafe { (self.pop)(self.token) }
        }
    }

    impl Runtime {
        fn pool(&self) -> Pool {
            Pool {
                token: unsafe { (self.pool_push)() },
                pop: self.pool_pop,
            }
        }
        fn msg_void(&self, recv: Id, sel: &core::ffi::CStr) {
            unsafe { self.send::<unsafe extern "C" fn(Id, Sel)>()(recv, self.sel(sel)) }
        }
        fn class(&self, name: &core::ffi::CStr) -> Class {
            // SAFETY: name is NUL-terminated; unknown class returns null.
            unsafe { (self.get_class)(name.as_ptr().cast()) }
        }
        fn sel(&self, name: &core::ffi::CStr) -> Sel {
            // SAFETY: name is NUL-terminated.
            unsafe { (self.sel)(name.as_ptr().cast()) }
        }
        /// `objc_msgSend` with a caller-chosen signature.
        ///
        /// # Safety
        /// `F` must be the exact signature of the method being invoked.
        unsafe fn send<F>(&self) -> F {
            // SAFETY: forwarded contract; msg_send is objc_msgSend.
            unsafe { core::mem::transmute_copy(&self.msg_send) }
        }
        fn msg_id(&self, recv: Id, sel: &core::ffi::CStr) -> Id {
            type F = unsafe extern "C" fn(Id, Sel) -> Id;
            // SAFETY: methods called through here return an object.
            unsafe { self.send::<F>()(recv, self.sel(sel)) }
        }
        fn msg_void_id(&self, recv: Id, sel: &core::ffi::CStr, arg: Id) {
            type F = unsafe extern "C" fn(Id, Sel, Id);
            // SAFETY: methods called through here take one object.
            unsafe { self.send::<F>()(recv, self.sel(sel), arg) }
        }
        fn msg_void_i64(&self, recv: Id, sel: &core::ffi::CStr, arg: i64) {
            type F = unsafe extern "C" fn(Id, Sel, i64);
            // SAFETY: methods called through here take one integer.
            unsafe { self.send::<F>()(recv, self.sel(sel), arg) }
        }
        fn msg_bool(&self, recv: Id, sel: &core::ffi::CStr) -> bool {
            type F = unsafe extern "C" fn(Id, Sel) -> ObjBool;
            // SAFETY: methods called through here return BOOL.
            unsafe { self.send::<F>()(recv, self.sel(sel)) != NO }
        }
        fn nsstring(&self, s: &str) -> Id {
            let cls = self.class(c"NSString");
            type F = unsafe extern "C" fn(Id, Sel, *const u8, usize, usize) -> Id;
            // SAFETY: initWithBytes:length:encoding: (UTF-8 = 4) on an
            // allocated NSString; bytes are valid for the call.
            unsafe {
                let alloc = self.msg_id(cls, c"alloc");
                self.send::<F>()(
                    alloc,
                    self.sel(c"initWithBytes:length:encoding:"),
                    s.as_ptr(),
                    s.len(),
                    4,
                )
            }
        }
    }

    impl Runtime {
        fn frame(&self, object: Id) -> Rect {
            type Frame = unsafe extern "C" fn(Id, Sel) -> Rect;
            // NSRect uses a hidden structure return pointer on x86-64.
            #[cfg(target_arch = "x86_64")]
            let frame: Frame = unsafe { core::mem::transmute(self.msg_stret) };
            #[cfg(not(target_arch = "x86_64"))]
            let frame: Frame = unsafe { self.send() };
            unsafe { frame(object, self.sel(c"frame")) }
        }

        fn backing_scale(&self, object: Id) -> f64 {
            type Scale = unsafe extern "C" fn(Id, Sel) -> f64;
            let scale = unsafe { self.send::<Scale>()(object, self.sel(c"backingScaleFactor")) };
            if scale.is_finite() && scale > 0. {
                scale
            } else {
                1.
            }
        }

        fn initial_scale(&self) -> f64 {
            let screen = self.msg_id(self.class(c"NSScreen"), c"mainScreen");
            if screen.is_null() {
                return 1.;
            }
            let fallback = self.backing_scale(screen);
            let description = self.msg_id(screen, c"deviceDescription");
            let key = self.nsstring("NSScreenNumber");
            if key.is_null() {
                return fallback;
            }
            // NSScreenNumber is the CGDirectDisplayID of this screen.
            let display = unsafe {
                let number = self.send::<unsafe extern "C" fn(Id, Sel, Id) -> Id>()(
                    description,
                    self.sel(c"objectForKey:"),
                    key,
                );
                self.msg_void(key, c"release");
                self.send::<unsafe extern "C" fn(Id, Sel) -> u32>()(
                    number,
                    self.sel(c"unsignedIntValue"),
                )
            };
            if display == 0 {
                return fallback;
            }
            let Some(pixels) = mode_pixels(display) else {
                return fallback;
            };
            let size = self.frame(screen).size;
            display_scale((size.width, size.height), pixels, fallback)
        }
    }

    // The compositor's pixel-to-point ratio can differ from the backing
    // store scale. Only the initial window placement needs the display mode.
    fn mode_pixels(display: u32) -> Option<(usize, usize)> {
        #[cfg(target_os = "macos")]
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGDisplayCopyDisplayMode(display: u32) -> Id;
            fn CGDisplayModeGetPixelWidth(mode: Id) -> usize;
            fn CGDisplayModeGetPixelHeight(mode: Id) -> usize;
            fn CGDisplayModeRelease(mode: Id);
        }
        #[cfg(target_os = "macos")]
        let (copy, width, height, release) = (
            CGDisplayCopyDisplayMode,
            CGDisplayModeGetPixelWidth,
            CGDisplayModeGetPixelHeight,
            CGDisplayModeRelease,
        );
        #[cfg(cosmo)]
        let library;
        #[cfg(cosmo)]
        let (copy, width, height, release) = {
            struct Library(Id);
            impl Drop for Library {
                fn drop(&mut self) {
                    unsafe {
                        crate::sys::cosmo_dlclose(self.0);
                    }
                }
            }
            let lib = crate::sys::dlopen(
                c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics",
            );
            if lib.is_null() {
                return None;
            }
            library = Library(lib);
            // Each signature matches the CoreGraphics declaration above.
            macro_rules! symbol {
                ($name:expr, $ty:ty) => {{
                    let raw = unsafe { crate::sys::dlsym(library.0, $name) };
                    if raw.is_null() {
                        return None;
                    }
                    unsafe { core::mem::transmute::<Id, $ty>(raw) }
                }};
            }
            type Dimension = unsafe extern "C" fn(Id) -> usize;
            (
                symbol!(c"CGDisplayCopyDisplayMode", unsafe extern "C" fn(u32) -> Id),
                symbol!(c"CGDisplayModeGetPixelWidth", Dimension),
                symbol!(c"CGDisplayModeGetPixelHeight", Dimension),
                symbol!(c"CGDisplayModeRelease", unsafe extern "C" fn(Id)),
            )
        };
        // SAFETY: The copied mode stays live through both queries.
        unsafe {
            let mode = copy(display);
            if mode.is_null() {
                return None;
            }
            let pixels = (width(mode), height(mode));
            release(mode);
            Some(pixels)
        }
    }

    #[cfg(feature = "metal")]
    mod metal {
        use super::*;
        use crate::window::gpu::Events;
        use core::ffi::CStr;

        /// An AppKit window with a view-owned CAMetalLayer on the main thread.
        pub struct MetalWindow {
            window: MacosWindow,
            layer: Id,
            #[cfg(cosmo)]
            libraries: [Id; 2],
        }

        /// Open on the main thread. The surface is exclusive to one renderer.
        pub fn open_metal(options: WindowOptions<'_>) -> Result<MetalWindow, Error> {
            if crate::os::Os::current() != crate::os::Os::MacOs {
                return Err(Error::Unsupported);
            }
            #[cfg(cosmo)]
            let libraries = {
                let handles = [
                    crate::sys::dlopen(c"/usr/lib/libobjc.A.dylib"),
                    crate::sys::dlopen(c"/System/Library/Frameworks/Metal.framework/Metal"),
                ];
                if handles.iter().any(|h| h.is_null()) {
                    return Err(Error::Unsupported);
                }
                handles
            };
            let window = open_view(options, View::Layer)?;
            let layer = window.metal_layer()?;
            Ok(MetalWindow {
                window,
                layer,
                #[cfg(cosmo)]
                libraries,
            })
        }

        impl MetalWindow {
            /// Borrow the CAMetalLayer. Drop its renderer before this window.
            pub fn layer(&self) -> Id {
                self.layer
            }

            /// Resolve process-lifetime Objective-C and Metal entry points.
            pub fn resolve(&self, name: &CStr) -> Id {
                #[cfg(cosmo)]
                for &library in &self.libraries {
                    let symbol = unsafe { crate::sys::dlsym(library, name) };
                    if !symbol.is_null() {
                        return symbol;
                    }
                }
                #[cfg(target_os = "macos")]
                {
                    #[link(name = "Metal", kind = "framework")]
                    unsafe extern "C" {
                        fn dlsym(handle: Id, name: *const core::ffi::c_char) -> Id;
                    }
                    // Darwin's RTLD_DEFAULT searches the linked frameworks.
                    unsafe { dlsym((-2isize) as Id, name.as_ptr()) }
                }
                #[cfg(not(target_os = "macos"))]
                core::ptr::null_mut()
            }
        }

        impl Events for MetalWindow {
            fn scale_factor(&self) -> f64 {
                self.window.scale
            }
            fn size(&self) -> (u32, u32) {
                Window::size(&self.window)
            }
            fn wait(&mut self) -> Result<(), Error> {
                Window::wait(&mut self.window)
            }
            fn suspended(&self) -> bool {
                Window::suspended(&self.window)
            }
            fn poll(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error> {
                Window::poll(&mut self.window, sink)
            }
        }
    }
    #[cfg(feature = "metal")]
    pub use metal::{MetalWindow, open_metal};

    struct Bitmap {
        size: (u32, u32),
        rep: Id,
    }

    pub struct MacosWindow {
        rt: Runtime,
        app: Id,
        window: Id,
        view: Id,
        mode: Id,
        bitmap: Option<Bitmap>,
        points: (u32, u32),
        scale: f64,
        close_sent: bool,
    }

    pub fn open(options: WindowOptions<'_>) -> Result<MacosWindow, Error> {
        open_view(options, View::Bitmap)
    }

    enum View {
        Bitmap,
        #[cfg(any(feature = "metal", all(cosmo, feature = "vulkan")))]
        Layer,
    }

    #[cfg(all(cosmo, feature = "vulkan"))]
    pub(crate) fn open_layer(options: WindowOptions<'_>) -> Result<MacosWindow, Error> {
        open_view(options, View::Layer)
    }

    fn open_view(options: WindowOptions<'_>, kind: View) -> Result<MacosWindow, Error> {
        let rt = load_runtime().ok_or(Error::Unsupported)?;
        let _pool = rt.pool();
        if !rt.msg_bool(rt.class(c"NSThread"), c"isMainThread") {
            return Err(Error::ConnectFailed);
        }
        let (w, h) = (options.width.max(1), options.height.max(1));
        // SAFETY: every send below matches the AppKit method signature;
        // objects are retained by the app/window hierarchy.
        unsafe {
            let app_cls = rt.class(c"NSApplication");
            if app_cls.is_null() {
                return Err(Error::ConnectFailed);
            }
            let app = rt.msg_id(app_cls, c"sharedApplication");
            type Policy = unsafe extern "C" fn(Id, Sel, i64) -> ObjBool;
            rt.send::<Policy>()(app, rt.sel(c"setActivationPolicy:"), 0);
            rt.msg_void(app, c"finishLaunching");

            let (class, (w, h)) = match kind {
                View::Bitmap => (
                    c"NSImageView",
                    scaled_size((w, h), rt.initial_scale().recip()),
                ),
                #[cfg(any(feature = "metal", all(cosmo, feature = "vulkan")))]
                View::Layer => (c"NSView", (w, h)),
            };
            let rect = Rect {
                origin: Point { x: 0.0, y: 0.0 },
                size: Size {
                    width: w as f64,
                    height: h as f64,
                },
            };
            let win_cls = rt.class(c"NSWindow");
            let window = rt.msg_id(win_cls, c"alloc");
            type InitWin = unsafe extern "C" fn(Id, Sel, Rect, u64, u64, ObjBool) -> Id;
            let window = rt.send::<InitWin>()(
                window,
                rt.sel(c"initWithContentRect:styleMask:backing:defer:"),
                rect,
                1 | 2 | 8, // titled | closable | resizable
                2,         // NSBackingStoreBuffered
                NO,
            );
            if window.is_null() {
                return Err(Error::ConnectFailed);
            }
            type SetBool = unsafe extern "C" fn(Id, Sel, ObjBool);
            rt.send::<SetBool>()(window, rt.sel(c"setReleasedWhenClosed:"), NO);
            let title = rt.nsstring(options.title);
            rt.msg_void_id(window, c"setTitle:", title);
            rt.msg_void(title, c"release");
            rt.send::<SetBool>()(window, rt.sel(c"setAcceptsMouseMovedEvents:"), YES);

            let view_cls = rt.class(class);
            let view = rt.msg_id(view_cls, c"alloc");
            type InitView = unsafe extern "C" fn(Id, Sel, Rect) -> Id;
            let view = rt.send::<InitView>()(view, rt.sel(c"initWithFrame:"), rect);
            if view.is_null() {
                rt.msg_void(window, c"release");
                return Err(Error::ConnectFailed);
            }
            if matches!(kind, View::Bitmap) {
                // NSImageScaleAxesIndependently maps the backing-sized bitmap to the view in points.
                rt.msg_void_i64(view, c"setImageScaling:", 1);
            }
            rt.msg_void_i64(view, c"setAutoresizingMask:", 2 | 16);
            rt.msg_void_id(window, c"setContentView:", view);
            rt.msg_void(view, c"release");
            rt.msg_void(window, c"center");
            rt.msg_void_id(window, c"orderFront:", core::ptr::null_mut());
            rt.msg_void(window, c"makeKeyWindow");
            rt.send::<SetBool>()(app, rt.sel(c"activateIgnoringOtherApps:"), YES);

            Ok(MacosWindow {
                mode: rt.nsstring("kCFRunLoopDefaultMode"),
                bitmap: None,
                scale: rt.backing_scale(window),
                rt,
                app,
                window,
                view,
                points: (w, h),
                close_sent: false,
            })
        }
    }

    impl MacosWindow {
        #[cfg(any(feature = "metal", all(cosmo, feature = "vulkan")))]
        pub(crate) fn metal_layer(&self) -> Result<Id, Error> {
            let _pool = self.rt.pool();
            #[cfg(target_os = "macos")]
            #[link(name = "QuartzCore", kind = "framework")]
            unsafe extern "C" {}
            #[cfg(cosmo)]
            if crate::sys::dlopen(c"/System/Library/Frameworks/QuartzCore.framework/QuartzCore")
                .is_null()
            {
                return Err(Error::Unsupported);
            }
            let layer = self.rt.msg_id(self.rt.class(c"CAMetalLayer"), c"layer");
            if layer.is_null() {
                return Err(Error::Unsupported);
            }
            self.rt.msg_void_id(self.view, c"setLayer:", layer);
            unsafe {
                self.rt.send::<unsafe extern "C" fn(Id, Sel, ObjBool)>()(
                    self.view,
                    self.rt.sel(c"setWantsLayer:"),
                    YES,
                );
            }
            if self.rt.msg_id(self.view, c"layer") != layer {
                return Err(Error::ConnectFailed);
            }
            Ok(layer)
        }

        fn create_bitmap(&mut self, w: u32, h: u32) -> Result<Id, Error> {
            unsafe {
                let rep_cls = self.rt.class(c"NSBitmapImageRep");
                let rep = self.rt.msg_id(rep_cls, c"alloc");
                type InitRep = unsafe extern "C" fn(
                    Id,
                    Sel,
                    *mut *mut u8,
                    i64,
                    i64,
                    i64,
                    i64,
                    ObjBool,
                    ObjBool,
                    Id,
                    usize,
                    i64,
                    i64,
                ) -> Id;
                let space = self.rt.nsstring("NSDeviceRGBColorSpace");
                let rep = self.rt.send::<InitRep>()(
                    rep,
                    self.rt.sel(
                        c"initWithBitmapDataPlanes:pixelsWide:pixelsHigh:bitsPerSample:samplesPerPixel:hasAlpha:isPlanar:colorSpaceName:bitmapFormat:bytesPerRow:bitsPerPixel:",
                    ),
                    core::ptr::null_mut(),
                    w as i64,
                    h as i64,
                    8,
                    4,
                    YES,
                    NO,
                    space,
                    0, // 8-bit RGBA samples in component order
                    i64::from(w)*4,
                    32,
                );
                self.rt.msg_void(space, c"release");
                if rep.is_null() {
                    return Err(Error::Closed);
                }
                let img_cls = self.rt.class(c"NSImage");
                let image = self.rt.msg_id(img_cls, c"alloc");
                type InitImg = unsafe extern "C" fn(Id, Sel, Size) -> Id;
                let image = self.rt.send::<InitImg>()(
                    image,
                    self.rt.sel(c"initWithSize:"),
                    Size {
                        width: w as f64,
                        height: h as f64,
                    },
                );
                if image.is_null() {
                    self.rt.msg_void(rep, c"release");
                    return Err(Error::Closed);
                }
                self.rt.msg_void_i64(image, c"setCacheMode:", 3); // NSImageCacheNever
                self.rt.msg_void_id(image, c"addRepresentation:", rep);
                self.rt.msg_void_id(self.view, c"setImage:", image);
                self.rt.msg_void(image, c"release");
                if let Some(old) = self.bitmap.replace(Bitmap { size: (w, h), rep }) {
                    self.rt.msg_void(old.rep, c"release");
                }
                Ok(rep)
            }
        }
    }

    impl Drop for MacosWindow {
        fn drop(&mut self) {
            let _pool = self.rt.pool();
            if let Some(bitmap) = self.bitmap.take() {
                self.rt.msg_void(bitmap.rep, c"release");
            }
            self.rt.msg_void(self.mode, c"release");
            if !self.close_sent {
                self.rt.msg_void(self.window, c"close");
            }
            self.rt.msg_void(self.window, c"release");
        }
    }

    impl MacosWindow {
        fn next_event(&self, until: Id, dequeue: ObjBool) -> Id {
            type NextEvent = unsafe extern "C" fn(Id, Sel, u64, Id, Id, ObjBool) -> Id;
            unsafe {
                self.rt.send::<NextEvent>()(
                    self.app,
                    self.rt
                        .sel(c"nextEventMatchingMask:untilDate:inMode:dequeue:"),
                    u64::MAX,
                    until,
                    self.mode,
                    dequeue,
                )
            }
        }
    }

    impl Window for MacosWindow {
        fn size(&self) -> (u32, u32) {
            scaled_size(self.points, self.scale)
        }

        fn present(&mut self, frame: &Framebuffer<'_>) -> Result<(), Error> {
            let (width, height) = self.size();
            let (w, h) = (width.min(frame.width), height.min(frame.height));
            if w == 0 || h == 0 {
                return Ok(());
            }
            let _pool = self.rt.pool();
            let rep = match &self.bitmap {
                Some(bitmap) if bitmap.size == (w, h) => bitmap.rep,
                _ => self.create_bitmap(w, h)?,
            };
            let len = (w as usize)
                .checked_mul(h as usize)
                .filter(|&n| n <= isize::MAX as usize / 4)
                .ok_or(Error::ConnectFailed)?;
            // The window retains the representation across redraws. Copy
            // before invalidating the view, on the owning AppKit thread.
            unsafe {
                type Data = unsafe extern "C" fn(Id, Sel) -> *mut u32;
                let ptr = self.rt.send::<Data>()(rep, self.rt.sel(c"bitmapData"));
                if ptr.is_null() || !ptr.is_aligned() {
                    return Err(Error::Closed);
                }
                let dst = std::slice::from_raw_parts_mut(ptr, len);
                let stride = frame.stride as usize;
                if stride < w as usize {
                    return Err(Error::ConnectFailed);
                }
                for (y, row) in dst.chunks_exact_mut(w as usize).enumerate() {
                    let start = y * stride;
                    copy_rgba(
                        row,
                        frame
                            .pixels
                            .get(start..start + w as usize)
                            .ok_or(Error::ConnectFailed)?,
                    );
                }
                type SetBool = unsafe extern "C" fn(Id, Sel, ObjBool);
                self.rt.send::<SetBool>()(self.view, self.rt.sel(c"setNeedsDisplay:"), YES);
                self.rt.msg_void(self.view, c"displayIfNeeded");
            }
            Ok(())
        }

        fn suspended(&self) -> bool {
            self.rt.msg_bool(self.window, c"isMiniaturized")
                || self.rt.msg_bool(self.app, c"isHidden")
        }

        fn wait(&mut self) -> Result<(), Error> {
            let _pool = self.rt.pool();
            let date = self.rt.msg_id(self.rt.class(c"NSDate"), c"distantFuture");
            self.next_event(date, NO);
            Ok(())
        }

        fn poll(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error> {
            let _pool = self.rt.pool();
            let mut delivered = 0;
            loop {
                let event = self.next_event(core::ptr::null_mut(), YES);
                if event.is_null() {
                    break;
                }
                type U64Fn = unsafe extern "C" fn(Id, Sel) -> u64;
                type U16Fn = unsafe extern "C" fn(Id, Sel) -> u16;
                type PointFn = unsafe extern "C" fn(Id, Sel) -> Point;
                type F64Fn = unsafe extern "C" fn(Id, Sel) -> f64;
                // AppKit raises an exception if keyCode is sent to a non-key event.
                let translated = unsafe {
                    read_event(
                        self.rt.send::<U64Fn>()(event, self.rt.sel(c"type")),
                        || self.rt.send::<U16Fn>()(event, self.rt.sel(c"keyCode")),
                        || {
                            let loc =
                                self.rt.send::<PointFn>()(event, self.rt.sel(c"locationInWindow"));
                            pointer_pixels(loc.x, loc.y, self.points.1, self.scale)
                        },
                        || self.rt.send::<F64Fn>()(event, self.rt.sel(c"scrollingDeltaY")) as i32,
                    )
                };
                if let Some(ev) = translated {
                    sink(ev);
                    delivered += 1;
                }
                self.rt.msg_void_id(self.app, c"sendEvent:", event);
            }
            // Close button: window hides itself (releasedWhenClosed = NO).
            if !self.close_sent && !self.suspended() && !self.rt.msg_bool(self.window, c"isVisible")
            {
                self.close_sent = true;
                sink(Event::Close);
                delivered += 1;
            }
            let before = self.size();
            let size = self.rt.frame(self.view).size;
            if size.width > 0. && size.height > 0. {
                self.points = (size.width.round() as u32, size.height.round() as u32);
                self.scale = self.rt.backing_scale(self.window);
                let (width, height) = self.size();
                if before != (width, height) {
                    sink(Event::Resize { width, height });
                    delivered += 1;
                }
            }
            Ok(delivered)
        }
    }
}

#[cfg(all(feature = "std", any(target_os = "macos", cosmo)))]
pub use imp::MacosWindow;
#[cfg(all(cosmo, feature = "vulkan"))]
pub(crate) use imp::open_layer;
#[cfg(all(feature = "metal", any(target_os = "macos", cosmo)))]
pub use imp::{MetalWindow, open_metal};

#[cfg(all(feature = "std", any(target_os = "macos", cosmo)))]
pub fn open(options: WindowOptions<'_>) -> Result<MacosWindow, Error> {
    imp::open(options)
}

#[cfg(not(all(feature = "std", any(target_os = "macos", cosmo))))]
pub struct MacosWindow;

#[cfg(not(all(feature = "std", any(target_os = "macos", cosmo))))]
impl Window for MacosWindow {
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

#[cfg(not(all(feature = "std", any(target_os = "macos", cosmo))))]
pub fn open(_options: WindowOptions<'_>) -> Result<MacosWindow, Error> {
    Err(Error::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_display_and_backing_scale_are_independent() {
        let requested = (960, 600);
        for (points, pixels, backing, logical, drawable) in [
            ((1707., 1067.), (2561, 1601), 2., (640, 400), (1280, 800)),
            ((1067., 1707.), (2561, 1601), 2., (640, 400), (1280, 800)),
            ((2048., 1280.), (2560, 1600), 2., (768, 480), (1536, 960)),
            ((1280., 800.), (2560, 1600), 2., (480, 300), (960, 600)),
            ((1920., 1080.), (1920, 1080), 1., (960, 600), (960, 600)),
        ] {
            let scale = display_scale(points, pixels, backing);
            assert_eq!(scaled_size(requested, scale.recip()), logical);
            assert_eq!(scaled_size(logical, backing), drawable);
        }
        assert_eq!(display_scale((0., 0.), (2560, 1600), 2.), 2.);
        assert_eq!(display_scale((1280., 800.), (0, 0), 2.), 2.);
        assert_eq!(display_scale((f64::NAN, 800.), (2560, 1600), 2.), 2.);
        assert_eq!(scaled_size((1, 1), 0.25), (1, 1));
    }

    #[test]
    fn pointer_positions_keep_subpoint_precision_until_scaled() {
        assert_eq!(pointer_pixels(3.5, 9.5, 10, 2.), (7, 1));
        assert_eq!(pointer_pixels(-0.5, 11., 10, 1.), (-1, -1));
        assert_eq!(pointer_pixels(0., 10., 10, 1.), (0, 0));
    }

    #[test]
    fn bitmap_samples_are_rgba_in_memory() {
        let mut row = [0; 3];
        copy_rgba(&mut row, &[0xff102030, 0x80402010, 0]);
        assert_eq!(
            row.map(u32::to_ne_bytes),
            [[16, 32, 48, 255], [64, 32, 16, 128], [0; 4]]
        );
    }

    #[test]
    fn keycode_table() {
        assert_eq!(keycode(0x00), 30); // A
        assert_eq!(keycode(0x24), 28); // Return
        assert_eq!(keycode(0x35), 1); // Escape
        assert_eq!(keycode(0x7B), 105); // Left
        assert!(keycode(0xFF) >= 0x1000);
    }

    #[test]
    fn event_accessors_are_specific_to_the_event_type() {
        let unexpected = || panic!("unrelated event accessor");
        assert_eq!(read_event(0, unexpected, || panic!(), || panic!()), None);
        assert_eq!(
            read_event(event_type::MOUSE_MOVED, unexpected, || (3, 4), || panic!()),
            Some(Event::PointerMotion { x: 3, y: 4 })
        );
        assert_eq!(
            read_event(event_type::SCROLL_WHEEL, unexpected, || panic!(), || 7),
            Some(Event::Scroll { dx: 0, dy: 7 })
        );
        assert_eq!(
            read_event(event_type::KEY_UP, || 0x35, || panic!(), || panic!()),
            Some(Event::Key {
                code: 1,
                pressed: false
            })
        );
    }

    #[test]
    fn translate_events() {
        assert_eq!(
            translate(event_type::KEY_DOWN, 0x00, 0, 0, 0),
            Some(Event::Key {
                code: 30,
                pressed: true
            })
        );
        assert_eq!(
            translate(event_type::LEFT_MOUSE_DOWN, 0, 10, 20, 0),
            Some(Event::PointerButton {
                button: 1,
                pressed: true,
                x: 10,
                y: 20
            })
        );
        assert_eq!(translate(999, 0, 0, 0, 0), None);
    }
}
