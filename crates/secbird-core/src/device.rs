//! Discovery and request/reply transport over HID feature reports.

use crate::commands as cmd;
use crate::db::{is_razer, Db, DeviceSpec, Kind};
use crate::error::{Error, Result};
use crate::proto::{Command, Report, Status, REPORT_LEN};
use crate::transport::Transport;
use hidapi::HidApi;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::thread::sleep;

static TRACE: AtomicBool = AtomicBool::new(false);
static TRACE_ENV: OnceLock<bool> = OnceLock::new();

/// Log every Protocol 2.5 request and reply to stderr (serial replies are redacted).
/// Also enabled when `SECBIRD_TRACE` is set to a non-empty value other than `0`.
pub fn set_trace(enabled: bool) {
    TRACE.store(enabled, Ordering::Relaxed);
}

fn trace_enabled() -> bool {
    TRACE.load(Ordering::Relaxed)
        || *TRACE_ENV.get_or_init(|| {
            std::env::var("SECBIRD_TRACE").is_ok_and(|v| !v.is_empty() && v != "0")
        })
}

fn format_trace_reply(rep: &Report, note: &str) -> String {
    if rep.command() == cmd::SERIAL.get() {
        format!("[trace] <- Report[{:?} tx={:02X} cmd=00:82 <redacted>]{note}", rep.status(), rep.txid())
    } else {
        format!("[trace] <- {rep:?}{note}")
    }
}

fn trace_reply(rep: &Report, note: &str) {
    eprintln!("{}", format_trace_reply(rep, note));
}

/// Synapse retries reads up to 30 times (5 ms apart, see [`Transport::read_delay`]).
const READ_RETRIES: u32 = 30;

/// Writes to the device's flash (macros) take longer: Synapse waits at least 10 ms between
/// reads and retries 40 times. Allow up to about two seconds.
const FLASH_RETRIES: u32 = 200;

/// How many times [`Device::transact_echo`] sends a request before giving up.
const ECHO_SENDS: u32 = 3;

/// Transaction ids seen across Razer devices, tried in order when the database has none.
pub const TXID_CANDIDATES: [u8; 4] = [0x1F, 0x3F, 0xFF, 0x9F];

pub struct Device {
    transport: Box<dyn Transport>,
    pub pid: u16,
    /// The product this unit really is. Differs from `pid` when a dongle serves several
    /// paired devices: the dongle's USB id is the keyboard's, a mouse behind it keeps its own.
    pub model: u16,
    /// Serial number read during discovery; empty if the device reports none.
    pub serial: String,
    pub interface: i32,
    pub path: CString,
    pub txid: u8,
    pub spec: Option<DeviceSpec>,
    /// Headset settings read once, then served from memory until a write or rescan.
    /// The tray editor reloads device state on every focus and after every change;
    /// without this each reload costs ~20 HID round trips.
    pub(crate) audio_cache: RefCell<Option<(crate::headset::Settings, BTreeMap<String, String>)>>,
    /// Windows' THX service, where a headset's EQ lives in software (BlackShark V2 Pro 2020).
    pub(crate) thx: Option<Box<dyn crate::thx::Backend>>,
    /// Whether its keys are remapped in software ([`Device::software_keys`]), once asked.
    pub(crate) soft_keys: Cell<Option<bool>>,
}

impl Device {
    pub fn name(&self) -> String {
        match &self.spec {
            Some(s) => s.name.clone(),
            None => format!("Unknown Razer device {:04X}", self.pid),
        }
    }

    /// The feature report id commands go out under: 0 over USB, the declared one over
    /// Bluetooth (see [`crate::transport::NumberedReport`]).
    pub fn report_id(&self) -> u8 {
        self.transport.report_id()
    }

