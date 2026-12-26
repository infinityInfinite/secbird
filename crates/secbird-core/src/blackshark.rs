//! BlackShark V2 Pro (2020) wireless receiver. It uses feature report FF on
//! FF00:0001, separate from both Protocol 2.5 and newer headsets.

use crate::error::{Error, Result};
use crate::transport::Transport;
use std::time::Duration;

pub const PID: u16 = 0x0528;
pub(crate) const INTERFACE: i32 = 3;
pub(crate) const REPORT_LEN: usize = 64;
/// The times Synapse offers. The register holds seconds, so other times are accepted
/// too, within [`AUTO_OFF_CUSTOM`]; every write is read back.
pub const AUTO_OFF_MINUTES: &[i16] = &[0, 15, 30, 60];
/// Shortest and longest custom time, in minutes.
pub const AUTO_OFF_CUSTOM: (i16, i16) = (5, 240);

// Synapse capture: https://github.com/openrazer/openrazer/issues/1280#issuecomment-1094116217
// Verified on 1532:0528 under Windows using only this GET.
const QUERY: [u8; 9] = [0xFF, 0x0A, 0x00, 0xFD, 0x04, 0x12, 0xF1, 0x02, 0x05];
const FRESH: [u8; 9] = [0xFF, 0x0F, 0x05, 0xFE, 0x12, 0x04, 0x1F, 0x08, 0x05];
const STALE: [u8; 9] = [0xFF, 0x01, 0x00, 0xFE, 0x12, 0x04, 0x1F, 0x08, 0x05];

// Synapse capture on 1532:0528 (Windows 11): register 41 returns an enable
// byte and a little-endian timeout in seconds. Synapse preserves the timeout
// when disabling the timer. Read and write verified without Synapse, including
// a 15-minute idle shutdown on the physical headset.
const AUTO_OFF_GET: [u8; 9] = [0xFF, 0x0A, 0x00, 0xFD, 0x04, 0x12, 0xF1, 0x02, 0x41];
const AUTO_OFF_SET: [u8; 9] = [0xFF, 0x0A, 0x00, 0xFF, 0x04, 0x12, 0xF1, 0x05, 0x41];
const AUTO_OFF_REPLY: [u8; 9] = [0xFF, 0x0C, 0x05, 0xFE, 0x12, 0x04, 0x1F, 0x05, 0x41];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AutoOff {
    enabled: bool,
    seconds: u16,
}

/// The receiver keeps one answer for every program talking to it, so two asking at the same
/// moment can read each other's. Each exchange waits its turn on a lock file next to the
/// settings, for up to 3 s so that a stuck program can't block the others for good.
fn alone() -> Option<std::fs::File> {
    if cfg!(test) {
        return None;
    }
    let path = crate::config_dir().join("receiver.lock");
    let file = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(path).ok()?;
    for _ in 0..300 {
        // Anything but "held by another program" (no locks on this disk): go on without one.
        let Err(std::fs::TryLockError::WouldBlock) = file.try_lock() else { break };
        std::thread::sleep(Duration::from_millis(10));
    }
    Some(file)
}

/// Switched off, the receiver repeats its last answer, whichever it was, with byte 1 = 01.
fn repeats_old_answer(reply: &[u8; REPORT_LEN]) -> bool {
    reply[..4] == STALE[..4]
}

fn read_auto_off(transport: &dyn Transport) -> Result<AutoOff> {
    let mut request = [0; REPORT_LEN];
    request[..AUTO_OFF_GET.len()].copy_from_slice(&AUTO_OFF_GET);
    transport.send_feature_report(&request)?;
    let mut off = false;
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(110));
        let mut reply = [0; REPORT_LEN];
        reply[0] = AUTO_OFF_GET[0];
        if transport.get_feature_report(&mut reply)? == REPORT_LEN
            && reply.starts_with(&AUTO_OFF_REPLY) && reply[9] <= 1
        {
            return Ok(AutoOff { enabled: reply[9] == 1, seconds: u16::from_le_bytes([reply[10], reply[11]]) });
        }
        off = repeats_old_answer(&reply);
    }
    Err(if off { Error::HeadsetOff } else { Error::System("no valid BlackShark automatic power-off reply".into()) })
}

pub(crate) fn auto_off_minutes(transport: &dyn Transport) -> Result<i16> {
    let _alone = alone();
    let timer = read_auto_off(transport)?;
    if !timer.enabled {
        return Ok(0);
    }
    if timer.seconds == 0 || !timer.seconds.is_multiple_of(60) {
        return Err(Error::Unsupported("unexpected BlackShark automatic power-off interval".into()));
    }
    Ok((timer.seconds / 60) as i16)
}

