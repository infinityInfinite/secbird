//! Streams each device's layered lighting ([`secbird_core::studio`]) while the tray runs.
//! Lives inside the [`crate::engine::Engine`], behind the same lock as everything else, and
//! runs on the tray's 30 fps timer.

use secbird_core::studio::{render, Canvas, Inputs, Kind, Press, Scene, FPS, WIRELESS_EVERY};
use secbird_core::{Device, Rgb, Store};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

/// Shared with the sensor threads: the latest sound level and screen colours.
#[derive(Default)]
pub struct Senses {
    pub audio: (f32, f32, f32),
    pub screen: Option<(usize, usize, Vec<Rgb>)>,
}

/// One device's scene while it streams.
struct Running {
    profile: String,
    scene: Scene,
    canvas: Canvas,
    /// Last frame sent; `None` until the device took the first one.
    last: Option<Vec<Rgb>>,
    /// Streams in a row that failed; the device is left alone after a few.
    failures: u32,
    wireless: bool,
    battery: Option<u8>,
}

pub struct Studio {
    /// Features this platform doesn't have, by the editor's key (for example "fx_audio"). A
    /// scene that needs one is not run: it would paint black, over the profile's own colors.
    pub unavailable: Vec<&'static str>,
    clock: Instant,
    tick: u32,
    running: HashMap<String, Running>,
    /// profiles.json time when the scenes were last read.
    read_at: Option<SystemTime>,
    /// Re-read the scenes on the next tick (the editor just saved one).
    dirty: bool,
    presses: HashMap<String, Vec<Press>>,
    pub senses: Arc<Mutex<Senses>>,
    /// Devices whose scene just ended: the tray puts their own lighting back.
    pub ended: Vec<String>,
    /// Devices that stopped taking frames, for the log.
    pub gave_up: Vec<String>,
}

/// A device that misses this many frames in a row is asleep or doesn't take frames.
const GIVE_UP_AFTER: u32 = 30;
/// Read profiles.json for changes about once a second.
const READ_EVERY: u32 = FPS;
/// Static scenes and wired keyboards: send the whole frame again every few seconds, as
/// keyboards drop per-key colours in quick adjustment mode without saying so (#45).
const RESEND_EVERY: u32 = FPS * 3;
/// Battery read once a minute, on tick [`BATTERY_TICK`] of that minute. Wireless devices only
/// get every [`WIRELESS_EVERY`]th tick, so the read has to fall on one of those: on any other
/// it never happened, and a battery layer kept the level it had when the stream started.
const BATTERY_EVERY: u32 = FPS * 60;
const BATTERY_TICK: u32 = WIRELESS_EVERY;
const _: () = assert!(BATTERY_TICK < BATTERY_EVERY && BATTERY_EVERY.is_multiple_of(WIRELESS_EVERY) && BATTERY_TICK.is_multiple_of(WIRELESS_EVERY));

/// Whether this tick is the battery's turn.
fn battery_turn(tick: u32) -> bool {
    tick % BATTERY_EVERY == BATTERY_TICK
}

impl Default for Studio {
    fn default() -> Self {
        Studio {
            unavailable: Vec::new(),
            clock: Instant::now(),
            tick: 0,
            running: HashMap::new(),
            read_at: None,
            dirty: true,
            presses: HashMap::new(),
            senses: Arc::new(Mutex::new(Senses::default())),
            ended: Vec::new(),
            gave_up: Vec::new(),
        }
    }
}

impl Studio {
    /// A studio for a platform with these features missing (see [`Studio::unavailable`]).
    pub fn with_unavailable(unavailable: Vec<&'static str>) -> Self {
        Studio { unavailable, ..Studio::default() }
    }

    pub fn now(&self) -> f32 {
        self.clock.elapsed().as_secs_f32()
    }

    /// Scenes changed (saved from the editor, a profile switch): read them on the next tick.
    pub fn reload(&mut self) {
        self.dirty = true;
    }