    /// A mouse dock is the docked mouse's receiver: every command reaches the mouse.
    /// Ask which mouse is paired and take its name, DPI range and lighting zones. Polling
    /// stays on the dock's `00:C0` command. If the answer is missing or isn't a mouse that
    /// pairs with the dock, keep the generic database entry.
    pub(crate) fn identify_docked_mouse(&mut self, db: &Db) {
        let dock = match self.pid {
            MOUSE_DOCK_PRO => "Mouse Dock Pro",
            MOUSE_DOCK_V2_PRO => "Mouse Dock V2 Pro",
            _ => return,
        };
        let Ok(reply) = self.get(cmd::WIRELESS_DEVICES, cmd::WIRELESS_DEVICES_SIZE, &[]) else { return };
        let Some(pid) = connected_mouse_pid(reply.args()).filter(|p| DOCK_PRO_MICE.contains(p)) else { return };
        let Some(mouse) = db.get(pid).filter(|s| s.kind == Kind::Mouse) else { return };
        if let Some(spec) = &mut self.spec {
            spec.name = format!("{} on {dock}", mouse.name.trim_end_matches(" (Wireless)"));
            spec.dpi = mouse.dpi.clone();
            spec.lighting = mouse.lighting;
            spec.leds = mouse.leds.clone();
            spec.unsupported_effects = mouse.unsupported_effects.clone();
            spec.onboard_profiles = mouse.onboard_profiles;
        }
    }

    /// A HyperPolling dongle is its paired mouse's receiver: ask which mouse it reports and
    /// label the device with that mouse, so the editor shows the mouse rather than the
    /// dongle. The dongle keeps its own transport, capabilities and profile key — the
    /// database entry for `00B3` describes the pair, and polling stays on the dongle's
    /// `00:C0` command. If the answer is missing or isn't a mouse, keep the generic entry.
    pub(crate) fn identify_hyperpolling_mouse(&mut self, db: &Db) {
        if self.pid != HYPERPOLLING_DONGLE {
            return;
        }
        let Ok(reply) = self.get(cmd::WIRELESS_DEVICES, cmd::WIRELESS_DEVICES_SIZE, &[]) else { return };
        let Some(pid) = connected_mouse_pid(reply.args()) else { return };
        let Some(mouse) = db.get(pid).filter(|s| s.kind == Kind::Mouse) else { return };
        if let Some(spec) = &mut self.spec {
            spec.name = format!("{} (via HyperPolling)", mouse.name.trim_end_matches(" (Wireless)"));
        }
    }

    /// Receivers answer for the device they pair with, so label the one they report.
    pub(crate) fn identify_receiver(&mut self, db: &Db) {
        self.identify_docked_mouse(db);
        self.identify_hyperpolling_mouse(db);
        self.add_dock_light();
    }

    /// A mouse dock's own light is one more zone beside the docked mouse's (#39).
    fn add_dock_light(&mut self) {
        if !self.is_mouse_dock() {
            return;
        }
        if let Some(spec) = self.spec.as_mut().filter(|s| !s.leds.iter().any(|l| l.id == DOCK_LED)) {
            spec.leds.push(crate::db::Led { name: "dock".into(), id: DOCK_LED });
        }
    }

    /// Whether `led` is a dock's own light, reached with [`DOCK_TXID`] and the newer
    /// lighting commands whatever the docked mouse uses.
    pub(crate) fn is_dock_led(&self, led: u8) -> bool {
        self.is_mouse_dock() && led == DOCK_LED
    }

    /// [`Device::transact`] for a lighting command to `led`, sent to the dock for its light.
    pub(crate) fn transact_led(&self, led: u8, command: Command, size: u8, args: &[u8]) -> Result<Report> {
        if self.is_dock_led(led) {
            self.transact_as(DOCK_TXID, command, size, args)
        } else {
            self.transact(command, size, args)
        }
    }

    /// Send one command and wait for its reply. `size` is the argument length the
    /// device expects for this command.
    pub fn transact(&self, command: Command, size: u8, args: &[u8]) -> Result<Report> {
        if crate::headset::is_headset(self.pid) || self.pid == crate::blackshark::PID {
            return Err(Error::Unsupported("this headset speaks HID audio reports, not Protocol 2.5".into()));
        }
        transact(self.transport.as_ref(), self.txid, command, size, args, READ_RETRIES, false, &[])
    }

    fn transact_echo_retries(
        &self,
        command: Command,
        size: u8,
        args: &[u8],
        echo: usize,
        retries: u32,
    ) -> Result<Report> {
        self.check_blackshark_protocol()?;
        let echo = &args[..echo.min(args.len())];
        let mut result = Err(Error::NoReply(command));
        for _ in 0..ECHO_SENDS {
            result = transact(self.transport.as_ref(), self.txid, command, size, args, retries, false, echo);
            if !matches!(result, Err(Error::NoReply(_))) {
                break;
            }
        }
        result
    }

