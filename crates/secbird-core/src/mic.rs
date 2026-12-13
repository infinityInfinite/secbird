//! USB microphones that speak compact 63-byte Razer Protocol 2.5 over a numbered HID
//! feature report alongside standard USB Audio Class (UAC) controls.
//!
//! Confirmed on hardware (**Razer Seiren V3 Mini**, `1532:056A`, firmware `1.1.0.0`,
//! C-Media CM65xx audio controller):
//!
//! - **HID interface 2** (`000C:0001`, vendor usage page `0xFF07`):
//!   - Feature Report ID `7` (64 bytes on the wire = report id `0x07` + 63-byte payload)
//!     carries Razer Protocol 2.5 with up to 53 argument bytes and an XOR checksum at
//!     payload byte 61 (`buf[62]`) covering bytes `1..61` (`txid` through last arg).
//!   - Implemented command classes (verified by scanning all 256 classes `0x00..=0xFF`):
//!     - Class `0x00`: `00:82` serial (22 B), `00:84` device mode (1 B), `00:86` 3-byte
//!       device info register, `00:87` full firmware version (`1.1.0.0`). Short `00:81`
//!       returns `NotSupported` (`0x05`).
//!     - Class `0x08` (Audio, OpenRazer issue #2758): `08:88` GET / `08:08` SET hardware
//!       microphone mute (`[store, muted]`, `muted` in `0..=1`; values `> 1` are ignored).
//!       Verified on hardware: toggling `08:08` mutes the audio path and switches the front
//!       status LED (green = unmuted, red = muted). Physical taps on the top capacitive
//!       sensor emit HID Input Report ID `5` (`05 11 01` muted / `05 11 00` unmuted) and
//!       update `08:88` without touching Windows UAC mute; double-taps and holds emit only
//!       standard mute-toggle reports and leave `00:86` unchanged.
//!     - All other command classes echo the request arguments untouched with `status = 0x02`,
//!       so [`Device::transact`](crate::Device::transact) refuses non-`00`/`08` classes on
//!       compact microphones.
//! - **USB Audio Class interface 0/1** (`MI_00`, UAC 1.0, Feature Unit ID 6):
//!   - Hardware gain (`-16..=+15 dB`, 1 dB step) and UAC mute (`hw_support = 0x3`),
//!     exposed on Windows via Core Audio (`IAudioEndpointVolume`) matched by USB VID/PID.
//!     Verified on hardware: UAC mute silences the Windows capture endpoint without changing
//!     the front LED.
//!   - Stream format (read-only): e.g. `48000 Hz`, `24-bit`, mono (`1 ch`).

use crate::commands as cmd;
use crate::db::Kind;
use crate::device::Device;
use crate::error::{Error, Result};
use crate::headset::Settings;
use serde::Serialize;
use std::collections::BTreeMap;

/// Razer Seiren V3 Mini USB product id.
pub const SEIREN_V3_MINI_PID: u16 = 0x056A;
/// Every product id known to use the compact microphone protocol.
pub const PIDS: [u16; 1] = [SEIREN_V3_MINI_PID];

/// Whether this product id is a known compact-report microphone.
pub fn is_mic(pid: u16) -> bool {
    PIDS.contains(&pid)
}

/// Every microphone setting exposed through `audio_read`/`audio_set`, in display order:
/// `(key, label, source)`.
pub const SETTINGS: &[(&str, &str, &str)] = &[
    ("mic-mute", "hardware mute", "08:88"),
    ("mic-gain", "microphone gain (dB)", "UAC"),
    ("uac-mute", "Windows mute", "UAC"),
];

/// Live USB Audio Class (UAC) endpoint properties for a microphone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MicUac {
    /// Current hardware gain in integer dB (e.g. `-16..=15` on Seiren V3 Mini).
    pub gain_db: i16,
    /// Minimum hardware gain in dB.
    pub min_db: i16,
    /// Maximum hardware gain in dB.
    pub max_db: i16,
    /// Hardware gain step in dB (1 on Seiren V3 Mini).
    pub step_db: i16,
    /// Windows scalar volume percentage (`0..=100`).
    pub volume_percent: u8,
    /// Windows UAC Feature Unit mute state.
    pub uac_mute: bool,
    /// Current sample rate in Hz (e.g. `48000` or `96000`), if reported.
    pub sample_rate: Option<u32>,
    /// Current bit depth (e.g. `16` or `24`), if reported.
    pub bit_depth: Option<u16>,
    /// Current channel count (e.g. `1`), if reported.
    pub channels: Option<u16>,
}