    /// Something was sent to these devices outside the stream (a profile was applied):
    /// send them a whole frame again, starting the stream over.
    pub fn restart(&mut self, keys: &[String]) {
        for key in keys {
            if let Some(r) = self.running.get_mut(key) {
                r.last = None;
                r.failures = 0;
            }
        }
        self.dirty = true;
    }

    pub fn is_streaming(&self, key: &str) -> bool {
        self.running.contains_key(key)
    }

    /// Which inputs some running scene needs: (key presses, sound, screen).
    pub fn wants(&self) -> (bool, bool, bool) {
        let any = |k: Kind| self.running.values().any(|r| r.scene.uses(k));
        (any(Kind::Reactive) || any(Kind::Ripple), any(Kind::Audio), any(Kind::Screen))
    }

    /// Whether the timer has anything to do.
    pub fn busy(&self) -> bool {
        !self.running.is_empty() || self.dirty
    }

    /// A key press or a click on the device with this product id. `names` are the key's
    /// names, the first one the device's layout has counts; none (a click, or a key the
    /// layout doesn't have) lights the whole device.
    pub fn press(&mut self, pid: u16, names: &[&str]) {
        let at = self.now();
        for (dev_key, r) in self.running.iter().filter(|(k, _)| k.starts_with(&format!("{pid:04X}"))) {
            let pixel = names.iter().find_map(|name| r.canvas.pixels.iter().position(|p| p.key.as_deref() == Some(*name)));
            let list = self.presses.entry(dev_key.clone()).or_default();
            list.retain(|p| at - p.at < 6.0);
            if list.len() >= 64 {
                list.remove(0);
            }
            list.push(Press { at, pixel });
        }
    }

    fn inputs(&self, key: &str, battery: Option<u8>) -> Inputs {
        let senses = self.senses.lock().unwrap_or_else(|p| p.into_inner());
        Inputs {
            presses: self.presses.get(key).cloned().unwrap_or_default(),
            audio: senses.audio,
            screen: senses.screen.clone(),
            battery,
        }
    }

