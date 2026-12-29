//! Local editor: one embedded page plus a small JSON API on 127.0.0.1.
//!
//! Any website can send requests to localhost, so every request must:
//! - carry a Host header naming this server (blocks DNS rebinding),
//! - have no Origin, or our own origin,
//! - include the per-session token (page: `?t=` query, API: `X-Secbird-Token` header;
//!   a custom header also forces a CORS preflight, which we never grant).

use crate::{engine::Engine, mic};
use secbird_core::studio::{KeyPos, Scene};
use secbird_core::{actions, config_dir, Device, Error, Kind, Rgb, Store};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const PAGE: &str = include_str!("editor.html");
const I18N: &str = include_str!("i18n.js");
const LOGO_PNG: &[u8] = include_bytes!("../../../assets/logo-64.png");
const MAX_HEADER: usize = 16 * 1024;
/// Profile imports with painted keys can be a few hundred KB.
const MAX_BODY: usize = 2 * 1024 * 1024;

pub struct Editor {
    pub url: String,
}

/// Bind a random local port and serve on a background thread.
pub fn start(engine: Arc<Mutex<Engine>>) -> std::io::Result<Editor> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let token = new_token();
    let url = format!("http://127.0.0.1:{port}/?t={token}");
    let server = Server { port, token, engine };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            server.handle(stream);
        }
    });
    Ok(Editor { url })
}

/// 128 bits from std's OS-seeded hasher keys; no extra crate needed.
fn new_token() -> String {
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut token = String::with_capacity(32);
    for i in 0..2u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_u128(nanos);
        token.push_str(&format!("{:016x}", h.finish()));
    }
    token
}

fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    fn query_param(&self, name: &str) -> Option<&str> {
        self.query.split('&').find_map(|kv| kv.strip_prefix(name)?.strip_prefix('='))
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEADER {
            return None;
        }
    };
    let head = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let target = first.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();

    let len: usize = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    if len > MAX_BODY {
        return None;
    }
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < len {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    Some(Request { method, path: path.to_string(), query: query.to_string(), headers, body })
}

struct Response {
    status: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Response {
    fn json(v: Value) -> Self {
        Response { status: "200 OK", content_type: "application/json", body: v.to_string().into_bytes() }
    }

    fn error(status: &'static str, msg: impl Into<String>) -> Self {
        let body = json!({ "error": msg.into() }).to_string().into_bytes();
        Response { status, content_type: "application/json", body }
    }

    fn text(status: &'static str, msg: &str) -> Self {
        Response { status, content_type: "text/plain; charset=utf-8", body: msg.as_bytes().to_vec() }
    }
}

struct Server {
    port: u16,
    token: String,
    engine: Arc<Mutex<Engine>>,
}

impl Server {
    fn handle(&self, mut stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let Some(req) = read_request(&mut stream) else { return };
        let resp = self.route(&req);
        let head = format!(
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
             X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n\
             Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src data:\r\n\
             Connection: close\r\n\r\n",
            resp.status,
            resp.content_type,
            resp.body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&resp.body);
    }

    fn origin_ok(&self, req: &Request) -> bool {
        let hosts = [format!("127.0.0.1:{}", self.port), format!("localhost:{}", self.port)];
        let host_ok = req.header("host").is_some_and(|h| hosts.iter().any(|x| x == h));
        let origin_ok = req
            .header("origin")
            .is_none_or(|o| hosts.iter().any(|x| o == format!("http://{x}")));
        host_ok && origin_ok
    }

    fn route(&self, req: &Request) -> Response {
        if !self.origin_ok(req) {
            return Response::text("403 Forbidden", "Forbidden");
        }
        if req.method == "GET" && req.path == "/" {
            return if req.query_param("t") == Some(self.token.as_str()) {
                let logo = format!("data:image/png;base64,{}", base64(LOGO_PNG));
                let settings = crate::settings::TraySettings::load();
                let page = PAGE.replace("{{LOGO}}", &logo)
                    .replace("{{I18N}}", I18N)
                    .replace("{{EDITOR_LANGUAGE}}", settings.editor_language());
                Response { status: "200 OK", content_type: "text/html; charset=utf-8", body: page.into_bytes() }
            } else {
                Response::text("403 Forbidden", "Open the editor from the Secretarybird tray menu.")
            };
        }
        if !req.path.starts_with("/api/") {
            return Response::text("404 Not Found", "Not found");
        }
        if req.header("x-secbird-token") != Some(self.token.as_str()) {
            return Response::error("403 Forbidden", "bad token");
        }
        let mut engine = match self.engine.lock() {
            Ok(e) => e,
            Err(poisoned) => poisoned.into_inner(),
        };
        let result = match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/api/state") => Ok(state(&engine)),
            ("GET", "/api/apps") => Ok(json!({ "apps": crate::apps::running() })),
            ("GET", "/api/live") => {
                let (seq, dpi) = engine.live_dpi();
                let dpi = dpi.iter().map(|(k, (x, y))| (k.clone(), json!([x, y]))).collect::<serde_json::Map<_, _>>();
                Ok(json!({ "seq": seq, "dpi": dpi, "list": engine.list_seq() }))
            }
            ("POST", "/api/rescan") => {
                engine.rescan();
                crate::win::rescanned();
                Ok(state(&engine))
            }
            ("GET", "/api/settings") => Ok(settings_json(&engine)),
            ("GET", "/api/export") => Store::load(&config_dir().join("profiles.json"))
                .and_then(|s| serde_json::to_value(&s).map_err(|e| Error::Db(e.to_string()))),
            ("POST", path) => {
                let answer = post(&mut engine, path, &req.body);
                // Changes to keys or profiles reach the software key remap at once.
                if ["button", "profile", "import", "restore", "key"].iter().any(|w| path.contains(w)) {
                    engine.update_soft_keys();
                }
                answer
            }
            _ => return Response::text("404 Not Found", "Not found"),
        };
        match result {
            Ok(v) => Response::json(v),
            Err(e) => Response::error("400 Bad Request", e.to_string()),
        }
    }
}

