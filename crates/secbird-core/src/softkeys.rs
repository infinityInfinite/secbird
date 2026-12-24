//! Key remaps done by Secretarybird itself, for keyboards whose firmware doesn't take
//! Razer's remap commands (02:8D/02:0D answer "not supported": BlackWidow Chroma, Chroma V2,
//! Reclusa X Mini and others). The profile keeps the same `key-*` settings as on boards
//! that remap in firmware; this module turns them into a table the tray's keyboard hook
//! uses: "this physical key (PC scan code) now sends that".
//!
//! A keyboard hook can't tell which keyboard a key came from: Windows reports the source
//! (Raw Input) only for keys the hook lets through, never for ones it swallows (checked
//! 2026-12-21). So a remap here applies to that key on every keyboard. For a main keyboard
//! that is what the user wants; keypads beside one (Tartarus) are left out until they can
//! be told apart.

use crate::buttons::{parse_setting_key, Action, Input, Layer, KEYS, MODIFIERS};
use crate::device::Device;
use crate::Kind;
use std::collections::BTreeMap;

/// What a remapped key sends instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// Nothing: the key is turned off.
    Nothing,
    /// A key with modifiers held around it (`usage` 0: the modifiers alone).
    Key { modifiers: u8, usage: u8 },
    /// A media key: a Windows virtual-key code (volume, play/pause, next, ...).
    Media(u8),
}

/// A physical key as the PC sees it: its set-1 scan code, with 0xE000 for keys that
/// come with the E0 prefix (arrows, right Ctrl, the Windows key, ...).
pub type Scan = u16;

impl Device {
    /// Whether this device's keys are remapped by Secretarybird rather than its firmware:
    /// a keyboard or laptop that doesn't answer key reads. Asked once per device.
    pub fn software_keys(&self) -> bool {
        if let Some(known) = self.soft_keys.get() {
            return known;
        }
        let keyboard = matches!(self.spec.as_ref().map(|s| s.kind), Some(Kind::Keyboard | Kind::Laptop));
        let soft = keyboard && self.input(Input::Key(31), Layer::Normal).is_err();
        self.soft_keys.set(Some(soft));
        soft
    }

    /// The keys of a device with [`Device::software_keys`]: every key of a full keyboard,
    /// each doing itself until remapped.
    pub fn software_key_list(&self) -> Vec<(u8, Action)> {
        KEYS.iter().filter(|k| scan_code(k.3).is_some()).map(|k| (k.0, Action::Key { modifiers: 0, usage: k.3 })).collect()
    }
}

/// Whether a key remapped in software can do `action`. Keys, key combinations, media keys
/// and "off"; mouse buttons, turbo, macros, DPI and HyperShift need the firmware.
pub fn supported(action: &Action) -> bool {
    output(action).is_some()
}

/// What the hook sends for `action`.
pub fn output(action: &Action) -> Option<Output> {
    match *action {
        Action::Disabled => Some(Output::Nothing),
        Action::Key { modifiers, usage: 0 } if modifiers != 0 => Some(Output::Key { modifiers, usage: 0 }),
        Action::Key { modifiers, usage } => scan_code(usage).map(|_| Output::Key { modifiers, usage }),
        Action::Media(usage) => media_vk(usage).map(Output::Media),
        _ => None,
    }
}

/// The hook's table for a profile's button settings: normal-layer `key-*` remaps whose
/// action works in software. Anything else is left out (the editor doesn't offer it).
pub fn table(buttons: &BTreeMap<String, String>) -> BTreeMap<Scan, Output> {
    buttons
        .iter()
        .filter_map(|(key, action)| {
            let (Input::Key(id), Layer::Normal) = parse_setting_key(key).ok()? else { return None };
            let usage = KEYS.iter().find(|k| k.0 == id)?.3;
            let out = output(&action.parse().ok()?)?;
            // A key mapped to itself needs no hook.
            (out != Output::Key { modifiers: 0, usage }).then_some((scan_code(usage)?, out))
        })
        .collect()
}

/// The scan codes of the modifier keys in `modifiers` ([`MODIFIERS`] bits), in bit order.
pub fn modifier_scans(modifiers: u8) -> Vec<Scan> {
    MODIFIERS
        .iter()
        .enumerate()
        .filter(|(_, m)| modifiers & m.0 != 0)
        .filter_map(|(i, _)| scan_code(0xE0 + i as u8))
        .collect()
}