    /// Re-read every device's scene when profiles.json changed. `foreground` picks the
    /// profile in use, as for everything else.
    /// The platform feature a scene needs that this platform doesn't have, if any.
    fn blocked_by(&self, scene: &Scene) -> Option<&'static str> {
        [(Kind::Audio, "fx_audio"), (Kind::Screen, "fx_screen"), (Kind::Reactive, "fx_reactive"), (Kind::Ripple, "fx_reactive")]
            .into_iter()
            .find(|(kind, feature)| scene.uses(*kind) && self.unavailable.contains(feature))
            .map(|(_, feature)| feature)
    }

    fn read_scenes(&mut self, devices: &[Device], foreground: Option<&str>, path: &std::path::Path) {
        let stamp = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if !self.dirty && stamp == self.read_at {
            return;
        }
        self.dirty = false;
        self.read_at = stamp;
        let Ok(mut store) = Store::load(path) else { return };
        let mut next = HashMap::new();
        for dev in devices {
            let key = dev.key();
            let p = store.for_device(dev);
            if p.lighting_off {
                continue;
            }
            let name = p.effective(foreground).to_string();
            let Some(scene) = p.profiles.get(&name).and_then(|p| p.studio.clone()).filter(Scene::is_on) else {
                continue;
            };
            if let Some(feature) = self.blocked_by(&scene) {
                secbird_core::log::diag(&format!(
                    "studio: {key} profile '{name}' has a scene that needs {feature}, which this platform doesn't have; not run"
                ));
                continue;
            }
            let canvas = Canvas::for_device(dev, &p.layout);
            if canvas.pixels.is_empty() {
                continue;
            }
            let wireless = dev.spec.as_ref().is_some_and(|s| s.wireless);
            match self.running.remove(&key) {
                // Same scene on the same lights: keep streaming without starting over.
                Some(r) if r.profile == name && r.scene == scene && r.canvas == canvas => {
                    next.insert(key, r);
                }
                old => {
                    let battery = old.and_then(|r| r.battery);
                    next.insert(key, Running { profile: name, scene, canvas, last: None, failures: 0, wireless, battery });
                }
            }
        }
        // Whatever is left stopped streaming: its device gets its own lighting back.
        self.ended.extend(self.running.keys().cloned());
        self.running = next;
    }

    /// One frame for every device with a scene. `away` and `paused` stop drawing (the
    /// lights are down, or the editor's light finder is showing one light).
    pub fn tick(&mut self, devices: &[Device], foreground: Option<&str>, path: &std::path::Path, away: bool, paused: bool) {
        self.tick = self.tick.wrapping_add(1);
        if self.dirty || self.running.is_empty() || self.tick.is_multiple_of(READ_EVERY) {
            self.read_scenes(devices, foreground, path);
        }
        if away || paused {
            // Start over when back: the device may have lost the stream meanwhile.
            for r in self.running.values_mut() {
                r.last = None;
            }
            return;
        }
        let t = self.now();
        let tick = self.tick;
        let keys: Vec<String> = self.running.keys().cloned().collect();
        for key in keys {
            let Some(dev) = devices.iter().find(|d| d.key() == key) else { continue };
            let (wireless, animated, started, battery_due) = {
                let r = &self.running[&key];
                (r.wireless, r.scene.animated(), r.last.is_some(), r.scene.uses(Kind::Battery) && (battery_turn(tick) || r.battery.is_none()))
            };
            if wireless && started && !tick.is_multiple_of(WIRELESS_EVERY) {
                continue;
            }
            // A failed start waits for replies that don't come: try again now and then,
            // not every frame, so other devices keep their pace.
            let failures = self.running[&key].failures;
            let backoff = if failures >= GIVE_UP_AFTER { FPS * 5 } else { FPS / 3 };
            if failures > 0 && !started && !tick.is_multiple_of(backoff) {
                continue;
            }
            let mut answered = false;
            if battery_due {
                let level = dev.battery().ok().flatten();
                answered = level.is_some();
                if let Some(r) = self.running.get_mut(&key) {
                    r.battery = level.or(r.battery);
                }
            }
            let resend = !wireless && tick.is_multiple_of(RESEND_EVERY);
            // Wireless devices get no regular resend (the traffic would keep them awake), only
            // the rows that changed. A keyboard can drop back to its own lighting without saying
            // so: a DeathStalker V2 Pro does after it was switched off and on, and showed its
            // saved green while the tray kept a 15 % battery bar on it, until a lock started the
            // stream over. So when a wireless device has just answered the battery read, its
            // stream starts over there and then: the device is awake, and the radio is in use for
            // that read anyway. Other scenes, and a device that doesn't answer, are left as they
            // were. With replies, as at any start: sent without waiting for them, two of the six
            // rows got lost on the way to that keyboard and stayed dark. A scene with a battery
            // layer therefore starts over once a minute even when the device never dropped back:
            // nothing tells the two cases apart, and a start takes about 45 ms.
            let refresh = wireless && started && answered && battery_turn(tick);
            if started && !animated && !resend {
                continue;
            }
            let input = self.inputs(&key, self.running[&key].battery);
            let r = self.running.get_mut(&key).expect("listed above");
            let frame = render(&r.scene, &r.canvas, t, &input);
            let result = match &r.last {
                None => dev.start_stream(&r.canvas, &frame),
                Some(_) if refresh => dev.start_stream(&r.canvas, &frame),
                Some(_) if resend => dev.stream(&r.canvas, &frame, None),
                Some(last) => dev.stream(&r.canvas, &frame, Some(last)),
            };
            match result {
                Ok(()) => {
                    r.last = Some(frame);
                    r.failures = 0;
                }
                Err(_) => {
                    r.failures += 1;
                    if r.failures == GIVE_UP_AFTER {
                        self.gave_up.push(key.clone());
                    }
                    // Asleep or gone: try a whole frame again now and then.
                    r.last = None;
                }
            }
        }
    }

    /// Whether this device is skipped for now after failing ([`GIVE_UP_AFTER`]).
    pub fn failing(&self, key: &str) -> bool {
        self.running.get(key).is_some_and(|r| r.failures >= GIVE_UP_AFTER)
    }

    /// The editor's live view: what the device shows now, one colour per light, drawn
    /// from `scene` (the one being edited) or the running one.
    pub fn preview(&self, dev: &Device, layout: &[secbird_core::studio::KeyPos], scene: Option<&Scene>) -> Vec<Rgb> {
        let key = dev.key();
        let canvas = Canvas::for_device(dev, layout);
        let battery = self.running.get(&key).and_then(|r| r.battery);
        let input = self.inputs(&key, battery);
        match scene.or(self.running.get(&key).map(|r| &r.scene)) {
            Some(scene) => render(scene, &canvas, self.now(), &input),
            None => Vec::new(),
        }
    }

    /// Every streaming device, for exit: they get their own lighting back.
    pub fn stop_all(&mut self) -> Vec<String> {
        let keys = self.running.keys().cloned().collect();
        self.running.clear();
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secbird_core::commands as cmd;
    use secbird_core::sim::{Sim, KEYBOARD_PID, WIRELESS_MOUSE_PID};
    use secbird_core::studio::Layer;

    /// A wireless device is skipped on every tick but each [`WIRELESS_EVERY`]th. The battery's
    /// turn used to be tick 1 of each minute, which is never one of those, so a battery layer
    /// kept showing the level from when its stream started while the device charged.
    #[test]
    fn a_wireless_device_gets_its_battery_read_again() {
        let sim = Sim::wireless_mouse();
        let dev = sim.open(WIRELESS_MOUSE_PID, Sim::spec_for(WIRELESS_MOUSE_PID)).expect("the simulated wireless mouse");
        let key = dev.key();
        let scene = Scene { layers: vec![Layer::parse(&["battery".to_string()]).expect("a battery layer")] };
        let canvas = Canvas::for_device(&dev, &[]);
        // A stream that started a minute ago, when the battery was at 75 %.
        let last = Some(vec![Rgb(0, 0, 0); canvas.pixels.len()]);
        let mut studio = Studio { dirty: false, tick: BATTERY_EVERY, ..Studio::default() };
        studio.running.insert(key.clone(), Running { profile: "Default".into(), scene, canvas, last, failures: 0, wireless: true, battery: Some(75) });
        sim.state().battery = Some(255); // charged since
        let devices = [dev];
        let no_profiles = std::path::Path::new("no-profiles.json");

        // Ticks 1801 and 1802 of this minute are not the device's; 1803 is, and the battery's.
        for (tick, level) in [(BATTERY_EVERY + 1, 75), (BATTERY_EVERY + 2, 75), (BATTERY_EVERY + 3, 100)] {
            studio.tick(&devices, None, no_profiles, false, false);
            assert_eq!((studio.tick, studio.running[&key].battery), (tick, Some(level)));
        }
    }

    /// A wireless keyboard that dropped back to its own lighting gets the frame again when its
    /// scene shows the battery: its stream starts over at the next battery read it answers.
    /// Before, it only got rows that changed, so an unchanged level never came back.
    #[test]
    fn a_wireless_keyboard_gets_its_whole_frame_again() {
        let (sim, devices, mut studio) = wireless_keyboard_streaming(&["static:00FF00", "battery"]);
        let no_profiles = std::path::Path::new("no-profiles.json");

        // Ticks 1801 and 1802 send nothing; on 1803 the battery is read (still 50 %) and the
        // stream starts over: six rows, then the effect.
        studio.tick(&devices, None, no_profiles, false, false);
        studio.tick(&devices, None, no_profiles, false, false);
        assert!(sim.state().log.is_empty());
        studio.tick(&devices, None, no_profiles, false, false);
        {
            let s = sim.state();
            assert_eq!(s.effects[&0][0], cmd::EFFECT_CUSTOM_FRAME);
            assert_eq!(s.log.iter().filter(|c| **c == cmd::MATRIX_FRAME).count(), 6);
            assert_eq!(s.log.last(), Some(&cmd::MATRIX_EFFECT));
            assert_eq!(s.key(5, 0), Some([0x80, 0xFF, 0]), "the bar's first key, yellow-green at 50 %");
        }
        // Once a minute only: 1806, the next tick the keyboard gets, sends nothing again.
        sim.state().log.clear();
        for _ in 0..3 {
            studio.tick(&devices, None, no_profiles, false, false);
        }
        assert!(sim.state().log.is_empty());
    }

    /// A scene that doesn't show the battery gets no refresh: it would add a radio wake-up.
    #[test]
    fn a_still_wireless_scene_is_left_alone() {
        let (sim, devices, mut studio) = wireless_keyboard_streaming(&["static:00FF00"]);
        let no_profiles = std::path::Path::new("no-profiles.json");
        for _ in 0..3 {
            studio.tick(&devices, None, no_profiles, false, false);
        }
        let s = sim.state();
        assert!(s.log.is_empty());
        assert_eq!(s.effects[&0][0], cmd::EFFECT_STATIC);
    }

    /// A keyboard that doesn't answer the battery read (switched off, out of reach) is not
    /// sent a frame and counts no failure: its stream stays as it is until it answers again.
    #[test]
    fn a_wireless_keyboard_that_does_not_answer_is_left_alone() {
        let (sim, devices, mut studio) = wireless_keyboard_streaming(&["static:00FF00", "battery"]);
        sim.state().battery = None;
        let no_profiles = std::path::Path::new("no-profiles.json");
        for _ in 0..3 {
            studio.tick(&devices, None, no_profiles, false, false);
        }
        let s = sim.state();
        assert!(!s.log.contains(&cmd::MATRIX_FRAME) && !s.log.contains(&cmd::MATRIX_EFFECT));
        assert_eq!(s.effects[&0][0], cmd::EFFECT_STATIC);
        let r = &studio.running[&devices[0].key()];
        assert!(r.last.is_some() && r.failures == 0 && r.battery == Some(50));
    }

    /// The stream starts over with replies, as at any start: a keyboard that refuses a row stops
    /// it there and counts as a failed frame. Sent without waiting for replies, rows got lost on
    /// the way to a real keyboard and nothing noticed.
    #[test]
    fn a_refused_row_ends_the_refresh_as_a_failed_frame() {
        let (sim, devices, mut studio) = wireless_keyboard_streaming(&["static:00FF00", "battery"]);
        sim.state().matrix = None; // the battery still answers, frame rows are refused
        let no_profiles = std::path::Path::new("no-profiles.json");
        for _ in 0..3 {
            studio.tick(&devices, None, no_profiles, false, false);
        }
        let s = sim.state();
        assert_eq!(s.log.iter().filter(|c| **c == cmd::MATRIX_FRAME).count(), 1);
        assert!(!s.log.contains(&cmd::MATRIX_EFFECT));
        let r = &studio.running[&devices[0].key()];
        assert!(r.last.is_none() && r.failures == 1);
    }

    /// The simulated keyboard as a wireless one at 50 %, streaming a scene of these layers
    /// since a minute ago, then dropped back to its own lighting. The counter is at 1800.
    fn wireless_keyboard_streaming(layers: &[&str]) -> (Sim, [Device; 1], Studio) {
        let sim = Sim::keyboard();
        sim.state().battery = Some(128);
        let spec = Sim::spec_for(KEYBOARD_PID).map(|s| secbird_core::DeviceSpec { wireless: true, ..s });
        let dev = sim.open(KEYBOARD_PID, spec).expect("the simulated keyboard");
        let layers = layers.iter().map(|l| Layer::parse(&[l.to_string()]).expect("a layer")).collect();
        let scene = Scene { layers };
        let canvas = Canvas::for_device(&dev, &[]);
        let frame = render(&scene, &canvas, 0.0, &Inputs { battery: Some(50), ..Inputs::default() });
        dev.start_stream(&canvas, &frame).expect("the stream starts");
        let mut studio = Studio { dirty: false, tick: BATTERY_EVERY, ..Studio::default() };
        studio.running.insert(dev.key(), Running { profile: "Default".into(), scene, canvas, last: Some(frame), failures: 0, wireless: true, battery: Some(50) });
        sim.state().effects.insert(0, vec![cmd::EFFECT_STATIC]);
        sim.state().log.clear();
        (sim, [dev], studio)
    }
}
