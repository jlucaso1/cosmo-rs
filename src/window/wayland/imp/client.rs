// Vulkan WSI needs live libwayland proxies. Only the GPU path loads the
// host client library. Dispatch feeds the same state machine as wire I/O.
use super::*;
use crate::window::vulkan::Library;
use core::ffi::{CStr, c_char, c_void};
use core::ptr::{null, null_mut};
use std::cell::RefCell;
use std::rc::Rc;

type Ptr = *mut c_void;

#[repr(C)]
struct Method {
    name: *const c_char,
    signature: *const c_char,
    types: *const *const Interface,
}

#[repr(C)]
struct Interface {
    name: *const c_char,
    version: i32,
    request_count: i32,
    requests: *const Method,
    event_count: i32,
    events: *const Method,
}

// SAFETY: Descriptors and every referenced string and array are immutable statics.
unsafe impl Sync for Interface {}

const fn method(name: &'static CStr, signature: &'static CStr) -> Method {
    Method {
        name: name.as_ptr(),
        signature: signature.as_ptr(),
        types: [null(); 4].as_ptr(),
    }
}

macro_rules! interface {
    (@version) => {1};
    (@version $v:literal) => {$v};
    ($id:ident, $name:literal, $($v:literal,)? [$(($method:literal,$args:literal)),*], [$(($event:literal,$params:literal)),*]) => {
        static $id:Interface = {
            const REQUESTS:&[Method] = &[$(method($method,$args)),*];
            const EVENTS:&[Method] = &[$(method($event,$params)),*];
            Interface {name:$name.as_ptr(), version:interface!(@version $($v)?),request_count:REQUESTS.len() as i32,
                requests:REQUESTS.as_ptr(),event_count:EVENTS.len() as i32,events:EVENTS.as_ptr()}
        };
    };
}

interface!(
    BASE,
    c"xdg_wm_base",
    6,
    [
        (c"destroy", c""),
        (c"create_positioner", c"n"),
        (c"get_xdg_surface", c"no"),
        (c"pong", c"u")
    ],
    [(c"ping", c"u")]
);
interface!(
    XDG,
    c"xdg_surface",
    6,
    [
        (c"destroy", c""),
        (c"get_toplevel", c"n"),
        (c"get_popup", c"n?oo"),
        (c"set_window_geometry", c"iiii"),
        (c"ack_configure", c"u")
    ],
    [(c"configure", c"u")]
);
interface!(
    TOP,
    c"xdg_toplevel",
    6,
    [
        (c"destroy", c""),
        (c"set_parent", c"?o"),
        (c"set_title", c"s")
    ],
    [
        (c"configure", c"iia"),
        (c"close", c""),
        (c"configure_bounds", c"4ii"),
        (c"wm_capabilities", c"5a")
    ]
);
interface!(
    DECOR,
    c"zxdg_decoration_manager_v1",
    [(c"destroy", c""), (c"get_toplevel_decoration", c"no")],
    []
);
interface!(
    FRAME,
    c"zxdg_toplevel_decoration_v1",
    [(c"destroy", c""), (c"set_mode", c"u")],
    [(c"configure", c"u")]
);
interface!(
    VIEWPORTER,
    c"wp_viewporter",
    [(c"destroy", c""), (c"get_viewport", c"no")],
    []
);
interface!(
    VIEW,
    c"wp_viewport",
    [
        (c"destroy", c""),
        (c"set_source", c"ffff"),
        (c"set_destination", c"ii")
    ],
    []
);
interface!(
    SCALER,
    c"wp_fractional_scale_manager_v1",
    [(c"destroy", c""), (c"get_fractional_scale", c"no")],
    []
);
interface!(
    SCALE,
    c"wp_fractional_scale_v1",
    [(c"destroy", c"")],
    [(c"preferred_scale", c"u")]
);
interface!(
    CURSORS,
    c"wp_cursor_shape_manager_v1",
    [(c"destroy", c""), (c"get_pointer", c"no")],
    []
);
interface!(
    CURSOR,
    c"wp_cursor_shape_device_v1",
    [(c"destroy", c""), (c"set_shape", c"uu")],
    []
);

type Callback = unsafe extern "C" fn(*const Listener, Ptr, u32, *const Method, *const Arg) -> i32;

