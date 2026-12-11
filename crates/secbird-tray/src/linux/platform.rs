//! The Linux side of the shared tray: the running programs (read from /proc), autostart through
//! a desktop entry, and the features Linux can't do yet, which the editor shows as disabled.

use secbird_app::platform::Platform;
use secbird_core::update::Release;
use std::collections::BTreeSet;
use std::path::PathBuf;

pub struct LinuxPlatform;

impl Platform for LinuxPlatform {
    fn running_apps(&self) -> Vec<String> {
        // This user's programs only, by the name the kernel keeps for each (like Windows' exe names).
        let me = unsafe { libc::getuid() };
        let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
        let mut names = BTreeSet::new();
        for entry in entries.flatten() {
            if !entry.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let dir = entry.path();
            let owner = std::fs::read_to_string(dir.join("status")).ok().and_then(|s| {
                let line = s.lines().find(|l| l.starts_with("Uid:"))?;
                line.split_whitespace().nth(1)?.parse::<u32>().ok()
            });
            if owner != Some(me) {
                continue;
            }
            if let Ok(comm) = std::fs::read_to_string(dir.join("comm")) {
                let name = comm.trim();
                if !name.is_empty() {
                    names.insert(name.to_string());
                }
            }
        }
        names.into_iter().collect()
    }

    fn synapse_running(&self) -> Vec<String> {
        // Synapse is a Windows program; there's nothing to watch for here.
        Vec::new()
    }

    fn autostart(&self) -> bool {
        autostart_file().exists()
    }

    fn set_autostart(&self, on: bool) {
        let path = autostart_file();
        if !on {
            let _ = std::fs::remove_file(path);
            return;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "secbird-tray".into());
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Secretarybird\nExec=\"{exe}\" --background\nIcon=secbird\nX-GNOME-Autostart-enabled=true\n"
        );
        let _ = std::fs::write(path, entry);
    }

    fn open_config_folder(&self) {
        let dir = secbird_core::config_dir();
        let _ = std::fs::create_dir_all(&dir);
        super::open(&dir.display().to_string());
    }

    fn request_update(&self, _release: Release) -> bool {
        // Linux copies are updated by installing the new download, not from inside the app.
        false
    }

    fn rescanned(&self) {}

    fn unavailable(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "per_app",
                "Switching profiles by program needs to know which window is in front. Wayland doesn't let an app ask that, so profiles stay on Default for now.",
            ),
            ("popups", "The popups over the clock are a Windows feature. Desktop notifications aren't in this version."),
            ("fx_audio", "The Music effects read the sound the PC plays. That isn't read on Linux yet."),
            ("fx_screen", "Screen ambient reads the picture on your screen. Wayland doesn't allow that to an app yet."),
            ("fx_reactive", "Reactive and Ripple follow key and mouse presses across the whole desktop. That isn't read on Linux yet."),
        ]
    }
}

fn autostart_file() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("autostart/secbird-tray.desktop")
}