    /// [`Device::transact`] that only takes a reply echoing `args[..echo]`. A dock, or
    /// Synapse talking to the same mouse, can hand back the reply to another request with
    /// the same command (seen on a Naga V3 Pro on a Mouse Dock Pro). Asks again if no
    /// reply fits.
    pub(crate) fn transact_echo(&self, command: Command, size: u8, args: &[u8], echo: usize) -> Result<Report> {
        self.transact_echo_retries(command, size, args, echo, READ_RETRIES)
    }

    /// [`Device::transact_echo`] for a GET.
    pub(crate) fn get_echo(&self, command: Command, size: u8, args: &[u8], echo: usize) -> Result<Report> {
        self.transact_echo(command.get(), size, args, echo)
    }

    /// Send one command without reading the reply: for streamed lighting frames, where the
    /// next frame replaces this one anyway. On the Basilisk V3 this reaches 111 frames a
    /// second with the device still answering after (RGB plan, phase 0).
    pub(crate) fn send_only(&self, command: Command, size: u8, args: &[u8]) -> Result<()> {
        self.send_only_as(self.txid, command, size, args)
    }

    /// [`Device::send_only`] with another transaction id (see [`DOCK_TXID`]).
    pub(crate) fn send_only_as(&self, txid: u8, command: Command, size: u8, args: &[u8]) -> Result<()> {
        self.check_blackshark_protocol()?;
        let req = Report::request(txid, command, size, args);
        let mut buf = [0u8; REPORT_LEN + 1];
        buf[1..].copy_from_slice(&req.0);
        self.transport.send_feature_report(&buf)
    }

    /// A read-only GET on a headset's own protocol ([`crate::headset`]).
    pub(crate) fn headset_query(&self, command: u8) -> Result<u8> {
        if !crate::headset::is_headset(self.pid) {
            return Err(Error::Unsupported("HID audio reports on this device".into()));
        }
        crate::headset::query(self.transport.as_ref(), command)
    }

    /// One headset request with arguments, answered by the headset.
    pub(crate) fn headset_transact(&self, command: u8, args: &[u8]) -> Result<Vec<u8>> {
        if !crate::headset::is_headset(self.pid) {
            return Err(Error::Unsupported("HID audio reports on this device".into()));
        }
        crate::headset::transact(self.transport.as_ref(), command, args)
    }

    /// [`Device::transact`] for commands that write flash and answer slowly.
    pub(crate) fn transact_slow(&self, command: Command, size: u8, args: &[u8]) -> Result<Report> {
        self.check_blackshark_protocol()?;
        transact(self.transport.as_ref(), self.txid, command, size, args, FLASH_RETRIES, false, &[])
    }

    /// [`Device::transact_slow`] that only takes a reply echoing `args[..echo]`.
    pub(crate) fn transact_slow_echo(&self, command: Command, size: u8, args: &[u8], echo: usize) -> Result<Report> {
        self.transact_echo_retries(command, size, args, echo, FLASH_RETRIES)
    }

    /// [`Device::transact`] with another transaction id (see [`DOCK_TXID`]).
    pub fn transact_as(&self, txid: u8, command: Command, size: u8, args: &[u8]) -> Result<Report> {
        self.check_blackshark_protocol()?;
        transact(self.transport.as_ref(), txid, command, size, args, READ_RETRIES, true, &[])
    }

    /// Whether this is a mouse dock, whose own settings take [`DOCK_TXID`].
    pub fn is_mouse_dock(&self) -> bool {
        matches!(self.pid, MOUSE_DOCK_PRO | MOUSE_DOCK_V2_PRO)
    }

    pub fn get(&self, command: Command, size: u8, args: &[u8]) -> Result<Report> {
        self.transact(command.get(), size, args)
    }

    fn is_wireless(&self) -> bool {
        self.spec.as_ref().is_some_and(|s| s.wireless)
    }

    /// Keyboards answer the DPI query with zeros; a mouse reports its sensitivity.
    fn looks_like_mouse(&self) -> bool {
        self.get(cmd::DPI, cmd::DPI_SIZE, &[0]).is_ok_and(|r| r.args().get(1..3).is_some_and(|x| x != [0, 0]))
    }

