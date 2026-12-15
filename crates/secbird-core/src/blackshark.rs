//! BlackShark V2 Pro (2020) wireless receiver. It uses feature report FF on
//! FF00:0001, separate from both Protocol 2.5 and newer headsets.

use crate::error::{Error, Result};
use crate::transport::Transport;
use std::time::Duration;

pub const PID: u16 = 0x0528;
pub(crate) const INTERFACE: i32 = 3;
pub(crate) const REPORT_LEN: usize = 64;
pub const AUTO_OFF_MINUTES: &[i16] = &[0, 15, 30, 60];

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

fn read_auto_off(transport: &dyn Transport) -> Result<AutoOff> {
    let mut request = [0; REPORT_LEN];
    request[..AUTO_OFF_GET.len()].copy_from_slice(&AUTO_OFF_GET);
    transport.send_feature_report(&request)?;
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(110));
        let mut reply = [0; REPORT_LEN];
        reply[0] = AUTO_OFF_GET[0];
        if transport.get_feature_report(&mut reply)? == REPORT_LEN
            && reply.starts_with(&AUTO_OFF_REPLY) && reply[9] <= 1
        {
            return Ok(AutoOff { enabled: reply[9] == 1, seconds: u16::from_le_bytes([reply[10], reply[11]]) });
        }
    }
    Err(Error::System("no valid BlackShark automatic power-off reply".into()))
}

pub(crate) fn auto_off_minutes(transport: &dyn Transport) -> Result<i16> {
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
    if !AUTO_OFF_MINUTES.contains(&minutes) {
        return Err(Error::InvalidArg("BlackShark automatic power-off needs 0, 15, 30 or 60 minutes".into()));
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
        stale = reply.starts_with(&STALE);
    }
    if stale {
        return Ok(Status { connected: false, battery: None, charge: None });
    }
    Err(Error::System("no valid BlackShark battery status reply".into()))
}
