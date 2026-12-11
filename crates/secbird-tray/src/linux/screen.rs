//! The screen watcher of the Linux tray: tells the lighting engine when the screen goes dark
//! and when it is back, and when the session is locked.
//!
//! Screen-off comes from the Wayland idle notifier (`ext-idle-notify-v1`), using the timeouts
//! KDE itself uses (`powerdevilrc`). While the session is locked the locked timeout applies, so
//! a locked screen that is still on keeps its keyboard lit. The lock state comes from the
//! screensaver's D-Bus signal (`dbus-monitor`, package `dbus`). Without a Wayland idle notifier,
//! the screensaver signal alone decides. The timeouts are re-read every few seconds, so a change
//! in System Settings is picked up without a restart.

use secbird_app::engine::Engine;
use std::os::fd::AsRawFd;
use secbird_app::settings::TraySettings;
use secbird_core::{log, Error};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry::WlRegistry, wl_seat::WlSeat};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::{self, ExtIdleNotifierV1},
};

/// KDE's two screen-off timeouts in milliseconds: the normal one, and the one used while locked.
type Timeouts = (Option<u32>, Option<u32>);

/// What the watcher hears about.
enum Event {
    /// The session was locked (or the screensaver started) and then unlocked (or it stopped).
    Locked(bool),
    /// An idle timer fired (`idle`) or activity resumed; `locked` says which timer it was.
    Idle { locked: bool, idle: bool },
    /// The D-Bus monitor stopped, so lock changes are no longer seen until it is started again.
    DbusStopped,
    /// The Wayland idle thread stopped: screen-off detection is off until the timers restart.
    IdleStopped,
}

/// The screensaver's start and stop, as GNOME and KDE (and others) announce them.
const SCREENSAVER_RULES: [&str; 2] = [
    "type='signal',interface='org.freedesktop.ScreenSaver',member='ActiveChanged'",
    "type='signal',interface='org.gnome.ScreenSaver',member='ActiveChanged'",
];

/// How often the timeouts are read again.
const TIMEOUT_CHECK: Duration = Duration::from_secs(5);

/// Whether the watcher last reported the screen dark (the rescan uses it for new keyboards).
static DARK: AtomicBool = AtomicBool::new(false);

pub fn is_dark() -> bool {
    DARK.load(Ordering::Relaxed)
}

/// Watch the screen and the session on a thread of their own, telling `engine` when they change.
pub fn start(engine: Arc<Mutex<Engine>>) {
    let _ = std::thread::Builder::new().name("screen".into()).spawn(move || watch(engine));
}

