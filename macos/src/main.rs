//! macOS (AppKit) front end of Ferry. The copy engine, the queue and the
//! translations live in `ferry-core`; the common Mac parts (menus, buttons,
//! drop target) in `rustbox`.

#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod graph;

fn main() {
    #[cfg(target_os = "macos")]
    app::run();
    #[cfg(not(target_os = "macos"))]
    eprintln!("ferry-macos runs on macOS only.");
}
