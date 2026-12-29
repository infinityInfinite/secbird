//! Device and profile handling for the tray, kept free of Win32 code.

use secbird_core::{config_dir, discover, hidapi::HidApi, Db, Device, Dimming, Result, Store};
use crate::studio::Studio;
use secbird_core::profile::{Applied, DeviceProfiles};
use std::cell::{RefCell, RefMut};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};

pub struct Engine {
    api: HidApi,
    devices: Vec<Device>,
    unsupported: Vec<Unsupported>,
    /// Synapse processes seen at the last rescan.
    synapse: Vec<String>,
    /// The program in front, when some profile is tied to it.
    foreground: Option<String>,
    /// Programs tied to any profile, and the profiles.json timestamp they were read at.
    apps: HashSet<String>,
    apps_read: Option<SystemTime>,
    /// Latest DPI each device reported through its event reports.
    live_dpi: HashMap<String, (u16, u16)>,
    live_seq: u64,
    /// Receivers with profile settings that could not reach their switched-off headset.
    pending_headsets: RefCell<HashSet<String>>,
    /// No per-key refresh until then, while the editor's light finder is open.
    frames_paused_until: Option<Instant>,
    /// Brightness percent while the PC is locked or its screen is off ([`Engine::lights_away`]).
    away: Option<u8>,
    /// Devices that didn't answer [`Engine::lights_back`], and until when to keep trying.
    relight: HashMap<String, Instant>,
    /// Devices that didn't answer [`Engine::lights_away`], and until when to keep trying.
    dim: HashMap<String, Instant>,
    /// Layered lighting streamed while the tray runs. In a cell because applying a profile
    /// (`&self`) has to tell it to start its stream over.
    studio: RefCell<Studio>,
    /// Grows each time a rescan finds other devices than the one before it.
    list_seq: u64,
}

const FINDER_PAUSE: Duration = Duration::from_secs(10 * 60);
/// A wireless keyboard can miss the "back" write and answer ~20 s later (#52).
pub const RELIGHT_FOR: Duration = Duration::from_secs(2 * 60);
/// A device can miss the "away" write too (a Basilisk V4 HyperSpeed often does, right as the
/// screen goes off) and then stays lit the whole time: try again for a while.
pub const DIM_FOR: Duration = Duration::from_secs(30);

/// Battery state of one wireless device.
pub struct Battery {
    pub key: String,
    pub name: String,
    pub percent: Option<u8>,
    pub charge: Option<secbird_core::blackshark::ChargeState>,
}

/// A connected Razer product that can't be controlled (yet), shown so it isn't silently missing.
/// Why a wireless device we know is quiet, most often: it sleeps until a keypress (#37).
const ASLEEP: &str = "Not answering. Asleep? Press a key or move it";
const BLUETOOTH: &str = "Connected over Bluetooth and not answering. Use the cable or the USB receiver";

pub struct Unsupported {
    pub pid: u16,
    pub name: String,
    pub reason: &'static str,
    /// What the database says it is: the kind of input that shows it woke up.
    pub kind: Option<secbird_core::Kind>,
}

/// What a retry of [`Engine::lights_away`] or [`Engine::lights_back`] did, by device key.
pub struct LightsRetry {
    /// Took the write this time.
    pub done: Vec<String>,
    /// Still not answering when the time ran out: no more tries.
    pub gave_up: Vec<String>,
}

/// What happened when a device's active profile was sent to it.
pub struct ApplyReport {
    pub device: String,
    pub profile: String,
    pub failures: Vec<String>,
    /// A wireless device that answered nothing at all: off or asleep, not broken.
    pub asleep: bool,
}

/// Whether these failures are those of a wireless device that is off or asleep: it answers
/// nothing, so every one of them is a timeout.
fn asleep(wireless: bool, timeouts: &[bool]) -> bool {
    wireless && !timeouts.is_empty() && timeouts.iter().all(|&t| t)
}

fn is_timeout(e: &secbird_core::Error) -> bool {
    matches!(e, secbird_core::Error::Device { status: secbird_core::proto::Status::Timeout, .. } | secbird_core::Error::NoReply(_) | secbird_core::Error::HeadsetOff)
}

/// Keep real failures visible and retry only settings blocked by an off headset.
fn defer_headset_off(pending: &mut HashSet<String>, key: &str, mut applied: Vec<Applied>) -> Vec<Applied> {
    let count = applied.len();
    applied.retain(|a| !matches!(a.result, Err(secbird_core::Error::HeadsetOff)));
    if applied.len() != count {
        pending.insert(key.to_string());
    } else {
        pending.remove(key);
    }
    applied
}

