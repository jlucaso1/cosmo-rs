//! Vulkan instance and surface ownership for portable executables.

use super::{Error, Event, Window, WindowOptions};
use crate::{os::Os, sys};
use core::ffi::{CStr, c_char, c_void};
use core::ptr::{null, null_mut};

type Handle = *mut c_void;

unsafe extern "C" {
    fn cosmo_dltramp(address: Handle) -> Handle;
}

pub(crate) struct Library(pub(crate) Handle);

impl Library {
    pub(crate) fn open(name: &CStr) -> Result<Self, Error> {
        let handle = sys::dlopen(name);
        if handle.is_null() {
            return Err(Error::Unsupported);
        }
        Ok(Self(handle))
    }

    pub(crate) fn function(&self, name: &CStr) -> Result<Handle, Error> {
        // SAFETY: The lookup borrows a live library. Its owner must outlive all calls.
        let raw = unsafe { sys::dlsym(self.0, name) };
        callable(raw)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            sys::cosmo_dlclose(self.0);
        }
    }
}

fn callable(address: Handle) -> Result<Handle, Error> {
    // On Linux the trampoline switches between Cosmopolitan and host libc TLS.
    let address = if !address.is_null() && sys::is_linux() {
        unsafe { cosmo_dltramp(address) }
    } else {
        address
    };
    if address.is_null() {
        Err(Error::Unsupported)
    } else {
        Ok(address)
    }
}

macro_rules! call {
    ($address:expr, ($($arg:expr => $ty:ty),* $(,)?) -> $ret:ty) => {{
        let address = $address;
        #[cfg(target_arch = "x86_64")]
        if sys::is_windows() {
            core::mem::transmute::<Handle,unsafe extern "win64" fn($($ty),*) -> $ret>(address)($($arg),*)
        } else {
            core::mem::transmute::<Handle,unsafe extern "C" fn($($ty),*) -> $ret>(address)($($arg),*)
        }
        #[cfg(not(target_arch = "x86_64"))]
        core::mem::transmute::<Handle,unsafe extern "C" fn($($ty),*) -> $ret>(address)($($arg),*)
    }};
}

#[repr(C)]
struct InstanceInfo {
    kind: u32,
    next: *const c_void,
    flags: u32,
    application: *const c_void,
    layers: u32,
    layer_names: *const *const c_char,
    extensions: u32,
    names: *const *const c_char,
}

#[repr(C)]
struct SurfaceInfo<T> {
    kind: u32,
    next: *const c_void,
    flags: u32,
    display: Handle,
    window: T,
}

const _: () = {
    assert!(size_of::<InstanceInfo>() == 64);
    assert!(size_of::<SurfaceInfo<Handle>>() == 40);
    assert!(size_of::<SurfaceInfo<u32>>() == 40);
    assert!(size_of::<SurfaceInfo<()>>() == 32);
};

struct Instance {
    raw: Handle,
    get: Handle,
    destroy: Handle,
    _loader: Library,
}

impl Instance {
    fn open(extension: &CStr) -> Result<Self, Error> {
        let loader = match Os::current() {
            Os::Windows => Library::open(c"vulkan-1.dll")?,
            Os::Linux => Library::open(c"libvulkan.so.1")?,
            Os::MacOs => Library::open(c"libvulkan.1.dylib")
                .or_else(|_| Library::open(c"libMoltenVK.dylib"))?,
            _ => return Err(Error::Unsupported),
        };
        let get = loader.function(c"vkGetInstanceProcAddr")?;
        let names = [
            c"VK_KHR_surface".as_ptr(),
            extension.as_ptr(),
            c"VK_KHR_portability_enumeration".as_ptr(),
        ];
        let info = InstanceInfo {
            kind: 1,
            next: null(),
            flags: u32::from(sys::is_xnu()),
            application: null(),
            layers: 0,
            layer_names: null(),
            extensions: if sys::is_xnu() { 3 } else { 2 },
            names: names.as_ptr(),
        };
        let mut raw = null_mut();
        // SAFETY: vkCreateInstance is a global command. All create-info pointers
        // refer to storage in this call and use the loader's native ABI.
        unsafe {
            let create = callable(
                call!(get,(null_mut()=>Handle,c"vkCreateInstance".as_ptr()=>*const c_char)->Handle),
            )?;
            let destroy = loader.function(c"vkDestroyInstance")?;
            let result = call!(create,(&info=>*const InstanceInfo,null()=>*const c_void,&mut raw=>*mut Handle)->i32);
            if result != 0 || raw.is_null() {
                return Err(Error::ConnectFailed);
            }
            Ok(Self {
                raw,
                get,
                destroy,
                _loader: loader,
            })
        }
    }

    fn resolve(&self, name: &CStr) -> Result<Handle, Error> {
        unsafe { callable(call!(self.get,(self.raw=>Handle,name.as_ptr()=>*const c_char)->Handle)) }
    }

