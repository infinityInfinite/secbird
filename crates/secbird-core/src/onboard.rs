//! Hardware on-board profile slots (class `05:*`, from Synapse 4's `obmEngine`).
//!
//! Mice with on-board memory keep up to 5 hardware profile slots (1-based). Out of the box
//! only slot 1 exists, so the mouse's underside profile button has nothing to cycle to until
//! additional slots are created with `05:02`. Each slot stores its own 250-byte metadata
//! header (GUID, UTF-8 name, owner, hash) via `05:08`/`05:88` and its own button assignments
//! via `02:0C` with `args[0] = slot`.

use crate::commands as cmd;
use crate::device::Device;
use crate::error::{Error, Result};
use crate::features::Rgb;
use serde::Serialize;

/// One on-board profile slot stored in the device's flash memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OnboardSlot {
    /// 1-based slot number (1..=5).
    pub id: u8,
    /// UTF-8 name from the slot's 250-byte header (empty if unnamed or unreadable).
    pub name: String,
    /// Whether this slot is currently active on the mouse.
    pub active: bool,
    /// Indicator LED color, when the device reports `05:8C`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

fn check_slot(slot: u8) -> Result<()> {
    if !(1..=cmd::MAX_ONBOARD_SLOTS).contains(&slot) {
        return Err(Error::InvalidArg(format!("on-board slot {slot}: use 1 to {}", cmd::MAX_ONBOARD_SLOTS)));
    }
    Ok(())
}

/// Write the 100-byte UTF-8 name slice (`16..116`) inside a 250-byte profile header,
/// leaving GUID (`0..16`), owner (`116..244`), and hash (`244..250`) untouched.
fn write_name(header: &mut [u8], name: &str) {
    header[16..116].fill(0);
    let mut end = name.len().min(99);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    header[16..16 + end].copy_from_slice(&name.as_bytes()[..end]);
}

/// 250-byte profile header: 16-byte GUID, 100-byte UTF-8 name, 128-byte owner, 6-byte hash
/// (matching Synapse 4's `obmEngine.setProfileNameStructure`).
fn encode_header(name: &str) -> Vec<u8> {
    let mut h = vec![0u8; cmd::PROFILE_HEADER_LEN];
    h[..16].copy_from_slice(&guid());
    write_name(&mut h, name);
    h
}

fn decode_name(header: &[u8]) -> String {
    if header.len() < 116 {
        return String::new();
    }
    let name = &header[16..116];
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    String::from_utf8_lossy(&name[..end]).trim().to_string()
}

fn guid() -> [u8; 16] {
    use std::hash::{BuildHasher, Hasher};
    let mut out = [0u8; 16];
    for (i, half) in out.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(i);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        half.copy_from_slice(&h.finish().to_le_bytes());
    }
    out
}

impl Device {
    /// Whether this model is opted in to multi-slot on-board profile management (`05:*`)
    /// via `onboard_profiles` in `devices.json`.
    pub fn supports_onboard_slots(&self) -> bool {
        self.spec.as_ref().is_some_and(|s| s.onboard_profiles > 0)
    }

    /// Maximum number of on-board profile slots from `devices.json` (default 5).
    /// When `05:81` answers with a valid capacity byte, [`Device::onboard_slot_list`]
    /// prefers the firmware's own capacity over this static fallback.
    pub fn max_onboard_slots(&self) -> u8 {
        match self.spec.as_ref().map(|s| s.onboard_profiles).unwrap_or(0) {
            0 => cmd::MAX_ONBOARD_SLOTS,
            n => n.min(cmd::MAX_ONBOARD_SLOTS),
        }
    }

    /// Active on-board profile slot (`05:84`), 1-based.
    pub fn active_onboard_slot(&self) -> Result<u8> {
        let r = self.get(cmd::ACTIVE_SLOT, cmd::PROFILE_SLOT_SIZE, &[])?;
        let slot = r.args()[0];
        if !(1..=cmd::MAX_ONBOARD_SLOTS).contains(&slot) {
            return Err(Error::Unsupported(format!("device reported out-of-range active on-board slot {slot}")));
        }
        Ok(slot)
    }

    /// Switch the active on-board profile slot (`05:04`).
    pub fn set_active_onboard_slot(&self, slot: u8) -> Result<()> {
        check_slot(slot)?;
        self.transact_slow(cmd::ACTIVE_SLOT, cmd::PROFILE_SLOT_SIZE, &[slot])?;
        Ok(())
    }

    /// Number of on-board profile slots currently created on the device (`05:80`).
    pub fn onboard_slot_count(&self) -> Result<u8> {
        let r = self.get(cmd::PROFILE_COUNT, cmd::PROFILE_COUNT_SIZE, &[])?;
        Ok(r.args()[0])
    }