#[repr(C)]
struct Array {
    size: usize,
    alloc: usize,
    data: *const u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
union Arg {
    word: u32,
    array: *const Array,
    object: Ptr,
    string: *const c_char,
}

struct Listener {
    id: u32,
    events: Rc<RefCell<Vec<Message>>>,
}

unsafe extern "C" fn receive(
    data: *const Listener,
    _: Ptr,
    opcode: u32,
    method: *const Method,
    args: *const Arg,
) -> i32 {
    // SAFETY: libwayland validates argument count and types against the
    // interface. The listener lives in a box until its proxy is destroyed.
    unsafe {
        let listener = &*data;
        let signature = CStr::from_ptr((*method).signature).to_bytes();
        let mut words = Vec::with_capacity(signature.len());
        for (i, ty) in signature
            .iter()
            .filter(|c| c.is_ascii_alphabetic())
            .enumerate()
        {
            let arg = &*args.add(i);
            match ty {
                b'u' | b'i' | b'f' => words.push(arg.word),
                b's' => {
                    let Ok(text) = CStr::from_ptr(arg.string).to_str() else {
                        return -1;
                    };
                    words.extend(encode_string(text));
                }
                // This connection owns one surface. Output objects and
                // keyboard key arrays are not part of the input contract.
                b'o' => words.push(SURFACE),
                b'a' if listener.id == TOPLEVEL && opcode == 0 => {
                    let Some(array) = arg.array.as_ref() else {
                        return -1;
                    };
                    if !array.size.is_multiple_of(4) || array.size > u16::MAX as usize {
                        return -1;
                    }
                    words.push(array.size as u32);
                    if array.size > 0 {
                        if array.data.is_null() {
                            return -1;
                        }
                        let bytes = std::slice::from_raw_parts(array.data, array.size);
                        words.extend(
                            bytes
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .copied()
                                .map(u32::from_ne_bytes),
                        );
                    }
                }
                b'a' => words.push(0),
                b'h' => {
                    use std::os::fd::{FromRawFd, OwnedFd};
                    drop(OwnedFd::from_raw_fd(arg.word as i32));
                }
                _ => return -1,
            }
        }
        listener.events.borrow_mut().push(Message {
            object: listener.id,
            opcode: opcode as u16,
            args: words,
        });
    }
    0
}

struct Proxy {
    ptr: Ptr,
    version: u32,
    interface: *const Interface,
    listener: Box<Listener>,
}

pub(super) struct Client {
    display: Ptr,
    proxies: Vec<Proxy>,
    events: Rc<RefCell<Vec<Message>>>,
    marshal: unsafe extern "C" fn(Ptr, u32, *const Interface, u32, u32, *mut Arg) -> Ptr,
    listen: unsafe extern "C" fn(Ptr, Callback, *const Listener, Ptr) -> i32,
    dispatch: unsafe extern "C" fn(Ptr, *const [i64; 2]) -> i32,
    flush: unsafe extern "C" fn(Ptr) -> i32,
    destroy: unsafe extern "C" fn(Ptr),
    disconnect: unsafe extern "C" fn(Ptr),
    library: Library,
}

impl Client {
    pub(super) fn connect() -> Result<Self, Error> {
        let library = Library::open(c"libwayland-client.so.0")?;
        macro_rules! symbol {
            ($name:literal,$ty:ty) => {{
                // SAFETY: Signatures follow wayland-client-core.h. The library
                // remains loaded until every proxy and the display are gone.
                unsafe { core::mem::transmute::<Ptr, $ty>(library.function($name)?) }
            }};
        }
        let connect = symbol!(
            c"wl_display_connect",
            unsafe extern "C" fn(*const c_char) -> Ptr
        );
        let mut client = Self {
            display: null_mut(),
            proxies: Vec::new(),
            events: Rc::default(),
            marshal: symbol!(
                c"wl_proxy_marshal_array_flags",
                unsafe extern "C" fn(Ptr, u32, *const Interface, u32, u32, *mut Arg) -> Ptr
            ),
            listen: symbol!(
                c"wl_proxy_add_dispatcher",
                unsafe extern "C" fn(Ptr, Callback, *const Listener, Ptr) -> i32
            ),
            dispatch: symbol!(
                c"wl_display_dispatch_timeout",
                unsafe extern "C" fn(Ptr, *const [i64; 2]) -> i32
            ),
            flush: symbol!(c"wl_display_flush", unsafe extern "C" fn(Ptr) -> i32),
            destroy: symbol!(c"wl_proxy_destroy", unsafe extern "C" fn(Ptr)),
            disconnect: symbol!(c"wl_display_disconnect", unsafe extern "C" fn(Ptr)),
            library,
        };
        client.display = unsafe { connect(null()) };
        if client.display.is_null() {
            return Err(Error::ConnectFailed);
        }
        Ok(client)
    }

    fn core(&self, name: &CStr) -> Result<*const Interface, Error> {
        let ptr = unsafe { crate::sys::dlsym(self.library.0, name) }.cast::<Interface>();
        if ptr.is_null() {
            return Err(Error::Unsupported);
        }
        Ok(ptr)
    }

    fn proxy(&self, id: u32) -> Result<&Proxy, Error> {
        self.proxies
            .iter()
            .find(|p| p.listener.id == id)
            .ok_or(Error::Closed)
    }

    pub(super) fn handles(&self) -> Result<(Ptr, Ptr), Error> {
        Ok((self.display, self.proxy(SURFACE)?.ptr))
    }

