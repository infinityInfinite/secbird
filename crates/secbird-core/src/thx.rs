//! THX Spatial Audio settings of headsets whose sound Windows processes rather than the
//! headset: the BlackShark V2 Pro (2020, 1532:0528) has no EQ of its own.
//!
//! THX's audio effects (THXOutAPO / THXMicAPO) run on the headset's Windows endpoints and
//! take their settings from the THX Spatial Audio service, VSSrv.exe. Windows installs both
//! from the headset's driver package (thxusbapo.inf names `USB\VID_1532&PID_0528&MI_00`);
//! Synapse is only a front end to the service's COM interfaces, which this module calls.
//! Interfaces and vtable slots are from the service's type library (VSSrvLib,
//! {1FD49704-F52F-4A60-80C6-E22723DEEBE2}). Every call was checked against the service with a
//! BlackShark V2 Pro and Synapse not installed: each Set read back with its Get and in the
//! service's saved state.
//!
//! THX keeps a configuration for each headset it supports, in
//! `%ProgramData%\THX\usb\1532\<pid>\thx_spatial.conf.json`; a headset with one gets these
//! settings ([`for_headset`]).
//!
//! The service has 16 modes ([`MODES`]), each with its own 31-band EQ (third octaves, 20 Hz
//! to 20 kHz) and a separate one for when THX spatial audio is on. Only the playing mode's
//! EQ can be read or written. Another mode's is read from the service's saved state or, when
//! it hasn't saved one yet, the mode's default in that configuration (what `ResetEQGains`
//! puts back), so reading never changes the mode; it is written by switching to that mode
//! and back. Gains are whole dB here; a band a write leaves unchanged keeps the service's exact
//! value (its presets use half dB).
//!
//! Volume leveling and the microphone's effects are numbered parameters ([`Param`]); their
//! names and order are those of THX's microphone effect (THXMicAPO: hpf-on, hpf-freq,
//! gate-on, gate-thre, mute, gain, dre-on, dre-amt, eq10-on, eq10-preset, clarity-on,
//! clarity-amt, deesser-on, deesser-amt, vol-norm-on, vol-norm-amt, lim-on, lim-amt).

use crate::error::{Error, Result};

/// The service's modes in its order (`SetProcessingMode` 0..=15): label, and the name its
/// saved state uses.
pub const MODES: [(&str, &str); 16] = [("Game", "Game Mode"), ("Game Grand", "Game Grand"),
    ("Hyperlocator", "Game Hyperlocator Mode"), ("Music", "Music Mode"), ("Cinema", "Cinema Mode"), ("Voice", "Voice Mode"),
    ("Custom", "Custom"), ("Flat", "Flat / Live"), ("Hip Hop", "Hip Hop"), ("Pop", "Pop"), ("EDM", "EDM"), ("R&B", "R&B"),
    ("Rock", "Rock"), ("Acoustic", "Acoustic"), ("Jazz", "Jazz"), ("Classical", "Classical")];

/// The settings, as [`crate::Device::audio_read`] names them, with a label and the COM
/// vtable slot of their getter (for the device report).
pub const SETTINGS: &[(&str, &str, u8)] = &[
    ("thx-spatial", "THX spatial audio", 4), ("eq-preset", "THX mode", 6),
    ("eq-0", "Game EQ", 10), ("eq-1", "Game Grand EQ", 10), ("eq-2", "Hyperlocator EQ", 10), ("eq-3", "Music EQ", 10),
    ("eq-4", "Cinema EQ", 10), ("eq-5", "Voice EQ", 10), ("eq-6", "Custom EQ", 10), ("eq-7", "Flat EQ", 10),
    ("eq-8", "Hip Hop EQ", 10), ("eq-9", "Pop EQ", 10), ("eq-10", "EDM EQ", 10), ("eq-11", "R&B EQ", 10),
    ("eq-12", "Rock EQ", 10), ("eq-13", "Acoustic EQ", 10), ("eq-14", "Jazz EQ", 10), ("eq-15", "Classical EQ", 10),
    ("bass-boost", "bass boost", 15), ("dialog-enhance", "dialog enhancement", 17), ("normalize", "sound normalization", 19),
    ("mic-eq", "microphone EQ", 23), ("mic-normalize", "microphone normalization", 25),
    ("mic-noise", "microphone noise reduction", 25), ("mic-clarity", "vocal clarity", 25),
    ("mic-gate", "microphone voice gate", 25),
];

/// A numbered setting of the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Param {
    /// `GetParam`/`SetParam`: 2 is the volume leveling bypass, 3 tilt.
    Speaker(u32),
    /// `GetDRCLevel`/`SetDRCLevel`: volume leveling strength, 0 to 100.
    Drc,
    /// `GetMicParams`/`SetMicParams`, in THXMicAPO's order (see the module notes).
    Mic(u32),
}