fn null_as_empty<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct Body {
    /// Device key (`PID:SERIAL`); older clients send only `pid`. The editor sends null when
    /// no device can be controlled (#51), which the app-wide requests don't need.
    #[serde(default, deserialize_with = "null_as_empty")]
    id: String,
    #[serde(default)]
    pid: String,
    #[serde(default)]
    x: u16,
    #[serde(default)]
    y: u16,
    #[serde(default)]
    hz: u32,
    #[serde(default)]
    zone: String,
    #[serde(default)]
    color: String,
    #[serde(default)]
    value: u8,
    #[serde(default)]
    action: String,
    #[serde(default)]
    name: String,
    /// Headset settings: the setting name and its new values.
    #[serde(default)]
    values: Vec<i16>,
    mic_level: Option<u8>,
    mic_muted: Option<bool>,
    #[serde(default)]
    keys: Vec<String>,
    /// Finding a keyboard's layout: the `[row, col]` light to show; none puts the profile back.
    #[serde(default)]
    light: Option<(u8, u8)>,
    #[serde(default)]
    apps: Vec<String>,
    /// A Settings page switch (`key`) and whether it is on; `data` for an imported file.
    #[serde(default)]
    key: String,
    #[serde(default)]
    on: bool,
    /// Device-wide lighting ownership, independent of the active profile.
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    data: Value,
    /// Button name, layer ("normal" / "hypershift") and action text ("" = reset).
    #[serde(default)]
    button: String,
    #[serde(default)]
    layer: String,
    #[serde(default)]
    assign: String,
    /// DPI stages: the 1-based stage in use and `[x, y]` per stage.
    #[serde(default)]
    active: u8,
    #[serde(default)]
    stages: Vec<(u16, u16)>,
    /// Sleep timer in minutes (0 = leave it), and the auto-sleep switch.
    #[serde(default)]
    minutes: u16,
    #[serde(default)]
    auto: Option<bool>,
    /// Laptop keyboard when idle: stays-lit, half, quarter or dark.
    #[serde(default)]
    dimming: String,
    /// Blade laptops: performance mode, like `balanced` or `custom:2:1`.
    #[serde(default)]
    power: String,
    /// Blade laptops: battery charge limit in percent, 100 for none.
    #[serde(default)]
    charge_limit: u8,
    /// Keyboards: the keys gaming mode blocks, `off` or like `win,alt-tab`.
    #[serde(default)]
    game_mode: String,
    /// Scroll wheel: any of the mode, the skipped modes (`none` or like `free-spin`),
    /// acceleration and Smart-Reel (`off`, `low`, `medium`, `high` or 0-4). Empty: left alone.
    #[serde(default)]
    scroll_mode: String,
    #[serde(default)]
    scroll_disabled: Option<String>,
    #[serde(default)]
    acceleration: String,
    #[serde(default)]
    smart_reel: String,
    /// Macro steps as text (`tap:ctrl+c wait:50`), and a macro id.
    #[serde(default)]
    script: String,
    #[serde(default)]
    macro_id: u16,
    /// On-board profile slot (1-5; 0 = active slot).
    #[serde(default)]
    slot: u8,
    /// Lighting effect text (`spectrum`, `wave:left@3`).
    #[serde(default)]
    effect: String,
}

/// Every button of a mouse with what it does on each layer, and which ones the active
/// profile remaps. When `include_slots` is true (initial section load and after slot
/// actions), also reads the hardware slot list on models opted in via `onboard_profiles`.
/// What a key does on a keyboard remapped in software when nothing remaps it: itself.
fn own_key(input: secbird_core::buttons::Input) -> String {
    use secbird_core::buttons::{Action, Input, KEYS};
    match input {
        Input::Key(id) => KEYS.iter().find(|k| k.0 == id).map_or_else(String::new, |k| Action::Key { modifiers: 0, usage: k.3 }.to_string()),
        Input::Button(_) => String::new(),
    }
}