impl MicUac {
    /// Clamp and snap a requested gain in dB to this endpoint's hardware range and step.
    pub fn clamp_db(&self, db: i16) -> i16 {
        let clamped = db.clamp(self.min_db, self.max_db);
        let step = self.step_db.max(1);
        let offset = clamped - self.min_db;
        self.min_db + ((offset + step / 2) / step) * step
    }
}

/// Interpret the second byte of a `08:88` GET Mic Mute reply.
/// Before the first HID mute write after power-on, the Seiren V3 Mini firmware returns
/// `[0xFF, 0xFF]` while unmuted (`In1[2] & 1 == 0`); only `0x01` means muted.
pub fn parse_hw_mute(args: &[u8]) -> Result<bool> {
    let raw = *args
        .get(1)
        .ok_or_else(|| Error::Unsupported("microphone mute reply was too short".into()))?;
    match raw {
        0x00 | 0xFF => Ok(false),
        0x01 => Ok(true),
        other => Err(Error::Unsupported(format!(
            "unexpected microphone mute byte 0x{other:02X}"
        ))),
    }
}

impl Device {
    /// Whether this device is a microphone (either by known PID or `devices.json` kind).
    pub fn is_mic(&self) -> bool {
        is_mic(self.pid) || self.spec.as_ref().is_some_and(|s| s.kind == Kind::Microphone)
    }

    /// Read the microphone's onboard HID hardware mute state (`08:88`).
    pub fn mic_mute(&self) -> Result<bool> {
        let rep = self.get(cmd::MIC_MUTE, cmd::MIC_MUTE_SIZE, &[])?;
        parse_hw_mute(rep.args())
    }

    /// Set the microphone's onboard HID hardware mute state (`08:08`) and verify read-back.
    pub fn set_mic_mute(&self, muted: bool) -> Result<()> {
        let want = u8::from(muted);
        self.transact(cmd::MIC_MUTE, cmd::MIC_MUTE_SIZE, &[cmd::NOSTORE, want])?;
        let actual = self.mic_mute()?;
        if actual != muted {
            return Err(Error::Unsupported(
                "the microphone didn't keep the new mute state; close Synapse and try again".into(),
            ));
        }
        self.audio_cache.borrow_mut().take();
        Ok(())
    }

    /// Read the microphone's 3-byte `00:86` device info register (read-only, for `report`).
    pub fn mic_device_info(&self) -> Result<[u8; 3]> {
        let rep = self.get(cmd::DEVICE_INFO_06, cmd::DEVICE_INFO_06_SIZE, &[])?;
        let a = rep.args();
        Ok([a[0], a[1], a[2]])
    }

    /// Live USB Audio Class (UAC) properties: hardware gain, UAC mute and stream format.
    /// Uses the simulator backend for simulated microphones and Windows Core Audio for real
    /// hardware on Windows; returns `None` if no matching audio endpoint is available.
    pub fn mic_uac(&self) -> Option<MicUac> {
        if !self.is_mic() {
            return None;
        }
        if let Some(sim) = self.transport_sim_mic_uac() {
            return Some(sim);
        }
        os_uac::read(self.pid)
    }

    /// Set the microphone's UAC hardware gain in dB (clamped to the endpoint's range).
    pub fn set_mic_gain_db(&self, db: i16) -> Result<i16> {
        if !self.is_mic() {
            return Err(Error::Unsupported("microphone gain on this device".into()));
        }
        let applied = match self.transport_sim_set_mic_gain_db(db) {
            Some(res) => res?,
            None => os_uac::set_gain_db(self.pid, db)?,
        };
        self.audio_cache.borrow_mut().take();
        Ok(applied)
    }

    /// Set the microphone's Windows UAC mute state.
    pub fn set_mic_uac_mute(&self, muted: bool) -> Result<()> {
        if !self.is_mic() {
            return Err(Error::Unsupported("microphone UAC mute on this device".into()));
        }
        match self.transport_sim_set_mic_uac_mute(muted) {
            Some(res) => res?,
            None => os_uac::set_mute(self.pid, muted)?,
        }
        self.audio_cache.borrow_mut().take();
        Ok(())
    }

