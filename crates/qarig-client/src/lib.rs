//! What the programs on the hub's machine share, the CLI and the tray: qarig's data directory
//! ([`home`]), the client of the hub's API on `127.0.0.1` ([`client`]) and how a failure is
//! carried ([`failure`]).

#![forbid(unsafe_code)]

pub mod client;
pub mod events;
pub mod failure;
pub mod home;
pub mod room;
