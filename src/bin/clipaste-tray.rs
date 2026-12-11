#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[path = "../desktop/mod.rs"]
mod desktop;

fn main() {
    #[cfg(windows)]
    std::process::exit(desktop::run());
    #[cfg(not(windows))]
    {
        eprintln!("The Clipaste tray app requires Windows.");
        std::process::exit(1);
    }
}