impl Engine {
    /// The text of `secbird report`, for the tray's "Make a device report" item. Only reads.
    pub fn report_text(&mut self) -> String {
        let _ = self.api.refresh_devices();
        let db = Db::load(Some(&config_dir().join("devices.json"))).unwrap_or_default();
        secbird_core::report::build(&self.api, &db).to_string()
    }

    pub fn new() -> Result<Self> {
        Ok(Self {
            api: HidApi::new()?,
            devices: Vec::new(),
            unsupported: Vec::new(),
            synapse: Vec::new(),
            foreground: None,
            apps: HashSet::new(),
            apps_read: None,
            live_dpi: HashMap::new(),
            live_seq: 0,
            pending_headsets: RefCell::new(HashSet::new()),
            frames_paused_until: None,
            away: None,
            relight: HashMap::new(),
            dim: HashMap::new(),
            studio: RefCell::new(Studio::default()),
            list_seq: 0,
        })
    }

    pub fn foreground(&self) -> Option<&str> {
        self.foreground.as_deref()
    }

    /// Collections that carry a device's own event reports (DPI and profile changes made
    /// with its buttons), as (device key, path). On the Basilisk V3 that is interface 1,
    /// collection 5 (usage 0001:0000, 16-byte reports); its sibling with the same usage
    /// stays silent, so listening to both costs nothing.
    /// The event collections to listen on: the device's key, its USB product id and the path.
    pub fn event_paths(&self) -> Vec<(String, u16, std::ffi::CString)> {
        self.devices
            .iter()
            .flat_map(|dev| {
                self.api
                    .device_list()
                    .filter(move |i| {
                        i.vendor_id() == secbird_core::db::RAZER_VID
                            && i.product_id() == dev.pid
                            && i.usage_page() == 0x0001
                            && i.usage() == 0x0000
                    })
                    .map(move |i| (dev.key(), dev.pid, i.path().to_owned()))
            })
            .collect()
    }

    pub fn open_events(&self, path: &std::ffi::CStr) -> Option<secbird_core::hidapi::HidDevice> {
        self.api.open_path(path).ok()
    }

    /// The device changed DPI by itself (its DPI button). Record it in the profile in
    /// use, so a replug or wake keeps it instead of going back.
    pub fn dpi_changed(&mut self, key: &str, x: u16, y: u16) {
        self.live_seq += 1;
        self.live_dpi.insert(key.to_string(), (x, y));
        let Some(dev) = self.devices.iter().find(|d| d.key() == key) else { return };
        if let Ok(mut store) = Self::store() {
            let p = store.for_device(dev);
            let name = p.effective(self.foreground.as_deref()).to_string();
            if let Some(profile) = p.profiles.get_mut(&name) {
                profile.dpi = Some((x, y));
                let _ = store.save();
            }
        }
    }

    /// Latest DPI reported by each device, and a counter that grows with every report,
    /// so the editor follows new reports without undoing a DPI just set in the editor.
    pub fn live_dpi(&self) -> (u64, &HashMap<String, (u16, u16)>) {
        (self.live_seq, &self.live_dpi)
    }

    /// Called when another window comes to the front, with its exe name. Devices whose
    /// profile depends on the program in front get that profile; nothing is sent when
    /// neither the old nor the new program is tied to a profile.
    pub fn set_foreground(&mut self, exe: Option<String>) -> Vec<ApplyReport> {
        self.refresh_apps();
        let exe = exe.map(|e| secbird_core::profile::normalize_app(&e)).filter(|e| self.apps.contains(e));
        if exe == self.foreground {
            return Vec::new();
        }
        let before = std::mem::replace(&mut self.foreground, exe);
        let Ok(mut store) = Self::store() else { return Vec::new() };
        let now = self.foreground.as_deref();
        let mut left = false;
        let changed: Vec<String> = self
            .devices
            .iter()
            .filter(|d| {
                let p = store.for_device(d);
                let was = p.effective(before.as_deref()).to_string();
                // A game's profile picked by hand goes back once that game leaves the front (#99).
                if before.is_some() && p.leave_tied(now) {
                    left = true;
                }
                was != p.effective(now)
            })
            .map(|d| d.key())
            .collect();
        if left && store.save().is_err() {
            secbird_core::log::append("profiles.json: could not save the profile to go back to");
        }
        self.apply(&changed)
    }