fn watch(engine: Arc<Mutex<Engine>>) {
    let (tx, rx) = mpsc::channel();
    if let Err(e) = listen("--session", &SCREENSAVER_RULES, tx.clone(), Event::Locked) {
        log::append(&format!("screen: lock detection is off: {e}"));
    }

    let mut timeouts = read_timeouts();
    let mut idle_ctl = start_idle(tx.clone(), timeouts);
    let mut idle_normal = false;
    let mut idle_locked = false;
    let mut session_locked = false;
    let mut was_dark = false;
    let mut next_check = Instant::now() + TIMEOUT_CHECK;
    let mut dbus_retries = 0u32;

    loop {
        let wait = next_check.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(Event::Locked(on)) => {
                session_locked = on;
                with_engine(&engine, |e| {
                    if on {
                        if let Some(percent) = TraySettings::load().away_percent() {
                            e.lights_away(percent);
                        }
                    } else {
                        e.lights_back();
                    }
                });
            }
            Ok(Event::Idle { locked, idle }) => {
                log::diag(&format!(
                    "screen: idle timer {} {}",
                    if locked { "locked" } else { "normal" },
                    if idle { "fired" } else { "resumed" }
                ));
                if locked {
                    idle_locked = idle;
                } else {
                    idle_normal = idle;
                }
            }
            Ok(Event::DbusStopped) => {
                // Tried a few times, then left alone: a desktop without a session bus would
                // otherwise fill the log.
                dbus_retries += 1;
                if dbus_retries <= 3 {
                    log::append("screen: the desktop's lock signals stopped; trying again in a few seconds");
                    std::thread::sleep(Duration::from_secs(5));
                    if let Err(e) = listen("--session", &SCREENSAVER_RULES, tx.clone(), Event::Locked) {
                        log::append(&format!("screen: lock detection is off: {e}"));
                    }
                } else {
                    log::append("screen: lock detection is off; the desktop's lock signals keep stopping");
                }
            }
            Ok(Event::IdleStopped) => {
                log::append("screen: screen-off detection stopped; it starts again when the timeouts change");
                idle_ctl = None;
                idle_normal = false;
                idle_locked = false;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        if Instant::now() >= next_check {
            next_check = Instant::now() + TIMEOUT_CHECK;
            // A change in System Settings must not wait for a restart.
            let now = read_timeouts();
            if now != timeouts {
                log::diag(&format!("screen: KDE screen-off timeouts changed to {now:?} ms (was {timeouts:?})"));
                timeouts = now;
                // The timers restart with the new values, and a timer that is still idle
                // reports again, so the idle state starts over.
                idle_normal = false;
                idle_locked = false;
                let sent = idle_ctl.as_ref().is_some_and(|ctl| ctl.send(now).is_ok());
                if !sent {
                    idle_ctl = start_idle(tx.clone(), now);
                }
            }
        }

        let dark = dark_state(idle_ctl.is_some(), idle_normal, idle_locked, session_locked);
        if dark != was_dark {
            was_dark = dark;
            DARK.store(dark, Ordering::Relaxed);
            log::diag(if dark { "screen: screen dark" } else { "screen: screen back" });
            // Read on every change, so the diagnostics switch takes effect without a restart.
            log::set_diagnostics(log::saved_diagnostics());
            with_engine(&engine, |e| e.set_screen_dark(dark));
        }
    }
}

fn with_engine(engine: &Arc<Mutex<Engine>>, f: impl FnOnce(&mut Engine)) {
    let mut guard = engine.lock().unwrap_or_else(|p| p.into_inner());
    f(&mut guard);
}

/// Dark when the idle timer for the current lock state has fired. Without Wayland timers, the
/// screensaver's signal alone decides (it is the lock).
fn dark_state(idle_timers: bool, idle_normal: bool, idle_locked: bool, session_locked: bool) -> bool {
    if idle_timers {
        (idle_normal && !session_locked) || (idle_locked && session_locked)
    } else {
        session_locked
    }
}

/// Start the Wayland idle timers if the timeouts allow it, logging why not.
fn start_idle(tx: Sender<Event>, timeouts: Timeouts) -> Option<Sender<Timeouts>> {
    if timeouts.0.is_none() && timeouts.1.is_none() {
        log::append("screen: KDE has no screen-off timeout set; using the screensaver signal only");
        return None;
    }
    match start_idle_watch(tx, timeouts) {
        Ok(ctl) => {
            log::append(&format!("screen: screen-off timers started, normal {:?} ms, locked {:?} ms", timeouts.0, timeouts.1));
            Some(ctl)
        }
        Err(e) => {
            log::append(&format!("screen: no Wayland idle timers ({e}); using the screensaver signal only"));
            None
        }
    }
}

/// KDE's screen-off timeouts, read from `~/.config/powerdevilrc`.
fn read_timeouts() -> Timeouts {
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    let text = std::fs::read_to_string(dir.join("powerdevilrc")).unwrap_or_default();
    parse_timeouts(&text)
}

/// The two screen-off timeouts in a `powerdevilrc` text, in milliseconds. The first matching
/// key wins.
fn parse_timeouts(text: &str) -> Timeouts {
    let read = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('=')?.trim().parse::<i64>().ok())
    };
    let to_ms = |secs: Option<i64>| secs.filter(|s| *s > 0).map(|s| (s * 1000) as u32);
    (
        to_ms(read("TurnOffDisplayIdleTimeoutSec")),
        to_ms(read("TurnOffDisplayIdleTimeoutWhenLockedSec")),
    )
}

/// Shared state for the Wayland side: where the idle events go.
struct IdleState {
    tx: Sender<Event>,
}

