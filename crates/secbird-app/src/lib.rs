//! The parts of Secretarybird's tray that are the same on every platform: the lighting engine,
//! the studio, the web editor and its server, and the tray's settings. Each platform's tray
//! supplies the rest through [`platform::Platform`].

pub mod engine;
pub mod platform;
pub mod server;
pub mod settings;
pub mod studio;