fn buttons_json(dev: &Device, store: &mut Store, include_slots: bool) -> Value {
    use secbird_core::buttons::{setting_key, Input, Layer};
    // Keyboards, keypads and laptops list their keys; everything else its mouse buttons.
    let keyboard = dev.spec.as_ref().is_some_and(|s| matches!(s.kind, Kind::Keyboard | Kind::Keypad | Kind::Laptop));
    // Keys remapped in software: the device can't say what they do, the profile does.
    let software = keyboard && dev.software_keys();
    let inputs: Vec<(Input, _)> = match keyboard {
        true if software => {
            let remaps = &store.for_device(dev).active().buttons;
            dev.software_key_list()
                .into_iter()
                .map(|(id, own)| {
                    let input = Input::Key(id);
                    let now = remaps.get(&input.name()).and_then(|a| a.parse().ok()).unwrap_or(own);
                    (input, now)
                })
                .collect()
        }
        true => dev.keys().into_iter().map(|(id, a)| (Input::Key(id), a)).collect(),
        false => dev.buttons().into_iter().map(|(id, a)| (Input::Button(id), a)).collect(),
    };
    let hw_info = if include_slots && dev.supports_onboard_slots() {
        dev.onboard_slots_with_capacity().ok()
    } else {
        None
    };
    let max_slots = hw_info.as_ref().map_or_else(|| dev.max_onboard_slots(), |(cap, _)| *cap);
    let hw_slots = hw_info.map(|(_, slots)| slots);
    let profiles = store.for_device(dev);
    let remapped = &profiles.active().buttons;
    let active_slot = if keyboard {
        1
    } else if let Some(id) = hw_slots.as_ref().and_then(|slots| slots.iter().find(|s| s.active).map(|s| s.id)) {
        id
    } else if !remapped.is_empty() || !profiles.onboard_slots.is_empty() {
        dev.active_onboard_slot().unwrap_or(1)
    } else {
        1
    };
    let onboard_active = profiles.onboard_save(active_slot);
    // Before a "Save to mouse" the active slot holds our remap; the original is in its backup.
    let original = |key: &str| onboard_active.and_then(|o| o.before.get(key)).cloned();
    let list: Vec<Value> = inputs
        .into_iter()
        .map(|(input, normal)| {
            let name = input.name();
            let hyper = dev.input(input, Layer::HyperShift).map(|a| a.to_string()).ok();
            let is_remapped = |layer| remapped.contains_key(&setting_key(&name, layer));
            // What the device itself holds: the live value unless the active profile remapped it.
            let saved = |layer, live: Option<String>| match is_remapped(layer) {
                _ if software => Some(own_key(input)),
                true => original(&setting_key(&name, layer))
                    .or_else(|| dev.slot_input(active_slot, input, layer).map(|a| a.to_string()).ok()),
                false => live,
            };
            json!({
                "name": name,
                "label": input.label(),
                "normal": normal.to_string(),
                "hypershift": hyper,
                "remapped": { "normal": is_remapped(Layer::Normal), "hypershift": is_remapped(Layer::HyperShift) },
                "saved": {
                    "normal": saved(Layer::Normal, Some(normal.to_string())),
                    "hypershift": saved(Layer::HyperShift, hyper.clone()),
                },
            })
        })
        .collect();
    // What "Save to mouse" put in the mouse's slot(s), and whether that profile changed since.
    let save_json = |o: &secbird_core::profile::OnboardSave| {
        let changed = profiles.profiles.get(&o.profile).map(|p| &p.buttons) != Some(&o.buttons);
        json!({ "slot": o.slot, "profile": o.profile, "count": o.buttons.len(), "changed": changed })
    };
    let onboard_saves: serde_json::Map<String, Value> = profiles
        .all_onboard_saves()
        .into_iter()
        .map(|o| (o.slot.to_string(), save_json(&o)))
        .collect();
    let onboard = onboard_active.or(profiles.onboard.as_ref()).map(save_json);
    let mut out = json!({
        "software": software,
        "buttons": list,
        "onboard": onboard,
        "onboard_saves": onboard_saves,
        "max_slots": max_slots,
    });
    if include_slots {
        let slots_val: Option<Vec<Value>> = hw_slots.map(|slots| {
            slots
                .into_iter()
                .map(|s| {
                    json!({
                        "id": s.id,
                        "name": s.name,
                        "active": s.active,
                        "saved": profiles.onboard_save(s.id).map(save_json),
                    })
                })
                .collect()
        });
        out["onboard_slots"] = json!(slots_val);
    }
    out
}