/// Set-1 scan code of a USB keyboard usage (HID page 7), as Windows reports it in a
/// keyboard hook: Microsoft's "USB HID to PS/2 scan code translation table".
pub fn scan_code(usage: u8) -> Option<Scan> {
    const LETTERS: [u16; 26] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13, 0x1F,
        0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    let scan = match usage {
        0x04..=0x1D => LETTERS[(usage - 0x04) as usize],
        // 1-9, 0
        0x1E..=0x27 => 0x02 + (usage - 0x1E) as u16,
        0x28 => 0x1C,  // Enter
        0x29 => 0x01,  // Esc
        0x2A => 0x0E,  // Backspace
        0x2B => 0x0F,  // Tab
        0x2C => 0x39,  // Space
        0x2D => 0x0C,  // -
        0x2E => 0x0D,  // =
        0x2F => 0x1A,  // [
        0x30 => 0x1B,  // ]
        0x31 => 0x2B,  // \
        0x32 => 0x2B,  // ISO # (same position code as \)
        0x33 => 0x27,  // ;
        0x34 => 0x28,  // '
        0x35 => 0x29,  // `
        0x36 => 0x33,  // ,
        0x37 => 0x34,  // .
        0x38 => 0x35,  // /
        0x39 => 0x3A,  // Caps Lock
        0x3A..=0x43 => 0x3B + (usage - 0x3A) as u16, // F1-F10
        0x44 => 0x57,  // F11
        0x45 => 0x58,  // F12
        0x46 => 0xE037, // Print Screen
        0x47 => 0x46,  // Scroll Lock
        0x48 => 0x45,  // Pause (the hook sees it as 0x45 without E0)
        0x49 => 0xE052, // Insert
        0x4A => 0xE047, // Home
        0x4B => 0xE049, // Page Up
        0x4C => 0xE053, // Delete
        0x4D => 0xE04F, // End
        0x4E => 0xE051, // Page Down
        0x4F => 0xE04D, // Right
        0x50 => 0xE04B, // Left
        0x51 => 0xE050, // Down
        0x52 => 0xE048, // Up
        0x53 => 0xE045, // Num Lock (the hook flags it extended)
        0x54 => 0xE035, // Numpad /
        0x55 => 0x37,  // Numpad *
        0x56 => 0x4A,  // Numpad -
        0x57 => 0x4E,  // Numpad +
        0x58 => 0xE01C, // Numpad Enter
        0x59 => 0x4F,  // Numpad 1
        0x5A => 0x50,
        0x5B => 0x51,
        0x5C => 0x4B,
        0x5D => 0x4C,
        0x5E => 0x4D,
        0x5F => 0x47,
        0x60 => 0x48,
        0x61 => 0x49, // Numpad 9
        0x62 => 0x52, // Numpad 0
        0x63 => 0x53, // Numpad .
        0x64 => 0x56, // ISO \ (right of left Shift)
        0x65 => 0xE05D, // Menu
        0x68..=0x73 => match usage - 0x68 {
            // F13-F24
            n @ 0..=2 => 0x64 + n as u16,
            n @ 3..=10 => 0x67 + n as u16 - 3,
            _ => 0x76,
        },
        0x87 => 0x73, // Ro
        0x88 => 0x70, // Katakana/Hiragana
        0x89 => 0x7D, // Yen
        0x8A => 0x79, // Henkan
        0x8B => 0x7B, // Muhenkan
        0xE0 => 0x1D,   // Left Ctrl
        0xE1 => 0x2A,   // Left Shift
        0xE2 => 0x38,   // Left Alt
        0xE3 => 0xE05B, // Left Windows
        0xE4 => 0xE01D, // Right Ctrl
        0xE5 => 0x36,   // Right Shift
        0xE6 => 0xE038, // Right Alt
        0xE7 => 0xE05C, // Right Windows
        _ => return None,
    };
    Some(scan)
}

/// Windows virtual-key code for a consumer-control usage, for the media keys Windows has
/// keys for.
fn media_vk(usage: u16) -> Option<u8> {
    Some(match usage {
        0xE2 => 0xAD, // mute
        0xEA => 0xAE, // volume down
        0xE9 => 0xAF, // volume up
        0xB5 => 0xB0, // next track
        0xB6 => 0xB1, // previous track
        0xB7 => 0xB2, // stop
        0xCD => 0xB3, // play/pause
        _ => return None,
    })
}

/// One key event the hook sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A key by scan code (0xE0xx: with the extended flag).
    Scan { scan: Scan, up: bool },
    /// A key by Windows virtual-key code: media keys, and Pause and Num Lock, whose scan
    /// codes Windows reads back the other way round.
    Vk { vk: u8, up: bool },
}