/// THXMicAPO's EQ switch is a bypass: 0 applies the bands, 1 bypasses them.
/// Verified on Windows with a physical 1532:0528 and an independent microphone frequency
/// measurement: a -12 dB cut at 1-4 kHz took effect at 0, and disappeared at 1.
/// Synapse also uses 0 for both flat and shaped curves.
const MIC_EQ_BYPASS: Param = Param::Mic(8);

// Synapse on a physical 1532:0528 (Windows 11): voice gate uses Mic(2) for
// enable and Mic(3) for the threshold. Slider positions 1 through 5 were
// captured individually: -60, -50, -40, -30 and -20 dB.
const MIC_GATE_ON: Param = Param::Mic(2);
const MIC_GATE_LEVEL: Param = Param::Mic(3);
const GATE_THRESHOLDS: [f32; 5] = [-60.0, -50.0, -40.0, -30.0, -20.0];

/// Settings that are a switch and a strength from 0 to 100, read and written as
/// `[on, strength]` like the V3 Pro's `anc`: the switch, whether 1 means off, the strength.
const LEVELS: [(&str, Param, bool, Param); 4] = [
    ("normalize", Param::Speaker(2), true, Param::Drc),
    ("mic-normalize", Param::Mic(14), false, Param::Mic(15)),
    ("mic-noise", Param::Mic(6), false, Param::Mic(7)),
    ("mic-clarity", Param::Mic(10), false, Param::Mic(11)),
];

/// Each EQ band's centre, as the editor labels them.
pub const FREQUENCIES: [&str; 31] = ["20", "25", "31", "40", "50", "63", "80", "100", "125", "160", "200", "250", "315", "400",
    "500", "630", "800", "1k", "1.2k", "1.6k", "2k", "2.5k", "3.1k", "4k", "5k", "6.3k", "8k", "10k", "12k", "16k", "20k"];

/// The service's band limits, in dB (`gmin_dB`/`gmax_dB` in its configuration).
const LIMIT: i16 = 12;

/// What the service offers: the real one is `Service` (Windows), tests use [`sim::Service`].
pub trait Backend: Send {
    fn mode(&self) -> Result<u32>;
    fn set_mode(&self, mode: u32) -> Result<()>;
    /// The playing mode's 31 gains.
    fn gains(&self) -> Result<Vec<f32>>;
    fn set_gains(&self, gains: &[f32]) -> Result<()>;
    /// Puts the playing mode's EQ back to the service's default for it.
    fn reset_gains(&self) -> Result<()>;
    /// Another mode's saved gains; `None` when the service has none yet (for the current
    /// spatial setting), as for a mode never played.
    fn saved_gains(&self, mode: u32) -> Result<Option<Vec<f32>>>;
    /// A mode's default gains from THX's configuration for the headset, when it has one.
    fn default_gains(&self, mode: u32) -> Result<Option<Vec<f32>>>;
    /// `thx-spatial`, `bass-boost` or `dialog-enhance`.
    fn switch(&self, name: &str) -> Result<bool>;
    fn set_switch(&self, name: &str, on: bool) -> Result<()>;
    fn mic_gains(&self) -> Result<Vec<f32>>;
    fn set_mic_gains(&self, gains: &[f32]) -> Result<()>;
    fn param(&self, param: Param) -> Result<f32>;
    fn set_param(&self, param: Param, value: f32) -> Result<()>;
}

fn whole_db(gains: Vec<f32>) -> Vec<i16> {
    gains.iter().map(|g| (g.round() as i16).clamp(-LIMIT, LIMIT)).collect()
}

/// The gains to write for `values`, keeping each band of `current` whose value doesn't change.
fn merge(values: &[i16], current: &[f32]) -> Result<Vec<f32>> {
    if values.len() != current.len() {
        return Err(Error::InvalidArg(format!("this EQ takes {} values", current.len())));
    }
    if values.iter().any(|v| !(-LIMIT..=LIMIT).contains(v)) {
        return Err(Error::InvalidArg(format!("EQ bands go from -{LIMIT} to +{LIMIT} dB")));
    }
    Ok(values.iter().zip(current).map(|(&v, &g)| if g.round() as i16 == v { g } else { f32::from(v) }).collect())
}

fn eq_mode(name: &str) -> Option<u32> {
    name.strip_prefix("eq-")?.parse().ok().filter(|&m| (m as usize) < MODES.len())
}