pub(crate) fn set_auto_off_minutes(transport: &dyn Transport, minutes: i16) -> Result<()> {
    let _alone = alone();
    let (min, max) = AUTO_OFF_CUSTOM;
    if minutes != 0 && !(min..=max).contains(&minutes) {
        return Err(Error::InvalidArg(format!("BlackShark automatic power-off needs 0 (never) or {min} to {max} minutes")));
    }
    let current = read_auto_off(transport)?;
    let wanted = AutoOff {
        enabled: minutes != 0,
        seconds: if minutes == 0 { current.seconds } else { minutes as u16 * 60 },
    };
    if current == wanted {
        return Ok(());
    }

    let mut request = [0; REPORT_LEN];
    request[..AUTO_OFF_SET.len()].copy_from_slice(&AUTO_OFF_SET);
    request[9] = u8::from(wanted.enabled);
    request[10..12].copy_from_slice(&wanted.seconds.to_le_bytes());
    transport.send_feature_report(&request)?;
    std::thread::sleep(Duration::from_millis(110));
    for _ in 0..3 {
        if read_auto_off(transport)? == wanted {
            return Ok(());
        }
    }
    Err(Error::Verify("the BlackShark did not confirm the requested automatic power-off setting".into()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub connected: bool,
    pub battery: Option<u8>,
    pub charge: Option<ChargeState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChargeState {
    Discharging,
    Charging,
    Full,
}

impl ChargeState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discharging => "discharging",
            Self::Charging => "charging",
            Self::Full => "fully charged",
        }
    }
}

pub(crate) fn read(transport: &dyn Transport) -> Result<Status> {
    let _alone = alone();
    let mut request = [0; REPORT_LEN];
    request[..QUERY.len()].copy_from_slice(&QUERY);
    transport.send_feature_report(&request)?;

    let mut stale = false;
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(100));
        let mut reply = [0; REPORT_LEN];
        reply[0] = QUERY[0];
        if transport.get_feature_report(&mut reply)? != REPORT_LEN {
            continue;
        }
        // The receiver can return an earlier payload while waiting for the headset.
        // On active charging (09), the reported percentage is unreliable.
        // https://github.com/HeyOkay/HaloBattery/blob/main/providers/blackshark2020.py
        if reply.starts_with(&FRESH) {
            let connected = reply[12..14] != [0, 0];
            let charge = match (connected, reply[11]) {
                (true, 0x01..=0x03) => Some(ChargeState::Discharging),
                (true, 0x06) => Some(ChargeState::Full),
                (true, 0x09) => Some(ChargeState::Charging),
                _ => None,
            };
            let battery = (connected && charge != Some(ChargeState::Charging) && reply[14] <= 100).then_some(reply[14]);
            return Ok(Status { connected, battery, charge });
        }
        stale = repeats_old_answer(&reply);
    }
    if stale {
        return Ok(Status { connected: false, battery: None, charge: None });
    }
    Err(Error::System("no valid BlackShark battery status reply".into()))
}

// Sidetone (hearing your own microphone). Register layout from Synapse's Avnera
// headset code for 1532:0528 (OpenSynapse RazerAvnera65Protocol.cs,
// https://github.com/A1mAssist/OpenSynapse); GET, SET and read-back verified on a
// 1532:0528 receiver and headset (firmware 1.00.13, Windows 11, Synapse closed).
// The value is one signed byte, -64 (off) to -18 (loudest): 46 steps. Writes get no
// reply, so they are confirmed by reading the value again.
const SIDETONE_GET: [u8; 12] = [0xFF, 0x0A, 0x00, 0xFD, 0x04, 0x00, 0xF1, 0x05, 0x81, 0x60, 0xB4, 0x01];
const SIDETONE_SET: [u8; 11] = [0xFF, 0x0A, 0x00, 0xFF, 0x04, 0x0E, 0xF1, 0x05, 0x01, 0x04, 0x00];
const SIDETONE_REPLY: [u8; 8] = [0xFE, 0x00, 0x04, 0x1F, 0x05, 0x81, 0x60, 0xB4];
const SIDETONE_MIN: i16 = -64;
const SIDETONE_STEPS: i16 = 46;

