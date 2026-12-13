//! Windows (WinUI 3) front end of Ferry.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod drop;
#[cfg(windows)]
mod icon;

fn main() {
    #[cfg(windows)]
    app::run();
    #[cfg(not(windows))]
    eprintln!("ferry-winui runs on Windows only; use `cargo run` for the GTK version.");
}
