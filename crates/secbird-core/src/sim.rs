//! Simulated Razer devices that answer Protocol 2.5 the way real hardware does.
//!
//! Tests use them to exercise discovery, retries, lighting and profiles without a
//! device on the desk. Setting `SECBIRD_SIM=all` (or a list of [`PRESETS`]) also makes the
//! CLI and tray show them, which is handy for working on the editor.
//!
//! The simulated product ids (`FFF1`-`FFF3`) are outside Razer's range, so they
//! can't be confused with real devices or their saved profiles.

use crate::commands as cmd;
use crate::db::DeviceSpec;
use crate::device::{Device, TXID_CANDIDATES};
use crate::error::{Error, Result};
use crate::proto::{checksum, Command, Report, Status, REPORT_LEN};
use crate::transport::Transport;
use std::collections::BTreeMap;
use std::ffi::CString;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

pub const MOUSE_PID: u16 = 0xFFF1;
pub const WIRELESS_MOUSE_PID: u16 = 0xFFF2;
pub const KEYBOARD_PID: u16 = 0xFFF3;
pub const OLD_KEYBOARD_PID: u16 = 0xFFF4;
pub const NAGA_PID: u16 = 0xFFF5;

const MOUSE_SPEC: &str = r#"{"pid":"FFF1","name":"Simulated Mouse","kind":"mouse","interface":0,
  "dpi":{"min":100,"max":26000,"step":50},"polling":"standard",
  "leds":[{"name":"scroll","id":1},{"name":"logo","id":4},{"name":"underglow","id":10}],
  "source":"simulator"}"#;

const WIRELESS_MOUSE_SPEC: &str = r#"{"pid":"FFF2","name":"Simulated Wireless Mouse","kind":"mouse",
  "interface":0,"dpi":{"min":100,"max":30000,"step":50},"polling":"standard",
  "leds":[{"name":"logo","id":4}],"wireless":true,"source":"simulator"}"#;

const NAGA_SPEC: &str = r#"{"pid":"FFF5","name":"Simulated Naga","kind":"mouse",
  "interface":0,"dpi":{"min":100,"max":30000,"step":50},"polling":"standard",
  "leds":[{"name":"logo","id":4}],"wireless":true,"onboard_profiles":5,"source":"simulator"}"#;

const OLD_KEYBOARD_SPEC: &str = r#"{"pid":"FFF4","name":"Simulated Keyboard (older)","kind":"keyboard",
  "interface":0,"polling":"standard","lighting":"standard",
  "leds":[{"name":"backlight","id":5},{"name":"logo","id":4}],
  "matrix":{"rows":6,"cols":22},"source":"simulator"}"#;

const KEYBOARD_SPEC: &str = r#"{"pid":"FFF3","name":"Simulated Keyboard","kind":"keyboard",
  "interface":0,"polling":"standard","leds":[{"name":"backlight","id":5}],
  "matrix":{"rows":6,"cols":22},"source":"simulator"}"#;

/// A stored macro: its 250-byte header and its steps.
pub type SimMacro = (Vec<u8>, Vec<u8>);

/// A Blade's embedded controller, as razer-ctl and blade-control describe it.
#[derive(Debug, Clone)]
pub struct LaptopSim {
    /// Mode byte per zone (CPU, GPU).
    pub modes: [u8; 2],
    /// Boost per cluster (CPU, GPU).
    pub boost: [u8; 2],
    /// Fan speed per zone, in hundreds of RPM.
    pub fans: [u8; 2],
    pub temps: (u8, u8),
    /// The charge limit byte; `None`: the 2020 firmware, which echoes class 07 and keeps nothing.
    pub charge: Option<u8>,
    /// The byte it keeps for Performance: 2, or 1 (Gaming) on the 2020 Blades.
    pub performance: u8,
}

impl LaptopSim {
    /// A newer Blade: every mode, boost, fans, temperatures and a charge limit (none set).
    pub fn modern() -> Self {
        LaptopSim { modes: [0, 0], boost: [1, 1], fans: [22, 24], temps: (48, 44), charge: Some(0x50), performance: 2 }
    }

    /// A 2020 Blade: Gaming for Performance, no fan speeds, a charge limit only echoed.
    pub fn base_2020() -> Self {
        LaptopSim { charge: None, performance: 1, ..LaptopSim::modern() }
    }

    fn handle(&mut self, c: Command, a: &[u8]) -> (Status, Vec<u8>) {
        let ok = |v: Vec<u8>| (Status::Success, v);
        let zone = |z: u8| matches!(z, 1 | 2).then(|| z as usize - 1);
        match (c.class, c.id) {
            (0x0D, 0x82) => match zone(a[1]) {
                Some(z) => ok(vec![0, a[1], self.modes[z], 0]),
                None => (Status::Failed, vec![]),
            },
            (0x0D, 0x02) => match zone(a[1]) {
                // Modes 0, 4 and 5 everywhere; Performance only as this model's byte.
                Some(z) if matches!(a[2], 0 | 4 | 5) || a[2] == self.performance => {
                    self.modes[z] = a[2];
                    ok(a[..4].to_vec())
                }
                // The 2020 firmware takes a byte it doesn't have and keeps what it had.
                Some(_) if self.performance == 1 => ok(a[..4].to_vec()),
                _ => (Status::Failed, vec![]),
            },
            (0x0D, 0x87) => match zone(a[1]) {
                Some(z) => ok(vec![0, a[1], self.boost[z]]),
                None => (Status::Failed, vec![]),
            },
            (0x0D, 0x07) => match zone(a[1]) {
                // Boost is only kept in Custom.
                Some(z) if self.modes == [4, 4] => {
                    self.boost[z] = a[2];
                    ok(a[..3].to_vec())
                }
                Some(_) => ok(a[..3].to_vec()),
                None => (Status::Failed, vec![]),
            },
            (0x0D, 0x88) if self.performance == 2 => match zone(a[1]) {
                Some(z) => ok(vec![0, a[1], self.fans[z]]),
                None => (Status::Failed, vec![]),
            },
            (0x0D, 0x85) => ok(vec![2, self.temps.0, self.temps.1]),
            (0x07, 0x92) => ok(vec![self.charge.unwrap_or(a[0])]),
            (0x07, 0x12) => {
                if self.charge.is_some() {
                    self.charge = Some(a[0]);
                }
                ok(vec![a[0]])
            }
            _ => (Status::NotSupported, vec![]),
        }
    }
}

/// Everything the simulated device remembers. Tests read and tweak it via [`Sim::state`].
#[derive(Debug, Clone)]
pub struct SimState {
    /// The only transaction id the device answers; others get no reply.
    pub txid: u8,
    /// A mouse dock's own light, answering [`crate::device::DOCK_TXID`] like the #39 dock:
    /// the last `0F:02` it took on LED 15 (`[effect, flags, rate, ...]`). It refuses the
    /// Battery Level effect (14). `None`: no dock answers that txid.
    pub dock_light: Option<Vec<u8>>,
    pub serial: String,
    pub firmware: (u8, u8),
    /// `None` = the device has no DPI sensor (keyboards).
    pub dpi: Option<(u16, u16)>,
    pub polling_code: u8,
    /// High-speed polling code (`00:C0`), or `None` when the device doesn't have it.
    pub polling_hs: Option<u8>,
    /// DPI stages as the device reports them: `(active, [(x, y)])`.
    pub dpi_stages: Option<(u8, Vec<(u16, u16)>)>,
    /// Sleep timer in seconds (`07:83`), and the auto-sleep switch where there is one.
    pub idle_seconds: Option<u16>,
    /// Laptops: Smart Dimming as (enabled, level), level 0 half, 1 quarter, 2 dark.
    pub smart_dimming: Option<(u8, u8)>,
    /// A Blade's embedded controller: performance, boost, fans, charge limit.
    pub laptop: Option<LaptopSim>,
    /// Keyboards: gaming mode bits (`00:08`); `None` where the device has none.
    pub game_mode: Option<u8>,
    pub auto_sleep: Option<bool>,
    /// The auto-sleep switch saved in the on-board slot, which the live one starts from.
    pub auto_sleep_saved: Option<bool>,
    /// Active on-board slot (`05:84`), when set. Lighting written to another slot is kept
    /// but not shown, like the DeathStalker V2 Pro in #37.
    pub active_slot: Option<u8>,
    /// On-board profile slots (`05:*`): slot id (1-5) -> 250-byte header. `None` = no multi-slot support.
    pub onboard_slots: Option<BTreeMap<u8, Vec<u8>>>,
    /// On-device macro memory (`None` = no macros): id -> (header, steps). Sized like a Basilisk V3.
    pub macros: Option<BTreeMap<u16, SimMacro>>,
    /// Bytes freed by deleted macros, not reusable until the memory is compacted.
    pub macro_recyclable: u32,
    /// What a receiver reports as paired (`00:BF`): `(connected, pid)`.
    pub paired: Vec<(bool, u16)>,
    pub battery: Option<u8>,
    pub charging: bool,
    /// LED ids that exist on the device.
    pub leds: Vec<u8>,
    pub brightness: BTreeMap<u8, u8>,
    /// Brightness shown now after a write that isn't saved (store 0). Reads still answer
    /// the saved level, as a real Basilisk V3 does.
    pub live_brightness: BTreeMap<u8, u8>,
    /// Last effect per LED: `[effect, flags, rate, ...colors]`.
    pub effects: BTreeMap<u8, Vec<u8>>,
    /// Effects written to a saved slot (not live-only), as `0F:82` reads them back.
    pub saved_effects: BTreeMap<u8, Vec<u8>>,
    /// Per-key colors `rows x cols`, row-major.
    pub matrix: Option<(u8, u8, Vec<[u8; 3]>)>,
    /// Speaks the older `03:xx` lighting commands instead of `0F:xx`.
    pub standard: bool,
    /// Older command set: per-LED on/off and color, and the whole-grid effect.
    pub led_on: BTreeMap<u8, bool>,
    pub led_rgb: BTreeMap<u8, [u8; 3]>,
    pub grid_effect: Vec<u8>,
    /// Button assignments by (slot, button id, layer): (function, data).
    pub buttons: BTreeMap<(u8, u8, u8), (u8, [u8; 5])>,
    /// The mouse's own button id list (02:84), or `None` for a device that doesn't answer it.
    pub button_list: Option<Vec<u8>>,
    /// Keyboard key assignments (02:0D) by (slot, key id, layer): (function, data). Empty:
    /// the device doesn't answer key commands.
    pub keys: BTreeMap<(u8, u8, u8), (u8, [u8; 5])>,
    /// Answer this many reads with Busy before the real reply.
    pub busy_reads: u32,
    /// Scroll wheel settings by (class, SET command id, store): the value.
    pub scroll: BTreeMap<(u8, u8, u8), u8>,
    /// Every well-formed command received, in order.
    pub log: Vec<Command>,
    reply: Option<Report>,
}

impl SimState {
    fn new(serial: &str) -> Self {
        SimState {
            txid: 0x1F,
            serial: serial.into(),
            firmware: (1, 2),
            dpi: None,
            polling_code: 0x01,
            polling_hs: None,
            dpi_stages: None,
            macros: None,
            macro_recyclable: 0,
            idle_seconds: None,
            smart_dimming: None,
            laptop: None,
            game_mode: None,
            auto_sleep: None,
            auto_sleep_saved: None,
            active_slot: None,
            onboard_slots: None,
            paired: Vec::new(),
            dock_light: None,
            battery: None,
            charging: false,
            leds: Vec::new(),
            brightness: BTreeMap::new(),
            live_brightness: BTreeMap::new(),
            effects: BTreeMap::new(),
            saved_effects: BTreeMap::new(),
            matrix: None,
            standard: false,
            led_on: BTreeMap::new(),
            led_rgb: BTreeMap::new(),
            grid_effect: Vec::new(),
            buttons: BTreeMap::new(),
            button_list: None,
            keys: BTreeMap::new(),
            busy_reads: 0,
            scroll: BTreeMap::new(),
            log: Vec::new(),
            reply: None,
        }
    }

    /// A write to a saved slot that isn't the active one: accepted, but not what shows.
    /// The dock's own light (see [`SimState::dock_light`]).
    fn handle_dock(&mut self, c: Command, a: &[u8], size: u8) -> (Status, Vec<u8>) {
        let led = crate::device::DOCK_LED;
        match c {
            cmd::MATRIX_EFFECT if a[1] == led && a[2] == 14 => (Status::NotSupported, vec![]),
            cmd::MATRIX_EFFECT if a[1] == led => {
                self.dock_light = Some(a[2..size as usize].to_vec());
                (Status::Success, a[..size as usize].to_vec())
            }
            cmd::MATRIX_BRIGHTNESS if a[1] == led => (Status::Success, a[..3].to_vec()),
            _ => (Status::Failed, vec![]),
        }
    }

    fn hidden_slot(&self, store: u8) -> bool {
        store != 0 && self.active_slot.is_some_and(|slot| slot != store)
    }

    /// On-board profile slot commands (class 05, from Synapse 4's `obmEngine`).
    fn handle_onboard(&mut self, c: Command, a: &[u8], size: u8) -> (Status, Vec<u8>) {
        use Status::{Failed, NotSupported, Success};
        let ok = |v: Vec<u8>| (Success, v);
        if self.onboard_slots.is_none() {
            return if c == cmd::ACTIVE_SLOT.get() {
                match (self.active_slot, self.buttons.is_empty()) {
                    (Some(slot), _) => ok(vec![slot]),
                    (None, true) => (NotSupported, vec![]),
                    (None, false) => ok(vec![1]),
                }
            } else {
                (NotSupported, vec![])
            };
        }
        match c {
            c if c == cmd::PROFILE_COUNT.get() => {
                let n = self.onboard_slots.as_ref().map_or(0, BTreeMap::len) as u8;
                ok(vec![n])
            }
            c if c == cmd::PROFILE_IDS.get() => {
                let slots = self.onboard_slots.as_ref().unwrap();
                let mut v = vec![cmd::MAX_ONBOARD_SLOTS];
                v.extend(slots.keys().copied());
                ok(v)
            }
            cmd::PROFILE_CREATE => {
                let slot = a[0];
                if !(1..=cmd::MAX_ONBOARD_SLOTS).contains(&slot) {
                    return (Failed, vec![]);
                }
                let slots = self.onboard_slots.as_mut().unwrap();
                slots.entry(slot).or_insert_with(|| vec![0u8; cmd::PROFILE_HEADER_LEN]);
                // Initialize new slot buttons from an existing slot's defaults when missing.
                let source_slot = slots.keys().copied().find(|&s| s != slot).unwrap_or(1);
                let defaults: Vec<_> = self
                    .buttons
                    .iter()
                    .filter(|((s, _, _), _)| *s == source_slot)
                    .map(|((_, id, layer), &val)| ((*id, *layer), val))
                    .collect();
                for ((id, layer), val) in defaults {
                    self.buttons.entry((slot, id, layer)).or_insert(val);
                }
                ok(vec![slot])
            }
            cmd::PROFILE_DELETE => {
                let slot = a[0];
                let slots = self.onboard_slots.as_mut().unwrap();
                if !slots.contains_key(&slot) || slots.len() <= 1 {
                    return (Failed, vec![]);
                }
                slots.remove(&slot);
                self.buttons.retain(|(s, _, _), _| *s != slot);
                if self.active_slot == Some(slot) {
                    self.active_slot = slots.keys().next().copied();
                }
                ok(vec![slot])
            }
            c if c == cmd::ACTIVE_SLOT.get() => ok(vec![self.active_slot.unwrap_or(1)]),
            cmd::ACTIVE_SLOT => {
                let slot = a[0];
                if !self.onboard_slots.as_ref().unwrap().contains_key(&slot) {
                    return (Failed, vec![]);
                }
                self.active_slot = Some(slot);
                ok(vec![slot])
            }
            c if c == cmd::PROFILE_NAME.get() => {
                let slot = a[0];
                let off = u16::from_be_bytes([a[1], a[2]]) as usize;
                let n = (size as usize).saturating_sub(5);
                let Some(head) = self.onboard_slots.as_ref().unwrap().get(&slot) else {
                    return (Failed, vec![]);
                };
                if off + n > head.len() {
                    return (Failed, vec![]);
                }
                let mut v = vec![slot, a[1], a[2], a[3], a[4]];
                v.extend_from_slice(&head[off..off + n]);
                ok(v)
            }
            cmd::PROFILE_NAME => {
                let slot = a[0];
                let off = u16::from_be_bytes([a[1], a[2]]) as usize;
                let n = (size as usize).saturating_sub(5);
                let Some(head) = self.onboard_slots.as_mut().unwrap().get_mut(&slot) else {
                    return (Failed, vec![]);
                };
                if off + n > head.len() {
                    return (Failed, vec![]);
                }
                head[off..off + n].copy_from_slice(&a[5..5 + n]);
                ok(a[..size as usize].to_vec())
            }
            _ => (NotSupported, vec![]),
        }
    }

    /// Macro memory commands, like the Basilisk V3: ids 1-100, 90 KB.
    fn handle_macro(&mut self, c: Command, a: &[u8], size: u8) -> (Status, Vec<u8>) {
        use Status::{Failed, NotSupported, Success};
        const MAX_BYTES: u32 = 92160;
        let recyclable = self.macro_recyclable;
        let Some(macros) = self.macros.as_mut() else { return (NotSupported, vec![]) };
        let used: u32 = macros.values().map(|(_, d)| crate::macros::footprint(d.len() as u32)).sum();
        let id = u16::from_be_bytes([a[0], a[1]]);
        let be32 = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
        match c {
            c if c == cmd::MACRO_STORAGE.get() => {
                let mut v = vec![0, 100];
                for n in [MAX_BYTES, MAX_BYTES - used - recyclable, recyclable] {
                    v.extend(n.to_be_bytes());
                }
                (Success, v)
            }
            c if c == cmd::MACRO_COUNT.get() => (Success, (macros.len() as u16).to_be_bytes().to_vec()),
            c if c == cmd::MACRO_IDS.get() => {
                let offset = id as usize; // the first two bytes are the offset here
                let n = (size as usize - 4) / 2;
                let mut v = vec![a[0], a[1], 0, n as u8];
                v.extend(macros.keys().skip(offset).take(n).flat_map(|k| k.to_be_bytes()));
                (Success, v)
            }
            cmd::MACRO_ALLOCATE => {
                if id == 0 || id > 100 || macros.contains_key(&id) {
                    return (Failed, vec![]);
                }
                macros.insert(id, (vec![0; cmd::MACRO_HEADER_LEN], vec![0; be32(&a[2..])]));
                (Success, a[..6].to_vec())
            }
            c if c == cmd::MACRO_ALLOCATE.get() => match macros.get(&id) {
                Some((_, d)) => {
                    let mut v = id.to_be_bytes().to_vec();
                    v.extend((d.len() as u32).to_be_bytes());
                    (Success, v)
                }
                None => (Failed, vec![]),
            },
            cmd::MACRO_NAME | cmd::MACRO_DATA => {
                let (start, at, len) = if c == cmd::MACRO_NAME {
                    (6, u16::from_be_bytes([a[2], a[3]]) as usize, size as usize - 6)
                } else {
                    (7, be32(&a[2..]), a[6] as usize)
                };
                let Some(entry) = macros.get_mut(&id) else { return (Failed, vec![]) };
                let buf = if c == cmd::MACRO_NAME { &mut entry.0 } else { &mut entry.1 };
                if at + len > buf.len() {
                    return (Failed, vec![]);
                }
                buf[at..at + len].copy_from_slice(&a[start..start + len]);
                (Success, a[..size as usize].to_vec())
            }
            c if c == cmd::MACRO_NAME.get() || c == cmd::MACRO_DATA.get() => {
                let Some(entry) = macros.get(&id) else { return (Failed, vec![]) };
                let (head, at, len, buf) = if c == cmd::MACRO_NAME.get() {
                    (6, u16::from_be_bytes([a[2], a[3]]) as usize, size as usize - 6, &entry.0)
                } else {
                    (7, be32(&a[2..]), a[6] as usize, &entry.1)
                };
                let end = (at + len).min(buf.len());
                let mut v = a[..head].to_vec();
                if c == cmd::MACRO_DATA.get() {
                    v[6] = end.saturating_sub(at) as u8;
                }
                v.extend_from_slice(buf.get(at..end).unwrap_or(&[]));
                (Success, v)
            }
            cmd::MACRO_DELETE => match macros.remove(&id) {
                Some((_, d)) => {
                    self.macro_recyclable += crate::macros::footprint(d.len() as u32);
                    (Success, a[..2].to_vec())
                }
                None => (Failed, vec![]),
            },
            _ => (NotSupported, vec![]),
        }
    }

    /// Per-key color at `(row, col)`.
    pub fn key(&self, row: u8, col: u8) -> Option<[u8; 3]> {
        let (rows, cols, frame) = self.matrix.as_ref()?;
        (row < *rows && col < *cols).then(|| frame[row as usize * *cols as usize + col as usize])
    }