/// Headset sidetone step (0..=46) to the percent the editor shows. Rounds so that
/// `percent_to_step(step_to_percent(s)) == s` for every step: a saved value is the one
/// read back, and re-applying it never writes again.
fn step_to_percent(step: i16) -> i16 {
    (step * 100 + SIDETONE_STEPS / 2) / SIDETONE_STEPS
}

fn percent_to_step(percent: i16) -> i16 {
    (percent * SIDETONE_STEPS + 50) / 100
}

fn read_sidetone_raw(transport: &dyn Transport) -> Result<i8> {
    let mut request = [0; REPORT_LEN];
    request[..SIDETONE_GET.len()].copy_from_slice(&SIDETONE_GET);
    transport.send_feature_report(&request)?;
    let mut off = false;
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(110));
        let mut reply = [0; REPORT_LEN];
        reply[0] = SIDETONE_GET[0];
        // A fresh answer has byte 1 = 0C; 01 is the receiver repeating an older one.
        if transport.get_feature_report(&mut reply)? == REPORT_LEN
            && reply[0] == 0xFF && reply[1] != 0x01 && reply[3..11] == SIDETONE_REPLY
        {
            let raw = reply[11] as i8;
            if !(SIDETONE_MIN..=SIDETONE_MIN + SIDETONE_STEPS).contains(&(raw as i16)) {
                return Err(Error::Unsupported("the headset reported a sidetone level outside its range".into()));
            }
            return Ok(raw);
        }
        off = repeats_old_answer(&reply);
    }
    Err(if off { Error::HeadsetOff } else { Error::System("the headset didn't answer the sidetone read".into()) })
}

/// Sidetone as 0..=100 percent; 0 is off.
pub(crate) fn sidetone_percent(transport: &dyn Transport) -> Result<i16> {
    let _alone = alone();
    Ok(step_to_percent(read_sidetone_raw(transport)? as i16 - SIDETONE_MIN))
}

pub(crate) fn set_sidetone_percent(transport: &dyn Transport, percent: i16) -> Result<()> {
    let _alone = alone();
    if !(0..=100).contains(&percent) {
        return Err(Error::InvalidArg("sidetone is a level from 0 (off) to 100".into()));
    }
    let raw = (SIDETONE_MIN + percent_to_step(percent)) as i8;
    if read_sidetone_raw(transport)? == raw {
        return Ok(());
    }
    let mut request = [0; REPORT_LEN];
    request[..SIDETONE_SET.len()].copy_from_slice(&SIDETONE_SET);
    request[SIDETONE_SET.len()] = raw as u8;
    transport.send_feature_report(&request)?;
    std::thread::sleep(Duration::from_millis(110));
    for _ in 0..3 {
        if read_sidetone_raw(transport)? == raw {
            return Ok(());
        }
    }
    Err(Error::Verify("the headset didn't confirm the new sidetone level".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidetone_percent_round_trips_every_headset_step() {
        assert_eq!((step_to_percent(0), step_to_percent(SIDETONE_STEPS)), (0, 100));
        assert_eq!((percent_to_step(0), percent_to_step(100)), (0, SIDETONE_STEPS));
        for step in 0..=SIDETONE_STEPS {
            assert_eq!(percent_to_step(step_to_percent(step)), step);
        }
        for percent in 0..=100 {
            assert!((0..=SIDETONE_STEPS).contains(&percent_to_step(percent)));
        }
        // Seen on hardware: -41 (0xD7) is Synapse's 50%.
        assert_eq!(SIDETONE_MIN + percent_to_step(50), -41);
    }

    #[test]
    fn a_switched_off_headset_repeating_a_sidetone_answer_reads_as_disconnected() {
        struct Off;
        impl Transport for Off {
            fn send_feature_report(&self, _: &[u8]) -> Result<()> {
                Ok(())
            }
            fn get_feature_report(&self, data: &mut [u8]) -> Result<usize> {
                // What a 0528 receiver answered to every request once its headset was off.
                data[..12].copy_from_slice(&[0xFF, 0x01, 0x00, 0xFE, 0x00, 0x04, 0x1F, 0x05, 0x81, 0x60, 0xB4, 0xC0]);
                Ok(data.len())
            }
        }
        assert_eq!(read(&Off).unwrap(), Status { connected: false, battery: None, charge: None });
        assert!(matches!(sidetone_percent(&Off), Err(Error::HeadsetOff)));
        assert!(matches!(auto_off_minutes(&Off), Err(Error::HeadsetOff)));
    }
}