fn post(engine: &mut Engine, path: &str, body: &[u8]) -> Result<Value, Error> {
    let b: Body = serde_json::from_slice(body).map_err(|e| Error::InvalidArg(e.to_string()))?;
    if path == "/api/sync" {
        return sync(engine, &b.color, &b.effect);
    }
    if let Some(answer) = app_post(engine, path, &b) {
        return answer;
    }
    let target = if b.id.is_empty() { b.pid.to_ascii_uppercase() } else { b.id.clone() };

    // A device can disappear between requests; rescan once and retry before giving up.
    let attempt = |engine: &Engine| -> Result<Value, Error> {
        let dev = engine
            .devices()
            .iter()
            .find(|d| d.key() == target || format!("{:04X}", d.model) == target)
            .ok_or_else(|| Error::NotFound(format!("device {target}")))?;
        if path == "/api/windows-mic" {
            let change = match (b.mic_level, b.mic_muted) {
                (Some(level), None) => mic::Change::Level(level),
                (None, Some(muted)) => mic::Change::Mute(muted),
                _ => return Err(Error::InvalidArg("Choose one microphone setting to change.".into())),
            };
            return mic::set(dev, change).map(|state| json!({ "windows_mic": state }));
        }
        let mut store = Store::load(&config_dir().join("profiles.json"))?;
        match path {
            "/api/lighting-control" => {
                let enabled = b.enabled.ok_or_else(|| Error::InvalidArg("enabled must be a boolean".into()))?;
                actions::set_lighting_control(dev, &mut store, enabled)?;
                Ok(json!({ "lighting_control": enabled }))
            }
            "/api/dpi" => {
                let (x, y) = actions::set_dpi(dev, &mut store, b.x, b.y)?;
                Ok(json!({ "dpi": [x, y] }))
            }
            "/api/polling" => actions::set_polling(dev, &mut store, b.hz).map(|_| json!({})),
            "/api/audio" => {
                actions::set_audio(dev, &mut store, &b.name, b.values.clone())?;
                Ok(json!({ "device": device_json(dev) }))
            }
            "/api/stages" => {
                let want = secbird_core::DpiStages { active: b.active, stages: b.stages.clone() };
                let sent = actions::set_dpi_stages(dev, &mut store, &want)?;
                let (x, y) = sent.stages[sent.active as usize - 1];
                Ok(json!({ "stages": { "active": sent.active, "list": sent.stages }, "dpi": [x, y] }))
            }
            "/api/dimming" => {
                actions::set_dimming(dev, &mut store, b.dimming.parse()?)?;
                Ok(json!({ "dimming": dev.dimming().ok().flatten().map(|d| d.to_string()) }))
            }
            "/api/power" => {
                actions::set_power(dev, &mut store, b.power.parse()?)?;
                Ok(json!({ "power": dev.power().ok().flatten().map(|p| p.to_string()) }))
            }
            "/api/charge-limit" => {
                dev.set_charge_limit(b.charge_limit)?;
                Ok(json!({ "charge_limit": dev.charge_limit().ok().flatten() }))
            }
            // Fan speeds and temperatures, read each time the editor asks (every few
            // seconds while the Performance panel is open).
            "/api/laptop-sensors" => Ok(json!(dev.laptop_sensors().map(|s| json!({
                "fans": s.fans, "cpu_temp": s.cpu_temp, "gpu_temp": s.gpu_temp,
            })))),
            "/api/gaming" => {
                actions::set_game_mode(dev, &mut store, b.game_mode.parse()?)?;
                Ok(json!({ "game_mode": dev.game_mode().ok().flatten().map(|g| g.to_string()) }))
            }
            "/api/scroll" => {
                // What was sent goes over the read-back: the wheel takes a moment to switch.
                let mut sent = secbird_core::ScrollSettings::default();
                if let Some(modes) = &b.scroll_disabled {
                    let modes = secbird_core::scroll::parse_modes(modes)?;
                    actions::set_scroll_disabled(dev, &mut store, modes.clone())?;
                    sent.disabled = Some(modes);
                }
                if !b.scroll_mode.is_empty() {
                    let m = b.scroll_mode.parse()?;
                    actions::set_scroll_mode(dev, &mut store, m)?;
                    sent.mode = Some(m);
                }
                if !b.acceleration.is_empty() {
                    let a = b.acceleration.parse()?;
                    actions::set_scroll_acceleration(dev, &mut store, a)?;
                    sent.acceleration = Some(a);
                }
                if !b.smart_reel.is_empty() {
                    let a = b.smart_reel.parse()?;
                    actions::set_smart_reel(dev, &mut store, a)?;
                    sent.smart_reel = Some(a);
                }
                Ok(json!({ "scroll": dev.scroll_wheel().ok().flatten().map(|w| sent.overlay(w)) }))
            }
            "/api/sleep" => {
                if let Some(on) = b.auto {
                    actions::set_auto_sleep(dev, &mut store, on)?;
                }
                if b.minutes > 0 {
                    actions::set_sleep_minutes(dev, &mut store, b.minutes)?;
                }
                Ok(json!({ "sleep": sleep_json(dev) }))
            }
            "/api/color" => {
                actions::set_color(dev, &mut store, &b.zone, b.color.parse::<Rgb>()?).map(|_| json!({}))
            }
            "/api/brightness" => actions::set_brightness(dev, &mut store, &b.zone, b.value).map(|_| json!({})),
            "/api/off" => actions::lights_off(dev, &mut store, &b.zone).map(|_| json!({})),
            "/api/effect" => actions::set_effect(dev, &mut store, &b.zone, b.effect.parse()?).map(|_| json!({})),
            "/api/keys" => {
                let keys = b.keys.iter().map(|k| k.parse::<Rgb>()).collect::<Result<Vec<_>, _>>()?;
                actions::set_keys(dev, &mut store, keys).map(|_| json!({}))
            }
            // Layered lighting: the active profile's scene (null or no layers turns it off).
            "/api/studio" => {
                let scene: Option<Scene> = match &b.data {
                    Value::Null => None,
                    v => Some(serde_json::from_value(v.clone()).map_err(|e| Error::InvalidArg(e.to_string()))?),
                };
                if let Some(s) = &scene {
                    s.check()?;
                }
                store.for_device(dev).active_mut().studio = scene.filter(|s| !s.layers.is_empty());
                store.save()?;
                engine.studio().reload();
                Ok(json!({}))
            }
            // Where the editor draws each key, for waves across the real board and the key
            // pressed lighting up.
            "/api/studio-layout" => {
                let layout: Vec<KeyPos> = serde_json::from_value(b.data.clone()).map_err(|e| Error::InvalidArg(e.to_string()))?;
                if layout.len() > 1024 {
                    return Err(Error::InvalidArg("layout too long".into()));
                }
                let p = store.for_device(dev);
                if p.layout != layout {
                    p.layout = layout;
                    store.save()?;
                    engine.studio().reload();
                }
                Ok(json!({}))
            }
            // The live view: what the active profile's scene shows now, one colour per light
            // (grid cells, else zones in the device's order).
            "/api/studio-frame" => {
                let p = store.for_device(dev);
                let scene = p.active().studio.clone();
                let studio = engine.studio();
                let colors = studio.preview(dev, &p.layout, scene.as_ref());
                Ok(json!({
                    "colors": colors.iter().map(Rgb::to_string).collect::<Vec<_>>(),
                    "streaming": studio.is_streaming(&dev.key()),
                    "failing": studio.failing(&dev.key()),
                }))
            }
            "/api/find-light" => match b.light {
                Some((row, col)) => actions::show_light(dev, &mut store, row, col).map(|_| json!({})),
                None => {
                    let failures: Vec<String> =
                        engine.apply(&[dev.key()]).into_iter().flat_map(|r| r.failures).collect();
                    match failures.is_empty() {
                        true => Ok(json!({})),
                        false => Err(Error::InvalidArg(failures.join("; "))),
                    }
                }
            },
            "/api/buttons" => Ok(buttons_json(dev, &mut store, true)),
            "/api/buttons-restore" => {
                actions::restore_all_buttons(dev, &mut store)?;
                Ok(buttons_json(dev, &mut store, false))
            }
            "/api/save-to-mouse" => {
                if b.slot > 0 {
                    actions::save_buttons_to_slot(dev, &mut store, b.slot)?;
                } else {
                    actions::save_buttons_to_mouse(dev, &mut store)?;
                }
                Ok(buttons_json(dev, &mut store, false))
            }
            "/api/put-back" => {
                if b.slot > 0 {
                    actions::put_back_slot(dev, &mut store, b.slot)?;
                } else {
                    actions::put_back_onboard(dev, &mut store)?;
                }
                Ok(buttons_json(dev, &mut store, false))
            }
            "/api/onboard-slot" => {
                match b.action.as_str() {
                    "new" => {
                        let name = (!b.name.trim().is_empty()).then_some(b.name.trim());
                        dev.create_onboard_slot(b.slot, name)?;
                    }
                    "use" => dev.set_active_onboard_slot(b.slot)?,
                    "delete" => {
                        actions::delete_onboard_slot(dev, &mut store, b.slot)?;
                    }
                    other => return Err(Error::InvalidArg(format!("unknown slot action '{other}'"))),
                }
                Ok(buttons_json(dev, &mut store, true))
            }
            "/api/macros" => macros_json(dev),
            "/api/firmware" => {
                use secbird_core::firmware::{check, Status};
                let connected: Vec<u16> = engine.devices().iter().map(|d| d.model).collect();
                Ok(match check(dev, &connected)? {
                    Status::UpToDate { current } => json!({ "current": current, "state": "current" }),
                    Status::NoneListed { current } => json!({ "current": current, "state": "none" }),
                    Status::Update { current, latest } => json!({
                        "current": current, "state": "update", "version": latest.version,
                        "url": latest.url, "guide": latest.guide,
                    }),
                })
            }
            "/api/macro" => {
                match b.action.as_str() {
                    "new" => {
                        let script: secbird_core::macros::Script = b.script.parse()?;
                        dev.create_macro(&b.name, &script.0)?;
                    }
                    "delete" => {
                        // A button still playing this macro would silently do nothing.
                        let used: Vec<String> = store
                            .for_device(dev)
                            .profiles
                            .iter()
                            .filter(|(_, p)| p.buttons.values().any(|a| macro_of(a) == Some(b.macro_id)))
                            .map(|(name, _)| name.clone())
                            .collect();
                        if !used.is_empty() {
                            return Err(Error::InvalidArg(format!(
                                "a button in {} plays this macro; change that button first",
                                used.join(", ")
                            )));
                        }
                        dev.delete_macro(b.macro_id)?;
                    }
                    other => return Err(Error::InvalidArg(format!("unknown action '{other}'"))),
                }
                macros_json(dev)
            }
            "/api/button" => {
                let layer = match b.layer.as_str() {
                    "hypershift" => secbird_core::buttons::Layer::HyperShift,
                    _ => secbird_core::buttons::Layer::Normal,
                };
                let action = match b.assign.trim() {
                    "" => None,
                    text => Some(text.parse()?),
                };
                actions::set_button(dev, &mut store, &b.button, layer, action)?;
                Ok(buttons_json(dev, &mut store, false))
            }
            "/api/profile" => {
                let profiles = store.for_device(dev);
                match b.action.as_str() {
                    "new" => profiles.create(b.name.trim())?,
                    "delete" => profiles.delete(&b.name)?,
                    "use" => profiles.switch(&b.name)?,
                    "apps" => profiles.set_apps(&b.name, &b.apps)?,
                    other => return Err(Error::InvalidArg(format!("unknown action '{other}'"))),
                }
                let switched = b.action == "use";
                let profiles = profiles.clone();
                store.save()?;
                let failures: Vec<String> = if switched {
                    engine
                        .apply_profile(&profiles, &profiles.active, dev)
                        .into_iter()
                        .filter_map(|a| a.result.err().map(|e| format!("{}: {e}", a.setting)))
                        .collect()
                } else {
                    Vec::new()
                };
                Ok(json!({ "device": device_json(dev), "failures": failures }))
            }
            _ => Err(Error::NotFound(path.to_string())),
        }
    };

    if path == "/api/find-light" {
        engine.pause_frames(b.light.is_some());
    }
    match attempt(engine) {
        Err(Error::Hid(_)) | Err(Error::NotFound(_)) | Err(Error::NoReply(_)) => {
            engine.rescan();
            crate::win::rescanned();
            attempt(engine)
        }
        other => other,
    }
}