    fn check_blackshark_protocol(&self) -> Result<()> {
        if self.pid == crate::blackshark::PID {
            return Err(Error::Unsupported("this headset uses its own HID reports".into()));
        }
        Ok(())
    }

    /// Ask the BlackShark V2 Pro (2020) receiver for fresh radio and battery status.
    pub fn blackshark_status(&self) -> Result<crate::blackshark::Status> {
        if self.pid != crate::blackshark::PID {
            return Err(Error::Unsupported("BlackShark V2 Pro (2020) status".into()));
        }
        crate::blackshark::read(self.transport.as_ref())
    }

    pub(crate) fn blackshark_auto_off(&self) -> Result<i16> {
        crate::blackshark::auto_off_minutes(self.transport.as_ref())
    }

    pub(crate) fn set_blackshark_auto_off(&self, minutes: i16) -> Result<()> {
        self.audio_cache.borrow_mut().take();
        crate::blackshark::set_auto_off_minutes(self.transport.as_ref(), minutes)
    }

    pub(crate) fn blackshark_sidetone(&self) -> Result<i16> {
        crate::blackshark::sidetone_percent(self.transport.as_ref())
    }

    pub(crate) fn set_blackshark_sidetone(&self, percent: i16) -> Result<()> {
        self.audio_cache.borrow_mut().take();
        crate::blackshark::set_sidetone_percent(self.transport.as_ref(), percent)
    }

    /// Stable identity of this physical device: `PID:SERIAL`, or just `PID` when the
    /// device has no usable serial. Profiles are stored under this key, so two
    /// identical mice keep separate settings.
    pub fn key(&self) -> String {
        if self.serial.is_empty() {
            format!("{:04X}", self.model)
        } else {
            format!("{:04X}:{}", self.model, self.serial)
        }
    }
}

/// Serial from a GET serial reply: printable ASCII only; placeholders count as none.
fn parse_serial(args: &[u8]) -> String {
    let raw = &args[..(cmd::SERIAL_SIZE as usize).min(args.len())];
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let s: String = raw[..end].iter().map(|&b| b as char).collect::<String>().trim().to_string();
    let usable = !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && s.chars().any(|c| c != '0' && c != 'F' && c != 'f');
    if usable { s } else { String::new() }
}

pub(crate) const MOUSE_DOCK_PRO: u16 = 0x00A4;
/// Mouse Dock V2 Pro. Works like the Mouse Dock Pro (#61, #72).
pub(crate) const MOUSE_DOCK_V2_PRO: u16 = 0x00F1;

/// Transaction id that reaches a mouse dock itself rather than the docked mouse.
/// Synapse's dock class (`rzDevice25Linker`) sends `0xE0 | n`; not yet seen on hardware.
pub const DOCK_TXID: u8 = 0xFF;
/// The dock's own light (Synapse `DockedLED`, the dock's brightness region).
pub const DOCK_LED: u8 = 0x0F;

/// The HyperPolling wireless dongle. It answers for the mouse paired to it.
pub(crate) const HYPERPOLLING_DONGLE: u16 = 0x00B3;

/// Mice that pair with the Mouse Dock Pro (Synapse's `DualDongleCompatibleDevices.json`).
/// The V2 Pro is assumed to take the same ones (seen with 00E3 and 00E8).
const DOCK_PRO_MICE: [u16; 11] =
    [0x00A8, 0x00AB, 0x00B0, 0x00CD, 0x00D7, 0x00DB, 0x00DF, 0x00E3, 0x00E8, 0x00EA, 0xB00B];

/// The one connected mouse in a paired-mice reply. `None` if there is none, or more than one.
fn connected_mouse_pid(args: &[u8]) -> Option<u16> {
    let mut connected = connected_pids(args).into_iter();
    let pid = connected.next()?;
    connected.next().is_none().then_some(pid)
}

/// Product ids flagged connected in a paired-devices reply (`00:BF`): a count, then
/// `[connected, pid_hi, pid_lo]` per entry.
fn connected_pids(args: &[u8]) -> Vec<u16> {
    paired_entries(args).into_iter().filter_map(|(on, pid)| on.then_some(pid)).collect()
}

