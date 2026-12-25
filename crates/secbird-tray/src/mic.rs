//! Windows microphone input controls. All reads and writes go through Core Audio.

use crate::sensors::{method, release, CLSID_MM_DEVICE_ENUMERATOR, IID_IMM_DEVICE_ENUMERATOR};
use secbird_core::{db::RAZER_VID, Device, Error, Result};
use serde::Serialize;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use windows_sys::core::{GUID, PWSTR};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_IDW, CM_Get_Parent, CM_Locate_DevNodeW, CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS,
    MAX_DEVICE_ID_LEN,
};
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

const IID_IAUDIO_ENDPOINT_VOLUME: GUID = GUID::from_u128(0x5CDF2C82_841E_4546_9722_0CF74078229A);
const E_CAPTURE: i32 = 1;
const DEVICE_STATE_ACTIVE: u32 = 1;

#[derive(Serialize)]
pub struct State {
    level: u8,
    muted: bool,
}

pub enum Change {
    Level(u8),
    Mute(bool),
}

pub fn state(dev: &Device) -> Option<State> {
    access(dev, None).ok()
}

pub fn set(dev: &Device, change: Change) -> Result<State> {
    if matches!(change, Change::Level(101..)) {
        return Err(Error::InvalidArg(
            "Microphone level must be between 0 and 100.".into(),
        ));
    }
    access(dev, Some(change))
}

fn access(dev: &Device, change: Option<Change>) -> Result<State> {
    let interface = dev
        .spec
        .as_ref()
        .and_then(|spec| spec.windows_mic_interface)
        .filter(|_| !dev.path.as_bytes().starts_with(b"sim:"))
        .ok_or_else(unavailable)?;
    unsafe {
        if CoInitializeEx(null(), COINIT_MULTITHREADED as u32) < 0 {
            return Err(unavailable());
        }
        let _apartment = Apartment;
        let endpoint = open_volume(dev.pid, interface).ok_or_else(unavailable)?;
        if let Some(change) = change {
            endpoint.write(change)?;
        }
        endpoint.read().ok_or_else(unavailable)
    }
}

fn unavailable() -> Error {
    Error::System("The Windows microphone is unavailable. Check that the headset receiver is connected and its microphone is enabled in Windows.".into())
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct Com(*mut c_void);

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { release(self.0) };
    }
}

impl Com {
    fn out(call: impl FnOnce(*mut *mut c_void) -> i32) -> Option<Self> {
        let mut ptr = null_mut();
        (call(&mut ptr) >= 0 && !ptr.is_null()).then(|| Self(ptr))
    }

    // IAudioEndpointVolume, vtable slots from endpointvolume.h (including IUnknown).
    unsafe fn read(&self) -> Option<State> {
        let get_level: unsafe extern "system" fn(*mut c_void, *mut f32) -> i32 =
            std::mem::transmute(method(self.0, 9));
        let get_mute: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32 =
            std::mem::transmute(method(self.0, 15));
        let (mut level, mut mute) = (0.0, 0);
        (get_level(self.0, &mut level) >= 0 && get_mute(self.0, &mut mute) >= 0).then(|| State {
            level: (level * 100.0).round() as u8,
            muted: mute != 0,
        })
    }

    unsafe fn write(&self, change: Change) -> Result<()> {
        let hr = match change {
            Change::Level(level) => {
                let set_level: unsafe extern "system" fn(*mut c_void, f32, *const GUID) -> i32 =
                    std::mem::transmute(method(self.0, 7));
                set_level(self.0, f32::from(level) / 100.0, null())
            }
            Change::Mute(mute) => {
                let set_mute: unsafe extern "system" fn(*mut c_void, i32, *const GUID) -> i32 =
                    std::mem::transmute(method(self.0, 14));
                set_mute(self.0, i32::from(mute), null())
            }
        };
        if hr < 0 {
            return Err(Error::System(
                "Windows could not change the microphone setting.".into(),
            ));
        }
        Ok(())
    }
}