/// One color, or one effect started together, on every zone of every connected device.
fn sync(engine: &mut Engine, color: &str, effect: &str) -> Result<Value, Error> {
    let mut store = Store::load(&config_dir().join("profiles.json"))?;
    let results = match effect.is_empty() {
        true => actions::sync_color(engine.devices(), &mut store, color.parse()?),
        false => actions::sync_effect(engine.devices(), &mut store, &effect.parse()?),
    };
    let zones = results.iter().filter(|r| r.result.is_ok()).count();
    let mut pids: Vec<&str> = results.iter().filter(|r| r.result.is_ok()).map(|r| r.key.as_str()).collect();
    pids.dedup();
    // Devices that can't show it at all (older lighting, or an effect the firmware doesn't
    // run) are named once; anything else is a real failure, per zone.
    let mut skipped: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for r in &results {
        match &r.result {
            Err(Error::Unsupported(_)) => {
                if !skipped.contains(&r.device) {
                    skipped.push(r.device.clone());
                }
            }
            Err(e) => failed.push(format!("{} {}: {e}", r.device, r.zone)),
            Ok(()) => {}
        }
    }
    Ok(json!({ "zones": zones, "devices": pids.len(), "skipped": skipped, "failed": failed, "state": state(engine) }))
}

/// The app's own settings, for the editor's Settings page.
fn settings_json(engine: &Engine) -> Value {
    let s = crate::settings::TraySettings::load();
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "repository": env!("CARGO_PKG_REPOSITORY"),
        "folder": config_dir().display().to_string(),
        "autostart": crate::settings::autostart_enabled(),
        "updates": !s.updates_off,
        "firmware_weekly": s.firmware_weekly,
        "popups": !s.popups_off,
        "battery_warning": !s.battery_warning_off,
        "battery_warning_at": s.low_battery(),
        "auto_switch": !s.auto_switch_off,
        "away_lights": s.away_lights.as_deref().unwrap_or(""),
        "sleep_lights_off": s.sleep_lights_off,
        "editor_language": s.editor_language(),
        "synapse": engine.synapse(),
    })
}