/// Every product id in a paired-devices reply, connected or not.
fn paired_pids(args: &[u8]) -> Vec<u16> {
    paired_entries(args).into_iter().map(|(_, pid)| pid).collect()
}

fn paired_entries(args: &[u8]) -> Vec<(bool, u16)> {
    let Some(&count) = args.first() else { return Vec::new() };
    let Some(entries) = args.get(1..1 + count as usize * 3) else { return Vec::new() };
    entries
        .as_chunks::<3>()
        .0
        .iter()
        .filter_map(|e| {
            let pid = u16::from_be_bytes([e[1], e[2]]);
            (pid != 0 && pid != 0xFFFF).then_some((e[0] == 1, pid))
        })
        .collect()
}

/// `exact`: only accept a reply carrying our txid. A dock forwards the docked mouse's
/// replies, which would otherwise pass for the dock's own. `echo`: only accept a reply
/// whose arguments start with these bytes.
#[allow(clippy::too_many_arguments)]
fn transact(
    hid: &dyn Transport,
    txid: u8,
    command: Command,
    size: u8,
    args: &[u8],
    retries: u32,
    exact: bool,
    echo: &[u8],
) -> Result<Report> {
    let req = Report::request(txid, command, size, args);
    let tracing = trace_enabled();
    if tracing {
        eprintln!("[trace] -> {req:?}");
    }
    let mut buf = [0u8; REPORT_LEN + 1]; // byte 0 is the HID report id (0)
    buf[1..].copy_from_slice(&req.0);
    hid.send_feature_report(&buf)?;

    for _ in 0..retries {
        sleep(hid.read_delay());
        let mut reply = [0u8; REPORT_LEN + 1];
        let n = hid.get_feature_report(&mut reply)?.min(reply.len());
        if n < REPORT_LEN {
            continue;
        }
        let mut body = [0u8; REPORT_LEN];
        body.copy_from_slice(&reply[n - REPORT_LEN..n]);
        let rep = Report(body);
        if rep.command() != command || (exact && rep.txid() != txid) {
            if tracing {
                trace_reply(&rep, " (ignored: command/txid mismatch)");
            }
            continue;
        }
        // The echo check only sorts out successful replies meant for another request. A
        // refusal ends the wait as it is: it need not repeat the arguments, and skipping it
        // would turn "not supported" into a slow "no reply" after every resend.
        let status = rep.status();
        if !rep.args().starts_with(echo) && matches!(status, Status::Success | Status::Busy | Status::New) {
            if tracing {
                trace_reply(&rep, " (ignored: echo mismatch)");
            }
            continue;
        }
        if tracing {
            trace_reply(&rep, "");
        }
        match status {
            Status::Success => return Ok(rep),
            Status::Busy | Status::New => continue,
            status => return Err(Error::Device { cmd: command, status }),
        }
    }
    if tracing {
        eprintln!("[trace] <- no reply for {command}");
    }
    Err(Error::NoReply(command))
}

/// A Razer HID interface seen during enumeration, before we know if it speaks Protocol 2.5.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub pid: u16,
    pub interface: i32,
    pub path: CString,
}

pub(crate) fn matches_control_collection(info: &hidapi::DeviceInfo) -> bool {
    match info.product_id() {
        crate::blackshark::PID => info.vendor_id() == crate::db::RAZER_VID
            && info.interface_number() == crate::blackshark::INTERFACE
            && info.usage_page() == 0xFF00 && info.usage() == 1,
        pid if crate::headset::is_headset(pid) => info.usage_page() == 0xFF14 && info.usage() == 1,
        _ => true,
    }
}

pub fn candidates(api: &HidApi) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = api
        .device_list()
        .filter(|d| is_razer(d.vendor_id(), d.product_id()))
        // Audio headsets only speak their own protocol, and only on the vendor collection.
        .filter(|d| matches_control_collection(d))
        .map(|d| Candidate {
            pid: d.product_id(),
            interface: d.interface_number(),
            path: d.path().to_owned(),
        })
        .collect();
    out.sort_by(|a, b| (a.pid, a.interface, &a.path).cmp(&(b.pid, b.interface, &b.path)));
    out.dedup_by(|a, b| a.path == b.path);
    out
}