    /// Read `05:81` and return `(capacity, sorted_slot_ids)`.
    /// Byte 0 of `05:81` is the firmware's slot table capacity (`05` on both Naga V3 Pro and
    /// Basilisk V3 even when fewer slots exist, while `05:80` returns the active slot count).
    /// Falls back to [`Device::max_onboard_slots`] if byte 0 is 0 or 1.
    pub fn onboard_slot_list(&self) -> Result<(u8, Vec<u8>)> {
        let r = self.get(cmd::PROFILE_IDS, cmd::PROFILE_IDS_SIZE, &[])?;
        let a = r.args();
        let raw_cap = a[0];
        let capacity = if (2..=cmd::MAX_ONBOARD_SLOTS).contains(&raw_cap) {
            raw_cap
        } else {
            self.max_onboard_slots()
        };
        let count = (raw_cap as usize).min(a.len().saturating_sub(1));
        let mut ids: Vec<u8> = a[1..1 + count]
            .iter()
            .copied()
            .filter(|&id| (1..=capacity).contains(&id))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        Ok((capacity, ids))
    }

    /// Sorted list of on-board profile slot ids currently created on the device (`05:81`).
    pub fn onboard_slot_ids(&self) -> Result<Vec<u8>> {
        self.onboard_slot_list().map(|(_, ids)| ids)
    }

    /// Read the first `len` bytes of the 250-byte profile header for `slot` (`05:88`) using
    /// echo-checked GETs on `[slot, offset_hi, offset_lo]` so a stale chunk from an earlier
    /// slot or offset is never decoded as this slot's name.
    fn read_profile_chunks(&self, slot: u8, len: usize) -> Result<Vec<u8>> {
        check_slot(slot)?;
        let target = len.min(cmd::PROFILE_HEADER_LEN);
        let mut out = Vec::with_capacity(target);
        while out.len() < target {
            let n = (target - out.len()).min(cmd::PROFILE_NAME_CHUNK);
            let [oh, ol] = (out.len() as u16).to_be_bytes();
            let r = self.get_echo(cmd::PROFILE_NAME, (n + 5) as u8, &[slot, oh, ol, 0, 0], 3)?;
            out.extend_from_slice(&r.args()[5..5 + n]);
        }
        Ok(out)
    }

    /// Read the full 250-byte profile header for `slot` (`05:88`).
    fn read_profile_header(&self, slot: u8) -> Result<Vec<u8>> {
        self.read_profile_chunks(slot, cmd::PROFILE_HEADER_LEN)
    }

    /// Read the name portion (`0..128`, covering bytes `16..116`) of `slot`'s profile header
    /// (`05:88`) and return its UTF-8 name.
    pub fn onboard_slot_name(&self, slot: u8) -> Result<String> {
        Ok(decode_name(&self.read_profile_chunks(slot, cmd::PROFILE_NAME_CHUNK * 2)?))
    }

    /// Write the 250-byte profile header for `slot` (`05:08`) with the given UTF-8 name.
    /// When the slot already has a readable header, preserves its GUID, owner and hash.
    /// Echo-matches `[slot, offset_hi, offset_lo]` on each chunk and waits briefly for the
    /// written name to read back so an immediate `slot list` doesn't see `(unnamed)`.
    pub fn set_onboard_slot_name(&self, slot: u8, name: &str) -> Result<()> {
        check_slot(slot)?;
        let trimmed = name.trim();
        let head = match self.read_profile_header(slot) {
            Ok(mut existing) if existing.len() == cmd::PROFILE_HEADER_LEN => {
                write_name(&mut existing, trimmed);
                existing
            }
            _ => encode_header(trimmed),
        };
        let expected = decode_name(&head);
        let [th, tl] = (cmd::PROFILE_HEADER_LEN as u16).to_be_bytes();
        for (i, chunk) in head.chunks(cmd::PROFILE_NAME_CHUNK).enumerate() {
            let [oh, ol] = ((i * cmd::PROFILE_NAME_CHUNK) as u16).to_be_bytes();
            let mut args = Vec::with_capacity(5 + chunk.len());
            args.extend_from_slice(&[slot, oh, ol, th, tl]);
            args.extend_from_slice(chunk);
            self.transact_slow_echo(cmd::PROFILE_NAME, args.len() as u8, &args, 3)?;
        }
        if !expected.is_empty() {
            // Some mice finish committing the 250-byte header to flash shortly after the last
            // chunk ACKs (seen on Basilisk V3); wait briefly until 05:88 returns the new name.
            for attempt in 0..4 {
                match self.onboard_slot_name(slot) {
                    Ok(got) if got == expected => break,
                    Err(Error::Device { status: crate::proto::Status::NotSupported, .. }) => break,
                    _ if attempt < 3 => std::thread::sleep(std::time::Duration::from_millis(25)),
                    _ => break,
                }
            }
        }
        Ok(())
    }