/// Settings page actions that are about the app, not one device. `None` for other paths.
fn app_post(engine: &mut Engine, path: &str, b: &Body) -> Option<Result<Value, Error>> {
    use crate::settings::{set_autostart, TraySettings};
    Some(match path {
        "/api/settings" => {
            let mut s = TraySettings::load();
            match b.key.as_str() {
                "autostart" => set_autostart(b.on),
                "updates" => s.updates_off = !b.on,
                "firmware_weekly" => s.firmware_weekly = b.on,
                "popups" => s.popups_off = !b.on,
                "battery_warning" => s.battery_warning_off = !b.on,
                "battery_warning_at" => {
                    let range = crate::settings::BATTERY_RANGE;
                    if !range.contains(&b.value) {
                        return Some(Err(Error::InvalidArg(format!(
                            "pick a battery warning level from {}% to {}%",
                            range.start(),
                            range.end()
                        ))));
                    }
                    s.battery_warning_at = Some(b.value);
                }
                "auto_switch" => s.auto_switch_off = !b.on,
                "sleep_lights_off" => s.sleep_lights_off = b.on,
                "editor_language" => {
                    let want = b.data.as_str().unwrap_or_default();
                    if !crate::settings::EDITOR_LANGUAGES.contains(&want) {
                        return Some(Err(Error::InvalidArg(format!("unknown editor language '{want}'"))));
                    }
                    s.editor_language = (want != "auto").then(|| want.to_string());
                }
                // `data`: "dim", "off", or "" to leave the lights as they are.
                "away_lights" => {
                    let want = b.data.as_str().unwrap_or_default();
                    if !want.is_empty() && !crate::settings::AWAY_LIGHTS.iter().any(|(name, _)| *name == want) {
                        return Some(Err(Error::InvalidArg(format!("unknown choice '{want}' for the lights when away"))));
                    }
                    s.away_lights = (!want.is_empty()).then(|| want.to_string());
                }
                other => return Some(Err(Error::InvalidArg(format!("unknown setting '{other}'")))),
            }
            s.save();
            Ok(settings_json(engine))
        }
        "/api/update-check" => secbird_core::update::check().map(|r| match r {
            Some(r) => json!({ "latest": r.version, "url": r.url, "installed": secbird_core::update::installed() }),
            None => json!({ "latest": null }),
        }),
        // The tray downloads, checks and installs it, and shows how it went; this tray and
        // this editor page close when the installer starts.
        "/api/update-install" => (|| {
            if !secbird_core::update::installed() {
                return Err(Error::Unsupported("this copy was unzipped, not installed, so it can't update itself; download the new version from the release page".into()));
            }
            let r = secbird_core::update::check()?.ok_or_else(|| Error::InvalidArg("you already have the latest version".into()))?;
            if !crate::win::request_update(r.clone()) {
                return Err(Error::Unsupported("the tray isn't running, so it can't update; start Secretarybird and try again".into()));
            }
            Ok(json!({ "version": r.version }))
        })(),
        "/api/import-synapse-db" => (|| {
            let dir = secbird_core::synapse_db::default_dir()
                .ok_or_else(|| Error::NotFound("Synapse 4's profiles on this PC (is Synapse 4 installed?)".into()))?;
            let db = secbird_core::Db::load(Some(&config_dir().join("devices.json"))).or_else(|_| secbird_core::Db::builtin())?;
            let found = secbird_core::synapse_db::read_profiles(&dir)?;
            let mut store = Store::load(&config_dir().join("profiles.json"))?;
            let (mut added, mut skipped, mut names) = (0, Vec::new(), Vec::new());
            for (product, bodies) in found {
                let r = secbird_core::synapse::import_profiles(product, None, &bodies, &db, &engine.all_keys());
                added += store.import(r.store);
                skipped.extend(r.skipped);
                names.push(r.device);
            }
            store.save()?;
            Ok(json!({ "added": added, "device": names.join(", "), "skipped": skipped, "state": state(engine) }))
        })(),
        "/api/import" => (|| {
            if secbird_core::synapse::is_export(&b.data) {
                let db = secbird_core::Db::load(Some(&config_dir().join("devices.json"))).or_else(|_| secbird_core::Db::builtin())?;
                let r = secbird_core::synapse::import(&b.data, &db, &engine.all_keys())?;
                let mut store = Store::load(&config_dir().join("profiles.json"))?;
                let added = store.import(r.store);
                store.save()?;
                return Ok(json!({ "added": added, "device": r.device, "skipped": r.skipped, "state": state(engine) }));
            }
            let incoming: Store = serde_json::from_value(b.data.clone())
                .map_err(|e| Error::InvalidArg(format!("not a Secretarybird export: {e}")))?;
            let mut store = Store::load(&config_dir().join("profiles.json"))?;
            let added = store.import_for(incoming, &engine.all_keys());
            store.save()?;
            Ok(json!({ "added": added, "state": state(engine) }))
        })(),
        "/api/open-folder" => {
            crate::settings::open_config_folder();
            Ok(json!({}))
        }
        "/api/report" => Ok(json!({ "text": engine.report_text() })),
        "/api/restore-all-buttons" => Ok(json!({ "results": engine.restore_buttons().into_iter().map(|(name, r)| match r {
            Ok(n) => json!({ "device": name, "restored": n }),
            Err(e) => json!({ "device": name, "error": e.to_string() }),
        }).collect::<Vec<_>>() })),
        _ => return None,
    })
}

