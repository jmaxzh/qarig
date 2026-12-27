//! `qarig-tray`: qarig in the notification area of the hub's machine (ADR 0034). An icon shows
//! how things stand, a click opens the board in a window of its own, and what needs a person is
//! said once as a notification.
//!
//! It is a program of its own that only uses the hub's API: when it ends, however it ends, the
//! hub and the jobs go on. `qarig up --install` installs it, and `qarig-background` starts it
//! at login and again after a crash.
//!
//! ```text
//! qarig-tray           runs until "Quit"; the launcher passes the data directory in QARIG_HOME
//! qarig-tray --open <data directory>    what the Start menu runs: shows the board
//! qarig-tray --forget <data directory>  removes the Start menu entry (`qarig down`)
//! ```

#![cfg_attr(windows, windows_subsystem = "windows")]
#![warn(missing_docs)]

// The parts that need no window build and are tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
mod icon;
#[cfg_attr(not(windows), allow(dead_code))]
mod state;
#[cfg_attr(not(windows), allow(dead_code))]
mod text;

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod board;
#[cfg(windows)]
mod hub;
#[cfg(windows)]
mod os;
#[cfg(windows)]
mod settings;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    app::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("qarig-tray only runs on Windows so far");
    std::process::ExitCode::from(2)
}
