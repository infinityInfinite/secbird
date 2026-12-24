//! Profiles exported from Razer Synapse 4 (`.synapse4` files), turned into Secretarybird
//! profiles.
//!
//! The file is JSON: `{productId, deviceName, category, profiles: [{name, payload, hash}],
//! macros}`. `productId` is the decimal USB product id (153 = 0x0099). Each `payload` is a
//! profile as base64 JSON (`hash` is Synapse's own check; it isn't needed to read it):
//! `dpi`, `dpiStages`, `pollingRate`, `scrollWheel`, `brightness`, `quickEffects` and
//! `mappings`, one per remapped input: `{inputID, isHyperShift, outputType, <outputType>: ...}`.
//!
//! Input ids and their firmware button ids come from Synapse's `InputIDToMapping_Mouse_Generic`
//! and `InputIDToMapping_Keyboard_Generic` tables (middleware chunk 763); action names from its
//! encoders there (`mouseGroupToFnDataByte`, `sensitivityGroupToFnDataByte`, ...). Checked
//! against a real export of a Basilisk V3 and the mouse's own read-back (2026-12-21).
//!
//! Imported: DPI and DPI stages, polling rate, scroll wheel mode / acceleration / Smart-Reel,
//! brightness, and button and key remaps (keys, mouse buttons, turbo, DPI, profile, media,
//! HyperShift, disabled). Not yet: lighting effects (Synapse's effect ids aren't mapped),
//! macros, and the actions Secretarybird has no equivalent for (launch a program, text, ...).
//! Each one left out is listed in [`Imported::skipped`].

use crate::buttons::{button_name, Action, KEYS};
use crate::db::{Db, Polling};
use crate::error::{Error, Result};
use crate::features::DpiStages;
use crate::profile::{DeviceProfiles, Profile, Store, Zone};
use crate::scroll::{Assist, ScrollMode};
use serde_json::Value;
use std::collections::BTreeMap;

/// What [`import`] made of a file.
#[derive(Debug, Default)]
pub struct Imported {
    /// Profiles keyed like profiles.json: by connected device, or by product id.
    pub store: Store,
    /// Device name for messages, e.g. "Basilisk V3".
    pub device: String,
    /// Profiles read from the file.
    pub profiles: usize,
    /// One line per setting left out: `Import Test A: wheel tilt left: launch a program`.
    pub skipped: Vec<String>,
}

/// Whether `v` looks like a Synapse 4 export (rather than a Secretarybird backup).
pub fn is_export(v: &Value) -> bool {
    v["profiles"].as_array().is_some_and(|p| p.iter().all(|p| p["payload"].is_string()))
        && v.get("devices").is_none()
}

/// Turn a parsed `.synapse4` file into profiles for the devices it is meant for. `connected`
/// are the keys of the devices plugged in now (see [`crate::Device::key`]): the profiles go to
/// each of them that is that product (its cable, receiver or Bluetooth id), else to the bare
/// product id so the first one to connect takes them.
pub fn import(file: &Value, db: &Db, connected: &[String]) -> Result<Imported> {
    if !is_export(file) {
        return Err(Error::InvalidArg("not a Synapse 4 profile export (.synapse4)".into()));
    }
    let product = file["productId"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .ok_or_else(|| Error::InvalidArg("the file doesn't say which device it is for".into()))?;
    let mut bodies = Vec::new();
    let mut unreadable = Vec::new();
    for entry in file["profiles"].as_array().into_iter().flatten() {
        let name = entry["name"].as_str().unwrap_or("Synapse profile").trim().to_string();
        match decode_base64(entry["payload"].as_str().unwrap_or("")).and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            Some(mut body) => {
                // The file's name is the one Synapse shows; the payload's may be older.
                if !name.is_empty() {
                    body["name"] = Value::String(name);
                }
                bodies.push(body);
            }
            None => unreadable.push(format!("{name}: couldn't be read")),
        }
    }
    let mut out = import_profiles(product, file["deviceName"].as_str(), &bodies, db, connected);
    out.skipped.splice(0..0, unreadable);
    if file["macros"].as_array().is_some_and(|m| !m.is_empty()) {
        out.skipped.push("macros: not imported yet".into());
    }
    Ok(out)
}