/// Find every connected Razer device that answers Protocol 2.5, one handle per physical
/// device (several units of the same model are told apart by serial number).
///
/// Simulated devices named in `SECBIRD_SIM` (e.g. `mouse,keyboard`) are added at the end.
pub fn discover(api: &HidApi, db: &Db) -> Vec<Device> {
    let mut found = discover_hid(api, db);
    for dev in &mut found {
        dev.identify_receiver(db);
    }
    drop_empty_dongles(&mut found);
    found.extend(crate::sim::from_env());
    found
}

/// A dongle whose mouse is away answers for itself, so it would list the mouse a second
/// time when that mouse is connected elsewhere (e.g. to a Multi-Dongle). Drop it then.
fn drop_empty_dongles(found: &mut Vec<Device>) {
    let elsewhere: Vec<(u16, CString)> = found.iter().map(|d| (d.model, d.path.clone())).collect();
    found.retain(|d| {
        if !d.is_wireless() {
            return true;
        }
        let Ok(reply) = d.get(cmd::WIRELESS_DEVICES, cmd::WIRELESS_DEVICES_SIZE, &[]) else { return true };
        let (paired, connected) = (paired_pids(reply.args()), connected_pids(reply.args()));
        let empty = !paired.is_empty() && connected.is_empty();
        !(empty && paired.iter().any(|&p| elsewhere.iter().any(|(m, path)| *m == p && *path != d.path)))
    });
}

fn discover_hid(api: &HidApi, db: &Db) -> Vec<Device> {
    let all = candidates(api);
    let mut pids: Vec<u16> = all.iter().map(|c| c.pid).collect();
    pids.dedup();

    pids.into_iter()
        .filter_map(|pid| -> Option<Vec<Device>> {
            let spec = db.spec(pid);
            let mut ifaces: Vec<&Candidate> = all.iter().filter(|c| c.pid == pid).collect();
            // Known interface first; the rest still get a chance.
            if let Some(want) = spec.as_ref().and_then(|s| s.interface) {
                ifaces.sort_by_key(|c| c.interface != want);
            }
            let txids: Vec<u8> = match spec.as_ref().and_then(|s| s.txid) {
                Some(t) => std::iter::once(t).chain(TXID_CANDIDATES).collect(),
                None => TXID_CANDIDATES.to_vec(),
            };
            let mut iter = ifaces.into_iter();
            let first = iter.by_ref().find_map(|c| probe(api, c, &txids, spec.clone()))?;
            // More units of the same model answer on the same interface number.
            let mut units = vec![first];
            let rest: Vec<&Candidate> = iter.filter(|c| c.interface == units[0].interface).collect();
            for c in rest {
                if let Some(dev) = probe(api, c, &[units[0].txid], spec.clone()) {
                    if !dev.serial.is_empty() && units.iter().all(|u| u.serial != dev.serial) {
                        units.push(dev);
                    }
                }
            }
            add_paired_units(api, db, &mut units);
            Some(units)
        })
        .flatten()
        .collect()
}

/// A dongle with two connected devices answers for each on its own txid, e.g. a
/// keyboard and a mouse sharing a Multi-Dongle. Find the other units and give each its
/// real product, so a mouse isn't shown as the keyboard whose USB id the dongle carries.
pub(crate) fn add_paired_units(api: &HidApi, db: &Db, units: &mut Vec<Device>) {
    let first = &units[0];
    if !first.is_wireless() {
        return;
    }
    let Ok(reply) = first.get(cmd::WIRELESS_DEVICES, cmd::WIRELESS_DEVICES_SIZE, &[]) else { return };
    let paired = connected_pids(reply.args());
    let (path, pid, interface, txid) = (first.path.clone(), first.pid, first.interface, first.txid);
    if paired.len() >= 2 {
        for t in TXID_CANDIDATES.into_iter().filter(|&t| t != txid) {
            let Some(dev) = open_interface(api, &path, pid, interface, &[t], db.spec(pid)) else { continue };
            let exact = dev.transact_as(t, cmd::SERIAL.get(), cmd::SERIAL_SIZE, &[]).is_ok();
            if exact && !dev.serial.is_empty() && units.iter().all(|u| u.serial != dev.serial) {
                units.push(dev);
            }
        }
    }
    rename_mouse_units(units, &paired, db);
}

