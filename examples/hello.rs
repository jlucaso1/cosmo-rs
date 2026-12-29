//! Minimal consumer: detect the OS, then try to open a window.
//! Run natively with `cargo run --example hello --features window,x11,wayland,win32`.

fn main() {
    let os = cosmo::os::Os::current();
    println!("running on {os:?} (unix: {})", os.is_unix());

    #[cfg(feature = "window")]
    match cosmo::window::open(cosmo::window::WindowOptions {
        title: "hello from cosmo",
        ..Default::default()
    }) {
        Ok(_window) => println!("window opened"),
        Err(e) => println!("window not available yet: {e}"),
    }
}