/// Profiles (Synapse's profile JSON, as in an export's payload or its database) of one
/// product into [`Imported`]; see [`import`] for where they go.
pub fn import_profiles(product: u16, device_name: Option<&str>, bodies: &[Value], db: &Db, connected: &[String]) -> Imported {
    let pids = siblings(db, product);
    let device = db
        .get(product)
        .map(|s| base_name(&s.name).to_string())
        .or_else(|| device_name.filter(|n| !n.is_empty()).map(|n| n.trim_start_matches("Razer ").to_string()))
        .unwrap_or_else(|| format!("device {product:04X}"));

    let mut out = Imported { device, ..Default::default() };
    let mut profiles = BTreeMap::new();
    for body in bodies {
        let base = body["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).unwrap_or("Synapse profile");
        let mut name = base.to_string();
        let mut n = 2;
        while profiles.contains_key(&name) {
            name = format!("{base} ({n})");
            n += 1;
        }
        profiles.insert(name.clone(), (body, name));
        out.profiles += 1;
    }

    let targets: Vec<(String, u16)> = {
        let plugged: Vec<(String, u16)> = connected
            .iter()
            .filter_map(|k| Some((k.clone(), u16::from_str_radix(k.split(':').next()?, 16).ok()?)))
            .filter(|(_, pid)| pids.contains(pid))
            .collect();
        if plugged.is_empty() { vec![(format!("{product:04X}"), product)] } else { plugged }
    };
    for (i, (key, pid)) in targets.iter().enumerate() {
        let mut device = DeviceProfiles {
            active: String::new(),
            base: None,
            profiles: BTreeMap::new(),
            lighting_off: false,
            onboard: None,
            onboard_slots: BTreeMap::new(),
            layout: Vec::new(),
        };
        for (name, (body, label)) in &profiles {
            let mut notes = Vec::new();
            let profile = convert(body, db, *pid, &mut notes);
            // The same file read for a second device of that model says the same things.
            if i == 0 {
                out.skipped.extend(notes.into_iter().map(|n| format!("{label}: {n}")));
            }
            device.profiles.insert(name.clone(), profile);
        }
        device.active = device.profiles.keys().next().cloned().unwrap_or_default();
        out.store.devices.insert(key.clone(), device);
    }
    out
}

/// `product` and the other ids of the same product in the device list: "Basilisk V3 Pro
/// (Wired)" and "(Wireless)" are one Synapse product with one set of profiles.
fn siblings(db: &Db, product: u16) -> Vec<u16> {
    let mut pids = vec![product];
    if let Some(spec) = db.get(product) {
        let base = base_name(&spec.name);
        pids.extend(db.all().filter(|s| s.pid != product && base_name(&s.name) == base).map(|s| s.pid));
    }
    pids
}

fn base_name(name: &str) -> &str {
    [" (Wired)", " (Wireless)", " (Receiver)", " Wired", " Wireless"]
        .iter()
        .find_map(|end| name.strip_suffix(end))
        .unwrap_or(name)
}

fn convert(body: &Value, db: &Db, pid: u16, notes: &mut Vec<String>) -> Profile {
    let spec = db.get(pid);
    let mut p = Profile::default();
    let (min, max) = spec.and_then(|s| s.dpi.as_ref()).map_or((100, 45000), |d| (d.min, d.max));
    let dpi_ok = |v: &Value| {
        let x = v["x"].as_u64().and_then(|x| u16::try_from(x).ok()).filter(|x| (min..=max).contains(x))?;
        let y = v["y"].as_u64().and_then(|y| u16::try_from(y).ok()).filter(|y| (min..=max).contains(y)).unwrap_or(x);
        Some((x, y))
    };

    let table = &body["dpiStages"];
    if table["enable"] == true {
        let count = table["count"].as_u64().unwrap_or(0) as usize;
        let stages: Option<Vec<(u16, u16)>> =
            table["stages"].as_array().map(|rows| rows.iter().take(count.min(5)).map(dpi_ok).collect()).unwrap_or(None);
        let active = table["active"].as_u64().unwrap_or(1) as usize;
        match stages {
            Some(stages) if !stages.is_empty() && (1..=stages.len()).contains(&active) => {
                p.dpi_stages = Some(DpiStages { active: active as u8, stages });
            }
            _ => notes.push("DPI stages: not valid for this mouse".into()),
        }
    } else if !body["dpi"].is_null() {
        match dpi_ok(&body["dpi"]) {
            Some(xy) => p.dpi = Some(xy),
            None => notes.push("DPI: out of range for this mouse".into()),
        }
    }

    if let Some(polling) = spec.and_then(|s| s.polling) {
        let wireless = spec.is_some_and(|s| s.wireless && !s.name.ends_with("(Wired)"));
        let rate = if wireless { body.get("pollingRateWireless").or(body.get("pollingRate")) } else { body.get("pollingRate") };
        if let Some(hz) = rate.and_then(Value::as_u64) {
            let allowed: &[u64] = match polling {
                Polling::Standard => &[125, 500, 1000],
                Polling::High => &[125, 250, 500, 1000, 2000, 4000, 8000],
            };
            if allowed.contains(&hz) {
                p.polling = Some(hz as u32);
            } else {
                notes.push(format!("polling {hz} Hz: not offered by this device"));
            }
        }
    }

    let wheel = &body["scrollWheel"];
    if wheel.is_object() {
        p.scroll.mode = match wheel["scrollMode"].as_str() {
            Some("Tactile") => Some(ScrollMode::Tactile),
            Some("FreeSpin") => Some(ScrollMode::FreeSpin),
            Some("PrecisionTactile" | "MicroTactile") => Some(ScrollMode::PrecisionTactile),
            _ => None,
        };
        let assist = |on: &Value, level: &Value| match on.as_bool()? {
            false => Some(Assist::Off),
            true => Some(Assist::On(level.as_u64().filter(|l| *l <= u64::from(Assist::MAX_LEVEL)).unwrap_or(2) as u8)),
        };
        p.scroll.acceleration = assist(&wheel["accelerationEnabled"], &wheel["accelerationLevel"]);
        p.scroll.smart_reel = assist(&wheel["smartReelEnabled"], &wheel["smartReelLevel"]);
    }

    // Synapse has one brightness for the whole device; Secretarybird keeps one per zone.
    let brightness = &body["brightness"];
    if let Some(spec) = spec.filter(|s| !s.leds.is_empty()) {
        let off = brightness["isEnabled"] == false;
        let pct = brightness["value"].as_u64().filter(|v| *v <= 100).map(|v| v as u8);
        if off || pct.is_some() {
            for led in &spec.leds {
                let zone = Zone { off, brightness: if off { None } else { pct }, ..Default::default() };
                p.lighting.insert(led.name.clone(), zone);
            }
        }
    }
    if body["quickEffects"]["selectedEffectId"].is_number() || body["chromaEffects"].is_object() {
        notes.push("lighting effect: not imported yet (set it in Lighting)".into());
    }

    let mappings = body["mappings"].as_array().into_iter().flatten();
    let side = body["sidePanelMappings"].as_object().into_iter().flat_map(|m| m.values()).flat_map(|v| match v {
        Value::Array(rows) => rows.iter().collect::<Vec<_>>(),
        other => vec![other],
    });
    for row in mappings.chain(side) {
        let Some(id) = row["inputID"].as_str() else { continue };
        let Some(input) = input_name(id) else {
            notes.push(format!("{id}: no matching button"));
            continue;
        };
        let key = if row["isHyperShift"] == true { format!("{input}/hypershift") } else { input.clone() };
        match action(row) {
            Ok(Some(a)) => {
                p.buttons.entry(key).or_insert_with(|| a.to_string());
            }
            Ok(None) => {}
            Err(why) => notes.push(format!("{}: {why}", label(&key))),
        }
    }
    p
}

fn label(key: &str) -> String {
    let (name, layer) = key.split_once('/').map_or((key, ""), |(n, l)| (n, l));
    let text = crate::buttons::Input::parse(name).map_or(name.to_string(), |i| i.label().to_lowercase());
    if layer.is_empty() { text } else { format!("{text} (HyperShift)") }
}

/// Our button or key name for a Synapse input id.
fn input_name(id: &str) -> Option<String> {
    let button = |n: u8| Some(button_name(n));
    match id {
        "LeftClick" => button(1),
        "RightClick" => button(2),
        "ScrollButton" => button(3),
        "Button4" => button(4),
        "Button5" => button(5),
        "ScrollUp" => button(9),
        "ScrollDown" => button(10),
        "DKM_M_01" => button(11),
        "DKM_M_02" => button(12),
        "DKM_M_03" => button(6),
        "DKM_M_04" => button(7),
        "DKM_SB_01" => button(14),
        "DKM_SB_02" => button(15),
        "DKM_SB_03" => button(96),
        "DKM_SB_08" => button(109),
        "DKM_M_106" => button(106),
        // The wheel tilts. Synapse's device files name them RepeatScrollLeft/Right after
        // what they do out of the box (scroll sideways while held).
        "ScrollLeft" | "RepeatScrollLeft" => button(52),
        "ScrollRight" | "RepeatScrollRight" => button(53),
        _ => {
            if let Some(n) = id.strip_prefix("SPAD_NUM_").and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=12).contains(n)) {
                return button(63 + n);
            }
            if let Some(n) = id.strip_prefix("HPAD_NUM_").and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=7).contains(n)) {
                return button(79 + n);
            }
            // A keyboard key: find ours by what it types out of the box.
            let usage = key_usage(id)?;
            KEYS.iter().find(|k| k.3 == usage).map(|k| format!("key-{}", k.1))
        }
    }
}