/// Run `f` with `mode` playing, then put the playing mode back (also when `f` fails).
fn in_mode<T>(thx: &dyn Backend, mode: u32, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let playing = thx.mode()?;
    if playing == mode {
        return f();
    }
    thx.set_mode(mode)?;
    let result = f();
    thx.set_mode(playing)?;
    result
}

pub fn read(thx: &dyn Backend, name: &str) -> Result<Vec<i16>> {
    if let Some(&(_, switch, inverted, strength)) = LEVELS.iter().find(|l| l.0 == name) {
        return Ok(vec![i16::from((thx.param(switch)? != 0.0) != inverted), thx.param(strength)?.round() as i16]);
    }
    match name {
        "eq-preset" => Ok(vec![thx.mode()? as i16]),
        "thx-spatial" | "bass-boost" | "dialog-enhance" => Ok(vec![i16::from(thx.switch(name)?)]),
        // A bypassed EQ sounds flat even if the driver holds a shaped curve.
        "mic-eq" if thx.param(MIC_EQ_BYPASS)? != 0.0 => Ok(vec![0; 10]),
        "mic-eq" => Ok(whole_db(thx.mic_gains()?)),
        "mic-gate" => {
            let on = thx.param(MIC_GATE_ON)?;
            let threshold = thx.param(MIC_GATE_LEVEL)?;
            if !(-60.0..=-20.0).contains(&threshold) {
                return Err(Error::Unsupported("The THX voice gate has an unsupported threshold.".into()));
            }
            // Older saved settings can be between Synapse's five positions.
            let stage = ((threshold + 60.0) / 10.0).round() as i16 + 1;
            Ok(vec![i16::from(on != 0.0), stage])
        },
        _ => {
            let mode = eq_mode(name).ok_or_else(|| Error::Unsupported(format!("THX has no '{name}' setting")))?;
            if thx.mode()? == mode {
                return Ok(whole_db(thx.gains()?));
            }
            let gains = match thx.saved_gains(mode)? {
                Some(saved) => Some(saved),
                None => thx.default_gains(mode)?,
            };
            let label = MODES[mode as usize].0;
            gains.map(whole_db).ok_or_else(|| Error::Unsupported(format!("THX hasn't saved the {label} EQ yet; play {label} once to read it")))
        }
    }
}

/// Write one setting and check that the service kept it. An empty value list for an EQ
/// puts it back to the service's default.
pub fn write(thx: &dyn Backend, name: &str, values: &[i16]) -> Result<()> {
    let kept = |ok: bool| if ok { Ok(()) } else { Err(Error::Verify(format!("THX didn't keep the new {name}"))) };
    if let Some(&(_, switch, inverted, level)) = LEVELS.iter().find(|l| l.0 == name) {
        let &[on @ (0 | 1), strength @ 0..=100] = values else {
            return Err(Error::InvalidArg(format!("'{name}' takes 1 (on) or 0 (off), then a strength from 0 to 100")));
        };
        let switch_value = if (on == 1) != inverted { 1.0 } else { 0.0 };
        thx.set_param(level, f32::from(strength))?;
        thx.set_param(switch, switch_value)?;
        return kept(thx.param(level)?.round() as i16 == strength && thx.param(switch)? == switch_value);
    }
    match (name, values) {
        ("eq-preset", &[m]) if (0..MODES.len() as i16).contains(&m) => {
            thx.set_mode(m as u32)?;
            kept(thx.mode()? == m as u32)
        }
        ("eq-preset", _) => Err(Error::InvalidArg(format!("THX modes are 0 to {}", MODES.len() - 1))),
        ("thx-spatial" | "bass-boost" | "dialog-enhance", &[v @ (0 | 1)]) => {
            thx.set_switch(name, v == 1)?;
            kept(thx.switch(name)? == (v == 1))
        }
        ("thx-spatial" | "bass-boost" | "dialog-enhance", _) => Err(Error::InvalidArg(format!("'{name}' is 1 (on) or 0 (off)"))),
        ("mic-gate", &[on @ (0 | 1), stage @ 1..=5]) => {
            let threshold = GATE_THRESHOLDS[stage as usize - 1];
            // Disable before changing the threshold, or configure the threshold before enabling.
            if on == 0 {
                thx.set_param(MIC_GATE_ON, 0.0)?;
                thx.set_param(MIC_GATE_LEVEL, threshold)?;
            } else {
                thx.set_param(MIC_GATE_LEVEL, threshold)?;
                thx.set_param(MIC_GATE_ON, 1.0)?;
            }
            kept(thx.param(MIC_GATE_LEVEL)? == threshold && thx.param(MIC_GATE_ON)? == f32::from(on))
        }
        ("mic-gate", _) => Err(Error::InvalidArg("'mic-gate' takes 1 (on) or 0 (off), then a threshold stage from 1 to 5".into())),
        ("mic-eq", _) => {
            let gains = merge(values, &thx.mic_gains()?)?;
            thx.set_mic_gains(&gains)?;
            // Apply shaped curves and bypass a flat EQ.
            let bypass = if values.iter().any(|&v| v != 0) { 0.0 } else { 1.0 };
            thx.set_param(MIC_EQ_BYPASS, bypass)?;
            kept(thx.mic_gains()? == gains && thx.param(MIC_EQ_BYPASS)? == bypass)
        }
        _ => {
            let mode = eq_mode(name).ok_or_else(|| Error::Unsupported(format!("THX has no '{name}' setting")))?;
            in_mode(thx, mode, || {
                if values.is_empty() {
                    return thx.reset_gains();
                }
                let gains = merge(values, &thx.gains()?)?;
                thx.set_gains(&gains)?;
                kept(thx.gains()? == gains)
            })
        }
    }
}