    /// Re-read the tied programs only when profiles.json has changed: a foreground switch
    /// then costs one file-time lookup.
    fn refresh_apps(&mut self) {
        let stamp = std::fs::metadata(config_dir().join("profiles.json")).and_then(|m| m.modified()).ok();
        if stamp != self.apps_read || stamp.is_none() {
            self.apps = Self::store().map(|s| s.apps()).unwrap_or_default();
            self.apps_read = stamp;
        }
    }

    pub fn devices(&self) -> &[Device] {
        &self.devices
    }

    pub fn unsupported(&self) -> &[Unsupported] {
        &self.unsupported
    }

    pub fn synapse(&self) -> &[String] {
        &self.synapse
    }

    /// Battery of every wireless device that answers.
    pub fn batteries(&self) -> Vec<Battery> {
        self.devices
            .iter()
            .filter_map(|d| {
                use secbird_core::blackshark::ChargeState;
                let (percent, charge) = if d.pid == secbird_core::blackshark::PID {
                    let status = d.blackshark_status().ok()?;
                    (status.battery, status.charge)
                } else {
                    let percent = d.battery().ok().flatten()?;
                    let charge = if d.charging().unwrap_or(false) { ChargeState::Charging } else { ChargeState::Discharging };
                    (Some(percent), Some(charge))
                };
                (percent.is_some() || matches!(charge, Some(ChargeState::Charging | ChargeState::Full)))
                    .then(|| Battery { key: d.key(), name: d.name(), percent, charge })
            })
            .collect()
    }

    /// Zones showing a wireless mouse's battery (a dock's light, #39) follow its level.
    /// Failures are left out: a mouse off its dock or asleep doesn't answer, and the
    /// colour stays until the next check.
    pub fn refresh_battery_lights(&self) {
        let Ok(mut store) = Self::store() else { return };
        for dev in self.devices.iter().filter(|d| d.spec.as_ref().is_some_and(|s| s.wireless)) {
            let p = store.for_device(dev);
            let name = p.effective(self.foreground()).to_string();
            p.refresh_battery_lights(&name, dev);
        }
    }

    /// Per-key colors of wired keyboards and keypads, sent again. Leaving quick adjustment
    /// mode (#45) leaves them dark, and the keyboard doesn't say when; Synapse streams
    /// frames all the time, so this does the same at a slow pace. Wireless boards are left
    /// alone: the traffic would keep them awake. Failures are left out, as for batteries.
    /// Not while away: the lights are down then anyway.
    pub fn refresh_frames(&self) {
        if self.away.is_some() || self.frames_paused_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        let Ok(mut store) = Self::store() else { return };
        let wired_boards = self.devices.iter().filter(|d| {
            d.matrix().is_some()
                && d.spec.as_ref().is_some_and(|s| {
                    !s.wireless && matches!(s.kind, secbird_core::Kind::Keyboard | secbird_core::Kind::Keypad)
                })
        });
        let studio = self.studio.borrow();
        for dev in wired_boards.filter(|d| !studio.is_streaming(&d.key())) {
            let p = store.for_device(dev);
            let name = p.effective(self.foreground()).to_string();
            p.refresh_frame(&name, dev);
        }
    }

    /// Laptops set to "stays lit" still fade by themselves (#34), but any read restarts
    /// that idle fade, so read the setting back now and then. Only while the tray runs.
    pub fn keep_laptops_lit(&self) {
        if self.away.is_some() {
            return;
        }
        let Ok(mut store) = Self::store() else { return };
        let laptops = self.devices.iter().filter(|d| d.spec.as_ref().is_some_and(|s| s.kind == secbird_core::Kind::Laptop));
        for dev in laptops {
            let p = store.for_device(dev);
            let name = p.effective(self.foreground()).to_string();
            let stays_lit = Dimming::StaysLit.to_string();
            if p.profiles.get(&name).is_some_and(|p| p.dimming.as_deref() == Some(stays_lit.as_str())) {
                let _ = dev.dimming();
            }
        }
    }

    /// The PC was locked or its screen went off (#48): every zone this app controls goes
    /// to `percent` of its saved brightness, with writes that aren't saved, so a replug or
    /// power cycle brings the lights back. Also call it after a rescan while away, for
    /// devices that just arrived. Devices with the older lighting commands are left lit.
    /// Returns the keys of the devices that missed it: [`Engine::retry_lights_away`] tries
    /// them again for [`DIM_FOR`].
    pub fn lights_away(&mut self, percent: u8) -> Vec<String> {
        self.away = Some(percent);
        self.relight.clear();
        let missed = self.each_zone(|dev, led| dim_zone(dev, led, percent));
        let until = Instant::now() + DIM_FOR;
        self.dim = missed.iter().map(|key| (key.clone(), until)).collect();
        missed
    }