    /// Read one microphone setting by name (`mic-mute`, `mic-gain`, `uac-mute`).
    pub(crate) fn mic_audio_read(&self, name: &str) -> Result<Vec<i16>> {
        match name {
            "mic-mute" => Ok(vec![i16::from(self.mic_mute()?)]),
            "mic-gain" => {
                let uac = self
                    .mic_uac()
                    .ok_or_else(|| Error::Unsupported("no active USB audio endpoint found for this microphone".into()))?;
                Ok(vec![uac.gain_db])
            }
            "uac-mute" => {
                let uac = self
                    .mic_uac()
                    .ok_or_else(|| Error::Unsupported("no active USB audio endpoint found for this microphone".into()))?;
                Ok(vec![i16::from(uac.uac_mute)])
            }
            _ => Err(Error::InvalidArg(format!("no microphone setting is called '{name}'"))),
        }
    }

    /// Write one microphone setting by name (`mic-mute`, `mic-gain`, `uac-mute`).
    pub(crate) fn mic_audio_set(&self, name: &str, values: &[i16]) -> Result<()> {
        match (name, values) {
            ("mic-mute", [v]) if matches!(v, 0 | 1) => self.set_mic_mute(*v == 1),
            ("uac-mute", [v]) if matches!(v, 0 | 1) => self.set_mic_uac_mute(*v == 1),
            ("mic-gain", [db]) => {
                let uac = self
                    .mic_uac()
                    .ok_or_else(|| Error::Unsupported("no active USB audio endpoint found for this microphone".into()))?;
                if *db < uac.min_db || *db > uac.max_db {
                    return Err(Error::InvalidArg(format!(
                        "'mic-gain' must be between {} and {} dB (got {db})",
                        uac.min_db, uac.max_db
                    )));
                }
                self.set_mic_gain_db(*db)?;
                Ok(())
            }
            ("mic-mute" | "uac-mute" | "mic-gain", _) => {
                Err(Error::InvalidArg(format!("'{name}' can't use those values ({values:?})")))
            }
            _ => Err(Error::InvalidArg(format!("no microphone setting is called '{name}'"))),
        }
    }

    /// All microphone settings for [`Device::audio_state`].
    pub(crate) fn mic_audio_state(&self) -> (Settings, BTreeMap<String, String>) {
        let mut settings = Settings::new();
        let mut errors = BTreeMap::new();
        match self.mic_mute() {
            Ok(muted) => {
                settings.insert("mic-mute".into(), vec![i16::from(muted)]);
            }
            Err(e) => {
                errors.insert("mic-mute".into(), e.to_string());
            }
        }
        if let Some(uac) = self.mic_uac() {
            settings.insert("mic-gain".into(), vec![uac.gain_db]);
            settings.insert("uac-mute".into(), vec![i16::from(uac.uac_mute)]);
        }
        (settings, errors)
    }
}

#[cfg(windows)]
mod os_uac {
    //! Windows Core Audio (`IMMDeviceEnumerator` + `IAudioEndpointVolume`) over raw COM
    //! vtables using `windows-sys`, matching the microphone by USB VID/PID in
    //! `PKEY_Device_ControllerDeviceId` (`{B3F8FA53-0004-438E-9003-51A46E139BFC}`, pid 2).

    use super::MicUac;
    use crate::db::RAZER_VID;
    use crate::error::{Error, Result};
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use windows_sys::core::GUID;
    use windows_sys::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    const CLSID_MM_DEVICE_ENUMERATOR: GUID = GUID::from_u128(0xBCDE0395_E52F_467C_8E3D_C4579291692E);
    const IID_IMM_DEVICE_ENUMERATOR: GUID = GUID::from_u128(0xA95664D2_9614_4F35_A746_DE8DB63617E6);
    const IID_IAUDIO_ENDPOINT_VOLUME: GUID = GUID::from_u128(0x5CDF2C82_841E_4546_9722_0CF74078229A);