    /// Indicator LED color of on-board slot `slot` (`05:8C`).
    pub fn onboard_slot_color(&self, slot: u8) -> Result<Rgb> {
        check_slot(slot)?;
        let r = self.get_echo(cmd::PROFILE_COLOR, cmd::PROFILE_COLOR_SIZE, &[slot], 1)?;
        let a = r.args();
        Ok(Rgb(a[1], a[2], a[3]))
    }

    /// Set the indicator LED color of on-board slot `slot` (`05:0C`).
    pub fn set_onboard_slot_color(&self, slot: u8, color: Rgb) -> Result<()> {
        check_slot(slot)?;
        self.transact_slow(cmd::PROFILE_COLOR, cmd::PROFILE_COLOR_SIZE, &[slot, color.0, color.1, color.2])?;
        Ok(())
    }

    /// Every on-board profile slot currently on the device together with the firmware's
    /// reported slot capacity from `05:81`. Short-circuits `05:88` and `05:8C` probing on
    /// remaining slots if the firmware reports them unsupported or stops answering.
    pub fn onboard_slots_with_capacity(&self) -> Result<(u8, Vec<OnboardSlot>)> {
        let (capacity, ids) = self.onboard_slot_list()?;
        let fallback = ids.first().copied().unwrap_or(1);
        let active = self.active_onboard_slot().unwrap_or(fallback);
        let mut read_names = true;
        let mut read_colors = true;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let name = if read_names {
                match self.onboard_slot_name(id) {
                    Ok(n) => n,
                    Err(Error::NoReply(_) | Error::Device { status: crate::proto::Status::NotSupported, .. }) => {
                        read_names = false;
                        String::new()
                    }
                    Err(_) => String::new(),
                }
            } else {
                String::new()
            };
            let color = if read_colors {
                match self.onboard_slot_color(id) {
                    Ok(c) => Some(c.to_string()),
                    Err(_) => {
                        read_colors = false;
                        None
                    }
                }
            } else {
                None
            };
            out.push(OnboardSlot { id, name, active: id == active, color });
        }
        Ok((capacity, out))
    }

    /// Every on-board profile slot currently on the device, with its name and active state.
    pub fn onboard_slots(&self) -> Result<Vec<OnboardSlot>> {
        self.onboard_slots_with_capacity().map(|(_, slots)| slots)
    }

    /// Create a new on-board profile slot (`05:02`) and optionally write its name (`05:08`).
    pub fn create_onboard_slot(&self, slot: u8, name: Option<&str>) -> Result<()> {
        let max = self.onboard_slot_list().map_or_else(|_| self.max_onboard_slots(), |(cap, _)| cap);
        if !(1..=max).contains(&slot) {
            return Err(Error::InvalidArg(format!("on-board slot {slot}: use 1 to {max}")));
        }
        self.transact_slow(cmd::PROFILE_CREATE, cmd::PROFILE_SLOT_SIZE, &[slot])?;
        if let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) {
            // Some firmware builds don't store profile names; keep the created slot anyway.
            let _ = self.set_onboard_slot_name(slot, name);
        }
        Ok(())
    }

    /// Delete an on-board profile slot (`05:03`). Refuses to delete the last remaining slot.
    /// If `slot` is currently active, switches to another existing slot first.
    pub fn delete_onboard_slot(&self, slot: u8) -> Result<()> {
        let (max, ids) = self.onboard_slot_list()?;
        if !(1..=max).contains(&slot) {
            return Err(Error::InvalidArg(format!("on-board slot {slot}: use 1 to {max}")));
        }
        if !ids.contains(&slot) {
            return Err(Error::InvalidArg(format!("on-board slot {slot} doesn't exist on the device")));
        }
        if ids.len() <= 1 {
            return Err(Error::InvalidArg("cannot delete the last on-board profile slot".into()));
        }
        if self.active_onboard_slot().ok() == Some(slot) {
            if let Some(&fallback) = ids.iter().find(|&&id| id != slot) {
                self.set_active_onboard_slot(fallback)?;
            }
        }
        self.transact_slow(cmd::PROFILE_DELETE, cmd::PROFILE_SLOT_SIZE, &[slot])?;
        Ok(())
    }

    /// Reset an on-board profile slot to factory defaults (`05:0B`).
    pub fn reset_onboard_slot(&self, slot: u8) -> Result<()> {
        check_slot(slot)?;
        self.transact_slow(cmd::PROFILE_RESET, cmd::PROFILE_SLOT_SIZE, &[slot])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_header_round_trip() {
        let h = encode_header("MMO Raid");
        assert_eq!(h.len(), cmd::PROFILE_HEADER_LEN);
        assert_eq!(decode_name(&h), "MMO Raid");
    }

    #[test]
    fn long_utf8_name_truncates_on_char_boundary() {
        let long = "é".repeat(60); // 120 bytes > 99
        let h = encode_header(&long);
        let decoded = decode_name(&h);
        assert!(decoded.len() <= 99);
        assert!(decoded.chars().all(|c| c == 'é'));
    }
}