/// What a mapping does, as an [`Action`]. `Ok(None)` for "default" (nothing to remap).
fn action(row: &Value) -> std::result::Result<Option<Action>, String> {
    let kind = row["outputType"].as_str().unwrap_or("");
    let group = &row[kind];
    let a = match kind {
        "" | "defaultGroup" => return Ok(None),
        "disableGroup" => Action::Disabled,
        "hyperShiftGroup" => Action::HyperShift,
        "keyboardGroup" => {
            if !group["mouseGroup"].is_null() {
                return Err("a key and a mouse button together: not supported".into());
            }
            let (modifiers, usage) = keystroke(group)?;
            match turbo(group) {
                Some(rate) => Action::TurboKey { modifiers, usage, rate },
                None => Action::Key { modifiers, usage },
            }
        }
        "mouseGroup" => {
            let name = group["mouseAssignment"].as_str().unwrap_or("");
            if name == "DoubleClick" {
                Action::DoubleClick
            } else if name == "ScrollModeSwitch" {
                Action::ScrollMode(1)
            } else if let Some(plain) = name.strip_prefix("Repeat") {
                // Synapse sends these as turbo at its default 7 per second.
                Action::TurboMouse { button: mouse_code(plain).ok_or(format!("mouse action {name}"))?, rate: 7 }
            } else {
                let button = mouse_code(name).ok_or(format!("mouse action {name}"))?;
                match turbo(group) {
                    Some(rate) => Action::TurboMouse { button, rate },
                    None => Action::Mouse(button),
                }
            }
        }
        "sensitivityGroup" => match group["sensitivityAssignment"].as_str().unwrap_or("") {
            "DPI_Up" => Action::DpiUp,
            "DPI_Down" => Action::DpiDown,
            "DPI_CycleUp" => Action::DpiCycleUp,
            "DPI_CycleDown" => Action::DpiCycleDown,
            "DPI_Clutch" => {
                let n = |v: &Value| v.as_u64().and_then(|v| u16::try_from(v).ok()).filter(|v| (100..=30000).contains(v));
                let x = n(&group["x"]).ok_or("DPI clutch without a valid DPI")?;
                Action::DpiClutch { x, y: n(&group["y"]).unwrap_or(x) }
            }
            other => return Err(format!("sensitivity action {other}")),
        },
        "profileNavigationGroup" => match group["profileNavigationAssignment"].as_str().unwrap_or("") {
            "CycleUp" => Action::ProfileCycleUp,
            "CycleDown" => Action::ProfileCycleDown,
            "NextProfile" => Action::ProfileUp,
            "PreviousProfile" => Action::ProfileDown,
            other => return Err(format!("profile action {other}")),
        },
        "multimediaGroup" => Action::Media(match group["multimediaAssignment"].as_str().unwrap_or("") {
            "MuteVolume" => 0xE2,
            "VolumeDown" => 0xEA,
            "VolumeUp" => 0xE9,
            "PrevTrack" => 0xB6,
            "MediaStop" => 0xB7,
            "Play" => 0xCD,
            "NextTrack" => 0xB5,
            "MediaEject" => 0xB8,
            other => return Err(format!("media key {other}")),
        }),
        "scrollingGroup" => Action::ScrollMode(match group["scrollingAssignment"].as_str().unwrap_or("") {
            "SCROLL_Up" => 2,
            "SCROLL_Down" => 3,
            "SCROLL_CycleUp" => 4,
            "SCROLL_CycleDown" => 5,
            other => return Err(format!("scroll action {other}")),
        }),
        "macroGroup" => return Err("macro: not imported yet".into()),
        "launchGroup" | "launchProgramGroup" => return Err("launch a program: not supported".into()),
        "textBlockGroup" => return Err("text: not supported".into()),
        other => return Err(format!("{}: not supported", other.trim_end_matches("Group"))),
    };
    Ok(Some(a))
}