/// The THX service, for a headset THX has a configuration for. Nothing is asked of the
/// service until a setting is read or written.
pub fn for_headset(pid: u16) -> Option<Box<dyn Backend>> {
    #[cfg(windows)]
    if service::config_path(pid).is_file() {
        return Some(Box::new(service::Service(pid)));
    }
    let _ = pid;
    None
}

#[cfg(windows)]
mod service {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::core::{GUID, HRESULT};
    use windows_sys::Win32::System::Com::{CoCreateInstance, CoIncrementMTAUsage, CLSCTX_LOCAL_SERVER};

    /// IVSSrvTHXSettings (speaker side) and IVSSrvSettings (microphone EQ): coclass, interface.
    const THX: (GUID, GUID) = (GUID::from_u128(0x2CCFC059_A1C5_4408_BCE5_0B23690DA7A2), GUID::from_u128(0x3B3AF690_70A6_4DDA_BBEA_0B96493E9DA3));
    const MIC: (GUID, GUID) = (GUID::from_u128(0x087E4DB6_0519_4A63_9099_9201915E1371), GUID::from_u128(0x392375FF_8204_4A26_B4C5_AF4B71ACA729));
    /// Who the service records as having made a change.
    const ORIGINATOR: *const u8 = c"secbird".as_ptr().cast();

    type This = *mut c_void;
    type Get = unsafe extern "system" fn(This, *mut u32) -> HRESULT;
    type GetGains = unsafe extern "system" fn(This, *mut f32) -> HRESULT;
    // The service's setters also hand back a message of up to 4096 bytes and its size.
    type Set = unsafe extern "system" fn(This, *const u8, u32, *mut u64, *mut u8) -> HRESULT;
    type SetGains = unsafe extern "system" fn(This, *const u8, *const f32, *mut u64, *mut u8) -> HRESULT;
    type Reset = unsafe extern "system" fn(This, *const u8, *mut u64, *mut u8) -> HRESULT;
    type SetMicGains = unsafe extern "system" fn(This, *const f32) -> HRESULT;
    type GetParam = unsafe extern "system" fn(This, u32, *mut f32) -> HRESULT;
    type SetParam = unsafe extern "system" fn(This, *const u8, u32, f32, *mut u64, *mut u8) -> HRESULT;
    type SetDrc = unsafe extern "system" fn(This, *const u8, f32, *mut u64, *mut u8) -> HRESULT;
    type SetMicParam = unsafe extern "system" fn(This, u32, f32) -> HRESULT;

    /// The THX service of the headset with this USB product id.
    pub struct Service(pub u16);

    /// THX's configuration for a Razer headset, installed with its driver.
    pub fn config_path(pid: u16) -> std::path::PathBuf {
        let data = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
        std::path::Path::new(&data).join(format!(r"THX\usb\1532\{pid:04X}\thx_spatial.conf.json"))
    }