    /// [`Engine::lights_away`] again for the devices that missed it, while still away, until
    /// they answer or [`DIM_FOR`] runs out.
    pub fn retry_lights_away(&mut self) -> LightsRetry {
        let gave_up = expire(&mut self.dim, Instant::now());
        let Some(percent) = self.away.filter(|_| !self.dim.is_empty()) else {
            return LightsRetry { done: Vec::new(), gave_up };
        };
        let missed = self.each_zone(|dev, led| {
            if !self.dim.contains_key(&dev.key()) {
                return Ok(());
            }
            dim_zone(dev, led, percent)
        });
        let done: Vec<String> = self.dim.keys().filter(|k| !missed.contains(k) && self.has(k)).cloned().collect();
        for key in &done {
            self.dim.remove(key);
        }
        LightsRetry { done, gave_up }
    }

    /// Back from [`Engine::lights_away`]: the saved brightness again, read from the device
    /// (it answers the saved level, not the dimmed one), so it works after a tray restart too.
    /// Then the profiles, in case one changed while away. Returns the keys of the devices
    /// that missed it: [`Engine::retry_lights_back`] tries them again for [`RELIGHT_FOR`].
    pub fn lights_back(&mut self) -> Vec<String> {
        if self.away.take().is_none() {
            return Vec::new();
        }
        self.dim.clear();
        let missed = self.each_zone(|dev, led| dev.set_brightness_live(led, dev.brightness(led)?));
        let until = Instant::now() + RELIGHT_FOR;
        self.relight = missed.iter().map(|key| (key.clone(), until)).collect();
        self.apply(&self.all_keys());
        missed
    }

    /// [`Engine::lights_back`] again for the devices that missed it, until they answer or
    /// [`RELIGHT_FOR`] runs out. Those that answer get their profile again.
    pub fn retry_lights_back(&mut self) -> LightsRetry {
        let gave_up = expire(&mut self.relight, Instant::now());
        if self.relight.is_empty() || self.away.is_some() {
            return LightsRetry { done: Vec::new(), gave_up };
        }
        let missed = self.each_zone(|dev, led| {
            if !self.relight.contains_key(&dev.key()) {
                return Ok(());
            }
            dev.set_brightness_live(led, dev.brightness(led)?)
        });
        let done: Vec<String> = self.relight.keys().filter(|k| !missed.contains(k) && self.has(k)).cloned().collect();
        for key in &done {
            self.relight.remove(key);
        }
        if !done.is_empty() {
            self.apply(&done);
        }
        LightsRetry { done, gave_up }
    }

    /// Whether the device with this key is in the list.
    fn has(&self, key: &str) -> bool {
        self.devices.iter().any(|d| d.key() == key)
    }

    /// Device names for the log, without serial numbers.
    pub fn names(&self, keys: &[String]) -> String {
        let names: Vec<String> = keys
            .iter()
            .map(|key| match self.devices.iter().find(|d| d.key() == *key) {
                Some(dev) => self.label(dev),
                None => key.split(':').next().unwrap_or_default().to_string(),
            })
            .collect();
        names.join(", ")
    }

    pub fn is_away(&self) -> bool {
        self.away.is_some()
    }

    /// Run `f` on each lighting zone of each device whose lighting this app controls.
    /// Returns the keys of the devices where `f` failed: an asleep wireless device doesn't answer.
    fn each_zone(&self, f: impl Fn(&Device, u8) -> Result<()>) -> Vec<String> {
        let Ok(mut store) = Self::store() else { return Vec::new() };
        let mut failed = Vec::new();
        for dev in &self.devices {
            if store.for_device(dev).lighting_off {
                continue;
            }
            let leds: Vec<u8> = dev.spec.iter().flat_map(|s| s.leds.iter().map(|l| l.id)).collect();
            if leds.into_iter().map(|led| f(dev, led)).filter(Result::is_err).count() > 0 {
                failed.push(dev.key());
            }
        }
        failed
    }