/// Synapse's `turboMode` (on a key or a mouse button), as presses per second.
fn turbo(group: &Value) -> Option<u8> {
    let t = group.get("turboMode").unwrap_or(group);
    let on = |v: &Value| v == true || v == "true";
    if !(on(&t["isTurbo"]) || on(&t["isTurboEnabled"])) {
        return None;
    }
    let rate = match &t["keysPerSecond"] {
        Value::String(s) => s.parse::<u64>().ok(),
        v => v.as_u64(),
    };
    Some(rate.unwrap_or(7).clamp(1, 50) as u8)
}

/// Firmware button codes Synapse sends for its mouse actions (`QF` enum).
fn mouse_code(name: &str) -> Option<u8> {
    Some(match name {
        "Click" | "LeftClick" => 1,
        "Menu" | "RightClick" => 2,
        "ScrollButton" | "ScrollClick" => 3,
        "Previous" | "Button4" => 4,
        "Next" | "Button5" => 5,
        "ScrollUp" => 9,
        "ScrollDown" => 10,
        "ScrollLeft" => 0x68,
        "ScrollRight" => 0x69,
        _ => return None,
    })
}

/// `(modifier bits, usage)` of a `keyboardGroup`: `{key: "KEY_C", modifiers: ["KEY_LEFT_CTRL"]}`,
/// or `key` as `{pageID: 7, HID: 6}`.
fn keystroke(group: &Value) -> std::result::Result<(u8, u8), String> {
    let mut modifiers = 0u8;
    for m in group["modifiers"].as_array().into_iter().flatten() {
        let name = m.as_str().unwrap_or("");
        modifiers |= modifier_bit(name).ok_or(format!("modifier {name}"))?;
    }
    let key = &group["key"];
    let usage = if key.is_object() {
        let n = |v: &Value| v.as_u64().or_else(|| v.as_str()?.parse().ok());
        if n(&key["pageID"]) != Some(7) {
            return Err("a key outside the keyboard page".into());
        }
        n(&key["HID"]).and_then(|u| u8::try_from(u).ok()).ok_or("a key without a code")?
    } else {
        let name = key.as_str().unwrap_or("");
        key_usage(name).ok_or(format!("key {name}"))?
    };
    // A lone modifier is stored as the key itself; Secretarybird writes it as the modifier.
    if (0xE0..=0xE7).contains(&usage) && modifiers == 0 {
        return Ok((1 << (usage - 0xE0), 0));
    }
    Ok((modifiers, usage))
}