unsafe fn open_volume(pid: u16, interface: u8) -> Option<Com> {
    let enumerator = Com::out(|out| {
        CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            null_mut(),
            CLSCTX_ALL,
            &IID_IMM_DEVICE_ENUMERATOR,
            out,
        )
    })?;
    // IMMDeviceEnumerator::EnumAudioEndpoints, only active capture devices.
    let list: unsafe extern "system" fn(*mut c_void, i32, u32, *mut *mut c_void) -> i32 =
        std::mem::transmute(method(enumerator.0, 3));
    let devices = Com::out(|out| list(enumerator.0, E_CAPTURE, DEVICE_STATE_ACTIVE, out))?;
    // IMMDeviceCollection::GetCount and Item.
    let count: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 =
        std::mem::transmute(method(devices.0, 3));
    let item: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
        std::mem::transmute(method(devices.0, 4));
    let mut len = 0;
    if count(devices.0, &mut len) < 0 {
        return None;
    }
    let mut found = None;
    for i in 0..len {
        let dev = Com::out(|out| item(devices.0, i, out))?;
        if is_capture_endpoint(&dev, pid, interface) {
            // Secbird has no serial for this receiver. With two matches the target is ambiguous.
            if found.is_some() {
                return None;
            }
            found = Some(dev);
        }
    }
    let dev = found?;
    // IMMDevice::Activate.
    let activate: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        u32,
        *const c_void,
        *mut *mut c_void,
    ) -> i32 = std::mem::transmute(method(dev.0, 3));
    Com::out(|out| activate(dev.0, &IID_IAUDIO_ENDPOINT_VOLUME, CLSCTX_ALL, null(), out))
}

unsafe fn is_capture_endpoint(dev: &Com, pid: u16, interface: u8) -> bool {
    // IMMDevice::GetId. On Windows the audio endpoint's PnP instance is SWD\MMDEVAPI\<id>.
    let get_id: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> i32 =
        std::mem::transmute(method(dev.0, 5));
    let mut id = null_mut();
    if get_id(dev.0, &mut id) < 0 || id.is_null() {
        return false;
    }
    let mut instance: Vec<u16> = "SWD\\MMDEVAPI\\".encode_utf16().collect();
    let mut cursor = id;
    while *cursor != 0 {
        instance.push(*cursor);
        cursor = cursor.add(1);
    }
    instance.push(0);
    CoTaskMemFree(id.cast());

    let (mut node, mut parent) = (0, 0);
    let mut parent_id = [0; MAX_DEVICE_ID_LEN as usize];
    if CM_Locate_DevNodeW(&mut node, instance.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS
        || CM_Get_Parent(&mut parent, node, 0) != CR_SUCCESS
        || CM_Get_Device_IDW(parent, parent_id.as_mut_ptr(), MAX_DEVICE_ID_LEN, 0) != CR_SUCCESS
    {
        return false;
    }
    let end = parent_id
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(parent_id.len());
    matches_usb_interface(&String::from_utf16_lossy(&parent_id[..end]), pid, interface)
}

fn matches_usb_interface(parent_id: &str, pid: u16, interface: u8) -> bool {
    let prefix = format!("USB\\VID_{RAZER_VID:04X}&PID_{pid:04X}&MI_{interface:02X}\\");
    parent_id
        .get(..prefix.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(&prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_the_expected_usb_capture_interface() {
        let matches = |id| matches_usb_interface(id, 0x0528, 0);
        assert!(matches(r"usb\vid_1532&pid_0528&mi_00\receiver"));
        assert!(!matches(r"USB\VID_1532&PID_0528&MI_03\receiver"));
        assert!(!matches(r"USB\VID_1532&PID_0555&MI_00\receiver"));
        assert!(!matches(r"USB\VID_1533&PID_0528&MI_00\receiver"));
        assert!(!matches(r"USB\VID_1532&PID_0528&MI_001\receiver"));
    }
}