    /// Devices that keep power while the PC sleeps or is off, and so stay lit: a wireless
    /// keyboard charging on its cable while it is on its receiver. Seen as two devices with
    /// one serial (on the cable and on the receiver), or as a wireless one that is charging
    /// (`charging`, keys from the last battery check: nothing is asked of the devices here).
    /// On a cable alone, or on the receiver alone, they go dark by themselves.
    pub fn powered_in_sleep(&self, charging: &[String]) -> Vec<String> {
        let wireless = |d: &Device| d.spec.as_ref().is_some_and(|s| s.wireless);
        self.devices
            .iter()
            .filter(|d| {
                let twin = !d.serial.is_empty()
                    && self.devices.iter().any(|o| o.serial == d.serial && wireless(o) != wireless(d));
                twin || (wireless(d) && charging.contains(&d.key()))
            })
            .map(|d| d.key())
            .collect()
    }

    /// The lights of these devices down in `steps` (percent of the saved level), `pause`
    /// apart, then off; not saved, so they come back with [`Engine::lights_back`]. The
    /// saved level is read once. Returns the keys of the devices that missed the last step.
    pub fn power_down(&mut self, keys: &[String], steps: &[u8], pause: Duration) -> Vec<String> {
        let Ok(mut store) = Self::store() else { return Vec::new() };
        let zones: Vec<(&Device, u8, u8)> = self
            .devices
            .iter()
            .filter(|d| keys.contains(&d.key()) && !store.for_device(d).lighting_off)
            .flat_map(|d| d.spec.iter().flat_map(|s| s.leds.iter().map(|l| l.id)).map(move |led| (d, led)))
            .filter_map(|(d, led)| d.brightness(led).ok().map(|saved| (d, led, saved)))
            .collect();
        if zones.is_empty() {
            return Vec::new();
        }
        for &percent in steps {
            for &(d, led, saved) in &zones {
                let _ = d.set_brightness_live(led, (saved as u32 * percent as u32 / 100) as u8);
            }
            std::thread::sleep(pause);
        }
        let mut missed: Vec<String> =
            zones.iter().filter(|(d, led, _)| d.set_brightness_live(*led, 0).is_err()).map(|(d, _, _)| d.key()).collect();
        missed.dedup();
        self.away.get_or_insert(0);
        missed
    }

    /// The editor's light finder shows one light at a time; don't paint over it. A finder
    /// left open (a closed browser never says) stops pausing after a while.
    pub fn pause_frames(&mut self, pause: bool) {
        self.frames_paused_until = pause.then(|| Instant::now() + FINDER_PAUSE);
    }

    /// Re-enumerate devices. Returns the keys of devices that were not present before.
    pub fn rescan(&mut self) -> Vec<String> {
        let before: HashSet<String> = self.devices.iter().map(|d| d.key()).collect();
        let listed_before = self.listed();
        self.devices.clear(); // close stale handles before reopening
        let _ = self.api.refresh_devices();
        let db = Db::load(Some(&config_dir().join("devices.json")))
            .or_else(|_| Db::builtin())
            .unwrap_or_default();
        self.devices = discover(&self.api, &db);
        self.unsupported = secbird_core::device::unanswered(&self.api, &self.devices)
            .into_iter()
            .map(|pid| {
                let spec = db.get(pid);
                let (name, reason) = match spec {
                    Some(spec) if secbird_core::headset::is_headset(pid) => {
                        (spec.name.clone(), "Not answering. Is it switched on? Is Synapse running?")
                    }
                    Some(spec) if spec.lighting == secbird_core::Lighting::Kraken => (spec.name.clone(), "Headset protocol not supported yet"),
                    Some(spec) if spec.wireless => (spec.name.clone(), ASLEEP),
                    Some(spec) => (spec.name.clone(), "Not answering. Is Synapse running?"),
                    None => match db.bluetooth_name(pid) {
                        Some(name) => (name, BLUETOOTH),
                        None => (format!("Razer device {pid:04X}"), "Unknown model. Run secbird report"),
                    },
                };
                Unsupported { pid, name, reason, kind: spec.map(|s| s.kind) }
            })
            .collect();
        self.synapse = secbird_core::debloat::synapse_running();
        if self.listed() != listed_before {
            self.list_seq += 1;
        }
        self.devices.iter().map(|d| d.key()).filter(|k| !before.contains(k)).collect()
    }

    /// Everything the editor lists, by name: the devices that answer, then the ones that
    /// don't. A receiver keeps its key when it learns which mouse it carries, but not its name.
    fn listed(&self) -> Vec<String> {
        let answering = self.devices.iter().map(|d| format!("+{} {}", d.key(), d.name()));
        let silent = self.unsupported.iter().map(|u| format!("-{:04X} {} {}", u.pid, u.name, u.reason));
        answering.chain(silent).collect()
    }