    /// Create the interface, `Init` it with this process id, and call vtable slot `slot` as `F`.
    fn call<F: Copy>(iface: (GUID, GUID), slot: usize, mut f: impl FnMut(F, This) -> HRESULT) -> Result<()> {
        // SAFETY: plain COM setup, once: it keeps the multithreaded apartment for every later
        // call. A thread already in another apartment can still reach a local server.
        static COM: std::sync::Once = std::sync::Once::new();
        COM.call_once(|| unsafe { CoIncrementMTAUsage(&mut std::ptr::null_mut()); });
        // Windows starts a stopped service for this call, and until the service has loaded the
        // headset it answers E_UNEXPECTED: ask again for up to 2 s, once per run.
        static STARTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        let mut tries = 0;
        loop {
            let mut this: This = std::ptr::null_mut();
            // SAFETY: valid GUIDs and out pointer.
            let hr = unsafe { CoCreateInstance(&iface.0, std::ptr::null_mut(), CLSCTX_LOCAL_SERVER, &iface.1, &mut this) };
            if hr < 0 || this.is_null() {
                return Err(Error::Unsupported(format!("the THX Spatial Audio service isn't available (0x{:08X}); it comes with the headset's Windows driver", hr as u32)));
            }
            // SAFETY: `this` is a live interface; slot 3 of both is Init(ULONG procId), slot 2
            // IUnknown::Release, and callers name the type library's signature for `slot`.
            let hr = unsafe {
                let vtable = *(this as *const *const *const c_void);
                let init: unsafe extern "system" fn(This, u32) -> HRESULT = std::mem::transmute(*vtable.add(3));
                let mut hr = init(this, std::process::id());
                if hr >= 0 {
                    hr = f(std::mem::transmute_copy(&*vtable.add(slot)), this);
                }
                let release: unsafe extern "system" fn(This) -> u32 = std::mem::transmute(*vtable.add(2));
                release(this);
                hr
            };
            if hr >= 0 {
                return Ok(());
            }
            tries += 1;
            if hr as u32 != 0x8000_FFFF || !STARTING.fetch_and(tries < 20, std::sync::atomic::Ordering::Relaxed) {
                return Err(Error::System(format!("the THX service answered with an error (0x{:08X})", hr as u32)));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    fn get(slot: usize) -> Result<u32> {
        let mut v = 0;
        call(THX, slot, |f: Get, this| unsafe { f(this, &mut v) })?;
        Ok(v)
    }

    fn set(slot: usize, value: u32) -> Result<()> {
        let (mut size, mut message) = (0u64, [0u8; 4096]);
        call(THX, slot, |f: Set, this| unsafe { f(this, ORIGINATOR, value, &mut size, message.as_mut_ptr()) })
    }

    /// Getter and setter slots of each switch.
    fn switch_slots(name: &str) -> (usize, usize) {
        match name { "bass-boost" => (15, 16), "dialog-enhance" => (17, 18), _ => (4, 5) }
    }

    impl Backend for Service {
        fn mode(&self) -> Result<u32> {
            get(6)
        }

        fn set_mode(&self, mode: u32) -> Result<()> {
            set(7, mode)
        }

        fn gains(&self) -> Result<Vec<f32>> {
            let mut gains = vec![0f32; 31];
            call(THX, 10, |f: GetGains, this| unsafe { f(this, gains.as_mut_ptr()) })?;
            Ok(gains)
        }

        fn set_gains(&self, gains: &[f32]) -> Result<()> {
            let gains: &[f32; 31] = gains.try_into().map_err(|_| Error::InvalidArg("a THX EQ has 31 bands".into()))?;
            let (mut size, mut message) = (0u64, [0u8; 4096]);
            call(THX, 11, |f: SetGains, this| unsafe { f(this, ORIGINATOR, gains.as_ptr(), &mut size, message.as_mut_ptr()) })
        }

        fn reset_gains(&self) -> Result<()> {
            let (mut size, mut message) = (0u64, [0u8; 4096]);
            call(THX, 12, |f: Reset, this| unsafe { f(this, ORIGINATOR, &mut size, message.as_mut_ptr()) })
        }

        /// From `HKCU\SOFTWARE\THX\SpatialAudio\UserState`, where the service keeps one JSON
        /// state per mode, spatial setting and headset: `<mode>-<0|1>-Headphones-usb\1532\<pid>`.
        fn saved_gains(&self, mode: u32) -> Result<Option<Vec<f32>>> {
            use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
            let name = format!("{}-{}-Headphones-usb\\1532\\{:04X}", MODES[mode as usize].1, get(4)?.min(1), self.0);
            let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
            let (key, value) = (wide(r"SOFTWARE\THX\SpatialAudio\UserState"), wide(&name));
            let mut buf = vec![0u16; 16384];
            let mut size = (buf.len() * 2) as u32;
            // SAFETY: valid strings and a buffer of `size` bytes.
            let status = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size) };
            if status != 0 {
                return Ok(None);
            }
            let text = String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]);
            let state: serde_json::Value = serde_json::from_str(&text).map_err(|_| Error::Unsupported("THX's saved state isn't the JSON this app knows".into()))?;
            let gains: Option<Vec<f32>> = state["eq_curve"].as_array().map(|a| a.iter().filter_map(|v| v.as_f64()).map(|v| v as f32).collect());
            Ok(gains.filter(|g| g.len() == 31))
        }