fn state(engine: &Engine) -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "devices": engine.devices().iter().map(device_json).collect::<Vec<_>>(),
        "unsupported": engine.unsupported().iter().map(|u| json!({
            "pid": format!("{:04X}", u.pid), "name": u.name, "reason": u.reason,
        })).collect::<Vec<_>>(),
        "synapse": engine.synapse(),
        "list": engine.list_seq(),
    })
}

/// The macro id an action text plays (`macro:3@hold` -> 3).
fn macro_of(action: &str) -> Option<u16> {
    action.strip_prefix("macro:")?.split('@').next()?.parse().ok()
}

/// Every macro on the device with its steps as text, and the memory left.
fn macros_json(dev: &Device) -> Result<Value, Error> {
    use secbird_core::macros::Script;
    let storage = dev.macro_storage()?;
    let list: Vec<Value> = dev
        .macros()?
        .into_iter()
        .map(|m| {
            let steps = dev.macro_steps(m.id).map(|s| Script(s).to_string());
            json!({
                "id": m.id, "name": m.name, "size": m.size,
                "steps": steps.as_ref().ok(),
                "error": steps.err().map(|e| e.to_string()),
            })
        })
        .collect();
    Ok(json!({
        "macros": list,
        "free": storage.free_bytes, "max": storage.max_bytes, "recyclable": storage.recyclable_bytes,
    }))
}

fn sleep_json(dev: &Device) -> Value {
    match dev.sleep_timer() {
        Ok(Some(t)) => json!({ "minutes": t.minutes, "max": t.max_minutes, "auto": t.auto_sleep }),
        _ => Value::Null,
    }
}