    /// A counter that grows when a rescan changes that list, so an open editor shows a
    /// device the tray found by itself (one that was asleep) without a click on Rescan.
    pub fn list_seq(&self) -> u64 {
        self.list_seq
    }

    /// Known wireless devices that are plugged in (their receiver is) but not answering yet.
    pub fn sleeping(&self) -> impl Iterator<Item = &Unsupported> {
        self.unsupported.iter().filter(|u| u.reason == ASLEEP)
    }

    pub fn has_sleeping(&self) -> bool {
        self.sleeping().next().is_some()
    }

    /// Read profiles fresh from disk, so changes made with the CLI are picked up.
    fn store() -> Result<Store> {
        Store::load(&config_dir().join("profiles.json"))
    }

    /// Profile names for a device and which one is active.
    pub fn profiles(dev: &Device) -> (Vec<String>, String) {
        match Self::store() {
            Ok(mut store) => {
                let p = store.for_device(dev);
                (p.profiles.keys().cloned().collect(), p.active.clone())
            }
            Err(_) => (Vec::new(), String::new()),
        }
    }

    /// The profile a device shows right now (see [`Engine::set_foreground`]).
    pub fn effective_profile(&self, dev: &Device) -> String {
        Self::store().map(|mut s| s.for_device(dev).effective(self.foreground()).to_string()).unwrap_or_default()
    }

    /// Apply the current profile of each listed device (by [`Device::key`]): the one tied
    /// to the program in front, else the active one.
    pub fn apply(&self, keys: &[String]) -> Vec<ApplyReport> {
        self.studio.borrow_mut().restart(keys);
        self.update_soft_keys();
        let mut store = Self::store();
        self.devices
            .iter()
            .filter(|d| keys.contains(&d.key()))
            .map(|dev| match &mut store {
                Ok(store) => {
                    let p = store.for_device(dev);
                    // Lights stay down while away (a lock screen in front switches profiles);
                    // this copy of the store is never saved.
                    p.lighting_off |= self.away.is_some();
                    let name = p.effective(self.foreground()).to_string();
                    let errors: Vec<(String, bool)> = self
                        .apply_profile(p, &name, dev)
                        .into_iter()
                        .filter_map(|a| a.result.err().map(|e| (format!("{}: {e}", a.setting), is_timeout(&e))))
                        .collect();
                    let asleep = asleep(dev.spec.as_ref().is_some_and(|s| s.wireless), &errors.iter().map(|e| e.1).collect::<Vec<_>>());
                    ApplyReport { device: dev.name(), profile: name, failures: errors.into_iter().map(|e| e.0).collect(), asleep }
                }
                Err(e) => ApplyReport {
                    device: dev.name(),
                    profile: String::new(),
                    failures: vec![format!("profiles.json: {e}")],
                    asleep: false,
                },
            })
            .collect()
    }

    /// Apply a profile, deferring only settings that cannot reach a switched-off BlackShark.
    /// Its Windows THX settings can still be applied while the dongle is connected.
    pub fn apply_profile(&self, profiles: &DeviceProfiles, name: &str, dev: &Device) -> Vec<Applied> {
        let applied = profiles.apply(name, dev);
        if dev.pid != secbird_core::blackshark::PID {
            return applied;
        }
        let mut pending = self.pending_headsets.borrow_mut();
        defer_headset_off(&mut pending, &dev.key(), applied)
    }

    /// The dongle remains listed when the headset is off. Only check for wake while
    /// settings are pending; once applied, no extra polling can keep it awake.
    pub fn retry_headsets(&self) -> Vec<ApplyReport> {
        let keys: Vec<String> = self.devices.iter()
            .filter(|dev| self.pending_headsets.borrow().contains(&dev.key()))
            .filter(|dev| dev.blackshark_status().is_ok_and(|status| status.connected))
            .map(Device::key)
            .collect();
        if keys.is_empty() {
            return Vec::new();
        }
        self.apply(&keys)
    }

    /// Give the keyboard hook the key remaps of every connected keyboard that is remapped in
    /// software, from the profile it shows right now. None: the hook goes away.
    pub fn update_soft_keys(&self) {
        let mut table = std::collections::BTreeMap::new();
        if let Ok(mut store) = Self::store() {
            for dev in self.devices.iter().filter(|d| d.software_keys()) {
                let p = store.for_device(dev);
                let name = p.effective(self.foreground()).to_string();
                if let Some(profile) = p.profiles.get(&name) {
                    table.extend(secbird_core::softkeys::table(&profile.buttons));
                }
            }
        }
        crate::softkeys::set(table);
    }