/// With the keyboard of a Multi-Dongle asleep only the mouse answers, and it is not the
/// dongle's product: give those units the mouse's own entry. Receivers that are a mouse's
/// own (docks, the HyperPolling dongle) keep their entry and profile key unless two or
/// more devices are connected.
pub(crate) fn rename_mouse_units(units: &mut [Device], connected: &[u16], db: &Db) {
    let Some(first) = units.first() else { return };
    let pid = first.pid;
    let mouse_receiver = first.spec.as_ref().is_some_and(|s| s.kind == Kind::Mouse);
    if connected.len() < 2 && mouse_receiver {
        return;
    }
    let mice: Vec<u16> =
        connected.iter().copied().filter(|&p| p != pid && db.get(p).is_some_and(|s| s.kind == Kind::Mouse)).collect();
    if let [mouse] = mice[..] {
        for dev in units.iter_mut().filter(|d| d.looks_like_mouse()) {
            dev.model = mouse;
            dev.spec = db.spec(mouse);
        }
    }
}

fn probe(api: &HidApi, c: &Candidate, txids: &[u8], spec: Option<DeviceSpec>) -> Option<Device> {
    open_interface(api, &c.path, c.pid, c.interface, txids, spec)
}

/// Open one HID interface and probe it. If it doesn't answer the USB way, try each
/// numbered feature report long enough for a Razer report (Bluetooth: #10, #51).
pub fn open_interface(
    api: &HidApi,
    path: &std::ffi::CStr,
    pid: u16,
    interface: i32,
    txids: &[u8],
    spec: Option<DeviceSpec>,
) -> Option<Device> {
    if pid == crate::blackshark::PID {
        api.device_list().find(|d| d.path() == path && d.product_id() == pid && matches_control_collection(d))?;
        if !crate::transport::feature_reports(api, path).contains(&(0xFF, crate::blackshark::REPORT_LEN - 1)) {
            return None;
        }
        let hid = api.open_path(path).ok()?;
        let dev = Device::open(Box::new(hid), pid, interface, path.to_owned(), &[], spec)?;
        return Some(Device { thx: crate::thx::for_headset(pid), ..dev });
    }
    let mut numbered: Vec<(u8, usize)> = crate::transport::feature_reports(api, path)
        .into_iter()
        .filter(|&(id, len)| id != 0 && len >= REPORT_LEN)
        .collect();
    numbered.sort_by_key(|&(_, len)| len != REPORT_LEN); // exactly 90 bytes first
    let hid = api.open_path(path).ok()?;
    if let Some(dev) = Device::open(Box::new(hid), pid, interface, path.to_owned(), txids, spec.clone()) {
        return Some(dev);
    }
    numbered.into_iter().find_map(|(id, len)| {
        let inner = api.open_path(path).ok()?;
        let transport = crate::transport::NumberedReport { inner, id, len };
        Device::open(Box::new(transport), pid, interface, path.to_owned(), txids, spec.clone())
    })
}

impl Device {
    /// Wrap a transport, keeping the first txid that answers a harmless GET (serial number).
    pub fn open(
        transport: Box<dyn Transport>,
        pid: u16,
        interface: i32,
        path: CString,
        txids: &[u8],
        spec: Option<DeviceSpec>,
    ) -> Option<Device> {
        // The receiver stays present while the headset is off. Read its radio status
        // when requested instead of dropping the device or probing it with Protocol 2.5.
        if pid == crate::blackshark::PID {
            return Some(Device { transport, pid, model: pid, serial: String::new(), interface, path, txid: 0, spec, audio_cache: RefCell::new(None), thx: None, soft_keys: Cell::new(None) });
        }
        if crate::headset::is_headset(pid) {
            // Headsets have no Protocol 2.5 serial; a battery read proves it answers, and
            // gives the device its key along the way.
            let dev = Device { transport, pid, model: pid, serial: String::new(), interface, path, txid: 0x60, spec, audio_cache: RefCell::new(None), thx: None, soft_keys: Cell::new(None) };
            dev.headset_query(crate::headset::BATTERY).ok()?;
            return Some(dev);
        }
        let (txid, reply) = txids.iter().copied().find_map(|t| {
            transact(transport.as_ref(), t, cmd::SERIAL.get(), cmd::SERIAL_SIZE, &[], READ_RETRIES, false, &[]).ok().map(|r| (t, r))
        })?;
        let serial = parse_serial(reply.args());
        Some(Device { transport, pid, model: pid, serial, interface, path, txid, spec, audio_cache: RefCell::new(None), thx: None, soft_keys: Cell::new(None) })
    }
}