        /// The headphone EQ targets in THX's configuration, named after the mode's saved name
        /// ("Pop / Pop Arena" for "Pop"). Custom has none.
        fn default_gains(&self, mode: u32) -> Result<Option<Vec<f32>>> {
            let Ok(text) = std::fs::read_to_string(config_path(self.0)) else { return Ok(None) };
            let config: serde_json::Value = serde_json::from_str(&text).map_err(|_| Error::Unsupported("THX's configuration isn't the JSON this app knows".into()))?;
            let name = MODES[mode as usize].1;
            let targets = config["HeadphonePath"]["FastEqualizer"]["Targets"].as_array().cloned().unwrap_or_default();
            let target = targets.iter().find(|t| t["name"].as_str().is_some_and(|n| n.starts_with(name)));
            let gains: Option<Vec<f32>> = target.and_then(|t| t["targets"].as_array()).map(|a| a.iter().filter_map(|v| v.as_f64()).map(|v| v as f32).collect());
            Ok(gains.filter(|g| g.len() == 31))
        }

        fn switch(&self, name: &str) -> Result<bool> {
            Ok(get(switch_slots(name).0)? != 0)
        }

        fn set_switch(&self, name: &str, on: bool) -> Result<()> {
            set(switch_slots(name).1, u32::from(on))
        }

        fn mic_gains(&self) -> Result<Vec<f32>> {
            let mut gains = vec![0f32; 10];
            call(MIC, 23, |f: GetGains, this| unsafe { f(this, gains.as_mut_ptr()) })?;
            Ok(gains)
        }

        fn set_mic_gains(&self, gains: &[f32]) -> Result<()> {
            let gains: &[f32; 10] = gains.try_into().map_err(|_| Error::InvalidArg("the microphone EQ has 10 bands".into()))?;
            call(MIC, 24, |f: SetMicGains, this| unsafe { f(this, gains.as_ptr()) })
        }

        fn param(&self, param: Param) -> Result<f32> {
            let mut v = 0f32;
            match param {
                Param::Speaker(n) => call(THX, 23, |f: GetParam, this| unsafe { f(this, n, &mut v) })?,
                Param::Drc => call(THX, 19, |f: GetGains, this| unsafe { f(this, &mut v) })?,
                Param::Mic(n) => call(MIC, 25, |f: GetParam, this| unsafe { f(this, n, &mut v) })?,
            }
            Ok(v)
        }

        fn set_param(&self, param: Param, value: f32) -> Result<()> {
            let (mut size, mut message) = (0u64, [0u8; 4096]);
            match param {
                Param::Speaker(n) => call(THX, 24, |f: SetParam, this| unsafe { f(this, ORIGINATOR, n, value, &mut size, message.as_mut_ptr()) }),
                Param::Drc => call(THX, 20, |f: SetDrc, this| unsafe { f(this, ORIGINATOR, value, &mut size, message.as_mut_ptr()) }),
                Param::Mic(n) => call(MIC, 26, |f: SetMicParam, this| unsafe { f(this, n, value) }),
            }
        }
    }
}

/// A stand-in for the service that keeps its settings in memory (tests, `SECBIRD_SIM`).
pub mod sim {
    use super::*;
    use std::sync::Mutex;

    pub struct Service(Mutex<State>);

    struct State {
        mode: u32,
        /// Per mode: the current curve and the service's default. The second half is for
        /// when spatial audio is on.
        curves: Vec<(Vec<f32>, Vec<f32>)>,
        /// How often the playing mode was changed.
        mode_changes: u32,
        switches: [bool; 3],
        mic: Vec<f32>,
        params: std::collections::HashMap<Param, f32>,
    }

    impl Default for Service {
        fn default() -> Self {
            // Game with a shaped curve; Voice with a half-dB band, like THX's own.
            let game: Vec<f32> = (0..31).map(|i| (i / 3 - 5) as f32).collect();
            let mut voice = vec![4.0; 31];
            voice[21] = 0.8;
            let mut curves = vec![(vec![0.0; 31], vec![0.0; 31]); MODES.len()];
            curves[0] = (game, vec![3.0; 31]);
            curves[5] = (voice.clone(), voice);
            curves.extend_from_within(..);
            // The test PC's values: leveling bypassed at strength 55, mic effects off.
            let params = [(Param::Speaker(2), 1.0), (Param::Drc, 55.0), (MIC_GATE_ON, 0.0), (MIC_GATE_LEVEL, -58.0),
                (Param::Mic(6), 0.0), (Param::Mic(7), 55.0), (MIC_EQ_BYPASS, 0.0),
                (Param::Mic(10), 0.0), (Param::Mic(11), 55.0), (Param::Mic(14), 0.0), (Param::Mic(15), 55.0)].into();
            Service(Mutex::new(State { mode: 0, mode_changes: 0, curves, switches: [false; 3], mic: vec![0.0; 10], params }))
        }
    }