    const E_CAPTURE: u32 = 1;
    const DEVICE_STATE_ACTIVE: u32 = 1;
    const STGM_READ: u32 = 0;
    const VT_LPWSTR: u16 = 31;
    const VT_BLOB: u16 = 65;
    const RPC_E_CHANGED_MODE: i32 = 0x80010106u32 as i32;

    #[repr(C)]
    struct PropertyKey {
        fmtid: GUID,
        pid: u32,
    }

    /// Windows endpoint PnP parent device id, e.g. `{1}.USB\VID_1532&PID_056A&MI_00\...`.
    const PKEY_DEVICE_CONTROLLER_ID: PropertyKey = PropertyKey {
        fmtid: GUID::from_u128(0xB3F8FA53_0004_438E_9003_51A46E139BFC),
        pid: 2,
    };

    /// `PKEY_AudioEngine_DeviceFormat` (`WAVEFORMATEX` / `WAVEFORMATEXTENSIBLE` blob).
    const PKEY_AUDIO_DEVICE_FORMAT: PropertyKey = PropertyKey {
        fmtid: GUID::from_u128(0xF19F064D_082C_4E27_BC73_6882A1BB8E4C),
        pid: 0,
    };

    #[repr(C)]
    #[derive(Default)]
    struct PropVariant {
        vt: u16,
        r1: u16,
        r2: u16,
        r3: u16,
        p1: usize,
        p2: usize,
    }

    #[link(name = "ole32")]
    extern "system" {
        fn PropVariantClear(pvar: *mut PropVariant) -> i32;
    }

    struct ComGuard(bool);

