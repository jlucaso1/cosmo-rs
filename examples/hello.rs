//! Minimal consumer: detect the OS, then open a window when asked.
//!
//! `COSMO_EXPECT_OS=Linux|Windows|MacOs` asserts OS detection (CI uses it
//! on every runner). `COSMO_OPEN_WINDOW=1` opens a real window, presents
//! one frame and polls events; without it the example only reports.

fn main() {
    let os = cosmo::os::Os::current();
    println!("running on {os:?} (unix: {})", os.is_unix());
    if let Ok(expect) = std::env::var("COSMO_EXPECT_OS") {
        assert_eq!(format!("{os:?}"), expect, "OS detection mismatch");
    }

    #[cfg(feature = "window")]
    if std::env::var_os("COSMO_OPEN_WINDOW").is_some() {
        use cosmo::window::{FrameClock, Framebuffer, WindowOptions};
        let clock = FrameClock::start();
        let mut window = cosmo::window::open(WindowOptions {
            title: "hello from cosmo",
            width: 320,
            height: 200,
        })
        .expect("open window");
        let (w, h) = window.size();
        println!("window opened {w}x{h}");
        let mut pixels = vec![0xFF336699u32; (w * h) as usize];
        let frame = Framebuffer {
            pixels: &mut pixels,
            width: w,
            height: h,
            stride: w,
        };
        window.present(&frame).expect("present frame");
        let mut events = 0;
        window.poll(&mut |_| events += 1).expect("poll events");
        println!(
            "presented one frame, {events} events in {:?}",
            clock.elapsed()
        );
    }
}