impl Dispatch<WlRegistry, GlobalListContents> for IdleState {
    fn event(_: &mut Self, _: &WlRegistry, _: wayland_client::protocol::wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlSeat, ()> for IdleState {
    fn event(_: &mut Self, _: &WlSeat, _: wayland_client::protocol::wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ExtIdleNotifierV1, ()> for IdleState {
    fn event(_: &mut Self, _: &ExtIdleNotifierV1, _: ext_idle_notifier_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

/// One idle timer. The data says whether it is the locked timer.
impl Dispatch<ExtIdleNotificationV1, bool> for IdleState {
    fn event(state: &mut Self, _: &ExtIdleNotificationV1, event: ext_idle_notification_v1::Event, locked: &bool, _: &Connection, _: &QueueHandle<Self>) {
        match event {
            ext_idle_notification_v1::Event::Idled => {
                let _ = state.tx.send(Event::Idle { locked: *locked, idle: true });
            }
            ext_idle_notification_v1::Event::Resumed => {
                let _ = state.tx.send(Event::Idle { locked: *locked, idle: false });
            }
            _ => {}
        }
    }
}

/// Replace the idle timers with ones for `timeouts`.
fn set_timers(
    timers: &mut Vec<ExtIdleNotificationV1>,
    notifier: &ExtIdleNotifierV1,
    seat: &WlSeat,
    qh: &QueueHandle<IdleState>,
    timeouts: Timeouts,
) {
    for timer in timers.drain(..) {
        timer.destroy();
    }
    for (ms, is_locked) in [(timeouts.0, false), (timeouts.1, true)] {
        if let Some(ms) = ms {
            timers.push(notifier.get_idle_notification(ms, seat, qh, is_locked));
        }
    }
}

/// Connect to the Wayland display and set up the screen-off timers. A thread reads the
/// compositor's events and sends idle changes to the watcher. Returns the channel that
/// replaces the timers when the timeouts change.
fn start_idle_watch(tx: Sender<Event>, timeouts: Timeouts) -> Result<Sender<Timeouts>, String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<IdleState>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let notifier: ExtIdleNotifierV1 = globals
        .bind(&qh, 1..=1, ())
        .map_err(|_| "the compositor has no ext-idle-notify-v1".to_string())?;
    let seat: WlSeat = globals.bind(&qh, 1..=9, ()).map_err(|_| "no seat".to_string())?;

    let mut timers = Vec::new();
    set_timers(&mut timers, &notifier, &seat, &qh, timeouts);
    let (ctl_tx, ctl_rx) = mpsc::channel::<Timeouts>();
    let mut state = IdleState { tx: tx.clone() };
    let fd = conn.backend().poll_fd().as_raw_fd();

    std::thread::spawn(move || {
        // The connection and the objects stay alive for as long as this loop runs.
        let _keep = (conn, notifier, seat);
        let stop = |why: String| {
            log::append(&format!("screen: Wayland idle thread stopped: {why}"));
            let _ = tx.send(Event::IdleStopped);
        };
        loop {
            while let Ok(new) = ctl_rx.try_recv() {
                set_timers(&mut timers, &_keep.1, &_keep.2, &qh, new);
            }
            if let Err(e) = queue.flush() {
                return stop(e.to_string());
            }
            if let Err(e) = queue.dispatch_pending(&mut state) {
                return stop(e.to_string());
            }
            // Wait up to half a second for the compositor, then look for timer changes again.
            if let Some(guard) = queue.prepare_read() {
                let mut pollfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                let ready = unsafe { libc::poll(&mut pollfd, 1, 500) };
                if ready > 0 {
                    if let Err(e) = guard.read() {
                        return stop(e.to_string());
                    }
                } else {
                    drop(guard);
                }
            }
        }
    });
    Ok(ctl_tx)
}

/// Start `dbus-monitor` for one bus and forward each matching signal's boolean as an event.
fn listen(bus: &str, rules: &[&str], tx: Sender<Event>, make: fn(bool) -> Event) -> Result<(), Error> {
    let mut child = Command::new("dbus-monitor")
        .arg(bus)
        .args(rules)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Error::Unsupported(format!("the tray needs dbus-monitor (package dbus): {e}")))?;
    let out = child.stdout.take().ok_or_else(|| Error::System("dbus-monitor has no output".into()))?;
    std::thread::spawn(move || {
        // A signal is a header line naming the member, then a line with its argument: `boolean true`.
        let mut expecting = false;
        for line in BufReader::new(out).lines().map_while(std::result::Result::ok) {
            if line.contains("member=ActiveChanged") {
                expecting = true;
            } else if expecting {
                if let Some(value) = line.trim().strip_prefix("boolean ") {
                    expecting = false;
                    if tx.send(make(value == "true")).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = child.wait();
        let _ = tx.send(Event::DbusStopped);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{dark_state, parse_timeouts};

    #[test]
    fn reads_kde_screen_off_timeouts() {
        // The lines KDE wrote on the test laptop (the normal timeout was set to 30 s for testing).
        let text = "[Migration]\nDimDisplayIdleTimeoutSec=-1\nDimDisplayWhenIdle=false\nTurnOffDisplayIdleTimeoutSec=30\nTurnOffDisplayIdleTimeoutWhenLockedSec=300\n";
        assert_eq!(parse_timeouts(text), (Some(30_000), Some(300_000)));
    }

    #[test]
    fn off_or_missing_timeouts_are_none() {
        assert_eq!(parse_timeouts("TurnOffDisplayIdleTimeoutSec=-1\n"), (None, None));
        assert_eq!(parse_timeouts(""), (None, None));
    }

    #[test]
    fn dark_follows_the_timer_for_the_lock_state() {
        // Unlocked: only the normal timer counts. Locked: only the locked timer counts.
        assert!(dark_state(true, true, false, false));
        assert!(!dark_state(true, false, true, false));
        assert!(dark_state(true, false, true, true));
        assert!(!dark_state(true, true, false, true));
        // Without timers, the lock alone decides.
        assert!(dark_state(false, false, false, true));
        assert!(!dark_state(false, true, true, false));
    }
}

