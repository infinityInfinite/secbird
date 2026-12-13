//! The byte pipe a [`Device`](crate::Device) talks through: real USB HID, or a simulator.

use crate::error::{Error, Result};
use std::time::Duration;

pub trait Transport: Send {
    /// Write one feature report (byte 0 is the HID report id).
    fn send_feature_report(&self, data: &[u8]) -> Result<()>;
    /// Read one feature report into `buf`; returns the number of bytes read.
    fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize>;
    /// Output/input reports, used by newer audio devices instead of feature reports.
    fn send_output_report(&self, _data: &[u8]) -> Result<()> {
        Err(Error::Unsupported("HID output reports on this transport".into()))
    }
    fn read_timeout(&self, _buf: &mut [u8], _timeout_ms: i32) -> Result<usize> {
        Err(Error::Unsupported("HID input reports on this transport".into()))
    }
    /// Wait between write and each read. Synapse uses 5 ms; simulators need none.
    fn read_delay(&self) -> Duration {
        Duration::from_millis(5)
    }
    /// The feature report id the Razer report goes out under; 0 (none) over USB.
    fn report_id(&self) -> u8 {
        0
    }
    /// Whether this transport carries Razer Protocol 2.5 in a compact 63-byte feature
    /// report (e.g. Report ID 7 on the Razer Seiren V3 Mini, 1532:056A).
    fn is_compact(&self) -> bool {
        false
    }
    /// Optional simulated USB Audio Class (UAC) microphone state. Real USB transports
    /// return `None` so [`crate::mic`] queries the OS audio endpoint directly.
    fn sim_mic_uac(&self) -> Option<crate::mic::MicUac> {
        None
    }
    fn sim_set_mic_gain_db(&self, _db: i16) -> Option<Result<i16>> {
        None
    }
    fn sim_set_mic_uac_mute(&self, _muted: bool) -> Option<Result<()>> {
        None
    }
}

/// Payload length (excluding report id) of a compact Protocol 2.5 feature report.
/// Verified on Razer Seiren V3 Mini (`1532:056A`, interface 2, usage `000C:0001` / `FF07:0001`,
/// Report ID 7, 64 bytes on the wire).
pub const COMPACT_LEN: usize = 63;
/// Maximum argument bytes in a compact 63-byte report: 8-byte header + 53 args + CRC + reserved.
pub const COMPACT_MAX_ARGS: usize = 53;

/// Checksum for a 63-byte compact Protocol 2.5 report (excluding report id): XOR of bytes
/// `1..61` (`txid` through the last argument byte). Verified on Razer Seiren V3 Mini
/// (`1532:056A`) across transaction ids `0x00`, `0x1F`, `0x3F` and `0xFF`.
pub fn compact_checksum(payload: &[u8; COMPACT_LEN]) -> u8 {
    payload[1..61].iter().fold(0, |acc, &b| acc ^ b)
}

/// Compact 63-byte Razer Protocol 2.5 over a numbered HID feature report (`id` + 63 bytes
/// = 64 bytes total), as used by the Razer Seiren V3 Mini (`1532:056A`, Report ID 7).
///
/// Callers keep framing requests as standard 90-byte Protocol 2.5 reports (`buf[0] = 0`,
/// `buf[1..91] = Report`); this wrapper repacks commands with `size <= 53` into 64 bytes
/// and unpacks replies back into the 90-byte layout while verifying the XOR checksum.
pub struct CompactReport<T: Transport> {
    pub inner: T,
    pub id: u8,
}

impl<T: Transport> Transport for CompactReport<T> {
    fn send_feature_report(&self, data: &[u8]) -> Result<()> {
        if data.len() < crate::proto::REPORT_LEN + 1 {
            return Err(Error::InvalidArg("compact report expects a 90-byte Protocol 2.5 frame".into()));
        }
        let arg_size = data[6] as usize;
        if arg_size > COMPACT_MAX_ARGS {
            return Err(Error::Unsupported(format!(
                "command argument size {arg_size} exceeds 63-byte report limit ({COMPACT_MAX_ARGS})"
            )));
        }
        let mut payload = [0u8; COMPACT_LEN];
        payload[..61].copy_from_slice(&data[1..62]);
        payload[61] = compact_checksum(&payload);
        payload[62] = 0;
        let mut raw = [0u8; COMPACT_LEN + 1];
        raw[0] = self.id;
        raw[1..].copy_from_slice(&payload);
        self.inner.send_feature_report(&raw)
    }

    fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
        let mut raw = [0u8; COMPACT_LEN + 1];
        raw[0] = self.id;
        let n = self.inner.get_feature_report(&mut raw)?;
        if n < COMPACT_LEN + 1 || raw[0] != self.id {
            return Ok(0);
        }
        let mut payload = [0u8; COMPACT_LEN];
        payload.copy_from_slice(&raw[1..=COMPACT_LEN]);
        // Verify checksum on completed replies (Success/Failed/NotSupported). Ignore
        // frames whose checksum doesn't match so unrelated 63-byte HID collections never
        // pass discovery by accident.
        if payload[0] >= 2 && compact_checksum(&payload) != payload[61] {
            return Ok(0);
        }
        let mut full = [0u8; crate::proto::REPORT_LEN];
        full[..61].copy_from_slice(&payload[..61]);
        full[88] = crate::proto::checksum(&full);
        buf.fill(0);
        let out_n = buf.len().min(crate::proto::REPORT_LEN + 1);
        if out_n > 1 {
            buf[1..out_n].copy_from_slice(&full[..out_n - 1]);
        }
        Ok(out_n)
    }

    fn read_delay(&self) -> Duration {
        self.inner.read_delay()
    }

    fn report_id(&self) -> u8 {
        self.id
    }

    fn is_compact(&self) -> bool {
        true
    }

    fn sim_mic_uac(&self) -> Option<crate::mic::MicUac> {
        self.inner.sim_mic_uac()
    }

    fn sim_set_mic_gain_db(&self, db: i16) -> Option<Result<i16>> {
        self.inner.sim_set_mic_gain_db(db)
    }

    fn sim_set_mic_uac_mute(&self, muted: bool) -> Option<Result<()>> {
        self.inner.sim_set_mic_uac_mute(muted)
    }
}

/// A Razer feature report the HID descriptor numbers, as over Bluetooth (see
/// [`crate::hid_descriptor`]). Callers keep framing reports the USB way, byte 0 = 0 and
/// 90 bytes after it; this sends them under `id`, sized to the declared `len` (at least 90).
pub struct NumberedReport<T: Transport> {
    pub inner: T,
    pub id: u8,
    pub len: usize,
}

impl<T: Transport> Transport for NumberedReport<T> {
    fn send_feature_report(&self, data: &[u8]) -> Result<()> {
        let mut buf = vec![0u8; self.len + 1];
        buf[0] = self.id;
        let n = data.len().saturating_sub(1).min(self.len);
        buf[1..=n].copy_from_slice(&data[1..=n]);
        self.inner.send_feature_report(&buf)
    }

    fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
        let mut raw = vec![0u8; self.len + 1];
        raw[0] = self.id;
        let n = self.inner.get_feature_report(&mut raw)?.min(buf.len());
        buf[..n].copy_from_slice(&raw[..n]);
        buf[0] = 0;
        Ok(n)
    }

    fn read_delay(&self) -> Duration {
        self.inner.read_delay()
    }

    fn report_id(&self) -> u8 {
        self.id
    }
}

impl Transport for hidapi::HidDevice {
    fn send_output_report(&self, data: &[u8]) -> Result<()> {
        // hidapi 2.6's windows-native send_output_report writes the feature-report buffer,
        // which is empty on these devices. write() uses the output report they have.
        if hidapi::HidDevice::write(self, data)? != data.len() {
            return Err(Error::Unsupported("incomplete HID output report".into()));
        }
        Ok(())
    }

    fn read_timeout(&self, buf: &mut [u8], timeout_ms: i32) -> Result<usize> {
        Ok(hidapi::HidDevice::read_timeout(self, buf, timeout_ms)?)
    }

    fn send_feature_report(&self, data: &[u8]) -> Result<()> {
        Ok(hidapi::HidDevice::send_feature_report(self, data)?)
    }

    fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
        // hidapi's Windows backend can count the report id byte on top of a full buffer
        // (BlackWidow Chroma 0203 returns 92 for a 91-byte buffer, #101).
        Ok(hidapi::HidDevice::get_feature_report(self, buf)?.min(buf.len()))
    }
}

/// The feature reports the HID interface at `path` declares: (report id, bytes). Empty when
/// it declares none or can't be read.
///
/// Windows: from the driver's caps. hidapi rebuilds a descriptor from them, but the rebuilt
/// one leaves the Razer report out (Basilisk V3 interface 3 shows an empty collection).
/// Elsewhere: parsed from the real descriptor. Every id gets the longest feature length,
/// which is all Windows tells.
pub fn feature_reports(api: &hidapi::HidApi, path: &std::ffi::CStr) -> Vec<(u8, usize)> {
    #[cfg(windows)]
    {
        let _ = api;
        windows_feature_reports(path)
    }
    #[cfg(not(windows))]
    {
        let Ok(hid) = api.open_path(path) else { return Vec::new() };
        let mut desc = [0u8; 4096];
        match hid.get_report_descriptor(&mut desc) {
            Ok(n) => crate::hid_descriptor::feature_reports(&desc[..n]),
            Err(_) => Vec::new(),
        }
    }
}