    impl ComGuard {
        fn init() -> Option<Self> {
            // SAFETY: COM apartment initialization for this thread; balanced on Drop only
            // when CoInitializeEx returned S_OK or S_FALSE.
            let hr = unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) };
            if hr >= 0 {
                Some(Self(true))
            } else if hr == RPC_E_CHANGED_MODE {
                Some(Self(false))
            } else {
                None
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    unsafe fn method(obj: *mut c_void, index: usize) -> *const c_void {
        let vtbl = *(obj as *const *const *const c_void);
        *vtbl.add(index)
    }

    unsafe fn release(obj: *mut c_void) {
        if !obj.is_null() {
            let f: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(method(obj, 2));
            f(obj);
        }
    }

    unsafe fn prop_value(store: *mut c_void, key: &PropertyKey) -> Option<PropVariant> {
        let get_val: unsafe extern "system" fn(*mut c_void, *const PropertyKey, *mut PropVariant) -> i32 =
            std::mem::transmute(method(store, 5));
        let mut pv = PropVariant::default();
        if get_val(store, key, &mut pv) >= 0 {
            Some(pv)
        } else {
            None
        }
    }

    unsafe fn wstr_from_pv(pv: &PropVariant) -> Option<String> {
        if pv.vt != VT_LPWSTR || pv.p1 == 0 {
            return None;
        }
        let ptr = pv.p1 as *const u16;
        let mut len = 0usize;
        while *ptr.add(len) != 0 && len < 1024 {
            len += 1;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)))
    }

    /// Find the active capture `IMMDevice` whose USB controller id matches `VID_1532&PID_<pid>`.
    unsafe fn find_endpoint(pid: u16) -> Option<*mut c_void> {
        let needle = format!("vid_{RAZER_VID:04x}&pid_{pid:04x}");
        let mut enumerator: *mut c_void = null_mut();
        if CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            null_mut(),
            CLSCTX_ALL,
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut enumerator,
        ) < 0
            || enumerator.is_null()
        {
            return None;
        }

        let enum_eps: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 =
            std::mem::transmute(method(enumerator, 3));
        let mut collection: *mut c_void = null_mut();
        let hr = enum_eps(enumerator, E_CAPTURE, DEVICE_STATE_ACTIVE, &mut collection);
        release(enumerator);
        if hr < 0 || collection.is_null() {
            return None;
        }

        let get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 =
            std::mem::transmute(method(collection, 3));
        let get_item: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
            std::mem::transmute(method(collection, 4));

        let mut count = 0u32;
        let mut found = None;
        if get_count(collection, &mut count) >= 0 {
            for i in 0..count {
                let mut dev: *mut c_void = null_mut();
                if get_item(collection, i, &mut dev) < 0 || dev.is_null() {
                    continue;
                }
                let open_store: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
                    std::mem::transmute(method(dev, 4));
                let mut store: *mut c_void = null_mut();
                let mut matched = false;
                if open_store(dev, STGM_READ, &mut store) >= 0 && !store.is_null() {
                    if let Some(mut pv) = prop_value(store, &PKEY_DEVICE_CONTROLLER_ID) {
                        if let Some(id) = wstr_from_pv(&pv) {
                            matched = id.to_ascii_lowercase().contains(&needle);
                        }
                        PropVariantClear(&mut pv);
                    }
                    release(store);
                }
                if matched {
                    found = Some(dev);
                    break;
                }
                release(dev);
            }
        }
        release(collection);
        found
    }

    unsafe fn activate_volume(dev: *mut c_void) -> Option<*mut c_void> {
        let activate: unsafe extern "system" fn(*mut c_void, *const GUID, u32, *const c_void, *mut *mut c_void) -> i32 =
            std::mem::transmute(method(dev, 3));
        let mut aev: *mut c_void = null_mut();
        if activate(dev, &IID_IAUDIO_ENDPOINT_VOLUME, CLSCTX_ALL, null(), &mut aev) >= 0 && !aev.is_null() {
            Some(aev)
        } else {
            None
        }
    }

    unsafe fn read_format(dev: *mut c_void) -> (Option<u32>, Option<u16>, Option<u16>) {
        let open_store: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
            std::mem::transmute(method(dev, 4));
        let mut store: *mut c_void = null_mut();
        if open_store(dev, STGM_READ, &mut store) < 0 || store.is_null() {
            return (None, None, None);
        }
        let mut out = (None, None, None);
        if let Some(mut pv) = prop_value(store, &PKEY_AUDIO_DEVICE_FORMAT) {
            if pv.vt == VT_BLOB && pv.p2 != 0 {
                // BLOB layout: cbSize (u32) in p1, pBlobData (*mut u8) in p2.
                let size = (pv.p1 as u32) as usize;
                if size >= 16 {
                    let bytes = std::slice::from_raw_parts(pv.p2 as *const u8, size);
                    let channels = u16::from_le_bytes([bytes[2], bytes[3]]);
                    let sample_rate = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                    let bit_depth = u16::from_le_bytes([bytes[14], bytes[15]]);
                    out = (Some(sample_rate), Some(bit_depth), Some(channels));
                }
            }
            PropVariantClear(&mut pv);
        }
        release(store);
        out
    }

    pub fn read(pid: u16) -> Option<MicUac> {
        let _com = ComGuard::init()?;
        unsafe {
            let dev = find_endpoint(pid)?;
            let format = read_format(dev);
            let aev = activate_volume(dev);
            release(dev);
            let aev = aev?;

            let get_db: unsafe extern "system" fn(*mut c_void, *mut f32) -> i32 =
                std::mem::transmute(method(aev, 8));
            let get_scalar: unsafe extern "system" fn(*mut c_void, *mut f32) -> i32 =
                std::mem::transmute(method(aev, 9));
            let get_mute: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32 =
                std::mem::transmute(method(aev, 15));
            let get_range: unsafe extern "system" fn(*mut c_void, *mut f32, *mut f32, *mut f32) -> i32 =
                std::mem::transmute(method(aev, 20));

            let (mut db, mut scalar, mut mute) = (0f32, 0f32, 0i32);
            let (mut min_db, mut max_db, mut step_db) = (0f32, 0f32, 1f32);
            let ok = get_db(aev, &mut db) >= 0
                && get_scalar(aev, &mut scalar) >= 0
                && get_mute(aev, &mut mute) >= 0
                && get_range(aev, &mut min_db, &mut max_db, &mut step_db) >= 0;
            release(aev);
            if !ok {
                return None;
            }
            Some(MicUac {
                gain_db: db.round() as i16,
                min_db: min_db.round() as i16,
                max_db: max_db.round() as i16,
                step_db: (step_db.round() as i16).max(1),
                volume_percent: (scalar.clamp(0.0, 1.0) * 100.0).round() as u8,
                uac_mute: mute != 0,
                sample_rate: format.0,
                bit_depth: format.1,
                channels: format.2,
            })
        }
    }

    pub fn set_gain_db(pid: u16, db: i16) -> Result<i16> {
        let _com = ComGuard::init().ok_or_else(|| Error::Unsupported("could not initialize Windows audio".into()))?;
        unsafe {
            let dev = find_endpoint(pid)
                .ok_or_else(|| Error::Unsupported("no active Windows audio endpoint found for this microphone".into()))?;
            let aev = activate_volume(dev);
            release(dev);
            let aev = aev.ok_or_else(|| Error::Unsupported("microphone audio volume control is unavailable".into()))?;

            let get_range: unsafe extern "system" fn(*mut c_void, *mut f32, *mut f32, *mut f32) -> i32 =
                std::mem::transmute(method(aev, 20));
            let set_db: unsafe extern "system" fn(*mut c_void, f32, *const GUID) -> i32 =
                std::mem::transmute(method(aev, 6));
            let get_db: unsafe extern "system" fn(*mut c_void, *mut f32) -> i32 =
                std::mem::transmute(method(aev, 8));

            let (mut min_db, mut max_db, mut step_db) = (-16.0f32, 15.0f32, 1.0f32);
            let _ = get_range(aev, &mut min_db, &mut max_db, &mut step_db);
            let target = (db as f32).clamp(min_db, max_db);
            let hr = set_db(aev, target, null());
            let mut actual = target;
            let _ = get_db(aev, &mut actual);
            release(aev);
            if hr < 0 {
                return Err(Error::Unsupported(format!(
                    "Windows refused microphone gain change (HRESULT 0x{:08X})",
                    hr as u32
                )));
            }
            Ok(actual.round() as i16)
        }
    }

    pub fn set_mute(pid: u16, muted: bool) -> Result<()> {
        let _com = ComGuard::init().ok_or_else(|| Error::Unsupported("could not initialize Windows audio".into()))?;
        unsafe {
            let dev = find_endpoint(pid)
                .ok_or_else(|| Error::Unsupported("no active Windows audio endpoint found for this microphone".into()))?;
            let aev = activate_volume(dev);
            release(dev);
            let aev = aev.ok_or_else(|| Error::Unsupported("microphone audio mute control is unavailable".into()))?;

            let set_mute: unsafe extern "system" fn(*mut c_void, i32, *const GUID) -> i32 =
                std::mem::transmute(method(aev, 14));
            let hr = set_mute(aev, i32::from(muted), null());
            release(aev);
            if hr < 0 {
                return Err(Error::Unsupported(format!(
                    "Windows refused microphone mute change (HRESULT 0x{:08X})",
                    hr as u32
                )));
            }
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod os_uac {
    use super::MicUac;
    use crate::error::{Error, Result};

    pub fn read(_pid: u16) -> Option<MicUac> {
        None
    }

    pub fn set_gain_db(_pid: u16, _db: i16) -> Result<i16> {
        Err(Error::Unsupported(
            "USB Audio gain control is only implemented for Windows Core Audio; use alsamixer or wpctl on Linux"
                .into(),
        ))
    }

    pub fn set_mute(_pid: u16, _muted: bool) -> Result<()> {
        Err(Error::Unsupported(
            "USB Audio mute control is only implemented for Windows Core Audio; use alsamixer or wpctl on Linux"
                .into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hw_mute_treats_uninitialized_boot_ff_as_unmuted() {
        assert!(!parse_hw_mute(&[0xFF, 0xFF]).unwrap());
        assert!(!parse_hw_mute(&[0x00, 0x00]).unwrap());
        assert!(parse_hw_mute(&[0x00, 0x01]).unwrap());
        assert!(parse_hw_mute(&[0x00, 0x02]).is_err());
        assert!(parse_hw_mute(&[0x00]).is_err());
    }

    #[test]
    fn uac_gain_clamping_respects_range_and_step() {
        let uac = MicUac {
            gain_db: 3,
            min_db: -16,
            max_db: 15,
            step_db: 1,
            volume_percent: 65,
            uac_mute: false,
            sample_rate: Some(48000),
            bit_depth: Some(24),
            channels: Some(1),
        };
        assert_eq!(uac.clamp_db(-20), -16);
        assert_eq!(uac.clamp_db(25), 15);
        assert_eq!(uac.clamp_db(3), 3);
    }
}