/// Razer products that are plugged in but didn't answer Protocol 2.5 (e.g. Kraken
/// headsets), so the user sees them instead of wondering where they went.
pub fn unanswered(api: &HidApi, found: &[Device]) -> Vec<u16> {
    let mut pids: Vec<u16> = candidates(api).iter().map(|c| c.pid).filter(|p| !found.iter().any(|d| d.pid == *p || d.model == *p)).collect();
    pids.dedup();
    pids
}

#[cfg(test)]
mod tests {
    use super::{connected_mouse_pid, connected_pids, paired_pids, parse_serial};

    #[test]
    fn paired_mice_reply_needs_exactly_one_connected_mouse() {
        assert_eq!(connected_mouse_pid(&[2, 1, 0, 0xAB, 0, 0xFF, 0xFF]), Some(0x00AB));
        for args in [
            &[][..], &[0], &[2, 1, 0, 0xAB], &[255, 1, 0, 0xAB],
            &[1, 0, 0, 0xAB], &[1, 1, 0xFF, 0xFF], &[1, 1, 0, 0],
            &[2, 1, 0, 0xAB, 1, 0, 0xA8],
        ] {
            assert_eq!(connected_mouse_pid(args), None, "{args:?}");
        }
    }

    #[test]
    fn multi_dongle_lists_every_connected_device() {
        // Viper V3 Pro and DeathStalker V2 Pro both connected to one Multi-Dongle.
        assert_eq!(connected_pids(&[2, 1, 0, 0xC1, 1, 2, 0x90]), vec![0x00C1, 0x0290]);
        assert_eq!(connected_pids(&[2, 0, 0, 0xC1, 1, 2, 0x90]), vec![0x0290]);
        assert!(connected_pids(&[]).is_empty());
        // The Viper's own dongle with the mouse away: paired, not connected.
        assert!(connected_pids(&[2, 0, 0, 0xC1, 0, 0xFF, 0xFF]).is_empty());
        assert_eq!(paired_pids(&[2, 0, 0, 0xC1, 0, 0xFF, 0xFF]), vec![0x00C1]);
    }

    #[test]
    fn serials_are_cleaned() {
        assert_eq!(parse_serial(b"AB1234C56789012\0\0\0\0\0\0\0"), "AB1234C56789012");
        assert_eq!(parse_serial(b"  ABC123  \0"), "ABC123");
        assert_eq!(parse_serial(&[0u8; 22]), "");
        assert_eq!(parse_serial(b"000000000000\0"), "");
        assert_eq!(parse_serial(&[0xFF; 22]), "");
        assert_eq!(parse_serial(b"AB\x01CD\0"), "");
    }

    #[test]
    fn serial_trace_is_always_redacted() {
        use super::format_trace_reply;
        use crate::commands as cmd;
        use crate::proto::Report;

        for status in [0x01u8, 0x02, 0x03, 0x05] {
            let mut raw = [0u8; 90];
            raw[0] = status;
            raw[1] = 0x1F;
            raw[5] = cmd::SERIAL_SIZE;
            raw[6] = cmd::SERIAL.get().class;
            raw[7] = cmd::SERIAL.get().id;
            raw[8..23].copy_from_slice(b"SECRET123456789");
            let line = format_trace_reply(&Report(raw), "");
            assert!(line.contains("<redacted>"), "{line}");
            assert!(!line.contains("53 45 43"), "serial bytes leaked: {line}");
        }

        let mut other = [0u8; 90];
        other[0] = 0x02;
        other[1] = 0x1F;
        other[5] = 1;
        other[6] = cmd::ACTIVE_SLOT.get().class;
        other[7] = cmd::ACTIVE_SLOT.get().id;
        other[8] = 0x02;
        let line = format_trace_reply(&Report(other), "");
        assert!(!line.contains("<redacted>") && line.contains("05:84"), "{line}");
    }
}