fn modifier_bit(name: &str) -> Option<u8> {
    let n = name.strip_prefix("KEY_").unwrap_or(name).to_ascii_uppercase().replace('_', "");
    Some(match n.as_str() {
        "LEFTCTRL" | "CTRL" => 0x01,
        "LEFTSHIFT" | "SHIFT" => 0x02,
        "LEFTALT" | "ALT" => 0x04,
        "LEFTGUI" | "LEFTWIN" | "WIN" | "GUI" => 0x08,
        "RIGHTCTRL" => 0x10,
        "RIGHTSHIFT" => 0x20,
        "RIGHTALT" => 0x40,
        "RIGHTGUI" | "RIGHTWIN" => 0x80,
        _ => return None,
    })
}

/// USB keyboard usage of a Synapse key name (`KEY_A`, `KEY_NUMPAD_1`, `KEY_LEFT_CTRL`).
fn key_usage(name: &str) -> Option<u8> {
    let k = name.strip_prefix("KEY_")?;
    let b = k.as_bytes();
    if b.len() == 1 && b[0].is_ascii_uppercase() {
        return Some(0x04 + (b[0] - b'A'));
    }
    if b.len() == 1 && b[0].is_ascii_digit() {
        return Some(if b[0] == b'0' { 0x27 } else { 0x1E + (b[0] - b'1') });
    }
    if let Some(n) = k.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()) {
        return match n {
            1..=12 => Some(0x3A + n - 1),
            13..=24 => Some(0x68 + n - 13),
            _ => None,
        };
    }
    if let Some(n) = k.strip_prefix("NUMPAD_").and_then(|n| n.parse::<u8>().ok()) {
        return match n {
            0 => Some(0x62),
            1..=9 => Some(0x59 + n - 1),
            _ => None,
        };
    }
    Some(match k {
        "ENTER" => 0x28,
        "ESC" => 0x29,
        "BACKSPACE" => 0x2A,
        "TAB" => 0x2B,
        "SPACEBAR" => 0x2C,
        "HYPEN" | "HYPHEN" | "MINUS" => 0x2D,
        "EQUAL" => 0x2E,
        "OPEN_SQUARE_BRACKET" => 0x2F,
        "CLOSE_SQUARE_BRACKET" => 0x30,
        "BACKSLASH" => 0x31,
        "NON_US_POUND" => 0x32,
        "SEMICOLON" => 0x33,
        "APOSTROPHE" => 0x34,
        "TILDE" => 0x35,
        "COMMA" => 0x36,
        "PERIOD" => 0x37,
        "SLASH" => 0x38,
        "CAPS_LOCK" => 0x39,
        "PRINT_SCREEN" => 0x46,
        "SCROLL_LOCK" => 0x47,
        "PAUSE" => 0x48,
        "INSERT" => 0x49,
        "HOME" => 0x4A,
        "PAGE_UP" => 0x4B,
        "DELETE" => 0x4C,
        "END" => 0x4D,
        "PAGE_DOWN" => 0x4E,
        "RIGHT_ARROW" => 0x4F,
        "LEFT_ARROW" => 0x50,
        "DOWN_ARROW" => 0x51,
        "UP_ARROW" => 0x52,
        "NUMPAD_NUM_LOCK" => 0x53,
        "NUMPAD_SLASH" => 0x54,
        "NUMPAD_ASTERISK" => 0x55,
        "NUMPAD_DASH" => 0x56,
        "NUMPAD_PLUS" => 0x57,
        "NUMPAD_ENTER" => 0x58,
        "NUMPAD_PERIOD" => 0x63,
        "NON_US_BACKSLASH" => 0x64,
        "APPLICATION" => 0x65,
        "POWER" => 0x66,
        "NUMPAD_EQUAL" => 0x67,
        "NUMPAD_COMMA" => 0x85,
        "RO" => 0x87,
        "KATAKANA_HIRAGANA" => 0x88,
        "YEN" => 0x89,
        "HENKAN" => 0x8A,
        "MUHENKAN" => 0x8B,
        "NUMPAD_JPCOMMA" => 0x8C,
        "HANGEUL" => 0x90,
        "HANJA" => 0x91,
        "KATAKANA" => 0x92,
        "HIRAGANA" => 0x93,
        "ZENKAKU_HANKAKU" => 0x94,
        "CANCEL" => 0x9B,
        "LEFT_CTRL" => 0xE0,
        "LEFT_SHIFT" => 0xE1,
        "LEFT_ALT" => 0xE2,
        "LEFT_GUI" => 0xE3,
        "RIGHT_CTRL" => 0xE4,
        "RIGHT_SHIFT" => 0xE5,
        "RIGHT_ALT" => 0xE6,
        "RIGHT_GUI" => 0xE7,
        _ => return None,
    })
}