    fn surface<T>(
        &self,
        name: &CStr,
        kind: u32,
        display: Handle,
        window: T,
    ) -> Result<Handle, Error> {
        let create = self.resolve(name)?;
        let info = SurfaceInfo {
            kind,
            next: null(),
            flags: 0,
            display,
            window,
        };
        let mut raw = null_mut();
        // SAFETY: The selected WSI command determines the type of the final
        // field. The platform window outlives the surface.
        let result = unsafe {
            call!(create,(self.raw=>Handle,&info=>*const SurfaceInfo<T>,null()=>*const c_void,&mut raw=>*mut Handle)->i32)
        };
        if result != 0 || raw.is_null() {
            return Err(Error::ConnectFailed);
        }
        Ok(raw)
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            call!(self.destroy,(self.raw=>Handle,null()=>*const c_void)->());
        }
    }
}

struct Xcb {
    display: Handle,
    disconnect: Handle,
    _library: Library,
}

impl Xcb {
    fn connect() -> Result<Self, Error> {
        let library = Library::open(c"libxcb.so.1")?;
        let connect = library.function(c"xcb_connect")?;
        let disconnect = library.function(c"xcb_disconnect")?;
        let error = library.function(c"xcb_connection_has_error")?;
        // XIDs identify windows across connections to the same X server.
        // Vulkan owns its XCB event stream. The host retains its wire socket.
        let display =
            unsafe { call!(connect,(null()=>*const c_char,null_mut()=>*mut i32)->Handle) };
        if display.is_null() {
            return Err(Error::ConnectFailed);
        }
        let conn = Self {
            display,
            disconnect,
            _library: library,
        };
        if unsafe { call!(error,(display=>Handle)->i32) } != 0 {
            return Err(Error::ConnectFailed);
        }
        Ok(conn)
    }
}

impl Drop for Xcb {
    fn drop(&mut self) {
        unsafe {
            call!(self.disconnect,(self.display=>Handle)->());
        }
    }
}

// A Window vtable would keep every CPU presenter and its dependencies
// linked into an executable that only presents through Vulkan.
trait Events {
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

/// The renderer must drop its swapchain and logical device before this window.
pub struct VulkanWindow {
    surface: Handle,
    destroy: Handle,
    instance: Instance,
    _xcb: Option<Xcb>,
    window: Box<dyn Events>,
}

impl VulkanWindow {
    pub fn wait(&mut self) -> Result<(), Error> {
        self.window.wait()
    }
    pub fn suspended(&self) -> bool {
        self.window.suspended()
    }
    pub fn size(&self) -> (u32, u32) {
        self.window.size()
    }
    pub fn poll(&mut self, sink: &mut dyn FnMut(Event)) -> Result<usize, Error> {
        self.window.poll(sink)
    }
    pub fn instance(&self) -> Handle {
        self.instance.raw
    }
    pub fn surface(&self) -> Handle {
        self.surface
    }
    pub fn resolve(&self, name: &CStr) -> Handle {
        self.instance.resolve(name).unwrap_or(null_mut())
    }
}

impl Drop for VulkanWindow {
    fn drop(&mut self) {
        unsafe {
            call!(self.destroy,(self.instance.raw=>Handle,self.surface=>Handle,null()=>*const c_void)->());
        }
    }
}

pub fn open(options: WindowOptions<'_>) -> Result<VulkanWindow, Error> {
    match Os::current() {
        Os::Windows => {
            let window = super::win32::open(options)?;
            let (module, hwnd) = window.handles();
            let instance = Instance::open(c"VK_KHR_win32_surface")?;
            let destroy = instance.resolve(c"vkDestroySurfaceKHR")?;
            let surface = instance.surface(c"vkCreateWin32SurfaceKHR", 1000009000, module, hwnd)?;
            Ok(VulkanWindow {
                surface,
                destroy,
                instance,
                _xcb: None,
                window: Box::new(window),
            })
        }
        Os::MacOs => {
            let window = super::macos::open(options)?;
            let layer = window.metal_layer()?;
            let instance = Instance::open(c"VK_EXT_metal_surface")?;
            let destroy = instance.resolve(c"vkDestroySurfaceKHR")?;
            let surface = instance.surface(c"vkCreateMetalSurfaceEXT", 1000217000, layer, ())?;
            Ok(VulkanWindow {
                surface,
                destroy,
                instance,
                _xcb: None,
                window: Box::new(window),
            })
        }
        Os::Linux if std::env::var_os("WAYLAND_DISPLAY").is_some() => {
            let window = super::wayland::open_host(options)?;
            let (display, wl_surface) = window.handles()?;
            let instance = Instance::open(c"VK_KHR_wayland_surface")?;
            let destroy = instance.resolve(c"vkDestroySurfaceKHR")?;
            let surface = instance.surface(
                c"vkCreateWaylandSurfaceKHR",
                1000006000,
                display,
                wl_surface,
            )?;
            Ok(VulkanWindow {
                surface,
                destroy,
                instance,
                _xcb: None,
                window: Box::new(window),
            })
        }
        Os::Linux => {
            let mut window = super::x11::open(options)?;
            let xid = window.mapped_id()?;
            let xcb = Xcb::connect()?;
            let instance = Instance::open(c"VK_KHR_xcb_surface")?;
            let destroy = instance.resolve(c"vkDestroySurfaceKHR")?;
            let surface =
                instance.surface(c"vkCreateXcbSurfaceKHR", 1000005000, xcb.display, xid)?;
            Ok(VulkanWindow {
                surface,
                destroy,
                instance,
                _xcb: Some(xcb),
                window: Box::new(window),
            })
        }
        _ => Err(Error::Unsupported),
    }
}