    fn handle(&mut self, c: Command, a: &[u8], size: u8) -> (Status, Vec<u8>) {
        use Status::{Failed, NotSupported, Success};
        let ok = |v: Vec<u8>| (Success, v);
        // Each device speaks one lighting generation and ignores the other.
        let old_lighting = c.class == 0x03 && c.id & 0x80 == 0;
        if (self.standard && c.class == 0x0F) || (!self.standard && old_lighting) {
            return (NotSupported, vec![]);
        }
        let known = |s: &Self, led: u8| s.leds.contains(&led);
        match c {
            c if c == cmd::FIRMWARE.get() => ok(vec![self.firmware.0, self.firmware.1]),
            c if c == cmd::SERIAL.get() => {
                let mut v = self.serial.as_bytes().to_vec();
                v.resize(cmd::SERIAL_SIZE as usize, 0);
                ok(v)
            }
            c if c == cmd::DPI.get() => match self.dpi {
                Some((x, y)) => {
                    let ([xh, xl], [yh, yl]) = (x.to_be_bytes(), y.to_be_bytes());
                    ok(vec![a[0], xh, xl, yh, yl, 0, 0])
                }
                None => (NotSupported, vec![]),
            },
            cmd::DPI => {
                let x = u16::from_be_bytes([a[1], a[2]]);
                let y = u16::from_be_bytes([a[3], a[4]]);
                match self.dpi {
                    None => (NotSupported, vec![]),
                    Some(_) if x == 0 || y == 0 => (Failed, vec![]),
                    Some(_) => {
                        self.dpi = Some((x, y));
                        ok(a[..7].to_vec())
                    }
                }
            }
            c if c == cmd::BUTTON.get() => match self.buttons.get(&(a[0], a[1], a[2])) {
                // Like the real mouse: size byte 1 whatever the function's data length.
                Some(&(function, d)) => ok(vec![a[0], a[1], a[2], function, 1, d[0], d[1], d[2], d[3], d[4]]),
                None => (Failed, vec![]),
            },
            c if c == cmd::BUTTON_IDS.get() => match &self.button_list {
                Some(ids) => ok([vec![ids.len() as u8], ids.clone()].concat()),
                None => (NotSupported, vec![]),
            },
            cmd::BUTTON => {
                if !self.buttons.contains_key(&(1, a[1], a[2])) {
                    return (Failed, vec![]);
                }
                self.buttons.insert((a[0], a[1], a[2]), (a[3], [a[5], a[6], a[7], a[8], a[9]]));
                ok(a[..10].to_vec())
            }
            c if c == cmd::KEY.get() => match self.keys.get(&(a[0], a[1], a[2])) {
                Some(&(function, d)) => ok(vec![a[0], a[1], a[2], function, 1, d[0], d[1], d[2], d[3], d[4]]),
                None if self.keys.is_empty() => (NotSupported, vec![]),
                None => (Failed, vec![]),
            },
            cmd::KEY => {
                if !self.keys.contains_key(&(1, a[1], a[2])) {
                    return (if self.keys.is_empty() { NotSupported } else { Failed }, vec![]);
                }
                self.keys.insert((a[0], a[1], a[2]), (a[3], [a[5], a[6], a[7], a[8], a[9]]));
                ok(a[..10].to_vec())
            }
            c if c == cmd::KEY_IDS => {
                if self.keys.is_empty() {
                    return (NotSupported, vec![]);
                }
                let ids = self.keys.keys().filter(|k| k.0 == a[0] && k.2 == a[1]).map(|k| k.1);
                ok([a[0], a[1]].into_iter().chain(ids).collect())
            }
            c if c.class == 0x05 => self.handle_onboard(c, a, size),
            c if c == cmd::POLLING.get() => ok(vec![self.polling_code]),
            cmd::POLLING => {
                if cmd::polling_hz(a[0]).is_none() {
                    return (Failed, vec![]);
                }
                self.polling_code = a[0];
                ok(vec![a[0]])
            }
            c if c == cmd::DPI_STAGES.get() => match &self.dpi_stages {
                Some((active, stages)) => {
                    let mut v = vec![a[0], *active, stages.len() as u8];
                    for (i, &(x, y)) in stages.iter().enumerate() {
                        let ([xh, xl], [yh, yl]) = (x.to_be_bytes(), y.to_be_bytes());
                        v.extend([i as u8 + 1, xh, xl, yh, yl, 0, 0]);
                    }
                    ok(v)
                }
                None => (NotSupported, vec![]),
            },
            cmd::DPI_STAGES => {
                let (active, n) = (a[1], a[2] as usize);
                let well_formed = (1..=cmd::MAX_DPI_STAGES).contains(&n)
                    && (1..=n as u8).contains(&active)
                    && size as usize == 7 * n + 3
                    && (0..n).all(|i| a[3 + 7 * i] == i as u8);
                match (&self.dpi_stages, well_formed) {
                    (None, _) => (NotSupported, vec![]),
                    (Some(_), false) => (Failed, vec![]),
                    (Some(_), true) => {
                        let stages: Vec<(u16, u16)> = (0..n)
                            .map(|i| {
                                let s = &a[3 + 7 * i..];
                                (u16::from_be_bytes([s[1], s[2]]), u16::from_be_bytes([s[3], s[4]]))
                            })
                            .collect();
                        self.dpi = Some(stages[active as usize - 1]);
                        self.dpi_stages = Some((active, stages));
                        ok(a[..size as usize].to_vec())
                    }
                }
            }
            c if c == cmd::IDLE_TIME.get() => match self.idle_seconds {
                Some(secs) => ok(secs.to_be_bytes().to_vec()),
                None => (NotSupported, vec![]),
            },
            cmd::IDLE_TIME => match self.idle_seconds {
                Some(_) => {
                    // Like most mice: 1 to 15 minutes, or up to 60 with an auto-sleep switch.
                    let secs = u16::from_be_bytes([a[0], a[1]]);
                    let max = if self.auto_sleep.is_some() { 3600 } else { 900 };
                    if (60..=max).contains(&secs) {
                        self.idle_seconds = Some(secs);
                    }
                    ok(a[..2].to_vec())
                }
                None => (NotSupported, vec![]),
            },
            c if c.class == 0x0D || (c.class == 0x07 && c.id & 0x7F == 0x12) => match self.laptop.as_mut() {
                Some(l) => l.handle(c, a),
                None => (NotSupported, vec![]),
            },
            c if c == cmd::SMART_DIMMING.get() => match self.smart_dimming {
                Some((on, level)) => ok(vec![a[0], on, level]),
                None => (NotSupported, vec![]),
            },
            cmd::SMART_DIMMING => match self.smart_dimming {
                Some(_) if a[1] <= 1 && a[2] <= 2 => {
                    self.smart_dimming = Some((a[1], a[2]));
                    ok(a[..3].to_vec())
                }
                _ => (NotSupported, vec![]),
            },
            c if c == cmd::GAME_MODE.get() => match self.game_mode {
                Some(bits) => ok(vec![bits, 0, 0, 0]),
                None => (NotSupported, vec![]),
            },
            cmd::GAME_MODE => match self.game_mode {
                Some(_) => {
                    self.game_mode = Some(a[0]);
                    ok(a[..4].to_vec())
                }
                None => (NotSupported, vec![]),
            },
            c if c == cmd::AUTO_SLEEP.get() => match self.auto_sleep {
                Some(on) => ok(vec![0, on as u8]),
                None => (NotSupported, vec![]),
            },
            cmd::AUTO_SLEEP => match self.auto_sleep {
                Some(_) if a[0] != 0 => {
                    self.auto_sleep_saved = Some(a[1] == 1);
                    ok(a[..2].to_vec())
                }
                Some(_) => {
                    self.auto_sleep = Some(a[1] == 1);
                    ok(a[..2].to_vec())
                }
                None => (NotSupported, vec![]),
            },
            c if c.class == 0x06 => self.handle_macro(c, a, size),
            c if c == cmd::POLLING_HS.get() => match self.polling_hs {
                Some(code) => ok(vec![0, code]),
                None => (NotSupported, vec![]),
            },
            cmd::POLLING_HS => match (self.polling_hs, cmd::polling_hs_hz(a[1])) {
                (Some(_), Some(_)) => {
                    self.polling_hs = Some(a[1]);
                    ok(vec![0, a[1]])
                }
                (None, _) => (NotSupported, vec![]),
                (Some(_), None) => (Failed, vec![]),
            },
            c if c == cmd::WIRELESS_DEVICES.get() => match self.paired.is_empty() {
                true => (NotSupported, vec![]),
                false => {
                    let mut v = vec![self.paired.len() as u8];
                    for &(connected, pid) in &self.paired {
                        v.push(connected as u8);
                        v.extend(pid.to_be_bytes());
                    }
                    ok(v)
                }
            },
            c if c == cmd::BATTERY.get() => match self.battery {
                Some(level) => ok(vec![0, level]),
                None => (NotSupported, vec![]),
            },
            c if c == cmd::CHARGING.get() => match self.battery {
                Some(_) => ok(vec![0, self.charging as u8]),
                None => (NotSupported, vec![]),
            },
            c if c == cmd::MATRIX_BRIGHTNESS.get() => match self.brightness.get(&a[1]) {
                Some(&v) => ok(vec![a[0], a[1], v]),
                None if self.leds.contains(&a[1]) => ok(vec![a[0], a[1], 255]),
                None => (Failed, vec![]),
            },
            cmd::MATRIX_BRIGHTNESS => {
                if !self.leds.contains(&a[1]) {
                    return (Failed, vec![]);
                }
                if self.hidden_slot(a[0]) {
                    return ok(a[..3].to_vec());
                }
                if a[0] != cmd::NOSTORE {
                    self.brightness.insert(a[1], a[2]);
                }
                self.live_brightness.insert(a[1], a[2]);
                ok(a[..3].to_vec())
            }
            cmd::MATRIX_EFFECT => {
                // LED 0 addresses the whole device (used by the custom-frame effect).
                let led = a[1];
                if led != 0 && !self.leds.contains(&led) {
                    return (Failed, vec![]);
                }
                if a[2] == cmd::EFFECT_CUSTOM_FRAME && self.matrix.is_none() {
                    return (NotSupported, vec![]);
                }
                if self.hidden_slot(a[0]) {
                    return ok(a[..size as usize].to_vec());
                }
                self.effects.insert(led, a[2..size as usize].to_vec());
                if a[0] != cmd::NOSTORE {
                    self.saved_effects.insert(led, a[2..size as usize].to_vec());
                }
                ok(a[..size as usize].to_vec())
            }
            c if c == cmd::MATRIX_EFFECT.get() => match self.saved_effects.get(&a[1]) {
                Some(e) => ok([&a[..2], &e[..]].concat()),
                None => (NotSupported, vec![]),
            },
            cmd::MATRIX_FRAME => {
                let Some((rows, cols, frame)) = self.matrix.as_mut() else {
                    return (NotSupported, vec![]);
                };
                let (row, start, end) = (a[2], a[3] as usize, a[4] as usize);
                let keys = end.wrapping_sub(start).wrapping_add(1);
                if row >= *rows || end < start || end >= *cols as usize || size as usize != 5 + 3 * keys {
                    return (Failed, vec![]);
                }
                let base = row as usize * *cols as usize;
                for (i, rgb) in a[5..5 + 3 * keys].chunks(3).enumerate() {
                    frame[base + start + i] = [rgb[0], rgb[1], rgb[2]];
                }
                ok(vec![])
            }
            c if c == cmd::LED_BRIGHTNESS.get() => match known(self, a[1]) {
                true => ok(vec![a[0], a[1], self.brightness.get(&a[1]).copied().unwrap_or(255)]),
                false => (Failed, vec![]),
            },
            cmd::LED_STATE | cmd::LED_RGB | cmd::LED_EFFECT | cmd::LED_BRIGHTNESS if !known(self, a[1]) => {
                (Failed, vec![])
            }
            cmd::LED_STATE => {
                self.led_on.insert(a[1], a[2] != 0);
                ok(a[..3].to_vec())
            }
            cmd::LED_RGB => {
                self.led_rgb.insert(a[1], [a[2], a[3], a[4]]);
                ok(a[..5].to_vec())
            }
            cmd::LED_EFFECT => {
                self.effects.insert(a[1], vec![a[2]]);
                ok(a[..3].to_vec())
            }
            cmd::LED_BRIGHTNESS => {
                self.brightness.insert(a[1], a[2]);
                ok(a[..3].to_vec())
            }
            cmd::GRID_EFFECT => {
                if self.matrix.is_none() {
                    return (NotSupported, vec![]);
                }
                self.grid_effect = a[..size as usize].to_vec();
                ok(self.grid_effect.clone())
            }
            cmd::GRID_FRAME => {
                let Some((rows, cols, frame)) = self.matrix.as_mut() else {
                    return (NotSupported, vec![]);
                };
                let (row, start, end) = (a[1], a[2] as usize, a[3] as usize);
                let keys = end.wrapping_sub(start).wrapping_add(1);
                if size != cmd::GRID_FRAME_SIZE || a[0] != 0xFF || row >= *rows || end < start
                    || end >= *cols as usize || 4 + 3 * keys > 80
                {
                    return (Failed, vec![]);
                }
                let base = row as usize * *cols as usize;
                for (i, rgb) in a[4..4 + 3 * keys].chunks(3).enumerate() {
                    frame[base + start + i] = [rgb[0], rgb[1], rgb[2]];
                }
                ok(vec![])
            }
            // Scroll wheel settings, `[store, value]`, by (class, SET id, store).
            c if self.scroll.keys().any(|&(class, id, _)| class == c.class && id == c.id & 0x7F) => {
                let key = (c.class, c.id & 0x7F, a[0]);
                match c.id & 0x80 != 0 {
                    true => match self.scroll.get(&key) {
                        Some(&v) => ok(vec![a[0], v]),
                        None => (Failed, vec![]),
                    },
                    false => {
                        self.scroll.insert(key, a[1]);
                        ok(a[..2].to_vec())
                    }
                }
            }
            _ => (NotSupported, vec![]),
        }
    }
}

/// A simulated device. Clones share state, so a test can keep one and hand another
/// to a [`Device`].
#[derive(Clone)]
pub struct Sim(Arc<Mutex<SimState>>);

impl Sim {
    pub fn new(state: SimState) -> Self {
        Sim(Arc::new(Mutex::new(state)))
    }

    /// Wired mouse shaped like a Basilisk V3: DPI, polling, three lighting zones.
    pub fn mouse() -> Self {
        let mut s = SimState::new("SIMMOUSE0001");
        s.dpi = Some((800, 800));
        s.dpi_stages = Some((2, vec![(400, 400), (800, 800), (1000, 1000), (1300, 1300), (6400, 6400)]));
        s.macros = Some(BTreeMap::new());
        s.active_slot = Some(1);
        s.onboard_slots = Some(BTreeMap::from([(1, vec![0u8; cmd::PROFILE_HEADER_LEN])]));
        s.leds = vec![1, 4, 10];
        // The Basilisk V3's factory buttons, as read from the real mouse, in the live
        // slot and the active saved slot, both layers.
        let factory: [(u8, u8, [u8; 5]); 9] = [
            (1, 1, [1, 0, 0, 0, 0]),
            (2, 1, [2, 0, 0, 0, 0]),
            (3, 1, [3, 0, 0, 0, 0]),
            (4, 1, [4, 0, 0, 0, 0]),
            (5, 1, [5, 0, 0, 0, 0]),
            (14, 7, [4, 0, 0, 0, 0]),
            (15, 6, [5, 0x01, 0x90, 0x01, 0x90]),
            (52, 14, [0x68, 0, 0x14, 0, 0]),
            (96, 6, [6, 0, 0, 0, 0]),
        ];
        for slot in [0, 1] {
            for layer in [0, 1] {
                for (id, function, data) in factory {
                    s.buttons.insert((slot, id, layer), (function, data));
                }
            }
        }
        Sim::new(s)
    }

    pub fn wireless_mouse() -> Self {
        let mut s = SimState::new("SIMWLMOUSE01");
        s.txid = 0x3F;
        s.dpi = Some((1600, 1600));
        s.battery = Some(191); // 75 %
        s.idle_seconds = Some(300);
        s.charging = true;
        s.leds = vec![4];
        Sim::new(s)
    }

    /// Wireless Naga with the 12-button side grid (factory keys 1-9, 0, -, =).
    pub fn naga() -> Self {
        let mut s = SimState::new("SIMNAGA00001");
        s.dpi = Some((1600, 1600));
        s.dpi_stages = Some((3, vec![(400, 400), (800, 800), (1600, 1600), (3200, 3200), (6400, 6400)]));
        s.battery = Some(0xE9);
        s.idle_seconds = Some(180);
        s.auto_sleep = Some(true);
        s.macros = Some(BTreeMap::new());
        s.active_slot = Some(1);
        s.onboard_slots = Some(BTreeMap::from([(1, vec![0u8; cmd::PROFILE_HEADER_LEN])]));
        s.leds = vec![4];
        // A HyperScroll wheel as a Naga V3 Pro showed it: tactile, all modes in the cycle,
        // acceleration and Smart-Reel off at medium.
        for store in [0, 1] {
            for (c, v) in [
                (cmd::SCROLL_MODE, 0),
                (cmd::SCROLL_MODES_ENABLED, 7),
                (cmd::SCROLL_ACCELERATION, 0),
                (cmd::SCROLL_ACCELERATION_LEVEL, 2),
                (cmd::SMART_REEL, 0),
                (cmd::SMART_REEL_LEVEL, 2),
            ] {
                s.scroll.insert((c.class, c.id, store), v);
            }
        }
        let mut factory: Vec<(u8, u8, [u8; 5])> = vec![
            (1, 1, [1, 0, 0, 0, 0]),
            (2, 1, [2, 0, 0, 0, 0]),
            (3, 1, [3, 0, 0, 0, 0]),
            (4, 1, [4, 0, 0, 0, 0]),
            (5, 1, [5, 0, 0, 0, 0]),
            (52, 14, [0x68, 0, 0x14, 0, 0]),
            (53, 14, [0x69, 0, 0x14, 0, 0]),
            (96, 6, [6, 0, 0, 0, 0]),
        ];
        let grid_keys = [0x1E, 0x1F, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x2D, 0x2E];
        factory.extend(grid_keys.iter().enumerate().map(|(i, &usage)| (64 + i as u8, 2, [0, usage, 0, 0, 0])));
        for slot in [0, 1] {
            for layer in [0, 1] {
                for &(id, function, data) in &factory {
                    s.buttons.insert((slot, id, layer), (function, data));
                }
            }
        }
        Sim::new(s)
    }

    /// Full-size keyboard: one backlight zone and a 6 x 22 per-key grid.
    pub fn keyboard() -> Self {
        let mut s = SimState::new("SIMKEYBOARD1");
        s.txid = 0xFF;
        s.leds = vec![5];
        s.matrix = Some((6, 22, vec![[0; 3]; 6 * 22]));
        s.game_mode = Some(0);
        with_keys(&mut s);
        Sim::new(s)
    }

    /// Pre-2019 style keyboard: older `03:xx` lighting commands, a logo LED and a 6 x 22 grid.
    pub fn old_keyboard() -> Self {
        let mut s = SimState::new("SIMOLDKEYBD1");
        s.txid = 0xFF;
        s.standard = true;
        s.leds = vec![5, 4];
        s.matrix = Some((6, 22, vec![[0; 3]; 6 * 22]));
        Sim::new(s)
    }

    pub fn state(&self) -> MutexGuard<'_, SimState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The database entry this simulator pretends to be, if it's one of the built-ins.
    pub fn spec_for(pid: u16) -> Option<DeviceSpec> {
        let json = match pid {
            MOUSE_PID => MOUSE_SPEC,
            WIRELESS_MOUSE_PID => WIRELESS_MOUSE_SPEC,
            KEYBOARD_PID => KEYBOARD_SPEC,
            OLD_KEYBOARD_PID => OLD_KEYBOARD_SPEC,
            NAGA_PID => NAGA_SPEC,
            _ => return None,
        };
        Some(serde_json::from_str(json).expect("built-in simulator spec"))
    }

    /// Open as a [`Device`], probing the txid like real discovery does.
    pub fn open(&self, pid: u16, spec: Option<DeviceSpec>) -> Option<Device> {
        let path = CString::new(format!("sim:{pid:04X}")).expect("no NUL");
        Device::open(Box::new(self.clone()), pid, 0, path, &TXID_CANDIDATES, spec)
    }
}

impl Transport for Sim {
    fn send_feature_report(&self, data: &[u8]) -> Result<()> {
        if data.len() != REPORT_LEN + 1 || data[0] != 0 {
            return Err(Error::InvalidArg(format!("simulator: bad report ({} bytes)", data.len())));
        }
        let mut body = [0u8; REPORT_LEN];
        body.copy_from_slice(&data[1..]);
        let req = Report(body);
        let mut s = self.state();
        let command = req.command();

        let to_dock = req.txid() == crate::device::DOCK_TXID && req.txid() != s.txid && s.dock_light.is_some();
        if req.txid() != s.txid && !to_dock {
            s.reply = None; // a real device ignores other transaction ids
            return Ok(());
        }
        let (status, args) = if checksum(&body) != body[88] {
            (Status::Failed, Vec::new())
        } else if to_dock {
            s.handle_dock(command, req.args(), body[5])
        } else {
            s.log.push(command);
            s.handle(command, req.args(), body[5])
        };
        let mut reply = Report::request(req.txid(), command, body[5], &args);
        reply.0[0] = match status {
            Status::New => 0,
            Status::Busy => 1,
            Status::Success => 2,
            Status::Failed => 3,
            Status::Timeout => 4,
            Status::NotSupported => 5,
            Status::Unknown(b) => b,
        };
        reply.0[88] = checksum(&reply.0);
        s.reply = Some(reply);
        Ok(())
    }

    fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
        let mut s = self.state();
        let mut out = s.reply.clone().map(|r| r.0).unwrap_or([0; REPORT_LEN]);
        if s.reply.is_some() && s.busy_reads > 0 {
            s.busy_reads -= 1;
            out[0] = 1;
        }
        let n = buf.len().min(REPORT_LEN + 1);
        buf[0] = 0;
        buf[1..n].copy_from_slice(&out[..n - 1]);
        Ok(n)
    }

    fn read_delay(&self) -> Duration {
        Duration::ZERO
    }
}