    /// A wireless keyboard's receiver, by the device database: worth looking for a keyboard
    /// that is missing from the list when it reports a device back.
    pub fn keyboard_receiver(&self, pid: u16) -> bool {
        let db = Db::load(Some(&config_dir().join("devices.json"))).or_else(|_| Db::builtin()).unwrap_or_default();
        db.get(pid).is_some_and(|s| s.wireless && matches!(s.kind, secbird_core::Kind::Keyboard | secbird_core::Kind::Keypad))
    }

    /// The wireless keyboards reached through the receiver with this product id: the ones to
    /// send their profile again when it reports a device back from sleep.
    pub fn wireless_keyboards_on(&self, pid: u16) -> Vec<String> {
        self.devices
            .iter()
            .filter(|d| d.pid == pid && d.spec.as_ref().is_some_and(|s| s.wireless && matches!(s.kind, secbird_core::Kind::Keyboard | secbird_core::Kind::Keypad)))
            .map(|d| d.key())
            .collect()
    }

    /// [`Engine::apply`] for devices that woke and came back with their own colors: while
    /// away, the lights are sent anyway and dimmed again, as they were before the sleep.
    pub fn apply_woken(&mut self, keys: &[String]) -> Vec<ApplyReport> {
        let away = self.away.take();
        let reports = self.apply(keys);
        if let Some(percent) = away {
            self.lights_away(percent);
        }
        reports
    }

    /// Wireless mice that dropped their button remaps while asleep (#45) get them back.
    /// `skip` holds keys re-sent moments ago, left alone so a mouse that keeps losing
    /// them isn't written over and over. Returns the keys re-sent, with their reports.
    pub fn restore_lost_buttons(&self, skip: &HashSet<String>) -> Vec<(String, ApplyReport)> {
        let Ok(mut store) = Self::store() else { return Vec::new() };
        self.devices
            .iter()
            .filter(|d| d.spec.as_ref().is_some_and(|s| s.wireless && s.kind == secbird_core::Kind::Mouse))
            .filter(|d| !skip.contains(&d.key()))
            .filter_map(|dev| {
                let p = store.for_device(dev);
                let name = p.effective(self.foreground()).to_string();
                if !p.buttons_lost(&name, dev) {
                    return None;
                }
                let errors: Vec<(String, bool)> = p
                    .apply_buttons(&name, dev)
                    .into_iter()
                    .filter_map(|a| a.result.err().map(|e| (format!("{}: {e}", a.setting), is_timeout(&e))))
                    .collect();
                let asleep = asleep(dev.spec.as_ref().is_some_and(|s| s.wireless), &errors.iter().map(|e| e.1).collect::<Vec<_>>());
                let failures = errors.into_iter().map(|e| e.0).collect();
                Some((dev.key(), ApplyReport { device: self.label(dev), profile: name, failures, asleep }))
            })
            .collect()
    }

    pub fn all_keys(&self) -> Vec<String> {
        self.devices.iter().map(|d| d.key()).collect()
    }

    /// Make `name` the active profile for a device and apply it.
    /// Every mouse's remapped buttons back to what the mouse stores. Returns (device, count).
    pub fn restore_buttons(&self) -> Vec<(String, Result<usize>)> {
        let mut store = match Self::store() {
            Ok(s) => s,
            Err(e) => return vec![("profiles".into(), Err(e))],
        };
        self.devices
            .iter()
            .filter(|d| d.spec.as_ref().is_some_and(|s| s.kind == secbird_core::Kind::Mouse))
            .map(|d| (self.label(d), secbird_core::actions::restore_all_buttons(d, &mut store)))
            .collect()
    }

    pub fn switch_profile(&self, key: &str, name: &str) -> Result<Vec<ApplyReport>> {
        let dev = self
            .devices
            .iter()
            .find(|d| d.key() == key)
            .ok_or_else(|| secbird_core::Error::NotFound(format!("device {key}")))?;
        let mut store = Self::store()?;
        store.for_device(dev).switch(name)?;
        store.save()?;
        Ok(self.apply(&[key.to_string()]))
    }

