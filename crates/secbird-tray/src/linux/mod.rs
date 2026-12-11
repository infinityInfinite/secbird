//! The Linux tray: the engine, editor, and lighting logic it shares with Windows, plus the
//! desktop parts: a StatusNotifier tray icon where the desktop shows one (KDE, and GNOME with
//! the AppIndicator extension), the screen watcher, and one running copy at a time. Without a
//! tray icon host it runs in the background, and the menu launcher (or `--quit`) is the way in.

mod platform;
mod screen;

use ksni::blocking::TrayMethods;
use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
use ksni::Tray;
use platform::LinuxPlatform;
use secbird_app::engine::Engine;
use secbird_app::platform::Platform;
use std::fs::OpenOptions;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Given by autostart: start without opening the editor.
const BACKGROUND: &str = "--background";
/// Given to a copy that is already running: stop it.
const QUIT: &str = "--quit";
/// The Windows tray's icon: its PNG frames, read from this file (assets/tray.ico).
const ICON_ICO: &[u8] = include_bytes!("../../../../assets/tray.ico");
/// Keeps the lights up to date every few seconds, as the Windows tray does.
const LIGHTS_EVERY: Duration = Duration::from_secs(3);
/// Devices are looked for again this often, so one plugged in later is picked up.
const RESCAN_EVERY: Duration = Duration::from_secs(30);
/// The studio's frame step: at frame rate while a scene runs, slower when none does (as Windows).
const STUDIO_FRAME: Duration = Duration::from_millis(1000 / secbird_core::studio::FPS as u64);
const STUDIO_IDLE: Duration = Duration::from_millis(500);

pub fn run() {
    let dir = secbird_core::config_dir();
    let _ = std::fs::create_dir_all(&dir);
    if std::env::args().any(|a| a == QUIT) {
        return quit(&dir);
    }
    let Some(_lock) = single_instance(&dir) else {
        // A copy is already running: show its editor, and leave.
        if let Ok(url) = std::fs::read_to_string(dir.join("editor.url")) {
            open(url.trim());
        }
        return;
    };
    let _ = std::fs::write(dir.join("tray.pid"), std::process::id().to_string());

    let engine = match Engine::new(Arc::new(LinuxPlatform)) {
        Ok(engine) => Arc::new(Mutex::new(engine)),
        Err(e) => return eprintln!("could not start HID access: {e}"),
    };
    rescan(&engine);
    let editor = match secbird_app::server::start(engine.clone()) {
        Ok(editor) => editor,
        Err(e) => return eprintln!("could not start the editor: {e}"),
    };
    let _ = std::fs::write(dir.join("editor.url"), &editor.url);
    screen::start(engine.clone());
    {
        let engine = engine.clone();
        spawn_named("studio", move || studio_loop(engine));
    }
    {
        let engine = engine.clone();
        spawn_named("lights", move || lights_loop(engine));
    }
    {
        let engine = engine.clone();
        spawn_named("rescan", move || loop {
            std::thread::sleep(RESCAN_EVERY);
            rescan(&engine);
        });
    }

    // Keep the icon's handle alive for as long as the tray runs.
    let _icon = match (LinuxTray { url: editor.url.clone(), engine: engine.clone() }).spawn() {
        Ok(handle) => Some(handle),
        Err(ksni::Error::Watcher(_)) => {
            secbird_core::log::append("tray: no tray icon host on this desktop; running without an icon");
            None
        }
        Err(e) => {
            eprintln!("tray icon: {e}; running without one");
            None
        }
    };
    if !std::env::args().any(|a| a == BACKGROUND) {
        open(&editor.url);
    }
    loop {
        std::thread::park();
    }
}

/// The tray icon and its menu.
struct LinuxTray {
    url: String,
    engine: Arc<Mutex<Engine>>,
}

impl Tray for LinuxTray {
    fn id(&self) -> String {
        "secbird-tray".into()
    }

    fn title(&self) -> String {
        "Secretarybird".into()
    }