/// Simulated devices listed in `SECBIRD_SIM`: `all`, or comma-separated [`PRESETS`] names.
pub fn from_env() -> Vec<Device> {
    let Ok(list) = std::env::var("SECBIRD_SIM") else { return Vec::new() };
    let names: Vec<&str> = match list.trim() {
        "all" => PRESETS.to_vec(),
        list => list.split(',').map(str::trim).collect(),
    };
    let db = crate::db::Db::builtin().unwrap_or_default();
    names.into_iter().filter_map(|name| open_preset(name, &db)).collect()
}

/// One [`PRESETS`] device, opened as discovery would open the hardware.
pub fn open_preset(name: &str, db: &crate::db::Db) -> Option<Device> {
    if name == "blackshark-v2-pro" {
        return open_blackshark(db, Some((0x01, 80))).map(|dev| dev.with_thx(Box::<crate::thx::sim::Service>::default()));
    }
    if name == "headset" {
        let path = CString::new("sim:headset").expect("no NUL");
        let pid = crate::headset::PID;
        return Device::open(Box::new(HeadsetSim::new()), pid, 5, path, &[], db.get(pid).cloned());
    }
    let (sim, pid) = preset(name)?;
    // Fake product ids carry their own spec; real ones use the device list, as for hardware.
    let spec = Sim::spec_for(pid).or_else(|| db.get(pid).cloned());
    let mut dev = sim.open(pid, spec)?;
    dev.identify_receiver(db);
    Some(dev)
}

/// Every preset `SECBIRD_SIM=all` loads.
pub const PRESETS: [&str; 25] = [
    "mouse", "wireless", "keyboard", "old-keyboard", "naga", "cobra", "dock", "dock-v2", "hyperpolling", "blackwidow",
    "goliathus", "firefly", "blade", "base-station", "naga-v2-pro", "huntsman", "blackwidow-v4", "deathstalker-tkl",
    "mini", "tartarus-pro", "tartarus-v2", "ornata", "blade-16", "headset", "blackshark-v2-pro",
];

fn open_blackshark(db: &crate::db::Db, power: Option<(u8, u8)>) -> Option<Device> {
    let pid = crate::blackshark::PID;
    let sim = BlackSharkSim { power, settings: Mutex::new((false, 900)), auto_off_reply: Mutex::new(false),
        sidetone: Mutex::new(-64), sidetone_reply: Mutex::new(false) };
    Device::open(Box::new(sim), pid, crate::blackshark::INTERFACE,
        c"sim:blackshark-v2-pro".into(), &[], db.get(pid).cloned())
}

struct BlackSharkSim {
    power: Option<(u8, u8)>,
    settings: Mutex<(bool, u16)>,
    auto_off_reply: Mutex<bool>,
    /// Signed sidetone byte, -64 (off) to -18, as read on a real 0528.
    sidetone: Mutex<i8>,
    sidetone_reply: Mutex<bool>,
}

impl Transport for BlackSharkSim {
    fn send_feature_report(&self, data: &[u8]) -> Result<()> {
        // Accept only the captured feature reports, including the zero padding.
        let battery = [0xFF, 0x0A, 0, 0xFD, 4, 0x12, 0xF1, 2, 5];
        let auto_off_read = [0xFF, 0x0A, 0, 0xFD, 4, 0x12, 0xF1, 2, 0x41];
        let auto_off_write = [0xFF, 0x0A, 0, 0xFF, 4, 0x12, 0xF1, 5, 0x41];
        let sidetone_read = [0xFF, 0x0A, 0, 0xFD, 4, 0, 0xF1, 5, 0x81, 0x60, 0xB4, 1];
        let sidetone_write = [0xFF, 0x0A, 0, 0xFF, 4, 0x0E, 0xF1, 5, 1, 4, 0];
        assert_eq!(data.len(), 64);
        *self.sidetone_reply.lock().unwrap() = false;
        if data.starts_with(&auto_off_write) {
            assert!(data[9] <= 1 && data[12..].iter().all(|&b| b == 0));
            assert!(self.power.is_some(), "writes need a live headset reply before sending");
            let seconds = u16::from_le_bytes([data[10], data[11]]);
            let mut settings = self.settings.lock().unwrap();
            if data[9] == 0 {
                assert_eq!(seconds, settings.1, "disabling preserves the stored timeout");
            } else {
                assert!(seconds.is_multiple_of(60) && (300..=14400).contains(&seconds));
            }
            *settings = (data[9] == 1, seconds);
        } else if data.starts_with(&sidetone_write) {
            let raw = data[11] as i8;
            assert!((-64..=-18).contains(&raw) && data[12..].iter().all(|&b| b == 0));
            assert!(self.power.is_some(), "writes need a live headset");
            *self.sidetone.lock().unwrap() = raw;
        } else if data.starts_with(&sidetone_read) {
            assert!(data[12..].iter().all(|&b| b == 0));
            *self.sidetone_reply.lock().unwrap() = true;
            *self.auto_off_reply.lock().unwrap() = false;
        } else {
            assert!((data.starts_with(&battery) || data.starts_with(&auto_off_read))
                && data[9..].iter().all(|&b| b == 0));
            *self.auto_off_reply.lock().unwrap() = data.starts_with(&auto_off_read);
        }
        Ok(())
    }

    fn get_feature_report(&self, data: &mut [u8]) -> Result<usize> {
        assert_eq!((data.len(), data[0]), (64, 0xFF));
        if *self.sidetone_reply.lock().unwrap() && self.power.is_some() {
            data[..11].copy_from_slice(&[0xFF, 0x0C, 5, 0xFE, 0, 4, 0x1F, 5, 0x81, 0x60, 0xB4]);
            data[11] = *self.sidetone.lock().unwrap() as u8;
            return Ok(data.len());
        }
        if *self.auto_off_reply.lock().unwrap() && self.power.is_some() {
            let (enabled, seconds) = *self.settings.lock().unwrap();
            data[..9].copy_from_slice(&[0xFF, 0x0C, 5, 0xFE, 0x12, 4, 0x1F, 5, 0x41]);
            data[9] = u8::from(enabled);
            data[10..12].copy_from_slice(&seconds.to_le_bytes());
            return Ok(data.len());
        }
        // The offline reply retains the old payload. The status header is the only difference.
        let mut reply = [0xFF, 0x0F, 5, 0xFE, 0x12, 4, 0x1F, 8, 5, 3, 5, 0x09, 0x0F, 0x18, 80];
        if let Some((state, level)) = self.power {
            reply[11] = state;
            reply[14] = level;
        } else {
            reply[1..3].copy_from_slice(&[1, 0]);
        }
        data[..reply.len()].copy_from_slice(&reply);
        Ok(data.len())
    }
}

/// A simulated device by name. The later ones copy devices users reported, under their real
/// product ids, so the editor treats them exactly as it treats the hardware.
pub fn preset(name: &str) -> Option<(Sim, u16)> {
    Some(match name {
        "mouse" => (Sim::mouse(), MOUSE_PID),
        "wireless" => (Sim::wireless_mouse(), WIRELESS_MOUSE_PID),
        "keyboard" => (Sim::keyboard(), KEYBOARD_PID),
        "old-keyboard" => (Sim::old_keyboard(), OLD_KEYBOARD_PID),
        "naga" => (Sim::naga(), NAGA_PID),
        // Cobra (wired), issue #1.
        "cobra" => {
            let mut s = SimState::new("SIMCOBRA0001");
            s.dpi = Some((800, 800));
            s.dpi_stages = Some((2, vec![(400, 400), (800, 800), (1600, 1600), (3200, 3200)]));
            s.leds = vec![4];
            s.macros = Some(BTreeMap::new());
            with_buttons(&mut s, &[(1, 1, [1, 0, 0, 0, 0]), (2, 1, [2, 0, 0, 0, 0]), (3, 1, [3, 0, 0, 0, 0]),
                (4, 1, [4, 0, 0, 0, 0]), (5, 1, [5, 0, 0, 0, 0]), (96, 6, [6, 0, 0, 0, 0])]);
            (Sim::new(s), 0x00A3)
        }
        // Mouse Dock Pro with a Basilisk V3 Pro on it, issues #3 and #6.
        "dock" => {
            let mut s = SimState::new("SIMDOCK00001");
            s.dpi = Some((1600, 1600));
            s.dpi_stages = Some((3, vec![(400, 400), (800, 800), (1600, 1600), (3200, 3200), (6400, 6400)]));
            s.polling_hs = Some(0x08);
            s.battery = Some(0xD0);
            s.charging = true;
            s.idle_seconds = Some(300);
            s.leds = vec![1, 4, 10];
            s.paired = vec![(true, 0x00AB)];
            s.dock_light = Some(vec![13, 1]);
            s.macros = Some(BTreeMap::new());
            with_buttons(&mut s, &[(1, 1, [1, 0, 0, 0, 0]), (2, 1, [2, 0, 0, 0, 0]), (3, 1, [3, 0, 0, 0, 0]),
                (4, 1, [4, 0, 0, 0, 0]), (5, 1, [5, 0, 0, 0, 0]), (14, 7, [4, 0, 0, 0, 0]),
                (15, 6, [5, 0x01, 0x90, 0x01, 0x90]), (52, 14, [0x68, 0, 0x14, 0, 0]), (53, 14, [0x69, 0, 0x14, 0, 0]), (96, 6, [6, 0, 0, 0, 0])]);
            (Sim::new(s), 0x00A4)
        }
        // Mouse Dock V2 Pro with a Naga V3 Pro on it, issue #61.
        "dock-v2" => {
            let sim = Sim::naga();
            {
                let mut s = sim.state();
                s.serial = "SIMDOCKV2001".into();
                s.polling_hs = Some(0x04);
                s.leds = vec![1, 4, 5];
                s.paired = vec![(true, 0x00E8)];
                s.dock_light = Some(vec![3, 0]);
            }
            (sim, 0x00F1)
        }
        // HyperPolling dongle (00B3) with a DeathAdder V3 Pro paired to it.
        "hyperpolling" => {
            let mut s = SimState::new("PM2327H26600383");
            s.dpi = Some((1600, 1600));
            s.polling_hs = Some(0x04);
            s.battery = Some(0xF3);
            s.charging = false;
            s.paired = vec![(true, 0x00B7)];
            (Sim::new(s), 0x00B3)
        }
        // BlackWidow V4 75%, issue #6: per-key grid, high-speed polling, no DPI.
        "blackwidow" => {
            let mut s = SimState::new("SIMBW75KEYS1");
            s.polling_hs = Some(0x08);
            s.leds = vec![5];
            s.matrix = Some((6, 16, vec![[0; 3]; 6 * 16]));
            (Sim::new(s), 0x02A5)
        }
        // Goliathus mousepad (reported on Reddit): one zone, no polling rate.
        "goliathus" => {
            let mut s = SimState::new("SIMGOLIATH01");
            s.txid = 0x3F;
            s.leds = vec![0];
            s.matrix = Some((1, 1, vec![[0; 3]]));
            (Sim::new(s), 0x0C01)
        }
        // Firefly V2 Pro mousepad: a strip of 17 LEDs.
        "firefly" => {
            let mut s = SimState::new("SIMFIREFLY01");
            s.txid = 0x3F;
            s.leds = vec![0];
            s.matrix = Some((1, 17, vec![[0; 3]; 17]));
            (Sim::new(s), 0x0C08)
        }
        // Blade 15 Advanced (Early 2021), issue #7: older lighting commands, keyboard and lid logo.
        "blade" => {
            let mut s = SimState::new("SIMBLADE0001");
            s.standard = true;
            s.leds = vec![5, 4];
            s.matrix = Some((6, 16, vec![[0; 3]; 6 * 16]));
            // Smart Dimming on, going dark when idle, as in issue #20.
            s.smart_dimming = Some((1, 2));
            // Its controller as the 2020 Blades behave: Gaming for Performance, the charge
            // limit only echoed. Untested on a 2021 Blade; it covers the refusals.
            s.laptop = Some(LaptopSim::base_2020());
            (Sim::new(s), 0x026D)
        }
        // Base Station V2 Chroma, issue #6.
        "base-station" => {
            let mut s = SimState::new("SIMBASEST001");
            s.leds = vec![0];
            s.matrix = Some((1, 8, vec![[0; 3]; 8]));
            (Sim::new(s), 0x0F20)
        }
        // Naga V2 Pro over its receiver: logo, side grid and profile zones, battery.
        "naga-v2-pro" => {
            let sim = Sim::naga();
            {
                let mut s = sim.state();
                s.serial = "SIMNAGAV2P01".into();
                s.leds = vec![4, 5, 10];
                s.battery = Some(0x9A);
            }
            (sim, 0x00A8)
        }
        // Huntsman V3 Pro: full-size 6 x 22 grid, gaming mode, high-speed polling.
        "huntsman" => {
            let mut s = SimState::new("SIMHUNTSMAN1");
            s.txid = 0xFF;
            s.polling_hs = Some(0x08);
            s.game_mode = Some(0);
            s.leds = vec![5];
            s.matrix = Some((6, 22, vec![[0; 3]; 6 * 22]));
            (Sim::new(s), 0x02A6)
        }
        // BlackWidow V4: 8 x 23 grid with the underglow strip and macro column.
        "blackwidow-v4" => {
            let mut s = SimState::new("SIMBWV4FULL1");
            s.txid = 0xFF;
            s.game_mode = Some(0);
            s.leds = vec![5];
            s.matrix = Some((8, 23, vec![[0; 3]; 8 * 23]));
            (Sim::new(s), 0x0287)
        }
        // DeathStalker V2 Pro TKL, wireless: low-profile 6 x 17 grid, battery.
        "deathstalker-tkl" => {
            let mut s = SimState::new("SIMDSV2TKL01");
            s.txid = 0x9F;
            s.battery = Some(0x40);
            s.leds = vec![5];
            s.matrix = Some((6, 17, vec![[0; 3]; 6 * 17]));
            (Sim::new(s), 0x0296)
        }
        // BlackWidow V4 Mini HyperSpeed, wireless: 65 % layout, 5 x 14.
        "mini" => {
            let mut s = SimState::new("SIMBWMINI001");
            s.txid = 0x9F;
            s.battery = Some(0xC8);
            s.charging = true;
            s.leds = vec![5];
            s.matrix = Some((5, 14, vec![[0; 3]; 5 * 14]));
            (Sim::new(s), 0x02BA)
        }
        // Tartarus Pro keypad, issue #60: one row of 21 keys and a profile LED.
        "tartarus-pro" => {
            let mut s = SimState::new("SIMTARTPRO01");
            s.txid = 0xFF;
            s.leds = vec![5, 11];
            s.matrix = Some((1, 21, vec![[0; 3]; 21]));
            (Sim::new(s), 0x0244)
        }
        // Tartarus V2 keypad: 4 x 6 grid.
        "tartarus-v2" => {
            let mut s = SimState::new("SIMTARTV2001");
            s.txid = 0xFF;
            s.leds = vec![5];
            s.matrix = Some((4, 6, vec![[0; 3]; 4 * 6]));
            (Sim::new(s), 0x022B)
        }
        // Ornata V3: ten lighting zones in one row, not per key.
        "ornata" => {
            let mut s = SimState::new("SIMORNATAV31");
            s.txid = 0xFF;
            s.leds = vec![5];
            s.matrix = Some((1, 10, vec![[0; 3]; 10]));
            (Sim::new(s), 0x02A1)
        }
        // Blade 16 (2025): older lighting commands, 6 x 17 keyboard and the lid logo.
        "blade-16" => {
            let mut s = SimState::new("SIMBLADE1625");
            s.standard = true;
            s.leds = vec![5, 4];
            s.matrix = Some((6, 17, vec![[0; 3]; 6 * 17]));
            s.smart_dimming = Some((0, 0));
            s.laptop = Some(LaptopSim::modern());
            (Sim::new(s), 0x02C6)
        }
        _ => return None,
    })
}

/// A BlackShark V3 Pro on its wireless dongle, answering the headset's own 64-byte output and
/// input reports ([`crate::headset`]) the way #18 describes the real one. Settings stick, so
/// the editor's changes read back.
#[derive(Clone)]
pub struct HeadsetSim(Arc<Mutex<HeadsetState>>);

struct HeadsetState {
    /// Value bytes by GET command; EQ slots by slot number.
    values: BTreeMap<u8, Vec<u8>>,
    eq: [[u8; 10]; 6],
    /// Each slot's EQ order entry (`60`): [slot, voice, enabled, active, 0, 0].
    order: [[u8; 6]; 6],
    pending: Option<[u8; 64]>,
}

impl HeadsetSim {
    pub fn new() -> Self {
        let flat = [128u8; 10]; // the headset sends -0 for a flat band
        let mut eq = [flat; 6];
        eq[1] = [3, 2, 1, 128, 128, 128, 1, 2, 3, 3]; // a "bass and treble" slot
        let mut order = [[0u8; 6]; 6];
        for (slot, o) in order.iter_mut().enumerate() {
            *o = [slot as u8, 0, 1, u8::from(slot == 0), 0, 0];
        }
        let values = BTreeMap::from([
            (crate::headset::BATTERY, vec![76]),
            (crate::headset::CHARGING, vec![0]),
            (0x12, vec![1, 6]),  // noise cancelling on, level 6
            (0x13, vec![0]),
            (0x16, vec![32]),
            (0x17, vec![128; 10]),
            (0x19, vec![40]),
            (0x55, vec![0]),
            (0x2C, vec![15]),
        ]);
        HeadsetSim(Arc::new(Mutex::new(HeadsetState { values, eq, order, pending: None })))
    }
}