fn device_json(dev: &Device) -> Value {
    // Headset settings are read once and then served from memory; anything else here
    // already costs a single round trip at most.
    let (audio, audio_errors) = dev.audio_cached();
    let thx = dev.has_thx();
    let (battery, wireless_status, charge_status) = if dev.pid == secbird_core::blackshark::PID {
        match dev.blackshark_status() {
            Ok(status) => (
                status.battery,
                Some(if status.connected { "connected" } else { "disconnected" }),
                status.charge.map(secbird_core::blackshark::ChargeState::as_str),
            ),
            Err(_) => (None, Some("unknown"), None),
        }
    } else {
        (dev.battery().ok().flatten(), None, None)
    };
    let spec = dev.spec.as_ref();
    let (profile_names, active) = Engine::profiles(dev);
    let all = Store::load(&config_dir().join("profiles.json")).ok().map(|mut s| s.for_device(dev).clone());
    let profile = all.as_ref().and_then(|p| serde_json::to_value(p.active()).ok()).unwrap_or(Value::Null);
    let lighting_control = all.as_ref().is_some_and(|p| !p.lighting_off);
    // Every profile's settings, so the editor can show them side by side.
    let profiles_data = all.and_then(|p| serde_json::to_value(p.profiles).ok()).unwrap_or(Value::Null);
    let dpi_range = spec.and_then(|s| s.dpi.as_ref());
    let polling_options: &[u32] = match spec.and_then(|s| s.polling) {
        Some(secbird_core::db::Polling::High) => &[125, 250, 500, 1000, 2000, 4000, 8000],
        _ => &[125, 500, 1000],
    };
    let kind = match spec.map(|s| s.kind) {
        Some(Kind::Mouse) => "mouse",
        Some(Kind::Keyboard) => "keyboard",
        Some(Kind::Headset) => "headset",
        Some(Kind::Mousepad) => "mousepad",
        Some(Kind::Keypad) => "keypad",
        Some(Kind::Laptop) => "laptop",
        Some(Kind::Accessory) => "accessory",
        None => "unknown",
    };
    json!({
        "id": dev.key(),
        "pid": format!("{:04X}", dev.model),
        "name": dev.name(),
        "kind": kind,
        "known": spec.is_some(),
        "lighting_control": lighting_control,
        "firmware": dev.firmware_version().ok(),
        // Read once at discovery; asking the device again costs a USB round trip per page load.
        "serial": (!dev.serial.is_empty()).then(|| dev.serial.clone()),
        // Some keyboards acknowledge DPI reads but return zero; only mice have DPI.
        // Keep probing unknown devices, as with polling and DPI stages.
        "dpi": spec
            .is_none_or(|s| s.kind == Kind::Mouse)
            .then(|| dev.dpi().ok())
            .flatten()
            .map(|(x, y)| json!({
                "x": x, "y": y,
                "min": dpi_range.map_or(100, |r| r.min),
                "max": dpi_range.map_or(20000, |r| r.max),
                "step": dpi_range.map_or(50, |r| r.step),
            })),
        // Mousepads and docks answer the polling question too, but have no polling rate to
        // set: only show it where the device list says there is one (or the model is unknown).
        "polling": spec
            .is_none_or(|s| s.polling.is_some())
            .then(|| dev.polling_rate().ok())
            .flatten()
            .map(|hz| json!({ "hz": hz, "options": polling_options })),
        "battery": battery,
        "wireless_status": wireless_status,
        "charge_status": charge_status,
        "stages": spec
            .is_none_or(|s| s.dpi.is_some())
            .then(|| dev.dpi_stages().ok())
            .flatten()
            .map(|s| json!({ "active": s.active, "list": s.stages, "max": secbird_core::commands::MAX_DPI_STAGES })),
        "sleep": sleep_json(dev),
        "dimming": dev.dimming().ok().flatten().map(|d| d.to_string()),
        // Blade laptops whose controller answers get the Performance section; the charge
        // limit only where it can be read back.
        "power": dev.power().ok().flatten().map(|p| p.to_string()),
        "charge_limit": dev.charge_limit().ok().flatten(),
        // Only keyboards that answer the read get the Gaming section.
        "game_mode": dev.game_mode().ok().flatten().map(|g| g.to_string()),
        // Only mice whose wheel answers get the Scroll wheel section.
        "scroll": dev.scroll_wheel().ok().flatten(),
        "macros": dev.macro_storage().is_ok(),
        "matrix": spec.and_then(|s| s.matrix).map(|m| json!({ "rows": m.rows, "cols": m.cols, "first": m.first })),
        "leds": spec.map(|s| s.leds.iter().map(|l| json!({ "name": l.name, "id": l.id })).collect::<Vec<_>>()).unwrap_or_default(),
        "unsupported_effects": spec.map(|s| s.unsupported_effects.as_slice()).unwrap_or_default(),
        "profiles": profile_names,
        "active": active,
        "profile": profile,
        "profilesData": profiles_data,
        "audio": audio,
        "audio_errors": audio_errors,
        "windows_mic": mic::state(dev),
        "auto_off_minutes": (dev.pid == secbird_core::blackshark::PID).then_some(secbird_core::blackshark::AUTO_OFF_MINUTES),
        "auto_off_custom": (dev.pid == secbird_core::blackshark::PID).then_some(secbird_core::blackshark::AUTO_OFF_CUSTOM),
        // THX headsets: the service's mode names and its 31 EQ bands.
        "eq_slots": thx.then(|| secbird_core::thx::MODES.map(|(label, _)| label)),
        "eq_bands": thx.then_some(secbird_core::thx::FREQUENCIES),
    })
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }
}