    // The icon is sent as pixels, so it shows whether or not the app is installed.
    fn icon_name(&self) -> String {
        String::new()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        tray_icon()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        open(&self.url);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Open editor".into(),
                activate: Box::new(|tray: &mut Self| open(&tray.url)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Rescan devices".into(),
                activate: Box::new(|tray: &mut Self| rescan(&tray.engine)),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Start with the session".into(),
                checked: LinuxPlatform.autostart(),
                activate: Box::new(|_: &mut Self| LinuxPlatform.set_autostart(!LinuxPlatform.autostart())),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|_: &mut Self| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Keep the lights up to date: re-send the per-key colors (keyboards drop them when left alone),
/// retry the devices that didn't answer, and keep laptops lit in the way their setting asks.
fn lights_loop(engine: Arc<Mutex<Engine>>) {
    loop {
        std::thread::sleep(LIGHTS_EVERY);
        // The diagnostics switch can be set from the command line; follow it here too.
        secbird_core::log::set_diagnostics(secbird_core::log::saved_diagnostics());
        let mut engine = engine.lock().unwrap_or_else(|p| p.into_inner());
        let _ = engine.retry_lights_back();
        let _ = engine.retry_lights_away();
        engine.refresh_frames();
        engine.keep_laptops_lit();
    }
}

/// A background thread with a name, so the diagnostics log can say which one sent a write.
fn spawn_named(name: &str, body: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.to_string()).spawn(body);
}

/// The tray icon: the largest PNG frame of the Windows icon, up to 64 pixels, as ARGB pixels.
fn tray_icon() -> Vec<ksni::Icon> {
    let ico = ICON_ICO;
    let Some(count) = ico.get(4..6).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize) else { return Vec::new() };
    let mut best: Option<(usize, &[u8])> = None;
    for i in 0..count {
        let Some(e) = ico.get(6 + 16 * i..6 + 16 * i + 16) else { break };
        let width = if e[0] == 0 { 256 } else { e[0] as usize };
        let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let offset = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        let Some(frame) = ico.get(offset..offset + size) else { continue };
        if frame.starts_with(b"\x89PNG") && width <= 64 && best.is_none_or(|(w, _)| width > w) {
            best = Some((width, frame));
        }
    }
    best.and_then(|(_, png)| decode_argb(png)).into_iter().collect()
}

/// A PNG as the tray's ARGB32 pixels (the tray wants alpha first, then red, green, blue).
fn decode_argb(bytes: &[u8]) -> Option<ksni::Icon> {
    let mut reader = png::Decoder::new(bytes).read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let data = buf[..info.buffer_size()]
        .chunks_exact(4)
        .flat_map(|p| [p[3], p[0], p[1], p[2]])
        .collect();
    Some(ksni::Icon { width: info.width as i32, height: info.height as i32, data })
}

/// Advance the studio's scenes, and log the lights that didn't take a frame.
fn studio_loop(engine: Arc<Mutex<Engine>>) {
    loop {
        let busy = {
            let engine = engine.lock().unwrap_or_else(|p| p.into_inner());
            for r in engine.studio_tick().iter().filter(|r| !r.failures.is_empty()) {
                secbird_core::log::append(&format!("lighting back to {} on {}: {}", r.profile, r.device, r.failures.join("; ")));
            }
            let busy = engine.studio().busy();
            busy
        };
        std::thread::sleep(if busy { STUDIO_FRAME } else { STUDIO_IDLE });
    }
}

/// Look for devices, and apply the profiles of any that are new. Keeps the lights dark if the
/// screen is.
fn rescan(engine: &Arc<Mutex<Engine>>) {
    let mut engine = engine.lock().unwrap_or_else(|p| p.into_inner());
    let new = engine.rescan();
    if !new.is_empty() {
        let _ = engine.apply(&new);
    }
    engine.set_screen_dark(screen::is_dark());
}

/// Open a URL or a folder in the desktop's default program, without waiting for it.
pub(crate) fn open(target: &str) {
    let mut command = Command::new("xdg-open");
    command.arg(target).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    std::thread::spawn(move || {
        let _ = command.status();
    });
}

/// The lock for one running copy. Held while the file stays open; the kernel drops it when the
/// process ends, however it ends.
fn single_instance(dir: &Path) -> Option<std::fs::File> {
    let file = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("tray.lock")).ok()?;
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    locked.then_some(file)
}

/// Stop the running copy (for the background mode, which has no menu to quit from).
fn quit(dir: &Path) {
    let pid = std::fs::read_to_string(dir.join("tray.pid")).ok().and_then(|s| s.trim().parse::<i32>().ok());
    match pid {
        Some(pid) if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 => println!("Secretarybird stopped."),
        _ => println!("Secretarybird isn't running."),
    }
}

#[cfg(test)]
mod tests {
    use super::tray_icon;

    #[test]
    fn the_tray_icon_is_the_windows_icon_as_pixels() {
        let icons = tray_icon();
        assert_eq!(icons.len(), 1, "the icon file has a PNG frame up to 64 px");
        let icon = &icons[0];
        assert_eq!((icon.width, icon.height), (64, 64));
        assert_eq!(icon.data.len(), 64 * 64 * 4, "ARGB, four bytes a pixel");
        assert!(icon.data.chunks_exact(4).any(|p| p[0] != 0), "some pixels are opaque");
    }
}