    pub(super) fn read(&self, wait: bool) -> Result<Vec<Message>, Error> {
        let timeout = [0i64; 2];
        // No other reader uses the default queue. WSI uses its own queue.
        unsafe {
            (self.flush)(self.display);
            if (self.dispatch)(self.display, if wait { null() } else { &timeout }) < 0 {
                return Err(Error::Closed);
            }
        }
        Ok(self.events.take())
    }

    fn bind_type(&self, iface: &str) -> Result<*const Interface, Error> {
        Ok(match iface {
            "wl_compositor" => self.core(c"wl_compositor_interface")?,
            "wl_shm" => self.core(c"wl_shm_interface")?,
            "wl_seat" => self.core(c"wl_seat_interface")?,
            "xdg_wm_base" => &BASE,
            "zxdg_decoration_manager_v1" => &DECOR,
            "wp_viewporter" => &VIEWPORTER,
            "wp_fractional_scale_manager_v1" => &SCALER,
            "wp_cursor_shape_manager_v1" => &CURSORS,
            _ => return Err(Error::Unsupported),
        })
    }

    pub(super) fn request(&mut self, id: u32, op: u16, words: &[u32]) -> Result<(), Error> {
        let (parent, interface) = if id == DISPLAY {
            (self.display, self.core(c"wl_display_interface")?)
        } else {
            let proxy = self.proxy(id)?;
            (proxy.ptr, proxy.interface)
        };
        // These requests are generated locally. A registry bind carries the
        // interface name and version explicitly, unlike other constructors.
        let mut args = [Arg { object: null_mut() }; 4];
        let mut child: *const Interface = null();
        let mut new_id = 0;
        let mut version = if matches!(id, WM_BASE | XDG_SURFACE) {
            self.proxy(id)?.version
        } else {
            1
        };
        let mut string = Vec::new();
        if id == REGISTRY {
            let (name, used) = decode_string(words, 1).ok_or(Error::Closed)?;
            child = self.bind_type(&name)?;
            version = words[1 + used];
            new_id = words[2 + used];
            args[0].word = words[0];
            args[1].string = unsafe { (*child).name };
            args[2].word = version;
        } else {
            if i32::from(op) >= unsafe { (*interface).request_count } {
                return Err(Error::Closed);
            }
            let method = unsafe { &*(*interface).requests.add(op as usize) };
            let signature = unsafe { CStr::from_ptr(method.signature) }.to_bytes();
            for (i, ty) in signature
                .iter()
                .filter(|c| c.is_ascii_alphabetic())
                .enumerate()
            {
                match ty {
                    b'n' => {
                        new_id = words[i];
                        child = match (id, op) {
                            (DISPLAY, 1) => self.core(c"wl_registry_interface")?,
                            (DISPLAY, 0) => self.core(c"wl_callback_interface")?,
                            (COMPOSITOR, 0) => {
                                version = 4;
                                self.core(c"wl_surface_interface")?
                            }
                            (WM_BASE, 2) => &XDG,
                            (XDG_SURFACE, 1) => &TOP,
                            _ if core::ptr::eq(interface, &DECOR) => &FRAME,
                            _ if core::ptr::eq(interface, &VIEWPORTER) => &VIEW,
                            _ if core::ptr::eq(interface, &SCALER) => &SCALE,
                            _ if core::ptr::eq(interface, &CURSORS) => &CURSOR,
                            (_, 0) => {
                                version = 5;
                                self.core(c"wl_pointer_interface")?
                            }
                            (_, 1) => {
                                version = 5;
                                self.core(c"wl_keyboard_interface")?
                            }
                            _ => return Err(Error::Unsupported),
                        };
                    }
                    b'o' => args[i].object = self.proxy(words[i])?.ptr,
                    b'u' | b'i' => args[i].word = words[i],
                    b's' => {
                        for word in &words[i + 1..] {
                            string.extend(word.to_ne_bytes());
                        }
                        args[i].string = string.as_ptr().cast();
                    }
                    _ => return Err(Error::Unsupported),
                }
            }
        }
        let ptr =
            unsafe { (self.marshal)(parent, op.into(), child, version, 0, args.as_mut_ptr()) };
        if !child.is_null() {
            if ptr.is_null() {
                return Err(Error::Closed);
            }
            let listener = Box::new(Listener {
                id: new_id,
                events: self.events.clone(),
            });
            let status = unsafe { (self.listen)(ptr, receive, &*listener, null_mut()) };
            self.proxies.push(Proxy {
                ptr,
                version,
                interface: child,
                listener,
            });
            if status < 0 {
                return Err(Error::Closed);
            }
        }
        Ok(())
    }

    pub(super) fn retire(&mut self, id: u32) {
        if let Some(i) = self.proxies.iter().position(|p| p.listener.id == id) {
            let proxy = self.proxies.swap_remove(i);
            unsafe {
                (self.destroy)(proxy.ptr);
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        unsafe {
            for proxy in self.proxies.drain(..).rev() {
                (self.destroy)(proxy.ptr);
            }
            if !self.display.is_null() {
                (self.disconnect)(self.display);
            }
        }
    }
}