/// Standard base64 (with or without padding); `None` on anything else.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let clean: Vec<u8> = text.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    let clean = clean.strip_suffix(b"==").or_else(|| clean.strip_suffix(b"=")).unwrap_or(&clean);
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        if chunk.len() == 1 {
            return None;
        }
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= value(c)? << (18 - 6 * i);
        }
        let bytes = n.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn b64(text: &str) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in text.as_bytes().chunks(3) {
            let mut n = 0u32;
            for (i, &b) in chunk.iter().enumerate() {
                n |= u32::from(b) << (16 - 8 * i);
            }
            for i in 0..4 {
                out.push(if i <= chunk.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
            }
        }
        out
    }

    /// Shaped like the real Basilisk V3 export of 2026-12-21 ("Import Test A").
    fn export(profile: Value) -> Value {
        json!({ "productId": 153, "deviceName": "", "category": "MOUSE", "macros": [],
                "profiles": [{ "name": profile["name"], "payload": b64(&profile.to_string()), "hash": "x" }] })
    }

    fn test_a() -> Value {
        json!({
            "guid": "52afada4", "name": "Import Test A",
            "dpi": { "x": 1800, "y": 1800 },
            "brightness": { "isEnabled": true, "value": 70 },
            "scrollWheel": { "accelerationEnabled": false, "smartReelEnabled": false, "scrollMode": "Tactile" },
            "quickEffects": { "selectedEffectId": 3 },
            "mappings": [
                { "outputType": "keyboardGroup", "isHyperShift": false, "inputType": "MouseInput", "inputID": "Button5",
                  "keyboardGroup": { "keyGroup": 0, "key": "KEY_C", "modifiers": ["KEY_LEFT_CTRL"] } },
                { "outputType": "keyboardGroup", "isHyperShift": false, "inputType": "MouseInput", "inputID": "RepeatScrollLeft",
                  "keyboardGroup": { "keyGroup": 0, "key": "KEY_F11", "modifiers": [] } },
                { "outputType": "sensitivityGroup", "isHyperShift": false, "inputType": "DKMInput", "inputID": "DKM_SB_02",
                  "sensitivityGroup": { "sensitivityAssignment": "DPI_Clutch", "x": 600, "y": 600, "independent": false } },
                { "outputType": "keyboardGroup", "isHyperShift": true, "inputType": "MouseInput", "inputID": "Button5",
                  "keyboardGroup": { "keyGroup": 0, "key": "KEY_V", "modifiers": ["KEY_LEFT_CTRL"] } }
            ],
            "dpiStages": { "stages": [
                { "x": 400, "y": 400 }, { "x": 1200, "y": 1200 }, { "x": 2600, "y": 2600 },
                { "x": 3200, "y": 3200 }, { "x": 6400, "y": 6400 } ], "active": 3, "enable": true, "count": 5 },
            "pollingRate": 500,
            "sidePanelMappings": {}
        })
    }

    #[test]
    fn base64_round_trip() {
        for s in ["", "a", "ab", "abc", "abcd", "{\"x\":1}"] {
            assert_eq!(decode_base64(&b64(s)).unwrap(), s.as_bytes());
        }
        assert!(decode_base64("a").is_none());
        assert!(decode_base64("ab!d").is_none());
    }

    #[test]
    fn basilisk_v3_export() {
        let db = Db::builtin().unwrap();
        let r = import(&export(test_a()), &db, &[]).unwrap();
        assert_eq!(r.profiles, 1);
        assert_eq!(r.device, "Basilisk V3");
        let p = &r.store.devices["0099"].profiles["Import Test A"];
        assert_eq!(p.polling, Some(500));
        assert_eq!(p.dpi_stages.as_ref().unwrap().active, 3);
        assert_eq!(p.dpi_stages.as_ref().unwrap().stages[2], (2600, 2600));
        assert_eq!(p.dpi, None, "stages set the DPI");
        assert_eq!(p.scroll.mode, Some(ScrollMode::Tactile));
        assert_eq!(p.scroll.acceleration, Some(Assist::Off));
        assert_eq!(p.lighting["logo"].brightness, Some(70));
        let b = &p.buttons;
        assert_eq!(b["side-forward"], "key:ctrl+c");
        assert_eq!(b["side-forward/hypershift"], "key:ctrl+v");
        assert_eq!(b["tilt-left"], "key:f11");
        assert_eq!(b["sniper"], "dpi-clutch:600");
        assert_eq!(b.len(), 4);
        // Every action stored must read back as the same action.
        for action in b.values() {
            assert_eq!(action.parse::<Action>().unwrap().to_string(), *action);
        }
        assert_eq!(r.skipped, vec!["Import Test A: lighting effect: not imported yet (set it in Lighting)"]);
    }

    #[test]
    fn goes_to_the_connected_mouse() {
        let db = Db::builtin().unwrap();
        let connected = vec!["0099:PM2142H03106457".to_string(), "02D2".to_string()];
        let r = import(&export(test_a()), &db, &connected).unwrap();
        assert_eq!(r.store.devices.keys().collect::<Vec<_>>(), vec!["0099:PM2142H03106457"]);
    }

    #[test]
    fn wired_and_wireless_share_profiles() {
        let db = Db::builtin().unwrap();
        let mut file = export(test_a());
        file["productId"] = json!(0xAA); // Basilisk V3 Pro (Wired)
        let r = import(&file, &db, &["00AB:X".to_string()]).unwrap();
        assert!(r.store.devices.contains_key("00AB:X"));
    }

    #[test]
    fn unsupported_actions_are_listed() {
        let db = Db::builtin().unwrap();
        let mut a = test_a();
        a["mappings"] = json!([
            { "outputType": "macroGroup", "inputID": "Button4", "macroGroup": { "guid": "g", "macroPlaybackOption": "Once" } },
            { "outputType": "launchGroup", "inputID": "ScrollButton", "launchGroup": {} },
            { "outputType": "mouseGroup", "inputID": "DKM_SB_01", "mouseGroup": { "mouseAssignment": "RepeatScrollUp" } },
            { "outputType": "multimediaGroup", "inputID": "DKM_SB_03", "multimediaGroup": { "multimediaAssignment": "VolumeUp" } },
            { "outputType": "keyboardGroup", "inputID": "Button4", "isHyperShift": true,
              "keyboardGroup": { "key": "KEY_LEFT_SHIFT", "modifiers": [], "turboMode": { "isTurbo": true, "keysPerSecond": "15" } } },
            { "outputType": "disableGroup", "inputID": "SPAD_NUM_3", "disableGroup": {} },
            { "outputType": "defaultGroup", "inputID": "RightClick" },
            { "outputType": "keyboardGroup", "inputID": "SomethingNew", "keyboardGroup": { "key": "KEY_A" } }
        ]);
        let r = import(&export(a), &db, &[]).unwrap();
        let b = &r.store.devices["0099"].profiles["Import Test A"].buttons;
        assert_eq!(b["profile"], "turbo:scroll-up@7");
        assert_eq!(b["dpi"], "media:volume-up");
        assert_eq!(b["side-back/hypershift"], "turbo:key:shift@15");
        assert_eq!(b["grid-3"], "disabled");
        assert!(!b.contains_key("right") && !b.contains_key("side-back") && !b.contains_key("wheel"));
        let skipped = r.skipped.join("\n");
        assert!(skipped.contains("side button (back): macro: not imported yet"), "{skipped}");
        assert!(skipped.contains("wheel click: launch a program: not supported"), "{skipped}");
        assert!(skipped.contains("SomethingNew: no matching button"), "{skipped}");
    }

    #[test]
    fn keyboard_keys_by_position() {
        assert_eq!(input_name("KEY_CAPS_LOCK").as_deref(), Some("key-capslock"));
        assert_eq!(input_name("KEY_NUMPAD_7").as_deref(), Some("key-num7"));
        assert_eq!(input_name("KEY_LEFT_GUI").as_deref(), Some("key-lwin"));
        assert_eq!(input_name("KEY_HYPEN").as_deref(), Some("key-minus"));
        assert_eq!(input_name("HPAD_NUM_7").as_deref(), Some("hex-7"));
        assert_eq!(input_name("SPAD_NUM_12").as_deref(), Some("grid-12"));
    }

    #[test]
    fn a_backup_is_not_an_export() {
        assert!(!is_export(&json!({ "devices": {} })));
        assert!(is_export(&export(test_a())));
    }
}