    pub fn studio(&self) -> RefMut<'_, Studio> {
        self.studio.borrow_mut()
    }

    /// One frame of layered lighting for every device that has some ([`Studio::tick`]).
    /// Devices whose scene just ended get their profile again, so they show their own
    /// lighting; returned for the failure notes.
    pub fn studio_tick(&self) -> Vec<ApplyReport> {
        let paused = self.frames_paused_until.is_some_and(|t| Instant::now() < t);
        let path = config_dir().join("profiles.json");
        let ended = {
            let mut studio = self.studio.borrow_mut();
            studio.tick(&self.devices, self.foreground(), &path, self.away.is_some(), paused);
            for key in std::mem::take(&mut studio.gave_up) {
                secbird_core::log::append(&format!("lighting: {} stopped taking frames, trying again every 5 s", self.names(&[key])));
            }
            std::mem::take(&mut studio.ended)
        };
        self.lights_after_stream(&ended)
    }

    /// Devices that stopped streaming: their saved effect shown again, then the profile on
    /// top, so none stays on the last frame.
    fn lights_after_stream(&self, keys: &[String]) -> Vec<ApplyReport> {
        if keys.is_empty() {
            return Vec::new();
        }
        for dev in self.devices.iter().filter(|d| keys.contains(&d.key())) {
            dev.show_saved_lighting();
        }
        self.apply(keys)
    }

    /// Exit: every device that streams gets its own lighting back, so none freezes on the
    /// last frame.
    pub fn studio_stop(&self) {
        let keys = self.studio.borrow_mut().stop_all();
        self.lights_after_stream(&keys);
    }

    /// Menu/tooltip label: the name, plus a serial tail when several units share it.
    pub fn label(&self, dev: &Device) -> String {
        let twins = self.devices.iter().filter(|d| d.model == dev.model).count();
        match dev.serial.len() {
            n if twins > 1 && n > 0 => format!("{} ({})", dev.name(), &dev.serial[n.saturating_sub(4)..]),
            _ => dev.name(),
        }
    }
}

/// One zone to `percent` of its saved brightness, not saved on the device.
fn dim_zone(dev: &Device, led: u8, percent: u8) -> Result<()> {
    let saved = dev.brightness(led)?;
    dev.set_brightness_live(led, (saved as u32 * percent as u32 / 100) as u8)
}

/// Drop the entries whose time ran out, and return their keys.
fn expire(until: &mut HashMap<String, Instant>, now: Instant) -> Vec<String> {
    let mut gone: Vec<String> = until.iter().filter(|(_, t)| now >= **t).map(|(key, _)| key.clone()).collect();
    gone.sort();
    for key in &gone {
        until.remove(key);
    }
    gone
}

#[cfg(test)]
mod tests {
    use super::{asleep, defer_headset_off, expire};
    use secbird_core::{Error, profile::Applied};
    use std::collections::HashSet;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    #[test]
    fn only_a_wireless_device_that_answers_nothing_counts_as_asleep() {
        assert!(asleep(true, &[true, true, true]));
        assert!(!asleep(true, &[true, false]), "one refusal that is not a timeout is a real failure");
        assert!(!asleep(false, &[true, true]), "a wired device that times out is not asleep");
        assert!(!asleep(true, &[]));
    }

    #[test]
    fn headset_off_is_deferred_but_other_failures_are_reported() {
        let mut pending = HashSet::new();
        let outcomes = vec![
            Applied { setting: "audio auto-off".into(), result: Err(Error::HeadsetOff) },
            Applied { setting: "audio thx-spatial".into(), result: Ok(()) },
            Applied { setting: "audio eq-0".into(), result: Err(Error::InvalidArg("invalid EQ".into())) },
        ];
        let visible = defer_headset_off(&mut pending, "0528", outcomes);
        assert!(pending.contains("0528"));
        assert_eq!(visible.len(), 2);
        assert!(visible.iter().any(|a| matches!(a.result, Err(Error::InvalidArg(_)))));

        let applied = vec![Applied { setting: "audio auto-off".into(), result: Ok(()) }];
        assert_eq!(defer_headset_off(&mut pending, "0528", applied).len(), 1);
        assert!(pending.is_empty());
    }

    #[test]
    fn retries_run_out_one_device_at_a_time() {
        let now = Instant::now();
        let mut until = HashMap::from([("00EA:A".to_string(), now + Duration::from_secs(30)), ("02C9:B".to_string(), now)]);
        assert_eq!(expire(&mut until, now), ["02C9:B"]);
        assert_eq!(until.len(), 1);
        assert!(expire(&mut until, now + Duration::from_secs(29)).is_empty());
        assert_eq!(expire(&mut until, now + Duration::from_secs(30)), ["00EA:A"]);
        assert!(until.is_empty());
    }
}