    impl Service {
        /// How often the playing mode was changed.
        pub fn mode_changes(&self) -> u32 { self.0.lock().unwrap().mode_changes }
    }

    impl State {
        fn curve(&self, mode: u32) -> usize { mode as usize + if self.switches[2] { MODES.len() } else { 0 } }
    }

    fn index(name: &str) -> usize {
        match name { "bass-boost" => 0, "dialog-enhance" => 1, _ => 2 }
    }

    impl Backend for Service {
        fn mode(&self) -> Result<u32> { Ok(self.0.lock().unwrap().mode) }
        fn set_mode(&self, mode: u32) -> Result<()> { let mut s = self.0.lock().unwrap(); s.mode = mode; s.mode_changes += 1; Ok(()) }
        fn gains(&self) -> Result<Vec<f32>> { let s = self.0.lock().unwrap(); Ok(s.curves[s.curve(s.mode)].0.clone()) }
        fn set_gains(&self, gains: &[f32]) -> Result<()> { let mut s = self.0.lock().unwrap(); let m = s.curve(s.mode); s.curves[m].0 = gains.to_vec(); Ok(()) }
        fn reset_gains(&self) -> Result<()> { let mut s = self.0.lock().unwrap(); let m = s.curve(s.mode); s.curves[m].0 = s.curves[m].1.clone(); Ok(()) }
        /// Like a fresh service: Custom and Flat never played, so nothing saved.
        fn saved_gains(&self, mode: u32) -> Result<Option<Vec<f32>>> { Ok((mode != 6 && mode != 7).then(|| { let s = self.0.lock().unwrap(); s.curves[s.curve(mode)].0.clone() })) }
        /// THX's configuration has no target for Custom.
        fn default_gains(&self, mode: u32) -> Result<Option<Vec<f32>>> { Ok((mode != 6).then(|| self.0.lock().unwrap().curves[mode as usize].1.clone())) }
        fn switch(&self, name: &str) -> Result<bool> { Ok(self.0.lock().unwrap().switches[index(name)]) }
        fn set_switch(&self, name: &str, on: bool) -> Result<()> { self.0.lock().unwrap().switches[index(name)] = on; Ok(()) }
        fn mic_gains(&self) -> Result<Vec<f32>> { Ok(self.0.lock().unwrap().mic.clone()) }
        fn set_mic_gains(&self, gains: &[f32]) -> Result<()> { self.0.lock().unwrap().mic = gains.to_vec(); Ok(()) }
        fn param(&self, param: Param) -> Result<f32> { Ok(self.0.lock().unwrap().params[&param]) }
        fn set_param(&self, param: Param, value: f32) -> Result<()> { self.0.lock().unwrap().params.insert(param, value); Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eqs_of_other_modes_read_write_and_reset_without_changing_the_playing_mode() {
        let thx = sim::Service::default();
        let music: Vec<i16> = (-15..16).map(|n: i16| n.clamp(-12, 12)).collect();
        write(&thx, "eq-3", &music).unwrap();
        assert_eq!(read(&thx, "eq-3").unwrap(), music);
        // Nothing saved for Flat yet: its default; nothing for Custom either, and no default.
        assert_eq!(read(&thx, "eq-7").unwrap(), [0; 31]);
        assert!(read(&thx, "eq-6").is_err());
        write(&thx, "eq-0", &[]).unwrap();
        assert_eq!(read(&thx, "eq-0").unwrap(), [3; 31], "back to the service's default");
        assert_eq!(read(&thx, "eq-preset").unwrap(), [0], "Game kept playing throughout");
        write(&thx, "eq-preset", &[15]).unwrap();
        assert_eq!(read(&thx, "eq-preset").unwrap(), [15]);
    }

    #[test]
    fn reading_never_changes_the_playing_mode() {
        let thx = sim::Service::default();
        for mode in 0..MODES.len() {
            let _ = read(&thx, &format!("eq-{mode}"));
        }
        assert_eq!(thx.mode_changes(), 0);
    }

    #[test]
    fn unchanged_bands_keep_their_exact_gain() {
        let thx = sim::Service::default();
        let mut voice = read(&thx, "eq-5").unwrap();
        assert_eq!(voice[21], 1, "0.8 dB reads as 1");
        voice[0] = -3;
        write(&thx, "eq-5", &voice).unwrap();
        let saved = thx.saved_gains(5).unwrap().unwrap();
        assert_eq!((saved[0], saved[1], saved[21]), (-3.0, 4.0, 0.8));
    }

    #[test]
    fn invalid_values_are_refused() {
        let thx = sim::Service::default();
        for (name, values) in [("eq-1", &[13; 31][..]), ("eq-1", &[0; 9][..]), ("eq-16", &[0; 10][..]), ("eq-preset", &[16][..])] {
            assert!(write(&thx, name, values).is_err(), "{name} {values:?}");
        }
    }

    #[test]
    fn switches_and_sound_normalization_check_their_values() {
        let thx = sim::Service::default();
        write(&thx, "bass-boost", &[1]).unwrap();
        assert_eq!((read(&thx, "bass-boost").unwrap(), read(&thx, "thx-spatial").unwrap()), (vec![1], vec![0]));
        assert_eq!(read(&thx, "normalize").unwrap(), [0, 55], "bypassed at 55");
        write(&thx, "normalize", &[1, 70]).unwrap();
        assert_eq!((read(&thx, "normalize").unwrap(), thx.param(Param::Speaker(2)).unwrap()), (vec![1, 70], 0.0));
        for (name, values) in [("bass-boost", &[2][..]), ("dialog-enhance", &[][..]), ("normalize", &[1][..]), ("normalize", &[1, 101][..])] {
            assert!(write(&thx, name, values).is_err(), "{name} {values:?}");
        }
    }

    #[test]
    fn voice_gate_uses_the_five_confirmed_thresholds() {
        let thx = sim::Service::default();
        assert_eq!(read(&thx, "mic-gate").unwrap(), [0, 1]);
        for (i, threshold) in GATE_THRESHOLDS.iter().enumerate() {
            let stage = i as i16 + 1;
            write(&thx, "mic-gate", &[1, stage]).unwrap();
            assert_eq!(thx.param(MIC_GATE_LEVEL).unwrap(), *threshold);
            assert_eq!(read(&thx, "mic-gate").unwrap(), [1, stage]);
            write(&thx, "mic-gate", &[0, stage]).unwrap();
            assert_eq!(read(&thx, "mic-gate").unwrap(), [0, stage]);
        }
        for values in [vec![2, 1], vec![1, 0], vec![1, 6], vec![1]] {
            assert!(write(&thx, "mic-gate", &values).is_err());
        }
        assert_eq!(read(&thx, "mic-gate").unwrap(), [0, 5]);
        thx.set_param(MIC_GATE_LEVEL, 430.0).unwrap();
        assert!(read(&thx, "mic-gate").is_err());
    }

    #[test]
    fn microphone_eq_switches_with_its_bands_and_effects_check_their_values() {
        let thx = sim::Service::default();
        write(&thx, "mic-eq", &[3, 2, 1, 0, 0, 0, -1, -2, -3, -4]).unwrap();
        assert_eq!(read(&thx, "mic-eq").unwrap(), [3, 2, 1, 0, 0, 0, -1, -2, -3, -4]);
        assert_eq!(thx.param(MIC_EQ_BYPASS).unwrap(), 0.0, "a shaped microphone EQ disables bypass");
        write(&thx, "mic-eq", &[0; 10]).unwrap();
        assert_eq!(thx.param(MIC_EQ_BYPASS).unwrap(), 1.0, "flat enables bypass");
        // Bands under half a dB read as 0 and are kept: flat still bypasses them.
        thx.set_mic_gains(&[0.4; 10]).unwrap();
        thx.set_param(MIC_EQ_BYPASS, 0.0).unwrap();
        write(&thx, "mic-eq", &[0; 10]).unwrap();
        assert_eq!(thx.param(MIC_EQ_BYPASS).unwrap(), 1.0);
        thx.set_mic_gains(&[5.0; 10]).unwrap();
        assert_eq!(read(&thx, "mic-eq").unwrap(), [0; 10]);
        thx.set_param(MIC_EQ_BYPASS, 0.0).unwrap();
        assert_eq!(read(&thx, "mic-eq").unwrap(), [5; 10]);
        write(&thx, "mic-clarity", &[1, 30]).unwrap();
        assert_eq!((read(&thx, "mic-clarity").unwrap(), read(&thx, "mic-noise").unwrap()), (vec![1, 30], vec![0, 55]));
        for (name, values) in [("mic-eq", &[0; 31][..]), ("mic-eq", &[][..]), ("mic-noise", &[2, 50][..]), ("mic-clarity", &[1, 101][..])] {
            assert!(write(&thx, name, values).is_err(), "{name} {values:?}");
        }
    }
}