/// Turns the physical key presses the hook sees into what it sends instead. Remembers what
/// each held key sent, so its release matches its press even if the table changes in between.
#[derive(Debug, Default)]
pub struct Remapper {
    table: BTreeMap<Scan, Output>,
    held: BTreeMap<Scan, Output>,
}

impl Remapper {
    pub const fn new() -> Self {
        Remapper { table: BTreeMap::new(), held: BTreeMap::new() }
    }

    pub fn table(&self) -> &BTreeMap<Scan, Output> {
        &self.table
    }

    /// Use `table` from now on. Keys held are released first (the events to send).
    pub fn set_table(&mut self, table: BTreeMap<Scan, Output>) -> Vec<Event> {
        if table == self.table {
            return Vec::new();
        }
        self.table = table;
        self.release_all()
    }

    /// A physical key went down or up. `None`: not remapped, let it through. `Some`:
    /// swallow it and send these events instead (possibly none).
    pub fn key(&mut self, scan: Scan, up: bool) -> Option<Vec<Event>> {
        if up {
            return self.held.remove(&scan).map(|out| events(out, true));
        }
        if let Some(&out) = self.held.get(&scan) {
            // Auto-repeat: the key again, without the modifiers around it.
            return Some(match out {
                Output::Key { usage, .. } if usage != 0 => vec![key_event(usage, false)],
                Output::Media(vk) => vec![Event::Vk { vk, up: false }],
                _ => Vec::new(),
            });
        }
        let out = *self.table.get(&scan)?;
        self.held.insert(scan, out);
        Some(events(out, false))
    }

    /// Release everything held (profile change, tray exit).
    pub fn release_all(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.held).into_values().flat_map(|out| events(out, true)).collect()
    }
}

/// What a press (`up` false) or release of `out` sends: modifiers go down before the key
/// and come up after it.
fn events(out: Output, up: bool) -> Vec<Event> {
    match out {
        Output::Nothing => Vec::new(),
        Output::Media(vk) => vec![Event::Vk { vk, up }],
        Output::Key { modifiers, usage } => {
            let mods = modifier_scans(modifiers).into_iter().map(|scan| Event::Scan { scan, up });
            let key = (usage != 0).then(|| key_event(usage, up));
            match up {
                false => mods.chain(key).collect(),
                true => key.into_iter().chain(mods.rev()).collect(),
            }
        }
    }
}

