//! The tray's own settings (`tray.json`), starting with Windows, and the settings folder:
//! read by the tray and changed from its menu or the editor's Settings page.

use secbird_core::config_dir;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const APP_NAME: &str = "Secretarybird";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Tray settings in `tray.json`.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct TraySettings {
    /// Check Razer's product pages for newer firmware once a week. Off until turned on.
    #[serde(default)]
    pub firmware_weekly: bool,
    /// Unix time of the last weekly check.
    #[serde(default)]
    pub firmware_checked: u64,
    /// Device key -> firmware version already announced, so each is announced once.
    #[serde(default)]
    pub firmware_notified: std::collections::BTreeMap<String, String>,
    /// Don't check GitHub for a newer Secretarybird. The check is on unless turned off.
    #[serde(default)]
    pub updates_off: bool,
    /// Unix time of the last daily new-version check.
    #[serde(default)]
    pub update_checked: u64,
    /// The newest version already announced, so each is announced once.
    #[serde(default)]
    pub update_notified: String,
    /// The version that ran last, to say "Updated to ..." once after an update.
    #[serde(default)]
    pub last_version: String,
    /// No small popups above the clock for DPI, on-board profile and game profile changes.
    #[serde(default)]
    pub popups_off: bool,
    /// No notification when a wireless device runs low.
    #[serde(default)]
    pub battery_warning_off: bool,
    /// Battery percent at or below which that notification shows; `None` is the default.
    #[serde(default)]
    pub battery_warning_at: Option<u8>,
    /// Don't switch profiles when a program tied to one comes to the front.
    #[serde(default)]
    pub auto_switch_off: bool,
    /// What the lights do while the PC is locked or its screen is off (#48): "dim", "off",
    /// or left as they are when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub away_lights: Option<String>,
    /// Editor language: "en", "zh-CN", or automatic browser-language detection.
    /// Kept here because the local editor uses a different origin after each restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_language: Option<String>,
    /// Keyboard layout: "ansi" (default QWERTY), "iso", "de", or "fr" (AZERTY).
    /// Kept here because the local editor uses a different origin after each restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyboard_layout: Option<String>,
}

pub const EDITOR_LANGUAGES: [&str; 3] = ["auto", "en", "zh-CN"];
pub const KEYBOARD_LAYOUTS: [&str; 4] = ["ansi", "iso", "de", "fr"];

/// Choices for [`TraySettings::away_lights`], with the percent of the saved brightness.
pub const AWAY_LIGHTS: [(&str, u8); 2] = [("dim", 25), ("off", 0)];

/// Low battery levels a person can pick, and the default.
pub const BATTERY_RANGE: std::ops::RangeInclusive<u8> = 1..=95;
pub const BATTERY_DEFAULT: u8 = 15;

impl TraySettings {
    /// Validate hand-edited settings before embedding the value in the editor page.
    pub fn editor_language(&self) -> &str {
        self.editor_language.as_deref().filter(|value| EDITOR_LANGUAGES.contains(value)).unwrap_or("auto")
    }

    /// Validate hand-edited keyboard layout before embedding the value in the editor page.
    pub fn keyboard_layout(&self) -> &str {
        self.keyboard_layout.as_deref().filter(|value| KEYBOARD_LAYOUTS.contains(value)).unwrap_or("ansi")
    }

    /// The low battery level, falling back to the default for a missing or hand-edited value.
    pub fn low_battery(&self) -> u8 {
        self.battery_warning_at.filter(|v| BATTERY_RANGE.contains(v)).unwrap_or(BATTERY_DEFAULT)
    }

    /// Brightness, in percent of the saved level, for the lights while away; `None` leaves them.
    pub fn away_percent(&self) -> Option<u8> {
        let want = self.away_lights.as_deref()?;
        AWAY_LIGHTS.iter().find(|(name, _)| *name == want).map(|(_, pct)| *pct)
    }

    pub fn path() -> std::path::PathBuf {
        config_dir().join("tray.json")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::create_dir_all(config_dir());
            let _ = std::fs::write(Self::path(), text);
        }
    }
}

pub fn autostart_enabled() -> bool {
    unsafe {
        let mut key: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), 0, KEY_READ, &mut key) != ERROR_SUCCESS {
            return false;
        }
        let found =
            RegQueryValueExW(key, wide(APP_NAME).as_ptr(), null(), null_mut(), null_mut(), null_mut()) == ERROR_SUCCESS;
        RegCloseKey(key);
        found
    }
}

pub fn set_autostart(enable: bool) {
    unsafe {
        let mut key: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), 0, KEY_SET_VALUE, &mut key) != ERROR_SUCCESS {
            return;
        }
        if enable {
            if let Ok(exe) = std::env::current_exe() {
                let value = wide(&format!("\"{}\"", exe.display()));
                RegSetValueExW(
                    key,
                    wide(APP_NAME).as_ptr(),
                    0,
                    REG_SZ,
                    value.as_ptr() as *const u8,
                    (value.len() * 2) as u32,
                );
            }
        } else {
            RegDeleteValueW(key, wide(APP_NAME).as_ptr());
        }
        RegCloseKey(key);
    }
}

pub fn open_config_folder() {
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    unsafe {
        ShellExecuteW(
            null_mut(),
            wide("open").as_ptr(),
            wide(&dir.display().to_string()).as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::TraySettings;

    #[test]
    fn editor_language_survives_serialization_and_accepts_old_settings() {
        let old: TraySettings = serde_json::from_str(r#"{"updates_off":true}"#).unwrap();
        assert_eq!(old.editor_language(), "auto");
        for language in ["auto", "en", "zh-CN"] {
            let settings = TraySettings { editor_language: Some(language.into()), ..Default::default() };
            let saved = serde_json::to_string(&settings).unwrap();
            let restored: TraySettings = serde_json::from_str(&saved).unwrap();
            assert_eq!(restored.editor_language(), language);
        }
    }

    #[test]
    fn unknown_editor_language_falls_back_without_resetting_other_options() {
        let settings: TraySettings = serde_json::from_str(r#"{"editor_language":"<script>","updates_off":true}"#).unwrap();
        assert_eq!(settings.editor_language(), "auto");
        assert!(settings.updates_off);
    }

    #[test]
    fn keyboard_layout_survives_serialization_and_rejects_unknown_values() {
        let old: TraySettings = serde_json::from_str(r#"{"updates_off":true}"#).unwrap();
        assert_eq!(old.keyboard_layout(), "ansi");
        for layout in ["ansi", "iso", "de", "fr"] {
            let settings = TraySettings { keyboard_layout: Some(layout.into()), ..Default::default() };
            let saved = serde_json::to_string(&settings).unwrap();
            let restored: TraySettings = serde_json::from_str(&saved).unwrap();
            assert_eq!(restored.keyboard_layout(), layout);
        }
        let bad: TraySettings = serde_json::from_str(r#"{"keyboard_layout":"<script>"}"#).unwrap();
        assert_eq!(bad.keyboard_layout(), "ansi");
    }
}