#[cfg(windows)]
fn windows_feature_reports(path: &std::ffi::CStr) -> Vec<(u8, usize)> {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::*;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileA, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};

    // SAFETY: the handle and preparsed data are released before returning; buffers are
    // sized from the counts the driver gives.
    unsafe {
        // Access 0: enough to read caps, even for collections Windows keeps for itself.
        let handle = CreateFileA(path.as_ptr().cast(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
        if handle == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut data: PHIDP_PREPARSED_DATA = 0;
        if HidD_GetPreparsedData(handle, &mut data) != 0 {
            let mut caps: HIDP_CAPS = std::mem::zeroed();
            if HidP_GetCaps(data, &mut caps) == HIDP_STATUS_SUCCESS && caps.FeatureReportByteLength > 1 {
                let len = caps.FeatureReportByteLength as usize - 1;
                let mut ids = Vec::new();
                let mut n = caps.NumberFeatureValueCaps;
                if n > 0 {
                    let mut list: Vec<HIDP_VALUE_CAPS> = vec![std::mem::zeroed(); n as usize];
                    if HidP_GetValueCaps(HidP_Feature, list.as_mut_ptr(), &mut n, data) == HIDP_STATUS_SUCCESS {
                        ids.extend(list[..n as usize].iter().map(|c| c.ReportID));
                    }
                }
                let mut n = caps.NumberFeatureButtonCaps;
                if n > 0 {
                    let mut list: Vec<HIDP_BUTTON_CAPS> = vec![std::mem::zeroed(); n as usize];
                    if HidP_GetButtonCaps(HidP_Feature, list.as_mut_ptr(), &mut n, data) == HIDP_STATUS_SUCCESS {
                        ids.extend(list[..n as usize].iter().map(|c| c.ReportID));
                    }
                }
                ids.sort_unstable();
                ids.dedup();
                if ids.is_empty() {
                    ids.push(0);
                }
                out = ids.into_iter().map(|id| (id, len)).collect();
            }
            HidD_FreePreparsedData(data);
        }
        CloseHandle(handle);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::REPORT_LEN;
    use crate::sim::{Sim, MOUSE_PID};
    use std::sync::Mutex;

    /// A Bluetooth-style collection: takes the Razer report only as id 5 with 91 bytes
    /// after it, and hands the simulator's reply back the same way.
    struct Bluetooth {
        sim: Sim,
        sent: Mutex<Vec<usize>>,
    }

    impl Transport for Bluetooth {
        fn send_feature_report(&self, data: &[u8]) -> Result<()> {
            self.sent.lock().unwrap().push(data.len());
            if data[0] != 5 || data.len() != 92 {
                return Err(crate::Error::InvalidArg("report id 0 isn't declared".into()));
            }
            let mut usb = [0u8; REPORT_LEN + 1];
            usb[1..].copy_from_slice(&data[1..=REPORT_LEN]);
            self.sim.send_feature_report(&usb)
        }

        fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
            assert_eq!((buf[0], buf.len()), (5, 92));
            let mut usb = [0u8; REPORT_LEN + 1];
            self.sim.get_feature_report(&mut usb)?;
            buf[1..=REPORT_LEN].copy_from_slice(&usb[1..]);
            Ok(buf.len())
        }

        fn read_delay(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn numbered_report_reaches_a_bluetooth_collection() {
        let open = |t: Box<dyn Transport>| {
            crate::Device::open(t, MOUSE_PID, -1, c"bt".into(), &crate::device::TXID_CANDIDATES, Sim::spec_for(MOUSE_PID))
        };
        let plain = Bluetooth { sim: Sim::mouse(), sent: Mutex::new(Vec::new()) };
        assert!(open(Box::new(plain)).is_none(), "report id 0 is refused, as on Windows");

        let bt = NumberedReport { inner: Bluetooth { sim: Sim::mouse(), sent: Mutex::new(Vec::new()) }, id: 5, len: 91 };
        let dev = open(Box::new(bt)).expect("answers under report id 5");
        assert_eq!(dev.report_id(), 5);
        assert_eq!(dev.dpi().unwrap(), (800, 800));
    }

    #[test]
    fn compact_report_packs_checksums_and_rejects_oversized_args() {
        struct Raw64 {
            last: Mutex<[u8; 64]>,
            corrupt_crc: bool,
        }
        impl Transport for Raw64 {
            fn send_feature_report(&self, data: &[u8]) -> Result<()> {
                assert_eq!(data.len(), 64);
                assert_eq!(data[0], 7);
                let mut payload = [0u8; COMPACT_LEN];
                payload.copy_from_slice(&data[1..]);
                assert_eq!(payload[61], compact_checksum(&payload));
                // Answer 00:82 (serial) with "SIMMIC01" and hardware checksum at byte 62.
                let mut reply = [0u8; 64];
                reply[0] = 7;
                reply[1] = 2; // success
                reply[2] = data[2]; // txid
                reply[6] = data[6]; // size
                reply[7] = data[7]; // class
                reply[8] = data[8]; // id
                reply[9..17].copy_from_slice(b"SIMMIC01");
                let mut rp = [0u8; COMPACT_LEN];
                rp.copy_from_slice(&reply[1..]);
                reply[62] = compact_checksum(&rp) ^ u8::from(self.corrupt_crc);
                *self.last.lock().unwrap() = reply;
                Ok(())
            }
            fn get_feature_report(&self, buf: &mut [u8]) -> Result<usize> {
                assert_eq!((buf[0], buf.len()), (7, 64));
                buf.copy_from_slice(&*self.last.lock().unwrap());
                Ok(64)
            }
            fn read_delay(&self) -> Duration {
                Duration::ZERO
            }
        }

        let compact = CompactReport { inner: Raw64 { last: Mutex::new([0; 64]), corrupt_crc: false }, id: 7 };
        // Rejects commands larger than 53 argument bytes before touching HID.
        let big = crate::proto::Report::request(0x1F, crate::commands::BUTTON_IDS.get(), 0x50, &[]);
        let mut big_buf = [0u8; REPORT_LEN + 1];
        big_buf[1..].copy_from_slice(&big.0);
        assert!(compact.send_feature_report(&big_buf).is_err());

        // Valid 00:82 serial reply unpacks cleanly and opens as a Device.
        let dev = crate::Device::open(
            Box::new(compact), 0x056A, 2, c"sim:compact".into(), &[0x1F], None,
        ).expect("compact report 7 answers 00:82");
        assert_eq!(dev.report_id(), 7);
        assert_eq!(dev.serial, "SIMMIC01");

        // Corrupted checksum is rejected instead of passing discovery.
        let bad = CompactReport { inner: Raw64 { last: Mutex::new([0; 64]), corrupt_crc: true }, id: 7 };
        assert!(crate::Device::open(Box::new(bad), 0x056A, 2, c"sim:bad".into(), &[0x1F], None).is_none());
    }
}