fn key_event(usage: u8, up: bool) -> Event {
    match usage {
        0x48 => Event::Vk { vk: 0x13, up }, // Pause
        0x53 => Event::Vk { vk: 0x90, up }, // Num Lock
        _ => Event::Scan { scan: scan_code(usage).unwrap_or(0), up },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buttons(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn every_key_of_the_table_has_a_scan_code() {
        for k in KEYS {
            assert!(scan_code(k.3).is_some(), "{} (usage {:02X})", k.1, k.3);
        }
        assert_eq!(scan_code(0x04), Some(0x1E), "A");
        assert_eq!(scan_code(0x39), Some(0x3A), "Caps Lock");
        assert_eq!(scan_code(0x4F), Some(0xE04D), "Right arrow");
        assert_eq!(scan_code(0x68), Some(0x64), "F13");
        assert_eq!(scan_code(0x73), Some(0x76), "F24");
        assert_eq!(scan_code(0x6B), Some(0x67), "F16");
    }

    #[test]
    fn a_profile_becomes_a_hook_table() {
        let t = table(&buttons(&[
            ("key-capslock", "key:esc"),
            ("key-f1", "key:ctrl+c"),
            ("key-scrolllock", "disabled"),
            ("key-pause", "media:play-pause"),
            ("key-a", "key:a"),
            ("key-b/hypershift", "key:f1"),
            ("key-c", "turbo:left@10"),
            ("side-forward", "key:f13"),
        ]));
        assert_eq!(t.get(&0x3A), Some(&Output::Key { modifiers: 0, usage: 0x29 }), "Caps Lock sends Esc");
        assert_eq!(t.get(&0x3B), Some(&Output::Key { modifiers: 1, usage: 0x06 }), "F1 sends Ctrl+C");
        assert_eq!(t.get(&0x46), Some(&Output::Nothing), "Scroll Lock off");
        assert_eq!(t.get(&0x45), Some(&Output::Media(0xB3)), "Pause plays");
        assert_eq!(t.len(), 4, "a key mapped to itself, HyperShift, turbo and mouse buttons stay out: {t:?}");
    }

    #[test]
    fn what_software_can_do() {
        assert!(supported(&"key:shift+f5".parse().unwrap()));
        assert!(supported(&"key:ctrl".parse().unwrap()), "a modifier alone");
        assert!(supported(&Action::Disabled));
        assert!(!supported(&"left".parse().unwrap()));
        assert!(!supported(&"dpi-up".parse().unwrap()));
        assert_eq!(modifier_scans(0x01 | 0x02 | 0x40), vec![0x1D, 0x2A, 0xE038]);
    }

    #[test]
    fn presses_releases_and_repeats() {
        use Event::Scan as S;
        let mut r = Remapper::default();
        let caps = 0x3A;
        r.set_table(table(&buttons(&[("key-capslock", "key:ctrl+shift+esc"), ("key-scrolllock", "disabled")])));
        assert_eq!(r.key(0x1E, false), None, "A is not remapped");
        let down = r.key(caps, false).unwrap();
        assert_eq!(down, vec![S { scan: 0x1D, up: false }, S { scan: 0x2A, up: false }, S { scan: 0x01, up: false }]);
        assert_eq!(r.key(caps, false).unwrap(), vec![S { scan: 0x01, up: false }], "auto-repeat sends the key alone");
        assert_eq!(r.key(caps, true).unwrap(), vec![S { scan: 0x01, up: true }, S { scan: 0x2A, up: true }, S { scan: 0x1D, up: true }]);
        assert_eq!(r.key(caps, true), None, "a release with no press goes through");
        assert_eq!(r.key(0x46, false), Some(vec![]), "off: swallowed");
        assert_eq!(r.key(0x46, true), Some(vec![]));
    }

    #[test]
    fn a_table_change_releases_what_is_held() {
        let mut r = Remapper::default();
        r.set_table(table(&buttons(&[("key-capslock", "key:ctrl")])));
        r.key(0x3A, false);
        let released = r.set_table(BTreeMap::new());
        assert_eq!(released, vec![Event::Scan { scan: 0x1D, up: true }]);
        assert_eq!(r.key(0x3A, true), None, "the key's own release goes through now");
        assert!(r.set_table(BTreeMap::new()).is_empty());
    }

    #[test]
    fn pause_and_num_lock_go_out_by_virtual_key() {
        let mut r = Remapper::default();
        r.set_table(table(&buttons(&[("key-f12", "key:pause"), ("key-f11", "media:mute")])));
        assert_eq!(r.key(0x58, false).unwrap(), vec![Event::Vk { vk: 0x13, up: false }]);
        assert_eq!(r.key(0x57, false).unwrap(), vec![Event::Vk { vk: 0xAD, up: false }]);
    }

    #[test]
    fn keys_on_an_old_keyboard_are_stored_not_sent() {
        use crate::buttons::Layer;
        use crate::profile::Store;
        use crate::sim::{Sim, OLD_KEYBOARD_PID};
        let dir = std::env::temp_dir().join(format!("secbird-softkeys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = Store::load(&dir.join("profiles.json")).unwrap();
        let dev = Sim::old_keyboard().open(OLD_KEYBOARD_PID, Sim::spec_for(OLD_KEYBOARD_PID)).unwrap();
        let set = |store: &mut Store, key: &str, layer, action: Option<&str>| {
            crate::actions::set_button(&dev, store, key, layer, action.map(|a| a.parse().unwrap()))
        };
        set(&mut store, "key-capslock", Layer::Normal, Some("key:esc")).unwrap();
        assert!(set(&mut store, "key-a", Layer::Normal, Some("left")).is_err(), "a mouse button needs the firmware");
        assert!(set(&mut store, "key-a", Layer::HyperShift, Some("key:b")).is_err(), "no HyperShift layer");
        let p = store.for_device(&dev);
        assert_eq!(p.active().buttons.get("key-capslock").map(String::as_str), Some("key:esc"));
        assert!(p.apply(&p.active.clone(), &dev).iter().all(|a| a.result.is_ok()), "nothing is sent to the keyboard");
        set(&mut store, "key-capslock", Layer::Normal, None).unwrap();
        assert!(store.for_device(&dev).active().buttons.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_old_keyboard_is_remapped_in_software() {
        use crate::sim::{Sim, KEYBOARD_PID, MOUSE_PID, OLD_KEYBOARD_PID};
        let open = |sim: &Sim, pid| sim.open(pid, Sim::spec_for(pid)).expect("simulator answers");
        let old = open(&Sim::old_keyboard(), OLD_KEYBOARD_PID);
        assert!(old.software_keys());
        assert!(old.software_key_list().len() > 100);
        assert!(!open(&Sim::keyboard(), KEYBOARD_PID).software_keys(), "firmware remaps");
        assert!(!open(&Sim::mouse(), MOUSE_PID).software_keys(), "not a keyboard");
    }
}
