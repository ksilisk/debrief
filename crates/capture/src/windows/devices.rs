//! The microphones and the outputs (speakers, headphones) that are connected.

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    eCommunications, eConsole,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, STGM_READ};
use windows::core::{HSTRING, Result};

use super::take_string;

pub struct Device {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    /// Windows keeps a second default, which call apps use.
    pub is_default_for_calls: bool,
}

pub fn list(flow: EDataFlow) -> Result<Vec<Device>> {
    let enumerator = enumerator()?;
    // There is no default when no device is connected.
    let default = |role: ERole| unsafe {
        enumerator
            .GetDefaultAudioEndpoint(flow, role)
            .and_then(|device| id(&device))
            .ok()
    };
    let (usual, calls) = (default(eConsole), default(eCommunications));
    let devices = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)? };
    (0..unsafe { devices.GetCount()? })
        .map(|index| {
            let device = unsafe { devices.Item(index)? };
            let id = id(&device)?;
            Ok(Device {
                name: name(&device).unwrap_or_else(|_| id.clone()),
                is_default: usual.as_ref() == Some(&id),
                is_default_for_calls: calls.as_ref() == Some(&id),
                id,
            })
        })
        .collect()
}

pub fn get(id: &str) -> Result<IMMDevice> {
    unsafe { enumerator()?.GetDevice(&HSTRING::from(id)) }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn id(device: &IMMDevice) -> Result<String> {
    Ok(take_string(unsafe { device.GetId()? }))
}

fn name(device: &IMMDevice) -> Result<String> {
    let name = unsafe {
        device
            .OpenPropertyStore(STGM_READ)?
            .GetValue(&PKEY_Device_FriendlyName)?
    };
    Ok(name.to_string())
}