impl Default for HeadsetSim {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for HeadsetSim {
    fn send_feature_report(&self, _: &[u8]) -> Result<()> {
        Err(Error::Unsupported("the headset has no feature reports".into()))
    }
    fn get_feature_report(&self, _: &mut [u8]) -> Result<usize> {
        Err(Error::Unsupported("the headset has no feature reports".into()))
    }
    fn send_output_report(&self, data: &[u8]) -> Result<()> {
        if data.len() != 64 || data[0] != 2 || data[2] != 0x60 || data[9] != 0x80 {
            return Err(Error::InvalidArg("simulated headset: bad output report".into()));
        }
        let (command, n) = (data[10], data[12] as usize);
        let args = data[13..13 + n.min(49)].to_vec();
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let slot = |a: &[u8]| a.first().map(|&x| x as usize).filter(|&x| x < 6);
        let answer: Option<Vec<u8>> = match command {
            0x15 => slot(&args).map(|i| [vec![i as u8], s.eq[i].to_vec()].concat()),
            0x60 => slot(&args).map(|i| s.order[i].to_vec()),
            0x95 if args.len() == 11 => slot(&args).map(|i| { s.eq[i].copy_from_slice(&args[1..]); args.clone() }),
            0xE0 if args.len() == 6 => slot(&args).map(|i| { s.order[i].copy_from_slice(&args); args.clone() }),
            0xE1 => Some(args.clone()),
            set if set & 0x80 != 0 => {
                // SETs: 92 anc, 93, 96, 97, 99, AC auto-off.
                let get = match set { 0xAC => 0x2C, other => other & 0x7F };
                s.values.contains_key(&get).then(|| { s.values.insert(get, args.clone()); args.clone() })
            }
            get => s.values.get(&get).cloned(),
        };
        let mut reply = [0u8; 64];
        reply[..13].copy_from_slice(&data[..13]);
        reply[11] = 1;
        match answer {
            Some(v) => {
                reply[1] = 2; // success
                reply[12] = v.len() as u8;
                reply[13..13 + v.len()].copy_from_slice(&v);
            }
            None => {
                reply[1] = 5; // not supported
                reply[12] = 0;
            }
        }
        reply[6] = 4 + reply[12];
        reply[62] = reply[..62].iter().fold(0, |crc, b| crc ^ b);
        s.pending = Some(reply);
        Ok(())
    }
    fn read_timeout(&self, buf: &mut [u8], _timeout_ms: i32) -> Result<usize> {
        let Some(reply) = self.0.lock().unwrap_or_else(|e| e.into_inner()).pending.take() else { return Ok(0) };
        let n = buf.len().min(64);
        buf[..n].copy_from_slice(&reply[..n]);
        Ok(n)
    }
    fn read_delay(&self) -> Duration {
        Duration::ZERO
    }
}

/// Every key in [`crate::buttons::KEYS`] typing itself, in the live and saved slot, on both
/// layers. How a keyboard that takes 02:0D might answer; no real one has been seen yet.
fn with_keys(s: &mut SimState) {
    for slot in [0, 1] {
        for layer in [0, 1] {
            for &(id, _, _, usage) in crate::buttons::KEYS {
                s.keys.insert((slot, id, layer), (2, [0, usage, 0, 0, 0]));
            }
        }
    }
}

/// Factory button assignments in the live slot and the saved slot, on both layers.
fn with_buttons(s: &mut SimState, factory: &[(u8, u8, [u8; 5])]) {
    for slot in [0, 1] {
        for layer in [0, 1] {
            for &(id, function, data) in factory {
                s.buttons.insert((slot, id, layer), (function, data));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::Rgb;
    use crate::profile::{Profile, Zone};

    fn open(sim: &Sim, pid: u16) -> Device {
        sim.open(pid, Sim::spec_for(pid)).expect("simulator answers")
    }

    #[test]
    fn blackshark_v2_pro_stays_visible_when_the_headset_is_off() {
        let db = crate::db::Db::builtin().unwrap();
        let connected = open_preset("blackshark-v2-pro", &db).unwrap();
        assert_eq!(connected.name(), "BlackShark V2 Pro (2020)");
        assert_eq!(connected.blackshark_status().unwrap(), crate::blackshark::Status {
            connected: true, battery: Some(80), charge: Some(crate::blackshark::ChargeState::Discharging),
        });
        assert_eq!(connected.battery().unwrap(), Some(80));

        let off = open_blackshark(&db, None).unwrap();
        assert_eq!(off.blackshark_status().unwrap(), crate::blackshark::Status {
            connected: false, battery: None, charge: None,
        });
        assert_eq!(off.battery().unwrap(), None);
        assert!(off.audio_read("mic-mute").is_err());
        assert!(off.transact_as(0xFF, crate::commands::SERIAL.get(), 0, &[]).is_err());
        let report = crate::report::probe(&off, true);
        assert_eq!(report.probes.len(), 3);
        assert_eq!(report.probes[0].status, "disconnected");
        assert!(report.probes[0].reply.is_empty());
        assert_eq!(report.probes[1].status, "headset disconnected");
        assert!(off.audio_read("auto-off").is_err());
        assert!(off.audio_set("auto-off", &[15]).is_err());
    }

    #[test]
    fn blackshark_v2_pro_distinguishes_charge_states() {
        use crate::blackshark::ChargeState;
        let db = crate::db::Db::builtin().unwrap();
        let charging = open_blackshark(&db, Some((0x09, 80))).unwrap();
        assert!(charging.charging().unwrap());
        let report = crate::report::probe(&charging, true);
        assert_eq!(report.probes.len(), 3);
        assert_eq!(report.probes[0].reply, "charging");
        assert_eq!(charging.battery().unwrap(), None);

        let full = open_blackshark(&db, Some((0x06, 100))).unwrap();
        let status = full.blackshark_status().unwrap();
        assert_eq!(status.charge, Some(ChargeState::Full));
        assert_eq!(status.battery, Some(100));
        assert!(!full.charging().unwrap());

        let unknown = open_blackshark(&db, Some((0xFF, 80))).unwrap();
        let status = unknown.blackshark_status().unwrap();
        assert_eq!(status.charge, None);
        assert_eq!(status.battery, Some(80));
        assert!(unknown.charging().is_err());
    }

    #[test]
    fn blackshark_v2_pro_auto_off_reads_writes_and_refreshes_the_editor_cache() {
        let db = crate::db::Db::builtin().unwrap();
        let dev = open_preset("blackshark-v2-pro", &db).unwrap();
        assert_eq!(dev.audio_cached().0["auto-off"], vec![0]);
        for minutes in [-1, 1, 4, 241, i16::MAX] {
            assert!(dev.audio_set("auto-off", &[minutes]).is_err());
        }
        for minutes in [15, 30, 60, 5, 45, 240, 0] {
            dev.audio_set("auto-off", &[minutes]).unwrap();
            assert_eq!(dev.audio_cached().0["auto-off"], vec![minutes]);
        }
        let report = crate::report::probe(&dev, true);
        assert_eq!(report.probes[1].reply, "off");
    }

    #[test]
    fn blackshark_v2_pro_sidetone_snaps_to_its_46_steps_and_round_trips() {
        let db = crate::db::Db::builtin().unwrap();
        let dev = open_preset("blackshark-v2-pro", &db).unwrap();
        assert_eq!(dev.audio_cached().0["sidetone"], vec![0]);
        assert!(dev.audio_set("sidetone", &[101]).is_err());
        assert!(dev.audio_set("sidetone", &[-1]).is_err());
        for percent in [100, 50, 1, 0] {
            dev.audio_set("sidetone", &[percent]).unwrap();
            let confirmed = dev.audio_cached().0["sidetone"][0];
            assert!((confirmed - percent).abs() <= 1, "{percent} read back as {confirmed}");
            // What was read back writes the same step again, so re-applying a profile is a no-op.
            dev.audio_set("sidetone", &[confirmed]).unwrap();
            assert_eq!(dev.audio_read("sidetone").unwrap(), vec![confirmed]);
        }
        assert_eq!(crate::report::probe(&dev, true).probes[2].reply, "off");
        let off = open_blackshark(&db, None).unwrap();
        assert!(off.audio_read("sidetone").is_err());
        assert!(off.audio_set("sidetone", &[50]).is_err());
    }

    #[test]
    fn a_profile_that_switches_thx_spatial_audio_sets_the_eq_that_plays_after_it() {
        let db = crate::db::Db::builtin().unwrap();
        let dev = open_preset("blackshark-v2-pro", &db).unwrap();
        let (wanted, other) = (vec![2i16; 31], vec![-4i16; 31]);
        dev.audio_set("eq-0", &other).unwrap();
        dev.audio_set("thx-spatial", &[1]).unwrap();
        dev.audio_set("eq-0", &wanted).unwrap();
        // Spatial on already plays `wanted`; the profile wants it with spatial off.
        let mut profile = crate::profile::Profile::default();
        profile.audio.insert("thx-spatial".into(), vec![0]);
        profile.audio.insert("eq-0".into(), wanted.clone());
        assert!(profile.apply(&dev).iter().all(|a| a.result.is_ok()));
        assert_eq!(dev.audio_read("eq-0").unwrap(), wanted);
    }

    #[test]
    fn a_blackshark_that_is_off_is_asked_once_and_not_remembered_as_broken() {
        let db = crate::db::Db::builtin().unwrap();
        let off = open_blackshark(&db, None).unwrap();
        let mut profile = crate::profile::Profile::default();
        profile.audio.insert("auto-off".into(), vec![15]);
        profile.audio.insert("sidetone".into(), vec![50]);
        let start = std::time::Instant::now();
        let results = profile.apply(&off);
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|a| matches!(a.result, Err(crate::Error::HeadsetOff))));
        assert!(start.elapsed() < std::time::Duration::from_millis(1000), "one read's wait, not four");
        assert_eq!(off.audio_cached().1.len(), 2);
        assert!(off.audio_cache.borrow().is_none(), "asked again once it may be on");
    }

    #[test]
    fn blackshark_v2_pro_eq_comes_from_the_thx_service() {
        let db = crate::db::Db::builtin().unwrap();
        assert!(!open_preset("headset", &db).unwrap().has_thx(), "the V3 Pro's EQ is its own");
        let dev = open_preset("blackshark-v2-pro", &db).unwrap();
        assert!(dev.has_thx());
        let names: Vec<_> = dev.audio_settings().iter().map(|&(name, _, _)| name).collect();
        assert_eq!(names[..4], ["auto-off", "sidetone", "thx-spatial", "eq-preset"]);
        let music: Vec<i16> = vec![3; 31];
        dev.audio_set("eq-3", &music).unwrap();
        dev.audio_set("bass-boost", &[1]).unwrap();
        let (settings, errors) = dev.audio_cached();
        // A fresh service has nothing saved for Custom, and THX's configuration no default.
        assert_eq!(errors.keys().collect::<Vec<_>>(), ["eq-6"], "{errors:?}");
        assert_eq!((&settings["eq-3"], &settings["eq-preset"], &settings["bass-boost"]), (&music, &vec![0], &vec![1]));
        let report = crate::report::probe(&dev, true);
        assert_eq!(report.probes.len(), 3 + crate::thx::SETTINGS.len());
        assert_eq!((report.probes[3].name, report.probes[3].command.as_str()), ("THX spatial audio", "THX COM:04 GET"));
    }

    #[test]
    fn simulated_headset_reads_and_keeps_settings() {
        let dev = open_preset("headset", &crate::db::Db::builtin().unwrap()).expect("the simulated headset opens");
        assert_eq!(dev.name(), "BlackShark V3 Pro (Wireless)");
        assert_eq!(dev.battery().unwrap(), Some(76));
        let (settings, errors) = dev.audio_state();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(settings["anc"], vec![1, 6]);
        assert_eq!(settings["eq-preset"], vec![0]);
        assert_eq!(settings["eq-1"][0], 3);
        dev.audio_set("sidetone", &[70]).unwrap();
        dev.audio_set("eq-2", &[-3, -2, 0, 0, 1, 2, 3, 4, 5, 6]).unwrap();
        dev.audio_set("eq-preset", &[2]).unwrap();
        assert_eq!(dev.audio_read("sidetone").unwrap(), vec![70]);
        assert_eq!(dev.audio_read("eq-2").unwrap(), vec![-3, -2, 0, 0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(dev.audio_read("eq-preset").unwrap(), vec![2]);
    }

    #[test]
    fn discovery_finds_each_txid() {
        for (sim, pid, txid) in [
            (Sim::mouse(), MOUSE_PID, 0x1F),
            (Sim::wireless_mouse(), WIRELESS_MOUSE_PID, 0x3F),
            (Sim::keyboard(), KEYBOARD_PID, 0xFF),
        ] {
            let dev = open(&sim, pid);
            assert_eq!(dev.txid, txid);
            assert!(dev.serial().unwrap().starts_with("SIM"));
        }
    }

    #[test]
    fn unknown_txid_is_not_a_device() {
        let sim = Sim::mouse();
        sim.state().txid = 0x42;
        assert!(sim.open(MOUSE_PID, None).is_none());
    }

    #[test]
    fn busy_replies_are_retried() {
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        sim.state().busy_reads = 5;
        assert_eq!(dev.firmware().unwrap(), (1, 2));
        sim.state().busy_reads = 100;
        assert!(matches!(dev.firmware(), Err(Error::NoReply(_))));
    }

    #[test]
    fn wheel_settings_turned_off_in_the_device_list_send_nothing() {
        // #126: writing the wheel settings stopped the Basilisk V4 Pro's wheel.
        use crate::{Assist, ScrollMode};
        let sim = Sim::naga();
        let spec = Sim::spec_for(NAGA_PID).map(|s| crate::DeviceSpec { scroll: Some(false), ..s });
        let dev = sim.open(NAGA_PID, spec).unwrap();
        assert!(dev.scroll_wheel().unwrap().is_none(), "no wheel section");
        let before = sim.state().scroll.clone();
        assert!(dev.set_scroll_mode(ScrollMode::FreeSpin).is_err());
        assert!(dev.set_scroll_acceleration(Assist::On(4)).is_err());
        assert!(dev.set_smart_reel(Assist::On(0)).is_err());
        assert_eq!(sim.state().scroll, before, "nothing reached the mouse");
        let mut p = crate::profile::Profile::default();
        p.scroll.acceleration = Some(Assist::On(4));
        assert!(p.apply_settings(&dev, true).iter().all(|a| !a.setting.contains("scroll")), "a profile leaves it alone too");
    }

    #[test]
    fn naga_scroll_wheel_settings() {
        use crate::{Assist, ScrollMode};
        let sim = Sim::naga();
        let dev = open(&sim, NAGA_PID);
        let wheel = dev.scroll_wheel().unwrap().unwrap();
        assert_eq!((wheel.mode, wheel.precision), (Some(ScrollMode::Tactile), true));
        assert!(wheel.disabled.is_empty());
        assert_eq!((wheel.acceleration, wheel.smart_reel), (Some(Assist::Off), Some(Assist::Off)));

        dev.set_scroll_mode(ScrollMode::PrecisionTactile).unwrap();
        dev.set_scroll_acceleration(Assist::On(4)).unwrap();
        dev.set_smart_reel(Assist::On(0)).unwrap();
        dev.set_scroll_disabled(&[ScrollMode::FreeSpin]).unwrap();
        let wheel = dev.scroll_wheel().unwrap().unwrap();
        assert_eq!(wheel.mode, Some(ScrollMode::PrecisionTactile));
        assert_eq!(wheel.disabled, [ScrollMode::FreeSpin]);
        assert_eq!((wheel.acceleration, wheel.smart_reel), (Some(Assist::On(4)), Some(Assist::On(0))));
        // Live store and the saved slot both get it; the mask leaves free-spin out.
        let scroll = |c: Command, store| sim.state().scroll[&(c.class, c.id, store)];
        assert_eq!((scroll(cmd::SCROLL_MODES_ENABLED, 0), scroll(cmd::SCROLL_MODES_ENABLED, 1)), (5, 5));

        // The mode in use can't be skipped, nor all three; switching to a skipped mode
        // puts it back in the cycle.
        assert!(dev.set_scroll_disabled(&[ScrollMode::PrecisionTactile]).is_err());
        assert!(dev.set_scroll_disabled(&[ScrollMode::Tactile, ScrollMode::FreeSpin, ScrollMode::PrecisionTactile]).is_err());
        dev.set_scroll_mode(ScrollMode::FreeSpin).unwrap();
        assert!(dev.scroll_wheel().unwrap().unwrap().disabled.is_empty());

        // A mouse without the commands has no scroll wheel settings.
        assert_eq!(open(&Sim::mouse(), MOUSE_PID).scroll_wheel().unwrap(), None);
    }

    #[test]
    fn profile_skips_the_mode_the_mouse_was_in() {
        use crate::{ScrollMode, ScrollSettings};
        // The mouse is in precision tactile; the profile wants tactile with precision skipped
        // (the Reddit Naga V3 Pro case, the other way round). Skipping first would be refused.
        let sim = Sim::naga();
        let dev = open(&sim, NAGA_PID);
        dev.set_scroll_mode(ScrollMode::PrecisionTactile).unwrap();
        let p = Profile {
            scroll: ScrollSettings { mode: Some(ScrollMode::Tactile), disabled: Some(vec![ScrollMode::PrecisionTactile]), ..Default::default() },
            ..Default::default()
        };
        let failed: Vec<_> = p.apply(&dev).into_iter().filter(|a| a.result.is_err()).map(|a| a.setting).collect();
        assert!(failed.is_empty(), "{failed:?}");
        let wheel = dev.scroll_wheel().unwrap().unwrap();
        assert_eq!((wheel.mode, wheel.disabled), (Some(ScrollMode::Tactile), vec![ScrollMode::PrecisionTactile]));
    }

    #[test]
    fn older_wheel_switches_assists_without_levels() {
        use crate::Assist;
        // Tactile/free-spin only (02:14), acceleration and Smart-Reel on/off with no level
        // commands, as OpenRazer lists the Basilisk V3.
        let sim = Sim::mouse();
        for store in [0, 1] {
            for c in [cmd::SCROLL_MODE_OLD, cmd::SCROLL_ACCELERATION, cmd::SMART_REEL] {
                sim.state().scroll.insert((c.class, c.id, store), 0);
            }
        }
        let dev = open(&sim, MOUSE_PID);
        let wheel = dev.scroll_wheel().unwrap().unwrap();
        assert!(!wheel.precision);
        dev.set_smart_reel(Assist::On(2)).unwrap();
        dev.set_scroll_acceleration(Assist::On(4)).unwrap();
        let wheel = dev.scroll_wheel().unwrap().unwrap();
        assert!(matches!(wheel.smart_reel, Some(Assist::On(_))) && matches!(wheel.acceleration, Some(Assist::On(_))));
        dev.set_smart_reel(Assist::Off).unwrap();
        assert_eq!(dev.scroll_wheel().unwrap().unwrap().smart_reel, Some(Assist::Off));
    }

    #[test]
    fn acceleration_alone_is_a_scroll_wheel() {
        use crate::{Assist, ScrollMode};
        // Naga V2 Pro (#108): 02:96 answers; mode (02:B0, 02:94) and Smart-Reel don't.
        let sim = Sim::mouse();
        for store in [0, 1] {
            sim.state().scroll.insert((cmd::SCROLL_ACCELERATION.class, cmd::SCROLL_ACCELERATION.id, store), 0);
        }
        let dev = open(&sim, MOUSE_PID);
        let wheel = dev.scroll_wheel().unwrap().unwrap();
        assert_eq!((wheel.mode, wheel.acceleration, wheel.smart_reel), (None, Some(Assist::Off), None));
        dev.set_scroll_acceleration(Assist::On(2)).unwrap();
        assert!(matches!(dev.scroll_wheel().unwrap().unwrap().acceleration, Some(Assist::On(_))));
        assert!(dev.set_scroll_mode(ScrollMode::FreeSpin).is_err());
        assert!(dev.set_scroll_disabled(&[]).is_err());
    }

    #[test]
    fn bad_checksum_is_rejected() {
        let sim = Sim::mouse();
        let mut req = Report::request(0x1F, cmd::FIRMWARE.get(), 2, &[]);
        req.0[88] ^= 0xFF;
        let mut data = vec![0u8];
        data.extend_from_slice(&req.0);
        sim.send_feature_report(&data).unwrap();
        let mut buf = [0u8; REPORT_LEN + 1];
        sim.get_feature_report(&mut buf).unwrap();
        assert_eq!(buf[1], 3, "status Failed");
        assert!(sim.state().log.is_empty());
    }

    #[test]
    fn mouse_settings_round_trip() {
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        assert_eq!(dev.set_dpi(1234, 1234).unwrap(), (1250, 1250));
        assert_eq!(dev.dpi().unwrap(), (1250, 1250));
        dev.set_polling_rate(500).unwrap();
        assert_eq!(dev.polling_rate().unwrap(), 500);
        assert!(dev.set_polling_rate(333).is_err());
        assert_eq!(dev.battery().unwrap(), None);

        dev.set_static_color(4, Rgb(0x12, 0x34, 0x56)).unwrap();
        dev.set_brightness(4, 50).unwrap();
        dev.lights_off(10).unwrap();
        let s = sim.state();
        assert_eq!(s.effects[&4], [cmd::EFFECT_STATIC, 0, 0, 1, 0x12, 0x34, 0x56]);
        assert_eq!(s.brightness[&4], 127);
        assert_eq!(s.effects[&10][0], cmd::EFFECT_OFF);
    }

    #[test]
    fn buttons_remap_reset_and_follow_profiles() {
        use crate::buttons::{Action, Layer};
        use crate::profile::DeviceProfiles;
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        let found: Vec<u8> = dev.buttons().iter().map(|b| b.0).collect();
        assert_eq!(found, [1, 2, 3, 4, 5, 14, 15, 52, 96]);
        assert_eq!(dev.button(15, Layer::Normal).unwrap(), Action::DpiClutch { x: 400, y: 400 });

        let key_a: Action = "key:a".parse().unwrap();
        assert!(dev.set_button(5, Layer::Normal, key_a).unwrap());
        assert!(!dev.set_button(5, Layer::Normal, key_a).unwrap(), "unchanged buttons are not rewritten");
        assert_eq!(dev.button(5, Layer::Normal).unwrap(), key_a);
        assert_eq!(sim.state().buttons[&(1, 5, 0)].0, 1, "saved slot untouched");
        dev.reset_button(5, Layer::Normal).unwrap();
        assert_eq!(dev.button(5, Layer::Normal).unwrap(), Action::Mouse(5));
        assert!(dev.set_button(77, Layer::Normal, key_a).is_err(), "unknown button");

        // Switching to a profile without the remap puts the button back.
        let mut p = DeviceProfiles::default();
        p.create("Gaming").unwrap();
        p.profiles.get_mut("Gaming").unwrap().buttons.insert("side-forward/hypershift".into(), "turbo:left@10".into());
        assert!(p.apply("Gaming", &dev).iter().all(|a| a.result.is_ok()));
        assert_eq!(dev.button(5, Layer::HyperShift).unwrap(), Action::TurboMouse { button: 1, rate: 10 });
        assert!(p.apply("Default", &dev).iter().all(|a| a.result.is_ok()));
        assert_eq!(dev.button(5, Layer::HyperShift).unwrap(), Action::Mouse(5));
    }

    #[test]
    fn a_modifier_as_key_bind_reaches_the_mouse_as_a_keystroke() {
        use crate::buttons::{Action, Layer};
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        let bind: Action = "key:ctrl+win".parse().unwrap();
        assert!(dev.set_button(5, Layer::Normal, bind).unwrap());
        // Ctrl as a modifier bit and left Win as the key (usage 0xE3), the way Synapse writes
        // this bind: two modifier bits with no key send no keystroke at all.
        assert_eq!(sim.state().buttons[&(0, 5, 0)], (2, [0x01, 0xE3, 0, 0, 0]));
        assert_eq!(dev.button(5, Layer::Normal).unwrap(), bind, "and it survives the read back");
    }

    #[test]
    fn buttons_lost_in_sleep_are_noticed_and_sent_again() {
        use crate::buttons::{Action, Layer};
        use crate::profile::DeviceProfiles;
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        let mut p = DeviceProfiles::default();
        assert!(!p.buttons_lost("Default", &dev), "nothing remapped, nothing to lose");
        p.active_mut().buttons.insert("side-forward".into(), "key:ctrl+tab".into());
        assert!(p.apply("Default", &dev).iter().all(|a| a.result.is_ok()));
        assert!(!p.buttons_lost("Default", &dev));

        // Waking from sleep, the mouse fills the live slot from its saved one (#45).
        {
            let mut s = sim.state();
            let saved: Vec<_> = s.buttons.iter().filter(|(k, _)| k.0 == 1).map(|(k, v)| ((0, k.1, k.2), *v)).collect();
            s.buttons.extend(saved);
        }
        assert!(p.buttons_lost("Default", &dev));
        assert!(p.apply_buttons("Default", &dev).iter().all(|a| a.result.is_ok()));
        assert_eq!(dev.button(5, Layer::Normal).unwrap(), "key:ctrl+tab".parse::<Action>().unwrap());
        assert!(!p.buttons_lost("Default", &dev));
    }

    #[test]
    fn buttons_lost_in_sleep_are_noticed_when_the_first_remap_matches_the_saved_slot() {
        use crate::profile::DeviceProfiles;
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        let mut p = DeviceProfiles::default();
        // side-back comes first and holds what the saved slot holds anyway; side-forward
        // is the remap a wake takes away.
        p.active_mut().buttons.insert("side-back".into(), "back".into());
        p.active_mut().buttons.insert("side-forward".into(), "key:ctrl+tab".into());
        assert!(p.apply("Default", &dev).iter().all(|a| a.result.is_ok()));
        assert!(!p.buttons_lost("Default", &dev));
        {
            let mut s = sim.state();
            let saved: Vec<_> = s.buttons.iter().filter(|(k, _)| k.0 == 1).map(|(k, v)| ((0, k.1, k.2), *v)).collect();
            s.buttons.extend(saved);
        }
        assert!(p.buttons_lost("Default", &dev), "side-back still matches, side-forward is gone");
    }

    #[test]
    fn dpi_stages_round_trip_and_move_the_mouse() {
        use crate::features::DpiStages;
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        let read = dev.dpi_stages().unwrap();
        assert_eq!(read, DpiStages { active: 2, stages: vec![(400, 400), (800, 800), (1000, 1000), (1300, 1300), (6400, 6400)] });

        let want = DpiStages { active: 3, stages: vec![(450, 450), (1234, 1234), (30000, 26050)] };
        let sent = dev.set_dpi_stages(&want).unwrap();
        assert_eq!(sent.stages, [(450, 450), (1250, 1250), (26000, 26000)], "snapped to the 26000 max");
        assert_eq!(dev.dpi_stages().unwrap(), sent);
        assert_eq!(dev.dpi().unwrap(), (26000, 26000), "mouse moved to the active stage");

        for bad in [
            DpiStages { active: 1, stages: vec![] },
            DpiStages { active: 1, stages: vec![(800, 800); 6] },
            DpiStages { active: 0, stages: vec![(800, 800)] },
            DpiStages { active: 2, stages: vec![(800, 800)] },
        ] {
            assert!(matches!(dev.set_dpi_stages(&bad), Err(Error::InvalidArg(_))), "{bad:?}");
        }
        assert_eq!(dev.dpi_stages().unwrap(), sent, "rejected stages never reach the mouse");
    }

    #[test]
    fn dpi_stages_follow_profiles() {
        use crate::features::DpiStages;
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        let mut store = crate::Store::default();
        let stages = DpiStages { active: 1, stages: vec![(500, 500), (1500, 1500)] };
        // A store with no path can't save; record by hand what actions::set_dpi_stages would.
        let p = store.for_device(&dev).active_mut();
        p.dpi_stages = Some(stages.clone());
        let failures: Vec<_> = p.apply(&dev).into_iter().filter(|a| a.result.is_err()).collect();
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(dev.dpi_stages().unwrap(), stages);
        assert_eq!(dev.dpi().unwrap(), (500, 500));
    }

    #[test]
    fn sleep_timer_limits_and_switch() {
        // Wired mouse: no sleep timer.
        let wired = open(&Sim::mouse(), MOUSE_PID);
        assert_eq!(wired.sleep_timer().unwrap(), None);
        assert!(wired.set_sleep_minutes(5).is_err());

        // Wireless mouse without the switch: 1-15 minutes.
        let sim = Sim::wireless_mouse();
        let dev = open(&sim, WIRELESS_MOUSE_PID);
        let t = dev.sleep_timer().unwrap().unwrap();
        assert_eq!((t.minutes, t.max_minutes, t.auto_sleep), (5, 15, None));
        dev.set_sleep_minutes(15).unwrap();
        assert_eq!(sim.state().idle_seconds, Some(900));
        assert!(matches!(dev.set_sleep_minutes(16), Err(Error::InvalidArg(_))));
        assert!(matches!(dev.set_sleep_minutes(0), Err(Error::InvalidArg(_))));
        assert!(dev.set_auto_sleep(false).is_err(), "no switch on this mouse");

        // Naga with the switch: up to 60 minutes, and sleeping can be turned off.
        let sim = Sim::naga();
        let dev = open(&sim, NAGA_PID);
        let t = dev.sleep_timer().unwrap().unwrap();
        assert_eq!((t.minutes, t.max_minutes, t.auto_sleep), (3, 60, Some(true)));
        dev.set_sleep_minutes(45).unwrap();
        dev.set_auto_sleep(false).unwrap();
        assert_eq!(dev.sleep_timer().unwrap().unwrap().auto_sleep, Some(false));
        assert_eq!(sim.state().idle_seconds, Some(2700));
    }

    #[test]
    fn effects_are_sent_and_follow_profiles() {
        use crate::effects::Effect;
        use crate::profile::DeviceProfiles;
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        dev.set_effect(4, &"wave:left@5".parse().unwrap()).unwrap();
        assert_eq!(sim.state().effects[&4], [4, 2, 15, 0]);
        dev.set_effect(1, &"breathing:FF0000,0000FF".parse().unwrap()).unwrap();
        assert_eq!(sim.state().effects[&1], [2, 2, 0, 2, 0xFF, 0, 0, 0, 0, 0xFF]);
        assert!(dev.set_effect(7, &Effect::Spectrum).is_err(), "unknown zone");

        let mut p = DeviceProfiles::default();
        p.create("Party").unwrap();
        let zone = p.profiles.get_mut("Party").unwrap().lighting.entry("logo".into()).or_default();
        zone.color = Some(Rgb(0, 0xFF, 0));
        zone.effect = Some(Effect::Spectrum);
        assert!(p.apply("Party", &dev).iter().all(|a| a.result.is_ok()));
        assert_eq!(sim.state().effects[&4], [3, 0, 0, 0], "the effect wins over the static color");

        let old = open(&Sim::old_keyboard(), OLD_KEYBOARD_PID);
        // Its grid runs effects (older_keyboard_uses_the_03_command_set); a single LED doesn't.
        assert!(matches!(old.set_effect(4, &Effect::Spectrum), Err(Error::Unsupported(_))));
    }

    #[test]
    fn macros_are_stored_listed_read_and_deleted() {
        use crate::buttons::{Action, Layer, MacroPlay};
        use crate::macros::Script;
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        assert!(dev.macros().unwrap().is_empty());
        let free = dev.macro_storage().unwrap().free_bytes;

        // Long enough to need several 72-byte data reports.
        let text = (0..30).map(|i| format!("tap:{} wait:{}", (b'a' + i % 26) as char, 20 + i)).collect::<Vec<_>>().join(" ");
        let script: Script = text.parse().unwrap();
        let first = dev.create_macro("Long one", &script.0).unwrap();
        let second = dev.create_macro("Copy ✓", &"tap:ctrl+c".parse::<Script>().unwrap().0).unwrap();
        assert_eq!((first, second), (1, 2), "lowest free ids");

        let list = dev.macros().unwrap();
        assert_eq!(list.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["Long one", "Copy ✓"]);
        assert_eq!(dev.macro_steps(first).unwrap(), script.0);
        assert_eq!(Script(dev.macro_steps(second).unwrap()).to_string(), "tap:ctrl+c");
        assert!(dev.macro_storage().unwrap().free_bytes < free);

        // A button plays it.
        let play = Action::Macro { id: second, play: MacroPlay::WhileHeld };
        assert!(dev.set_button(5, Layer::Normal, play).unwrap());
        assert_eq!(dev.button(5, Layer::Normal).unwrap(), play);

        dev.delete_macro(first).unwrap();
        assert_eq!(dev.macro_ids().unwrap(), [second]);
        assert!(dev.macro_storage().unwrap().recyclable_bytes > 0);
        assert_eq!(dev.create_macro("Reuses id 1", &script.0).unwrap(), 1);
        assert!(dev.create_macro("  ", &script.0).is_err(), "needs a name");
    }

    #[test]
    fn macro_too_big_for_memory_is_refused_before_writing() {
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        let huge = vec![crate::macros::Step::Delay(10); 50_000];
        assert!(matches!(dev.create_macro("Huge", &huge), Err(Error::InvalidArg(_))));
        assert!(sim.state().macros.as_ref().unwrap().is_empty());
        let kb = open(&Sim::keyboard(), KEYBOARD_PID);
        assert!(kb.macro_storage().is_err(), "devices without macro memory say so");
    }

    #[test]
    fn last_left_click_is_kept_and_everything_can_be_restored() {
        use crate::buttons::{Action, Layer};
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        let dir = std::env::temp_dir().join(format!("secbird-restore-{}", std::process::id()));
        let mut store = crate::Store::load(&dir.join("profiles.json")).unwrap();
        let middle: Action = "middle".parse().unwrap();
        let err = crate::actions::set_button(&dev, &mut store, "left", Layer::Normal, Some(middle)).unwrap_err();
        assert!(err.to_string().contains("only left click"), "{err}");
        assert_eq!(dev.button(1, Layer::Normal).unwrap(), Action::Mouse(1));

        // With another left click it's allowed; HyperShift is never blocked.
        let left: Action = "left".parse().unwrap();
        crate::actions::set_button(&dev, &mut store, "side-back", Layer::Normal, Some(left)).unwrap();
        crate::actions::set_button(&dev, &mut store, "left", Layer::Normal, Some(middle)).unwrap();
        crate::actions::set_button(&dev, &mut store, "left", Layer::HyperShift, Some(middle)).unwrap();
        assert_eq!(store.for_device(&dev).active().buttons.len(), 3);

        assert_eq!(crate::actions::restore_all_buttons(&dev, &mut store).unwrap(), 3);
        assert_eq!(dev.button(1, Layer::Normal).unwrap(), Action::Mouse(1));
        assert_eq!(dev.button(4, Layer::Normal).unwrap(), Action::Mouse(4));
        assert!(store.for_device(&dev).active().buttons.is_empty(), "remaps forgotten, not re-applied later");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn every_preset_opens_with_its_real_spec() {
        let db = crate::db::Db::builtin().unwrap();
        // The headset speaks its own protocol: its own test above.
        for name in PRESETS.into_iter().filter(|&n| !matches!(n, "headset" | "blackshark-v2-pro")) {
            let (sim, pid) = preset(name).unwrap();
            let spec = Sim::spec_for(pid).or_else(|| db.get(pid).cloned());
            assert!(spec.is_some(), "{name}: no spec");
            let mut dev = sim.open(pid, spec).unwrap_or_else(|| panic!("{name} doesn't answer"));
            dev.identify_docked_mouse(&db);
            for led in dev.spec.clone().unwrap().leds {
                dev.set_static_color(led.id, Rgb(1, 2, 3)).unwrap_or_else(|e| panic!("{name} {}: {e}", led.name));
            }
            if let Some(m) = dev.matrix() {
                let frame = vec![Rgb(9, 9, 9); m.rows as usize * m.cols as usize];
                dev.show_frame(&frame).unwrap_or_else(|e| panic!("{name} keys: {e}"));
            }
        }
        let (sim, pid) = preset("dock").unwrap();
        let mut dock = sim.open(pid, db.get(pid).cloned()).unwrap();
        dock.identify_docked_mouse(&db);
        assert_eq!(dock.name(), "Basilisk V3 Pro on Mouse Dock Pro");
        assert_eq!(dock.polling_rate().unwrap(), 1000);
    }

    #[test]
    fn a_docked_mouse_keeps_the_effects_it_cant_run() {
        let (sim, mut dev, db) = docked_basilisk();
        sim.state().paired = vec![(true, 0x00EA)];
        dev.identify_docked_mouse(&db);
        assert_eq!(dev.name(), "Basilisk V4 HyperSpeed on Mouse Dock Pro");
        let reactive = crate::effects::Effect::Reactive { color: Rgb(255, 0, 0), duration: 2 };
        assert!(!dev.supports_effect(&reactive));
        assert!(dev.supports_effect(&crate::effects::Effect::Spectrum));
    }

    #[test]
    fn mouse_dock_v2_pro_works_like_the_dock_pro() {
        let db = crate::db::Db::builtin().unwrap();
        let (sim, pid) = preset("dock-v2").unwrap();
        let mut dev = sim.open(pid, db.get(pid).cloned()).unwrap();
        dev.identify_receiver(&db);
        assert_eq!(dev.name(), "Naga V3 Pro on Mouse Dock V2 Pro");
        assert_eq!(dev.key(), "00F1:SIMDOCKV2001", "profiles stay with the dock");
        assert_eq!(dev.polling_rate().unwrap(), 2000);
        let leds: Vec<&str> = dev.spec.as_ref().unwrap().leds.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(leds, ["logo", "scroll", "side", "dock"]);

        let dock = dev.led_id("dock").unwrap();
        dev.set_static_color(dock, Rgb(0, 0, 255)).unwrap();
        assert_eq!(sim.state().dock_light.as_deref(), Some(&[cmd::EFFECT_STATIC, 0, 0, 1, 0, 0, 255][..]));
        dev.set_static_color(dev.led_id("side").unwrap(), Rgb(1, 2, 3)).unwrap();
        assert_eq!(sim.state().effects[&5][4..7], [1, 2, 3], "the Naga's own lights go to the Naga");
    }

    #[test]
    fn naga_side_grid_is_listed_and_remappable() {
        use crate::buttons::{button_id, Action, Layer};
        let sim = Sim::mouse();
        // Factory grid keys 1-9, 0, -, = (Synapse's SPAD_NUM_1-12 defaults).
        let usages = [0x1E, 0x1F, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x2D, 0x2E];
        for (i, usage) in usages.into_iter().enumerate() {
            for slot in [0, 1] {
                for layer in [0, 1] {
                    sim.state().buttons.insert((slot, 64 + i as u8, layer), (2, [0, usage, 0, 0, 0]));
                }
            }
        }
        // A Basilisk's buttons with a grid added, opened as a Naga (which gets side plates).
        let dev = open(&sim, NAGA_PID);
        let ids: Vec<u8> = dev.buttons().iter().map(|b| b.0).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 14, 15, 52, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 96]);
        let labels: Vec<String> = dev.buttons().iter().filter(|b| b.0 >= 64 && b.0 <= 75).map(|b| b.1.to_string()).collect();
        assert_eq!(labels, ["key:1", "key:2", "key:3", "key:4", "key:5", "key:6", "key:7", "key:8", "key:9", "key:0", "key:minus", "key:equal"]);

        let grid12 = button_id("grid-12").unwrap();
        assert_eq!(grid12, 75);
        let f5: Action = "key:f5".parse().unwrap();
        assert!(dev.set_button(grid12, Layer::HyperShift, f5).unwrap());
        assert_eq!(dev.button(grid12, Layer::HyperShift).unwrap(), f5);
        dev.reset_button(grid12, Layer::HyperShift).unwrap();
        assert_eq!(dev.button(grid12, Layer::HyperShift).unwrap().to_string(), "key:equal");
    }

    /// A Mouse Dock Pro answering for a docked Basilisk V3 Pro, shaped like issue #6's report.
    fn docked_basilisk() -> (Sim, Device, crate::db::Db) {
        let mut s = SimState::new("PM2400000076");
        s.dpi = Some((950, 950));
        s.battery = Some(0xF3);
        s.polling_hs = Some(0x08);
        s.leds = vec![1, 4, 10];
        s.paired = vec![(true, 0x00AB)];
        let sim = Sim::new(s);
        let db = crate::db::Db::builtin().unwrap();
        let dev = sim.open(0x00A4, db.get(0x00A4).cloned()).unwrap();
        (sim, dev, db)
    }

    #[test]
    fn mouse_dock_pro_controls_the_docked_mouse() {
        let (_sim, mut dev, db) = docked_basilisk();
        dev.identify_docked_mouse(&db);
        assert_eq!(dev.name(), "Basilisk V3 Pro on Mouse Dock Pro");
        assert_eq!(dev.key(), "00A4:PM2400000076", "profiles stay with the dock");
        assert_eq!(dev.battery().unwrap(), Some(95));
        assert_eq!(dev.polling_rate().unwrap(), 1000);
        dev.set_polling_rate(500).unwrap();
        assert_eq!(dev.polling_rate().unwrap(), 500);
        assert_eq!(dev.set_dpi(31000, 31000).unwrap(), (30000, 30000));
        let leds: Vec<u8> = dev.spec.as_ref().unwrap().leds.iter().map(|l| l.id).collect();
        assert_eq!(leds, [4, 1, 10]);
    }

    #[test]
    fn the_dock_light_is_its_own_zone_on_the_dock_txid() {
        let (sim, mut dev, db) = docked_basilisk();
        sim.state().dock_light = Some(vec![13, 1]);
        dev.identify_receiver(&db);
        let led = dev.led_id("dock").unwrap();
        assert_eq!(led, crate::device::DOCK_LED);

        dev.set_static_color(led, Rgb(255, 0, 0)).unwrap();
        assert_eq!(sim.state().dock_light.as_deref(), Some(&[cmd::EFFECT_STATIC, 0, 0, 1, 255, 0, 0][..]));
        assert!(!sim.state().effects.contains_key(&led), "nothing sent to the mouse");
        dev.set_effect(led, &crate::effects::Effect::Spectrum).unwrap();
        assert_eq!(sim.state().dock_light.as_ref().unwrap()[0], 3);

        // Battery: the mouse is at 95%, so the dock goes green.
        dev.set_effect(led, &crate::effects::Effect::Battery).unwrap();
        assert_eq!(sim.state().dock_light.as_ref().unwrap()[4..7], [0, 255, 0]);
        sim.state().battery = Some(0x30); // 19%
        dev.set_effect(led, &crate::effects::Effect::Battery).unwrap();
        assert_eq!(sim.state().dock_light.as_ref().unwrap()[4..7], [255, 0x28, 0]);

        // The mouse's own lights still go to the mouse.
        dev.set_static_color(dev.led_id("logo").unwrap(), Rgb(1, 2, 3)).unwrap();
        assert_eq!(sim.state().effects[&4][4..7], [1, 2, 3]);
    }

    #[test]
    fn report_asks_the_dock_itself_with_its_own_txid() {
        let (_sim, mut dev, db) = docked_basilisk();
        dev.identify_docked_mouse(&db);
        let r = crate::report::probe(&dev, true);
        assert_eq!(r.leds, [1, 4, 10], "the docked mouse, on the usual txid");
        // The simulator only answers txid 1F, like a dock that ignores 0xFF would.
        assert!(!r.dock.is_empty() && r.dock.iter().all(|p| p.status == "no reply"));
        assert!(r.dock_leds.is_empty());
    }

    #[test]
    fn laptop_keyboard_dimming_reads_sets_and_reads_back() {
        use crate::Dimming;
        let (sim, pid) = preset("blade").unwrap();
        let db = crate::db::Db::builtin().unwrap();
        let dev = sim.open(pid, db.get(pid).cloned()).unwrap();
        assert_eq!(dev.dimming().unwrap(), Some(Dimming::Dark));
        dev.set_dimming(Dimming::StaysLit).unwrap();
        assert_eq!(dev.dimming().unwrap(), Some(Dimming::StaysLit));
        assert_eq!(sim.state().smart_dimming, Some((0, 2)), "turning it off keeps the level");
        dev.set_dimming(Dimming::Half).unwrap();
        assert_eq!(sim.state().smart_dimming, Some((1, 0)));
        for d in Dimming::ALL {
            assert_eq!(d.to_string().parse::<Dimming>().unwrap(), d);
        }
        // Only laptops have it.
        let mouse = open(&Sim::mouse(), MOUSE_PID);
        assert_eq!(mouse.dimming().unwrap(), None);
    }

    #[test]
    fn blade_performance_mode_boost_and_charge_limit_read_back() {
        use crate::laptop::{Power, PowerMode};
        let (sim, pid) = preset("blade-16").unwrap();
        let db = crate::db::Db::builtin().unwrap();
        let dev = sim.open(pid, db.get(pid).cloned()).unwrap();
        assert_eq!(dev.power_mode().unwrap(), Some(PowerMode::Balanced));
        for mode in PowerMode::ALL {
            dev.set_power(Power { mode, boost: None }).unwrap();
            assert_eq!(dev.power_mode().unwrap(), Some(mode));
        }
        assert_eq!(sim.state().laptop.as_ref().unwrap().modes, [4, 4], "both zones written");
        dev.set_power("custom:3:2".parse().unwrap()).unwrap();
        assert_eq!(dev.power().unwrap().unwrap().to_string(), "custom:3:2");
        // Boost is never sent outside Custom.
        dev.set_power("silent".parse().unwrap()).unwrap();
        assert!(dev.set_boost(1, 1).is_err());
        assert_eq!(sim.state().laptop.as_ref().unwrap().boost, [3, 2]);

        assert_eq!(dev.charge_limit().unwrap(), Some(100));
        dev.set_charge_limit(80).unwrap();
        assert_eq!(dev.charge_limit().unwrap(), Some(80));
        assert_eq!(sim.state().laptop.as_ref().unwrap().charge, Some(0x80 | 80));
        dev.set_charge_limit(100).unwrap();
        assert_eq!(sim.state().laptop.as_ref().unwrap().charge, Some(0x50));
        assert!(dev.set_charge_limit(40).is_err());

        let s = dev.laptop_sensors().unwrap();
        assert_eq!((s.fans, s.cpu_temp, s.gpu_temp), (vec![2200, 2400], Some(48), Some(44)));
    }

    #[test]
    fn a_2020_blade_gets_gaming_and_no_charge_limit_it_cant_keep() {
        use crate::laptop::{Power, PowerMode};
        let (sim, pid) = preset("blade").unwrap();
        let db = crate::db::Db::builtin().unwrap();
        let dev = sim.open(pid, db.get(pid).cloned()).unwrap();
        // Performance is 2 on newer Blades; this one keeps only 1 (Gaming).
        dev.set_power(Power { mode: PowerMode::Performance, boost: None }).unwrap();
        assert_eq!(sim.state().laptop.as_ref().unwrap().modes, [1, 1]);
        assert_eq!(dev.power_mode().unwrap(), Some(PowerMode::Performance));
        // It echoes the charge limit without keeping it: offered as "none", refused on set.
        assert_eq!(dev.charge_limit().unwrap(), Some(100));
        let err = dev.set_charge_limit(80).unwrap_err().to_string();
        assert!(err.contains("didn't keep"), "{err}");
        // No fan speeds, temperatures only.
        let s = dev.laptop_sensors().unwrap();
        assert!(s.fans.is_empty() && s.cpu_temp == Some(48));
        // Not a laptop: nothing to show, nothing sent.
        let mouse = open(&Sim::mouse(), MOUSE_PID);
        assert_eq!(mouse.power_mode().unwrap(), None);
        assert_eq!(mouse.charge_limit().unwrap(), None);
        assert!(mouse.set_power("balanced".parse().unwrap()).is_err());
    }

    #[test]
    fn hyperpolling_dongle_names_its_mouse_and_writes_both_polling_selectors() {
        let (sim, pid) = preset("hyperpolling").unwrap();
        let db = crate::db::Db::builtin().unwrap();
        let mut dev = sim.open(pid, db.get(pid).cloned()).unwrap();
        dev.identify_receiver(&db);
        assert_eq!(dev.name(), "DeathAdder V3 Pro (via HyperPolling)");
        assert_eq!(dev.key(), "00B3:PM2327H26600383", "profiles stay with the dongle");
        assert_eq!(dev.battery().unwrap(), Some(95));
        assert_eq!(dev.polling_rate().unwrap(), 2000);

        // Both the live (0x00) and the stored (0x01) selector, or the device comes back
        // up at its old rate.
        sim.state().log.clear();
        dev.set_polling_rate(8000).unwrap();
        assert_eq!(sim.state().log.iter().filter(|c| **c == cmd::POLLING_HS).count(), 2);
        assert_eq!(dev.polling_rate().unwrap(), 8000);
    }

    #[test]
    fn a_dock_with_one_mouse_keeps_its_product_id_as_model() {
        let (_sim, dev, db) = docked_basilisk();
        let mut units = vec![dev];
        crate::device::rename_mouse_units(&mut units, &[0x00AB], &db);
        assert_eq!(units[0].model, 0x00A4);
        assert_eq!(units[0].key(), "00A4:PM2400000076");
        assert_eq!(units[0].name(), "Mouse on Mouse Dock Pro");
    }

    /// A Multi-Dongle carries the DeathStalker's id; a Viper behind it answers on its own txid.
    fn multi_dongle_unit(serial: &str, txid: u8, dpi: Option<(u16, u16)>) -> Device {
        let db = crate::db::Db::builtin().unwrap();
        let mut s = SimState::new(serial);
        s.txid = txid;
        s.dpi = dpi;
        Sim::new(s).open(0x0290, db.get(0x0290).cloned()).expect("simulator answers")
    }

    #[test]
    fn multi_dongle_gives_the_mouse_its_own_product_and_leaves_the_keyboard() {
        let db = crate::db::Db::builtin().unwrap();
        for connected in [vec![0x00C1, 0x0290], vec![0x00C1]] {
            let mut units = vec![multi_dongle_unit("KB000000001", 0x9F, None), multi_dongle_unit("MS000000001", 0x1F, Some((800, 800)))];
            crate::device::rename_mouse_units(&mut units, &connected, &db);
            assert_eq!(units[0].model, 0x0290, "{connected:?}");
            assert_eq!(units[1].model, 0x00C1, "{connected:?}");
            assert_eq!(units[1].name(), "Viper V3 Pro (Wireless)");
        }
    }

    #[test]
    fn hyperpolling_dongle_keeps_its_entry_when_no_mouse_is_paired() {
        let (sim, pid) = preset("hyperpolling").unwrap();
        let db = crate::db::Db::builtin().unwrap();
        let mut dev = sim.open(pid, db.get(pid).cloned()).unwrap();
        for paired in [vec![], vec![(false, 0x00B7)], vec![(true, 0x00FF)], vec![(true, 0x02A7)]] {
            sim.state().paired = paired.clone();
            dev.identify_receiver(&db);
            assert_eq!(dev.key(), "00B3:PM2327H26600383", "the key never changes");
            assert_eq!(dev.name(), "HyperPolling Wireless Dongle", "{paired:?}");
        }
    }

    #[test]
    fn mouse_dock_pro_keeps_generic_entry_when_mouse_is_unknown() {
        for paired in [vec![], vec![(false, 0x00AB)], vec![(true, 0x00FF)], vec![(true, 0x0099)]] {
            let (sim, mut dev, db) = docked_basilisk();
            sim.state().paired = paired.clone();
            dev.identify_docked_mouse(&db);
            assert_eq!(dev.name(), "Mouse on Mouse Dock Pro", "{paired:?}");
            assert_eq!(dev.battery().unwrap(), Some(95));
            assert_eq!(dev.polling_rate().unwrap(), 1000);
        }
    }

    #[test]
    fn docked_basilisk_v4_pro_is_named_and_shows_only_its_buttons() {
        use crate::buttons::BUTTONS;
        let (sim, mut dev, db) = docked_basilisk();
        {
            // Like #16: the dock answers for every button id, Naga plates included.
            let mut s = sim.state();
            s.paired = vec![(true, 0x00E3)];
            for &(id, _, _) in BUTTONS {
                s.buttons.insert((0, id, 0), (0, [0; 5]));
                s.buttons.insert((1, id, 0), (0, [0; 5]));
            }
        }
        dev.identify_docked_mouse(&db);
        assert_eq!(dev.name(), "Basilisk V4 Pro on Mouse Dock Pro");
        let ids: Vec<u8> = dev.buttons().iter().map(|b| b.0).collect();
        assert!(ids.contains(&1) && ids.contains(&106));
        assert!(!ids.iter().any(|id| (64..=86).contains(id)), "no Naga side plates: {ids:?}");

        // When the mouse lists its buttons, that list wins, unnamed ids included.
        sim.state().button_list = Some(vec![1, 2, 0x34, 15, 120]);
        sim.state().buttons.insert((0, 120, 0), (33, [0x79, 0xC4, 0x73, 0xCE, 0x11]));
        let ids: Vec<u8> = dev.buttons().iter().map(|b| b.0).collect();
        assert_eq!(ids, [1, 2, 15, 0x34, 120]);
        assert_eq!(crate::buttons::button_name(120), "button-120");
        assert_eq!(crate::buttons::button_id("button-120"), Some(120));
    }

    #[test]
    fn wireless_reports_battery() {
        let dev = open(&Sim::wireless_mouse(), WIRELESS_MOUSE_PID);
        assert_eq!(dev.battery().unwrap(), Some(75));
        assert!(dev.charging().unwrap());
    }

    #[test]
    fn unknown_led_and_unsupported_commands_fail() {
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        assert!(matches!(dev.set_brightness(7, 50), Err(Error::Device { status: Status::Failed, .. })));
        let kb = open(&Sim::keyboard(), KEYBOARD_PID);
        assert!(matches!(kb.dpi(), Err(Error::Device { status: Status::NotSupported, .. })));
    }

    #[test]
    fn keyboard_keys_remap_reset_and_follow_profiles() {
        use crate::buttons::{parse_setting_key, Action, Input, Layer};
        let sim = Sim::keyboard();
        let dev = open(&sim, KEYBOARD_PID);
        assert_eq!(dev.keys().len(), crate::buttons::KEYS.len());
        assert!(dev.buttons().is_empty(), "keys aren't mouse buttons");
        let caps = Input::Key(30);
        assert_eq!(parse_setting_key("key-capslock").unwrap(), (caps, Layer::Normal));
        assert_eq!(parse_setting_key("key-left/hypershift").unwrap(), (Input::Key(79), Layer::HyperShift));
        assert_eq!(parse_setting_key("left").unwrap(), (Input::Button(1), Layer::Normal), "the mouse button");
        assert_eq!(Input::Key(200).name(), "key-id200");
        assert_eq!(Input::parse("key-id200"), Some(Input::Key(200)));

        let esc = Action::Key { modifiers: 0, usage: 0x29 };
        let dir = std::env::temp_dir().join(format!("secbird-keys-{}", std::process::id()));
        let mut store = crate::Store::load(&dir.join("profiles.json")).unwrap();
        crate::actions::set_button(&dev, &mut store, "key-capslock", Layer::Normal, Some(esc)).unwrap();
        assert_eq!(sim.state().keys[&(0, 30, 0)].1[1], 0x29, "live slot");
        assert_eq!(sim.state().keys[&(1, 30, 0)].1[1], 0x39, "saved slot untouched");
        assert!(sim.state().log.contains(&cmd::KEY), "sent as a key, not a button");
        assert_eq!(store.for_device(&dev).active().buttons["key-capslock"], "key:esc");

        // A profile switch puts the key back; switching again sends it again.
        let p = store.for_device(&dev);
        p.profiles.insert("Plain".into(), Profile::default());
        p.apply("Plain", &dev);
        assert_eq!(dev.input(caps, Layer::Normal).unwrap(), Action::Key { modifiers: 0, usage: 0x39 });
        p.apply("Default", &dev);
        assert_eq!(dev.input(caps, Layer::Normal).unwrap(), esc);

        assert_eq!(crate::actions::restore_all_buttons(&dev, &mut store).unwrap(), 1);
        assert_eq!(dev.input(caps, Layer::Normal).unwrap(), Action::Key { modifiers: 0, usage: 0x39 });
    }

    #[test]
    fn keyboards_without_key_commands_list_no_keys() {
        let sim = Sim::old_keyboard();
        let dev = open(&sim, OLD_KEYBOARD_PID);
        assert!(dev.keys().is_empty());
        let mouse = Sim::mouse();
        assert!(open(&mouse, MOUSE_PID).keys().is_empty(), "mice have no keys");
    }

    #[test]
    fn keyboard_shows_a_full_frame() {
        let sim = Sim::keyboard();
        let dev = open(&sim, KEYBOARD_PID);
        let m = dev.matrix().unwrap();
        let frame: Vec<Rgb> = (0..m.rows as usize * m.cols as usize)
            .map(|i| Rgb((i / m.cols as usize) as u8 * 40, (i % m.cols as usize) as u8 * 10, 7))
            .collect();
        dev.show_frame(&frame).unwrap();

        let s = sim.state();
        assert_eq!(s.key(0, 0), Some([0, 0, 7]));
        assert_eq!(s.key(5, 21), Some([200, 210, 7]));
        assert_eq!(s.effects[&0][0], cmd::EFFECT_CUSTOM_FRAME);
        // 6 rows, then the effect, live only (nothing saved on the device).
        assert_eq!(s.log.iter().filter(|c| **c == cmd::MATRIX_FRAME).count(), 6);
        assert_eq!(s.log.iter().filter(|c| **c == cmd::MATRIX_EFFECT).count(), 1);
    }

    #[test]
    fn save_to_mouse_writes_the_slot_keeps_a_backup_and_puts_it_back() {
        use crate::buttons::{Action, Layer};
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        let path = std::env::temp_dir().join(format!("secbird-onboard-{}.json", std::process::id()));
        let mut store = crate::Store::load(&path).unwrap();
        let factory = dev.slot_button(1, 5, Layer::Normal).unwrap();
        let f13 = Action::Key { modifiers: 0, usage: 0x68 };
        crate::actions::set_button(&dev, &mut store, "side-forward", Layer::Normal, Some(f13)).unwrap();
        assert_eq!(dev.slot_button(1, 5, Layer::Normal).unwrap(), factory, "a remap is live only");

        assert_eq!(crate::actions::save_buttons_to_mouse(&dev, &mut store).unwrap(), 1);
        assert_eq!(dev.slot_button(1, 5, Layer::Normal).unwrap(), f13, "saved in slot 1");
        let save = store.for_device(&dev).onboard.clone().unwrap();
        assert_eq!(save.before["side-forward"], factory.to_string(), "the backup holds the factory setting");

        // Waking from sleep refills the live slot from the saved one: nothing is lost now.
        {
            let mut s = sim.state();
            let saved: Vec<_> = s.buttons.iter().filter(|(k, _)| k.0 == 1).map(|(k, v)| ((0, k.1, k.2), *v)).collect();
            s.buttons.extend(saved);
        }
        assert!(!store.for_device(&dev).buttons_lost("Default", &dev));

        // A profile without the remap goes back to the factory setting, not the saved remap.
        store.for_device(&dev).create("Game").unwrap();
        store.for_device(&dev).profiles.get_mut("Game").unwrap().buttons.clear();
        store.for_device(&dev).apply("Game", &dev);
        assert_eq!(dev.button(5, Layer::Normal).unwrap(), factory);

        // Saving a profile that doesn't remap it puts the slot back for that button.
        store.for_device(&dev).active = "Game".into();
        crate::actions::save_buttons_to_mouse(&dev, &mut store).unwrap();
        assert_eq!(dev.slot_button(1, 5, Layer::Normal).unwrap(), factory);

        // Put back, and Restore all, leave the slot as the factory had it.
        store.for_device(&dev).active = "Default".into();
        crate::actions::save_buttons_to_mouse(&dev, &mut store).unwrap();
        assert_eq!(crate::actions::restore_all_buttons(&dev, &mut store).unwrap(), 1);
        assert_eq!(dev.slot_button(1, 5, Layer::Normal).unwrap(), factory);
        assert_eq!(dev.button(5, Layer::Normal).unwrap(), factory);
        assert!(store.for_device(&dev).onboard.is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn gaming_mode_blocks_keys_and_is_kept_in_the_profile() {
        use crate::GameMode;
        let sim = Sim::keyboard();
        let dev = open(&sim, KEYBOARD_PID);
        assert_eq!(dev.game_mode().unwrap(), Some(GameMode::default()));
        let path = std::env::temp_dir().join(format!("secbird-gaming-{}.json", std::process::id()));
        let mut store = crate::Store::load(&path).unwrap();
        let want: GameMode = "win,alt-tab".parse().unwrap();
        crate::actions::set_game_mode(&dev, &mut store, want).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(sim.state().game_mode, Some(1 | 4 | 8), "Synapse's bits");
        assert_eq!(dev.game_mode().unwrap(), Some(want));
        assert_eq!(store.for_device(&dev).active_mut().game_mode.as_deref(), Some("win,alt-tab"));

        dev.set_game_mode(GameMode::default()).unwrap();
        assert_eq!(sim.state().game_mode, Some(0), "off is all bits clear");
        assert_eq!(GameMode::default().to_string(), "off");
        assert_eq!("off".parse::<GameMode>().unwrap(), GameMode::default());
        assert!("ctrl".parse::<GameMode>().is_err());

        let mouse = open(&Sim::mouse(), MOUSE_PID);
        assert_eq!(mouse.game_mode().unwrap(), None, "not a keyboard");
    }

    #[test]
    fn a_colour_on_a_zone_left_at_zero_brightness_lights_it() {
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        let dir = std::env::temp_dir().join(format!("secbird-dark-{}", std::process::id()));
        let mut store = crate::Store::load(&dir.join("profiles.json")).unwrap();
        dev.set_brightness(1, 0).unwrap();
        crate::actions::set_color(&dev, &mut store, "scroll", Rgb(255, 0, 0)).unwrap();
        assert_eq!(dev.brightness(1).unwrap(), 100, "#30: dark zone brought up to 100 %");
        assert_eq!(store.for_device(&dev).active_mut().lighting["scroll"].brightness, Some(100));

        // A brightness the user chose stays, even 0.
        crate::actions::set_brightness(&dev, &mut store, "scroll", 0).unwrap();
        crate::actions::set_color(&dev, &mut store, "scroll", Rgb(0, 255, 0)).unwrap();
        assert_eq!(dev.brightness(1).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_brightness_isnt_saved_and_reads_answer_the_saved_level() {
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        dev.set_brightness(1, 80).unwrap();
        dev.set_brightness_live(1, 0).unwrap();
        assert_eq!(sim.state().live_brightness[&1], 0, "dark now");
        assert_eq!(dev.brightness(1).unwrap(), 80, "the saved level, as a real Basilisk V3 answers");
        dev.set_brightness_live(1, dev.brightness(1).unwrap()).unwrap();
        assert_eq!(sim.state().live_brightness[&1], 204);
    }

    #[test]
    fn per_key_colors_come_back_after_the_keyboard_drops_them() {
        use crate::profile::DeviceProfiles;
        let sim = Sim::keyboard();
        let dev = open(&sim, KEYBOARD_PID);
        let mut p = DeviceProfiles::default();
        assert!(p.refresh_frame("Default", &dev).is_none(), "no per-key colors, nothing to send");
        p.active_mut().keys = vec![Rgb(9, 8, 7); 6 * 22];
        p.apply("Default", &dev);

        // Quick adjustment mode (#45) leaves the keys dark.
        sim.state().matrix.as_mut().unwrap().2.fill([0; 3]);
        assert_eq!(sim.state().key(3, 10), Some([0, 0, 0]));
        assert!(p.refresh_frame("Default", &dev).unwrap().is_ok());
        assert_eq!(sim.state().key(3, 10), Some([9, 8, 7]));

        p.lighting_off = true;
        assert!(p.refresh_frame("Default", &dev).is_none(), "lighting left to another app");
    }

    #[test]
    fn finding_a_light_shows_only_that_one_and_saves_nothing() {
        let sim = Sim::keyboard();
        let dev = open(&sim, KEYBOARD_PID);
        let mut store = crate::Store::default();
        crate::actions::show_light(&dev, &mut store, 0, 21).unwrap();
        let s = sim.state();
        assert_eq!(s.key(0, 21), Some([255, 255, 255]));
        assert_eq!(s.key(0, 20), Some([0, 0, 0]));
        assert!(store.for_device(&dev).active_mut().keys.is_empty());
        assert!(crate::actions::show_light(&dev, &mut store, 6, 0).is_err());
    }

    #[test]
    fn frame_size_is_checked() {
        let dev = open(&Sim::keyboard(), KEYBOARD_PID);
        assert!(matches!(dev.show_frame(&[Rgb(1, 2, 3); 10]), Err(Error::InvalidArg(_))));
        assert!(matches!(dev.set_row(6, 0, &[Rgb(1, 2, 3)]), Err(Error::InvalidArg(_))));
        assert!(matches!(dev.set_row(0, 20, &[Rgb(1, 2, 3); 3]), Err(Error::InvalidArg(_))));
        let mouse = open(&Sim::mouse(), MOUSE_PID);
        assert!(matches!(mouse.show_frame(&[]), Err(Error::Unsupported(_))));
    }

    #[test]
    fn wide_rows_are_split_into_packets() {
        let mut s = SimState::new("SIMWIDE00001");
        s.leds = vec![5];
        s.matrix = Some((1, 30, vec![[0; 3]; 30]));
        let sim = Sim::new(s);
        let mut spec = Sim::spec_for(KEYBOARD_PID).unwrap();
        spec.matrix = Some(crate::db::Matrix { rows: 1, cols: 30, first: 1 });
        let dev = sim.open(KEYBOARD_PID, Some(spec)).unwrap();
        let row: Vec<Rgb> = (0..30).map(|i| Rgb(i, i, i)).collect();
        dev.set_row(0, 0, &row).unwrap();
        let s = sim.state();
        assert_eq!(s.log.iter().filter(|c| **c == cmd::MATRIX_FRAME).count(), 2);
        assert_eq!(s.key(0, 29), Some([29, 29, 29]));
        assert_eq!(s.key(0, 24), Some([24, 24, 24]));
    }

    #[test]
    fn profile_applies_to_simulated_mouse() {
        let sim = Sim::mouse();
        let dev = open(&sim, MOUSE_PID);
        let mut p = Profile { dpi: Some((3200, 3200)), polling: Some(125), ..Default::default() };
        p.lighting.insert("logo".into(), Zone { color: Some(Rgb(255, 0, 0)), off: false, brightness: Some(100), effect: None });
        p.lighting.insert("underglow".into(), Zone { color: None, off: true, brightness: None, effect: None });
        let results = p.apply(&dev);
        assert!(results.iter().all(|r| r.result.is_ok()), "{:?}", results.iter().map(|r| &r.result).collect::<Vec<_>>());
        let s = sim.state();
        assert_eq!(s.dpi, Some((3200, 3200)));
        assert_eq!(s.polling_code, 0x08);
        assert_eq!(s.effects[&4][4..7], [255, 0, 0]);
        assert_eq!(s.effects[&10][0], cmd::EFFECT_OFF);
    }

    #[test]
    fn lighting_goes_to_the_active_slot() {
        let sim = Sim::keyboard();
        sim.state().active_slot = Some(2);
        let dev = open(&sim, KEYBOARD_PID);
        let led = dev.led_id("backlight").unwrap();
        dev.set_static_color(led, Rgb(0, 255, 0)).unwrap();
        dev.set_brightness(led, 100).unwrap();
        let s = sim.state();
        assert_eq!(s.effects[&5][4..7], [0, 255, 0]);
        assert_eq!(s.brightness[&5], 255);
    }

    #[test]
    fn auto_sleep_off_is_saved_too() {
        let sim = Sim::naga();
        sim.state().auto_sleep_saved = Some(true);
        let dev = open(&sim, NAGA_PID);
        dev.set_auto_sleep(false).unwrap();
        let s = sim.state();
        assert_eq!((s.auto_sleep, s.auto_sleep_saved), (Some(false), Some(false)));
    }

    #[test]
    fn keyboard_backlight_zone_works() {
        let sim = Sim::keyboard();
        let dev = open(&sim, KEYBOARD_PID);
        let led = dev.led_id("backlight").unwrap();
        dev.set_static_color(led, Rgb(0, 255, 0)).unwrap();
        dev.set_brightness(led, 100).unwrap();
        assert_eq!(sim.state().brightness[&5], 255);
    }

    #[test]
    fn painted_keys_are_saved_and_replace_zone_color() {
        use crate::{actions, Store};
        let path = std::env::temp_dir().join(format!("secbird-test-{}.json", std::process::id()));
        let mut store = Store::load(&path).unwrap();
        let sim = Sim::keyboard();
        let dev = open(&sim, KEYBOARD_PID);

        actions::set_color(&dev, &mut store, "backlight", Rgb(0, 0, 255)).unwrap();
        actions::set_brightness(&dev, &mut store, "backlight", 60).unwrap();
        let mut keys = vec![Rgb(0, 0, 0); 6 * 22];
        keys[23] = Rgb(255, 0, 0);
        actions::set_keys(&dev, &mut store, keys.clone()).unwrap();

        let saved = Store::load(&path).unwrap().for_device(&dev).active().clone();
        assert_eq!(saved.keys, keys);
        assert_eq!(saved.lighting["backlight"].color, None);
        assert_eq!(saved.lighting["backlight"].brightness, Some(60));
        assert_eq!(sim.state().key(1, 1), Some([255, 0, 0]));

        // Re-applying on a fresh device repaints the keys.
        let fresh = Sim::keyboard();
        let results = saved.apply(&open(&fresh, KEYBOARD_PID));
        assert!(results.iter().all(|r| r.result.is_ok()));
        assert_eq!(fresh.state().key(1, 1), Some([255, 0, 0]));

        // A whole-zone color clears the painted keys.
        actions::set_color(&dev, &mut store, "backlight", Rgb(9, 9, 9)).unwrap();
        assert!(Store::load(&path).unwrap().for_device(&dev).active().keys.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn older_keyboard_uses_the_03_command_set() {
        let sim = Sim::old_keyboard();
        let dev = open(&sim, OLD_KEYBOARD_PID);
        dev.set_static_color(5, Rgb(1, 2, 3)).unwrap();
        assert_eq!(sim.state().grid_effect, [cmd::GRID_STATIC, 1, 2, 3]);
        dev.lights_off(5).unwrap();
        assert_eq!(sim.state().grid_effect, [cmd::GRID_OFF]);

        // Effects on the whole grid, as openrazer sends them to the BlackWidow Chroma V2 (#49).
        let effect = |text: &str| {
            dev.set_effect(5, &text.parse().unwrap()).unwrap();
            sim.state().grid_effect.clone()
        };
        assert_eq!(effect("spectrum"), [0x04]);
        assert_eq!(effect("wave:left"), [0x01, 0x02]);
        assert_eq!(effect("reactive:0A0B0C@3"), [0x02, 3, 0x0A, 0x0B, 0x0C]);
        assert_eq!(effect("breathing:random"), [0x03, 0x03, 0, 0, 0, 0, 0, 0]);
        assert_eq!(effect("breathing:010203,040506"), [0x03, 0x02, 1, 2, 3, 4, 5, 6]);
        assert_eq!(effect("starlight:random@2"), [0x19]);

        dev.set_static_color(4, Rgb(9, 8, 7)).unwrap();
        dev.set_brightness(4, 100).unwrap();
        {
            let s = sim.state();
            assert_eq!(s.led_rgb[&4], [9, 8, 7]);
            assert_eq!(s.effects[&4], [cmd::CLASSIC_STATIC]);
            assert!(s.led_on[&4]);
            assert_eq!(s.brightness[&4], 255);
        }
        dev.lights_off(4).unwrap();
        assert!(!sim.state().led_on[&4]);

        let mut frame = vec![Rgb(0, 0, 0); 6 * 22];
        frame[22 * 5 + 21] = Rgb(255, 255, 255);
        dev.show_frame(&frame).unwrap();
        let s = sim.state();
        assert_eq!(s.key(5, 21), Some([255, 255, 255]));
        assert_eq!(s.grid_effect, [cmd::GRID_CUSTOM_FRAME, cmd::VARSTORE]);
        assert!(s.log.iter().all(|c| c.class != 0x0F), "no 0F:xx commands sent");
    }

    #[test]
    fn kraken_lighting_is_refused_cleanly() {
        let mut spec = Sim::spec_for(MOUSE_PID).unwrap();
        spec.lighting = crate::db::Lighting::Kraken;
        let dev = Sim::mouse().open(MOUSE_PID, Some(spec)).unwrap();
        assert!(matches!(dev.set_static_color(4, Rgb(1, 1, 1)), Err(Error::Unsupported(_))));
    }

    #[test]
    fn disabled_lighting_sends_no_rgb_commands_and_keeps_other_settings() {
        use crate::{actions, Store};
        let path = std::env::temp_dir().join(format!("secbird-lighting-control-{}.json", std::process::id()));
        let mut store = Store::load(&path).unwrap();
        for (sim, pid) in [(Sim::mouse(), MOUSE_PID), (Sim::keyboard(), KEYBOARD_PID), (Sim::old_keyboard(), OLD_KEYBOARD_PID)] {
            let dev = open(&sim, pid);
            let profiles = store.for_device(&dev);
            let profile = profiles.active_mut();
            profile.polling = Some(500);
            if pid == MOUSE_PID {
                profile.dpi = Some((1600, 1600));
                profile.buttons.insert("side-forward".into(), "key:a".into());
            }
            for led in &dev.spec.as_ref().unwrap().leds {
                profile.lighting.insert(led.name.clone(), Zone {
                    color: Some(Rgb(1, 2, 3)), brightness: Some(25), ..Zone::default()
                });
            }
            if let Some(m) = dev.matrix() {
                profile.keys = vec![Rgb(4, 5, 6); m.rows as usize * m.cols as usize];
            }
            profiles.create("Gaming").unwrap();
            profiles.profiles.get_mut("Gaming").unwrap().lighting.values_mut().for_each(|z| {
                z.off = true;
                z.effect = Some(crate::effects::Effect::Spectrum);
            });
            profiles.set_apps("Gaming", &["game.exe".into()]).unwrap();
            let saved = profiles.profiles.clone();
            sim.state().log.clear();
            actions::set_lighting_control(&dev, &mut store, false).unwrap();
            assert!(sim.state().log.is_empty(), "opting out must not send even an off command");
            store = Store::load(&path).unwrap();
            let profiles = store.for_device(&dev);
            assert!(profiles.lighting_off);
            for foreground in [None, Some("game.exe"), None] {
                let name = profiles.effective(foreground);
                assert!(profiles.apply(name, &dev).iter().all(|a| a.result.is_ok()));
            }
            assert!(sim.state().log.iter().all(|c| c.class != 0x03 && c.class != 0x0F));
            assert_eq!(dev.polling_rate().unwrap(), 500);
            if pid == MOUSE_PID {
                assert_eq!(dev.dpi().unwrap(), (1600, 1600));
                assert_eq!(dev.button(5, crate::buttons::Layer::Normal).unwrap(), "key:a".parse().unwrap());
            }
            sim.state().log.clear();
            let zone = &dev.spec.as_ref().unwrap().leds[0].name;
            for result in [
                actions::set_color(&dev, &mut store, zone, Rgb(9, 9, 9)),
                actions::set_effect(&dev, &mut store, zone, crate::effects::Effect::Spectrum),
                actions::set_brightness(&dev, &mut store, zone, 100),
                actions::lights_off(&dev, &mut store, zone),
                actions::set_keys(&dev, &mut store, vec![Rgb(9, 9, 9); 132]),
            ] {
                assert!(matches!(result, Err(Error::InvalidArg(_))));
            }
            assert!(sim.state().log.is_empty(), "editor and CLI writes must be rejected before USB access");
            assert_eq!(store.for_device(&dev).profiles, saved, "saved lighting must not change");
            actions::set_lighting_control(&dev, &mut store, true).unwrap();
            assert!(sim.state().log.is_empty(), "opting in only changes ownership");
            actions::set_color(&dev, &mut store, zone, Rgb(9, 9, 9)).unwrap();
            assert!(!sim.state().log.is_empty(), "opting back in allows RGB writes");
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn sync_skips_disabled_devices_including_identical_models() {
        use crate::{actions, Store};
        let path = std::env::temp_dir().join(format!("secbird-lighting-sync-{}.json", std::process::id()));
        let mut store = Store::load(&path).unwrap();
        let a = Sim::mouse();
        let b = Sim::mouse();
        b.state().serial = "SIMMOUSE0002".into();
        let keyboard = Sim::keyboard();
        let devices = [open(&a, MOUSE_PID), open(&b, MOUSE_PID), open(&keyboard, KEYBOARD_PID)];
        for dev in [&devices[0], &devices[2]] {
            actions::set_lighting_control(dev, &mut store, false).unwrap();
        }
        a.state().log.clear();
        keyboard.state().log.clear();
        for results in [
            actions::sync_color(&devices, &mut store, Rgb(1, 2, 3)),
            actions::sync_effect(&devices, &mut store, &crate::effects::Effect::Spectrum),
        ] {
            assert_eq!(results.len(), 3, "only the second mouse's zones count");
            assert!(results.iter().all(|r| r.key == devices[1].key() && r.result.is_ok()));
        }
        assert!(a.state().log.is_empty());
        assert!(keyboard.state().log.is_empty());
        assert!(!b.state().log.is_empty());
        assert_eq!(*store.for_device(&devices[0]).active(), Profile::default());
        assert_eq!(*store.for_device(&devices[2]).active(), Profile::default());
        actions::set_lighting_control(&devices[1], &mut store, false).unwrap();
        b.state().log.clear();
        assert!(actions::sync_color(&devices, &mut store, Rgb(9, 9, 9)).is_empty());
        assert!(actions::sync_effect(&devices, &mut store, &crate::effects::Effect::Spectrum).is_empty());
        assert!(b.state().log.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn sync_colors_every_zone_on_every_device() {
        use crate::{actions, Store};
        let path = std::env::temp_dir().join(format!("secbird-sync-{}.json", std::process::id()));
        let mut store = Store::load(&path).unwrap();
        let sims = [
            (Sim::mouse(), MOUSE_PID),
            (Sim::wireless_mouse(), WIRELESS_MOUSE_PID),
            (Sim::keyboard(), KEYBOARD_PID),
            (Sim::old_keyboard(), OLD_KEYBOARD_PID),
        ];
        let devices: Vec<Device> = sims.iter().map(|(s, p)| open(s, *p)).collect();
        let results = actions::sync_color(&devices, &mut store, Rgb(0x11, 0x22, 0x33));
        assert_eq!(results.len(), 3 + 1 + 1 + 2);
        assert!(results.iter().all(|r| r.result.is_ok()));

        assert_eq!(sims[0].0.state().effects[&10][4..7], [0x11, 0x22, 0x33]);
        assert_eq!(sims[2].0.state().effects[&5][4..7], [0x11, 0x22, 0x33]);
        assert_eq!(sims[3].0.state().grid_effect, [cmd::GRID_STATIC, 0x11, 0x22, 0x33]);
        assert_eq!(sims[3].0.state().led_rgb[&4], [0x11, 0x22, 0x33]);
        assert_eq!(Store::load(&path).unwrap().devices.len(), 4);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn identical_devices_get_separate_keys() {
        let a = Sim::mouse();
        let b = Sim::mouse();
        b.state().serial = "SIMMOUSE0002".into();
        let (da, db) = (open(&a, MOUSE_PID), open(&b, MOUSE_PID));
        assert_eq!(da.key(), "FFF1:SIMMOUSE0001");
        assert_eq!(db.key(), "FFF1:SIMMOUSE0002");
        let mut store = crate::Store::default();
        store.for_device(&da).active_mut().dpi = Some((400, 400));
        assert_eq!(store.for_device(&db).active().dpi, None);
    }

    /// A transport wrapper that injects one stale `02:8C` reply (from the live slot) before
    /// letting the real reply through, modelling a wireless receiver returning a cached reply.
    struct StaleButtonReply {
        inner: Sim,
        stale: Mutex<Option<[u8; REPORT_LEN]>>,
        injected: Mutex<bool>,
    }

    impl Transport for StaleButtonReply {
        fn send_feature_report(&self, data: &[u8]) -> Result<()> {
            let cmd = Command::new(data[7], data[8]);
            // Trigger once when reading slot 1 of button 5 (Normal layer).
            if cmd == cmd::BUTTON.get() && data[9] == 1 && data[10] == 5 && data[11] == 0 {
                let mut done = self.injected.lock().unwrap();
                if !*done {
                    *done = true;
                    // Stale reply for live slot (0), button 5, Normal layer, holding key:f13.
                    let mut b = [0u8; REPORT_LEN];
                    b[0] = 2; // Status::Success
                    b[1] = data[2];
                    b[5] = cmd::BUTTON_SIZE;
                    b[6] = cmd.class;
                    b[7] = cmd.id;
                    b[8..18].copy_from_slice(&[0, 5, 0, 2, 1, 0, 0x68, 0, 0, 0]);
                    b[88] = checksum(&b);
                    *self.stale.lock().unwrap() = Some(b);
                }
            }
            self.inner.send_feature_report(data)
        }

        fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
            if let Some(stale) = self.stale.lock().unwrap().take() {
                buf[0] = 0;
                buf[1..=REPORT_LEN].copy_from_slice(&stale);
                return Ok(REPORT_LEN + 1);
            }
            self.inner.get_feature_report(buf)
        }

        fn read_delay(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn save_to_mouse_ignores_stale_button_replies() {
        use crate::buttons::{Action, Layer};
        let sim = Sim::mouse();
        let factory = Action::Mouse(5);
        let f13 = Action::Key { modifiers: 0, usage: 0x68 };
        let transport = StaleButtonReply {
            inner: sim.clone(),
            stale: Mutex::new(None),
            injected: Mutex::new(false),
        };
        let dev = Device::open(
            Box::new(transport),
            MOUSE_PID,
            0,
            CString::new("sim:stale").unwrap(),
            &TXID_CANDIDATES,
            Sim::spec_for(MOUSE_PID),
        )
        .expect("wrapper opens");
        let path = std::env::temp_dir().join(format!("secbird-stale-btn-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut store = crate::Store::load(&path).unwrap();
        crate::actions::set_button(&dev, &mut store, "side-forward", Layer::Normal, Some(f13)).unwrap();
        assert_eq!(crate::actions::save_buttons_to_mouse(&dev, &mut store).unwrap(), 1);
        assert_eq!(dev.slot_button(1, 5, Layer::Normal).unwrap(), f13);
        let save = store.for_device(&dev).onboard.as_ref().unwrap();
        assert_eq!(save.before["side-forward"], factory.to_string());
        let _ = std::fs::remove_file(&path);
    }

    /// A transport wrapper that acknowledges `drop_writes` on-board `02:0C` writes with
    /// `Status::Success` without persisting them to `Sim`.
    struct FlakySlotFlash {
        inner: Sim,
        drop_writes: Mutex<u32>,
        fake_ok: Mutex<Option<[u8; REPORT_LEN]>>,
    }

    impl Transport for FlakySlotFlash {
        fn send_feature_report(&self, data: &[u8]) -> Result<()> {
            let cmd = Command::new(data[7], data[8]);
            if cmd == cmd::BUTTON && data[9] >= 1 {
                let mut remaining = self.drop_writes.lock().unwrap();
                if *remaining > 0 {
                    *remaining -= 1;
                    let mut b = [0u8; REPORT_LEN];
                    b.copy_from_slice(&data[1..=REPORT_LEN]);
                    b[0] = 2; // Status::Success
                    b[88] = checksum(&b);
                    *self.fake_ok.lock().unwrap() = Some(b);
                    return Ok(());
                }
            }
            self.inner.send_feature_report(data)
        }

        fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
            if let Some(rep) = self.fake_ok.lock().unwrap().take() {
                buf[0] = 0;
                buf[1..=REPORT_LEN].copy_from_slice(&rep);
                return Ok(REPORT_LEN + 1);
            }
            self.inner.get_feature_report(buf)
        }

        fn read_delay(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn save_to_mouse_retries_dropped_flash_writes_and_reports_unkept_slots() {
        use crate::buttons::{Action, Layer};
        let f13 = Action::Key { modifiers: 0, usage: 0x68 };

        // One silently dropped flash write is caught by read-back and succeeds on retry.
        let sim = Sim::mouse();
        let dev = Device::open(
            Box::new(FlakySlotFlash {
                inner: sim.clone(),
                drop_writes: Mutex::new(1),
                fake_ok: Mutex::new(None),
            }),
            MOUSE_PID,
            0,
            CString::new("sim:flaky1").unwrap(),
            &TXID_CANDIDATES,
            Sim::spec_for(MOUSE_PID),
        )
        .unwrap();
        dev.set_slot_button(1, 5, Layer::Normal, f13).unwrap();
        assert_eq!(dev.slot_button(1, 5, Layer::Normal).unwrap(), f13);

        // Permanently ignored flash writes surface an error instead of silently succeeding.
        let sim2 = Sim::mouse();
        let dev2 = Device::open(
            Box::new(FlakySlotFlash {
                inner: sim2,
                drop_writes: Mutex::new(10),
                fake_ok: Mutex::new(None),
            }),
            MOUSE_PID,
            0,
            CString::new("sim:flaky10").unwrap(),
            &TXID_CANDIDATES,
            Sim::spec_for(MOUSE_PID),
        )
        .unwrap();
        let err = dev2.set_slot_button(1, 5, Layer::Normal, f13).unwrap_err();
        assert!(matches!(err, Error::Verify(_)), "{err:?}");
        let msg = err.to_string();
        assert!(msg.contains("didn't keep") && !msg.starts_with("unsupported:"), "{msg}");
    }

    /// Wraps a simulated keyboard so `02:0D`/`02:8D` replies do not echo `[slot, id]`
    /// in `args[0..2]`, ensuring keyboard key remapping does not depend on echo bytes.
    struct NonEchoingKeyTransport {
        inner: Sim,
    }

    impl Transport for NonEchoingKeyTransport {
        fn send_feature_report(&self, data: &[u8]) -> Result<()> {
            self.inner.send_feature_report(data)
        }

        fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
            let n = self.inner.get_feature_report(buf)?;
            let cmd = Command::new(buf[7], buf[8]);
            if cmd == cmd::KEY || cmd == cmd::KEY.get() {
                buf[9] = 0xFF;
                buf[10] = 0xFF;
                let body: &[u8; REPORT_LEN] = buf[1..=REPORT_LEN].try_into().unwrap();
                buf[89] = checksum(body);
            }
            Ok(n)
        }

        fn read_delay(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn keyboard_key_io_does_not_require_echo() {
        use crate::buttons::{Action, Input, Layer};
        let sim = Sim::keyboard();
        let dev = Device::open(
            Box::new(NonEchoingKeyTransport { inner: sim }),
            KEYBOARD_PID,
            0,
            CString::new("sim:kb-noecho").unwrap(),
            &TXID_CANDIDATES,
            Sim::spec_for(KEYBOARD_PID),
        )
        .expect("keyboard opens");
        let caps = Input::Key(30);
        let esc = Action::Key { modifiers: 0, usage: 0x29 };
        assert!(dev.input(caps, Layer::Normal).is_ok());
        assert!(dev.set_input(caps, Layer::Normal, esc).unwrap());
        assert_eq!(dev.input(caps, Layer::Normal).unwrap(), esc);
        dev.set_slot_input(1, caps, Layer::Normal, esc).unwrap();
        assert_eq!(dev.slot_input(1, caps, Layer::Normal).unwrap(), esc);
    }

    /// Drops on-board slot writes for a single button id (simulating a button whose
    /// stored action doesn't match what was written during put-back/restore).
    struct StickySlotButton {
        inner: Sim,
        block_id: Mutex<Option<u8>>,
        fake_ok: Mutex<Option<[u8; REPORT_LEN]>>,
    }

    impl Transport for StickySlotButton {
        fn send_feature_report(&self, data: &[u8]) -> Result<()> {
            let cmd = Command::new(data[7], data[8]);
            let blocked = *self.block_id.lock().unwrap();
            if cmd == cmd::BUTTON && data[9] >= 1 && Some(data[10]) == blocked {
                let mut b = [0u8; REPORT_LEN];
                b.copy_from_slice(&data[1..=REPORT_LEN]);
                b[0] = 2; // Status::Success
                b[88] = checksum(&b);
                *self.fake_ok.lock().unwrap() = Some(b);
                return Ok(());
            }
            self.inner.send_feature_report(data)
        }

        fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
            if let Some(rep) = self.fake_ok.lock().unwrap().take() {
                buf[0] = 0;
                buf[1..=REPORT_LEN].copy_from_slice(&rep);
                return Ok(REPORT_LEN + 1);
            }
            self.inner.get_feature_report(buf)
        }

        fn read_delay(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn put_back_and_save_continue_when_one_button_does_not_stick() {
        use crate::buttons::{Action, Layer};
        use std::sync::Arc;
        let sim = Sim::mouse();
        let factory_back = Action::Mouse(4);
        let factory_fwd = Action::Mouse(5);
        let f13 = Action::Key { modifiers: 0, usage: 0x68 };
        let f14 = Action::Key { modifiers: 0, usage: 0x69 };
        let f15 = Action::Key { modifiers: 0, usage: 0x6A };

        let block_id = Arc::new(Mutex::new(None::<u8>));
        struct SharedBlock {
            inner: StickySlotButton,
            shared: Arc<Mutex<Option<u8>>>,
        }
        impl Transport for SharedBlock {
            fn send_feature_report(&self, data: &[u8]) -> Result<()> {
                *self.inner.block_id.lock().unwrap() = *self.shared.lock().unwrap();
                self.inner.send_feature_report(data)
            }
            fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
                self.inner.get_feature_report(buf)
            }
            fn read_delay(&self) -> Duration {
                Duration::ZERO
            }
        }
        let dev = Device::open(
            Box::new(SharedBlock {
                inner: StickySlotButton {
                    inner: sim.clone(),
                    block_id: Mutex::new(None),
                    fake_ok: Mutex::new(None),
                },
                shared: Arc::clone(&block_id),
            }),
            MOUSE_PID,
            0,
            CString::new("sim:sticky").unwrap(),
            &TXID_CANDIDATES,
            Sim::spec_for(MOUSE_PID),
        )
        .unwrap();

        let path = std::env::temp_dir().join(format!("secbird-sticky-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut store = crate::Store::load(&path).unwrap();

        // Save two remapped buttons to slot 1.
        crate::actions::set_button(&dev, &mut store, "side-back", Layer::Normal, Some(f13)).unwrap();
        crate::actions::set_button(&dev, &mut store, "side-forward", Layer::Normal, Some(f14)).unwrap();
        crate::actions::save_buttons_to_mouse(&dev, &mut store).unwrap();

        // Now block writes to side-back (id 4), then put back: side-forward (id 5) must
        // still be restored, while side-back is reported and kept in `save.before`.
        *block_id.lock().unwrap() = Some(4);
        let err = crate::actions::put_back_onboard(&dev, &mut store).unwrap_err();
        assert!(matches!(err, Error::Verify(_)), "{err:?}");
        assert!(err.to_string().contains("side-back"), "{err}");
        assert_eq!(dev.slot_button(1, 5, Layer::Normal).unwrap(), factory_fwd);
        assert_eq!(dev.slot_button(1, 4, Layer::Normal).unwrap(), f13);
        let remaining = store.for_device(&dev).onboard.as_ref().unwrap();
        assert!(remaining.before.contains_key("side-back"));
        assert!(!remaining.before.contains_key("side-forward"));

        // Save a new profile that drops both old remaps and remaps wheel (id 3):
        // re-add side-forward to slot 1 first so both old buttons need restoring.
        *block_id.lock().unwrap() = None;
        crate::actions::save_buttons_to_mouse(&dev, &mut store).unwrap();
        store.for_device(&dev).active_mut().buttons.clear();
        crate::actions::set_button(&dev, &mut store, "wheel", Layer::Normal, Some(f15)).unwrap();

        *block_id.lock().unwrap() = Some(4);
        let err = crate::actions::save_buttons_to_mouse(&dev, &mut store).unwrap_err();
        assert!(matches!(err, Error::Verify(_)), "{err:?}");
        assert!(err.to_string().contains("side-back"), "{err}");
        assert_eq!(dev.slot_button(1, 5, Layer::Normal).unwrap(), factory_fwd);
        assert_eq!(dev.slot_button(1, 3, Layer::Normal).unwrap(), f15);
        assert!(store.for_device(&dev).onboard.as_ref().unwrap().before.contains_key("side-back"));

        // restore_all_buttons must still reset live remaps even when an on-board button
        // fails verification during put_back_onboard.
        *block_id.lock().unwrap() = Some(4);
        let err = crate::actions::restore_all_buttons(&dev, &mut store).unwrap_err();
        assert!(matches!(err, Error::Verify(_)), "{err:?}");
        assert!(store.for_device(&dev).active().buttons.is_empty(), "live remaps were cleared");
        assert_eq!(dev.button(3, Layer::Normal).unwrap(), Action::Mouse(3), "live wheel button restored");

        // Once unblocked, put_back_onboard restores the remaining on-board button cleanly.
        *block_id.lock().unwrap() = None;
        assert_eq!(crate::actions::put_back_onboard(&dev, &mut store).unwrap(), 1);
        assert_eq!(dev.slot_button(1, 4, Layer::Normal).unwrap(), factory_back);
        assert!(store.for_device(&dev).onboard.is_none());
        let _ = std::fs::remove_file(&path);
    }

    /// Simulates the Naga V3 Pro (`00E8`) quirk where `02:8C` echoes `[slot, id]` in
    /// `args[0..2]` but returns `1` in `args[2]` even when Normal layer (`0`) was queried.
    struct MismatchedLayerEcho {
        inner: Sim,
    }

    impl Transport for MismatchedLayerEcho {
        fn send_feature_report(&self, data: &[u8]) -> Result<()> {
            self.inner.send_feature_report(data)
        }

        fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
            let n = self.inner.get_feature_report(buf)?;
            let cmd = Command::new(buf[7], buf[8]);
            if cmd == cmd::BUTTON.get() {
                buf[11] = 1; // args[2] differs from requested layer 0
                let body: &[u8; REPORT_LEN] = buf[1..=REPORT_LEN].try_into().unwrap();
                buf[89] = checksum(body);
            }
            Ok(n)
        }

        fn read_delay(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn naga_v3_pro_button_io_accepts_mismatched_layer_echo() {
        use crate::buttons::{Action, Layer};
        let sim = Sim::mouse();
        let dev = Device::open(
            Box::new(MismatchedLayerEcho { inner: sim }),
            MOUSE_PID,
            0,
            CString::new("sim:layer-echo").unwrap(),
            &TXID_CANDIDATES,
            Sim::spec_for(MOUSE_PID),
        )
        .unwrap();
        let f13 = Action::Key { modifiers: 0, usage: 0x68 };
        assert_eq!(dev.button(5, Layer::Normal).unwrap(), Action::Mouse(5));
        assert!(dev.set_button(5, Layer::Normal, f13).unwrap());
        assert_eq!(dev.button(5, Layer::Normal).unwrap(), f13);
        dev.set_slot_button(1, 5, Layer::Normal, f13).unwrap();
        assert_eq!(dev.slot_button(1, 5, Layer::Normal).unwrap(), f13);
    }

    #[test]
    fn naga_v3_pro_button_ids_and_save_to_mouse() {
        use crate::buttons::{button_name, Action, Layer};
        // Exact 33 button ids from Naga V3 Pro (00E8) `02:84` report (#91).
        const NAGA_V3_IDS: [u8; 33] = [
            0x01, 0x02, 0x0B, 0x0C, 0x0E, 0x03, 0x34, 0x35, 0x6A, 0x39, 0x80,
            0x42, 0x41, 0x40, 0x45, 0x44, 0x43, 0x48, 0x47, 0x46, 0x4B, 0x4A, 0x49,
            0x50, 0x51, 0x52, 0x53, 0x54, 0x55, 0x05, 0x04, 0x09, 0x0A,
        ];
        let mut s = SimState::new("SIMNAGAV3001");
        s.dpi = Some((1400, 1400));
        s.leds = vec![1, 4, 5];
        s.active_slot = Some(1);
        let defs: Vec<(u8, u8, [u8; 5])> = NAGA_V3_IDS
            .iter()
            .map(|&id| (id, if id == 1 { 1 } else { 2 }, [if id == 1 { 1 } else { 0 }, 0x1E, 0, 0, 0]))
            .collect();
        with_buttons(&mut s, &defs);
        s.button_list = Some(NAGA_V3_IDS.to_vec());

        let db = crate::Db::builtin().unwrap();
        let dev = Sim::new(s).open(0x00E8, db.spec(0x00E8)).expect("Naga V3 Pro opens");
        let ids = dev.button_ids().expect("button_ids");
        assert_eq!(ids.len(), 33);
        assert!(ids.iter().all(|&id| !button_name(id).starts_with("button-")), "every Naga V3 Pro id is named");
        assert_eq!(dev.polling_rate().unwrap(), 1000);

        let path = std::env::temp_dir().join(format!("secbird-nagav3-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut store = crate::Store::load(&path).unwrap();
        let f13 = Action::Key { modifiers: 0, usage: 0x68 };
        crate::actions::set_button(&dev, &mut store, "grid-1", Layer::Normal, Some(f13)).unwrap();
        crate::actions::set_button(&dev, &mut store, "side-extra", Layer::Normal, Some(f13)).unwrap();
        assert_eq!(crate::actions::save_buttons_to_mouse(&dev, &mut store).unwrap(), 1);
        assert_eq!(dev.slot_button(1, 0x40, Layer::Normal).unwrap(), f13);
        assert_eq!(dev.slot_button(1, 0x80, Layer::Normal).unwrap(), f13);
        assert_eq!(crate::actions::put_back_onboard(&dev, &mut store).unwrap(), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn onboard_slot_lifecycle() {
        let dev = Sim::naga().open(NAGA_PID, Sim::spec_for(NAGA_PID)).unwrap();
        assert_eq!(dev.onboard_slot_ids().unwrap(), vec![1]);
        assert_eq!(dev.active_onboard_slot().unwrap(), 1);
        assert!(dev.delete_onboard_slot(1).is_err(), "cannot delete last slot");

        dev.create_onboard_slot(2, Some("MMO Raid")).unwrap();
        assert_eq!(dev.onboard_slot_ids().unwrap(), vec![1, 2]);
        assert_eq!(dev.onboard_slot_name(2).unwrap(), "MMO Raid");

        dev.set_active_onboard_slot(2).unwrap();
        assert_eq!(dev.active_onboard_slot().unwrap(), 2);
        let slots = dev.onboard_slots().unwrap();
        assert_eq!(slots.len(), 2);
        assert!(!slots[0].active);
        assert!(slots[1].active);
        assert_eq!(slots[1].name, "MMO Raid");

        // Deleting the active slot switches to another existing slot first.
        dev.delete_onboard_slot(2).unwrap();
        assert_eq!(dev.onboard_slot_ids().unwrap(), vec![1]);
        assert_eq!(dev.active_onboard_slot().unwrap(), 1);
    }

    #[test]
    fn save_buttons_to_multiple_slots_independently() {
        use crate::buttons::{Action, Layer};
        let sim = Sim::naga();
        // Seed slot 1 with a Synapse-style header (non-zero GUID, owner, and hash) so we
        // can verify that saving buttons to slot 1 leaves its header untouched.
        {
            let mut st = sim.state();
            let mut h = vec![0u8; cmd::PROFILE_HEADER_LEN];
            h[..16].copy_from_slice(&[0xAB; 16]);
            h[16..23].copy_from_slice(b"Synapse");
            h[116..122].copy_from_slice(b"owner!");
            h[244..250].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
            st.onboard_slots.as_mut().unwrap().insert(1, h);
        }
        let dev = sim.open(NAGA_PID, Sim::spec_for(NAGA_PID)).unwrap();
        assert!(dev.supports_onboard_slots());
        assert!(!Sim::mouse().open(MOUSE_PID, Sim::spec_for(MOUSE_PID)).unwrap().supports_onboard_slots());

        let path = std::env::temp_dir().join(format!("secbird-multislot-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut store = crate::Store::load(&path).unwrap();

        let key_u = Action::Key { modifiers: 0, usage: 0x18 };
        let key_p = Action::Key { modifiers: 0, usage: 0x13 };

        // Save Default (grid-1 -> u) to slot 1: must NOT touch slot 1's header or create slots.
        crate::actions::set_button(&dev, &mut store, "grid-1", Layer::Normal, Some(key_u)).unwrap();
        assert_eq!(crate::actions::save_buttons_to_slot(&dev, &mut store, 1).unwrap(), 1);
        assert_eq!(dev.slot_button(1, 0x40, Layer::Normal).unwrap(), key_u);
        {
            let st = sim.state();
            let h = &st.onboard_slots.as_ref().unwrap()[&1];
            assert_eq!(&h[..16], &[0xAB; 16], "GUID preserved on save");
            assert_eq!(&h[116..122], b"owner!", "owner preserved on save");
            assert_eq!(&h[244..250], &[1, 2, 3, 4, 5, 6], "hash preserved on save");
        }
        // Renaming slot 1 explicitly also preserves GUID, owner and hash.
        dev.set_onboard_slot_name(1, "Renamed").unwrap();
        {
            let st = sim.state();
            let h = &st.onboard_slots.as_ref().unwrap()[&1];
            assert_eq!(&h[..16], &[0xAB; 16], "GUID preserved on rename");
            assert_eq!(&h[116..122], b"owner!", "owner preserved on rename");
            assert_eq!(&h[244..250], &[1, 2, 3, 4, 5, 6], "hash preserved on rename");
        }
        assert_eq!(dev.onboard_slot_name(1).unwrap(), "Renamed");

        // Explicitly create slot 2, then save a second software profile "Raid" (grid-1 -> p) to it.
        dev.create_onboard_slot(2, Some("Raid")).unwrap();
        store.for_device(&dev).create("Raid").unwrap();
        store.for_device(&dev).switch("Raid").unwrap();
        crate::actions::set_button(&dev, &mut store, "grid-1", Layer::Normal, Some(key_p)).unwrap();
        assert_eq!(crate::actions::save_buttons_to_slot(&dev, &mut store, 2).unwrap(), 2);

        // Slot 1 still has Default's remap; slot 2 has Raid's remap and name.
        assert_eq!(dev.onboard_slot_ids().unwrap(), vec![1, 2]);
        assert_eq!(dev.onboard_slot_name(2).unwrap(), "Raid");
        assert_eq!(dev.slot_button(1, 0x40, Layer::Normal).unwrap(), key_u);
        assert_eq!(dev.slot_button(2, 0x40, Layer::Normal).unwrap(), key_p);

        // Deleting a slot with an active save is refused until Put back is run.
        let err = crate::actions::delete_onboard_slot(&dev, &mut store, 2).unwrap_err();
        assert!(err.to_string().contains("put it back first"), "{err}");
        assert_eq!(dev.onboard_slot_ids().unwrap(), vec![1, 2]);

        // Putting back slot 2 leaves slot 1 intact, and then slot 2 can be deleted cleanly.
        assert_eq!(crate::actions::put_back_slot(&dev, &mut store, 2).unwrap(), 1);
        assert_eq!(dev.slot_button(1, 0x40, Layer::Normal).unwrap(), key_u);
        assert_ne!(dev.slot_button(2, 0x40, Layer::Normal).unwrap(), key_p);
        crate::actions::delete_onboard_slot(&dev, &mut store, 2).unwrap();
        assert_eq!(dev.onboard_slot_ids().unwrap(), vec![1]);

        // Saving to a deleted / non-existent slot is refused before touching button flash.
        let err = crate::actions::save_buttons_to_slot(&dev, &mut store, 2).unwrap_err();
        assert!(matches!(err, Error::InvalidArg(_)), "{err}");
        assert!(err.to_string().contains("doesn't exist"), "{err}");
        assert!(store.for_device(&dev).onboard_save(2).is_none());

        // Out-of-range slot numbers are rejected on put_back_slot.
        assert!(matches!(crate::actions::put_back_slot(&dev, &mut store, 0), Err(Error::InvalidArg(_))));
        assert!(matches!(crate::actions::put_back_slot(&dev, &mut store, 99), Err(Error::InvalidArg(_))));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn onboard_slots_handles_naga_v3_pro_id_layout_and_failed_metadata() {
        /// Models the Naga V3 Pro (`00E8`) replies: `05:81` returns `[05, 01, 00, 00, 00, 00]`
        /// and `05:88` returns `Status::Failed` for unnamed slots.
        struct NagaV3Slots {
            inner: Sim,
            reply: Mutex<Option<[u8; REPORT_LEN]>>,
        }
        impl Transport for NagaV3Slots {
            fn send_feature_report(&self, data: &[u8]) -> Result<()> {
                let cmd = Command::new(data[7], data[8]);
                if cmd == cmd::PROFILE_IDS.get() {
                    let mut b = [0u8; REPORT_LEN];
                    b[0] = 2; // Status::Success
                    b[1] = data[2];
                    b[5] = 6;
                    b[6] = cmd.class;
                    b[7] = cmd.id;
                    b[8..14].copy_from_slice(&[5, 1, 0, 0, 0, 0]);
                    b[88] = checksum(&b);
                    *self.reply.lock().unwrap() = Some(b);
                    return Ok(());
                }
                if cmd == cmd::PROFILE_NAME.get() {
                    let mut b = [0u8; REPORT_LEN];
                    b[0] = 3; // Status::Failed
                    b[1] = data[2];
                    b[5] = data[6];
                    b[6] = cmd.class;
                    b[7] = cmd.id;
                    b[88] = checksum(&b);
                    *self.reply.lock().unwrap() = Some(b);
                    return Ok(());
                }
                self.inner.send_feature_report(data)
            }
            fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
                if let Some(rep) = self.reply.lock().unwrap().take() {
                    buf[0] = 0;
                    buf[1..=REPORT_LEN].copy_from_slice(&rep);
                    return Ok(REPORT_LEN + 1);
                }
                self.inner.get_feature_report(buf)
            }
            fn read_delay(&self) -> Duration {
                Duration::ZERO
            }
        }

        let dev = Device::open(
            Box::new(NagaV3Slots { inner: Sim::naga(), reply: Mutex::new(None) }),
            NAGA_PID,
            0,
            CString::new("sim:nagav3-slots").unwrap(),
            &TXID_CANDIDATES,
            Sim::spec_for(NAGA_PID),
        )
        .unwrap();
        let (cap, slots) = dev.onboard_slots_with_capacity().unwrap();
        assert_eq!(cap, 5);
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].id, 1);
        assert!(slots[0].active);
        assert!(slots[0].name.is_empty());
    }

    #[test]
    fn onboard_slot_name_ignores_stale_chunk_replies_and_waits_for_commit() {
        /// Injects a stale slot-1 chunk reply ahead of slot-2's `05:88` read AND returns
        /// `Status::Failed` once right after `05:08` chunk 3 finishes (modeling a mouse whose
        /// flash commit completes just after the final chunk ACKs).
        struct SlowNameCommit {
            inner: Sim,
            pending: Mutex<std::collections::VecDeque<[u8; REPORT_LEN]>>,
            fail_next_slot2_read: std::sync::atomic::AtomicBool,
            stale_once: std::sync::atomic::AtomicBool,
        }
        impl Transport for SlowNameCommit {
            fn send_feature_report(&self, data: &[u8]) -> Result<()> {
                let cmd = Command::new(data[7], data[8]);
                if cmd == cmd::PROFILE_NAME && data[9] == 2 && u16::from_be_bytes([data[10], data[11]]) == 0x00C0 {
                    self.fail_next_slot2_read.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if cmd == cmd::PROFILE_NAME.get() && data[9] == 2 && u16::from_be_bytes([data[10], data[11]]) == 0 {
                    if self.fail_next_slot2_read.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        let mut b = [0u8; REPORT_LEN];
                        b[0] = 3; // Status::Failed while flash commits
                        b[1] = data[2];
                        b[5] = data[6];
                        b[6] = cmd.class;
                        b[7] = cmd.id;
                        b[88] = checksum(&b);
                        self.pending.lock().unwrap().push_back(b);
                        return Ok(());
                    }
                    if self.stale_once.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        // Push a stale Success reply for slot 1 offset 0x00C0 (all zeros)
                        // before the real slot-2 reply.
                        let mut stale = [0u8; REPORT_LEN];
                        stale[0] = 2; // Status::Success
                        stale[1] = data[2];
                        stale[5] = data[6];
                        stale[6] = cmd.class;
                        stale[7] = cmd.id;
                        stale[8] = 1; // wrong slot (slot 1)
                        stale[9] = 0x00;
                        stale[10] = 0xC0; // wrong offset
                        stale[88] = checksum(&stale);
                        self.pending.lock().unwrap().push_back(stale);
                    }
                }
                self.inner.send_feature_report(data)
            }
            fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
                if let Some(rep) = self.pending.lock().unwrap().pop_front() {
                    buf[0] = 0;
                    buf[1..=REPORT_LEN].copy_from_slice(&rep);
                    return Ok(REPORT_LEN + 1);
                }
                self.inner.get_feature_report(buf)
            }
            fn read_delay(&self) -> Duration {
                Duration::ZERO
            }
        }

        let dev = Device::open(
            Box::new(SlowNameCommit {
                inner: Sim::naga(),
                pending: Mutex::new(std::collections::VecDeque::new()),
                fail_next_slot2_read: std::sync::atomic::AtomicBool::new(false),
                stale_once: std::sync::atomic::AtomicBool::new(true),
            }),
            NAGA_PID,
            0,
            CString::new("sim:slow-name").unwrap(),
            &TXID_CANDIDATES,
            Sim::spec_for(NAGA_PID),
        )
        .unwrap();

        dev.create_onboard_slot(2, Some("secbird test")).unwrap();
        let slots = dev.onboard_slots().unwrap();
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[1].id, 2);
        assert_eq!(slots[1].name, "secbird test");
    }

    #[test]
    fn onboard_slot_list_respects_database_cap() {
        // Like the Basilisk V3 (0099): `devices.json` caps it at 4 slots while `05:81`
        // starts with `05`. Slot 5 must be refused and `max_slots` stays 4.
        let mut spec = Sim::spec_for(NAGA_PID).unwrap();
        spec.onboard_profiles = 4;
        let dev = Sim::naga().open(NAGA_PID, Some(spec)).unwrap();
        let (cap, ids) = dev.onboard_slot_list().unwrap();
        assert_eq!(cap, 4);
        assert_eq!(ids, vec![1]);
        assert!(matches!(dev.create_onboard_slot(5, None), Err(Error::InvalidArg(_))));
        dev.create_onboard_slot(4, None).unwrap();
        assert_eq!(dev.onboard_slot_ids().unwrap(), vec![1, 4]);
    }

    #[test]
    fn onboard_slot_writes_refused_without_opt_in() {
        // A device without `onboard_profiles` in `devices.json` (e.g. a keyboard or an
        // unopted-in mouse) must reject multi-slot write methods with Error::Unsupported
        // before sending any 05:* or 02:0C write packets.
        let sim = Sim::keyboard();
        let dev = sim.open(KEYBOARD_PID, Sim::spec_for(KEYBOARD_PID)).unwrap();
        assert!(!dev.supports_onboard_slots());

        let path = std::env::temp_dir().join("secbird-test-no-optin-slots.json");
        let _ = std::fs::remove_file(&path);
        let mut store = crate::profile::Store::load(&path).unwrap();

        let sent_before = sim.state().log.len();
        assert!(matches!(dev.create_onboard_slot(2, Some("x")), Err(Error::Unsupported(_))));
        assert!(matches!(dev.delete_onboard_slot(2), Err(Error::Unsupported(_))));
        assert!(matches!(dev.set_active_onboard_slot(2), Err(Error::Unsupported(_))));
        assert!(matches!(dev.set_onboard_slot_name(1, "x"), Err(Error::Unsupported(_))));
        assert!(matches!(crate::actions::save_buttons_to_slot(&dev, &mut store, 2), Err(Error::Unsupported(_))));
        assert!(matches!(crate::actions::delete_onboard_slot(&dev, &mut store, 2), Err(Error::Unsupported(_))));
        assert_eq!(sim.state().log.len(), sent_before, "no USB packets sent when not opted in");

        let _ = std::fs::remove_file(&path);
    }
}
