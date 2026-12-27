//! Which processes use sound now, from Core Audio's process objects.

use objc2_core_audio::{
    kAudioHardwarePropertyProcessObjectList, kAudioProcessPropertyBundleID,
    kAudioProcessPropertyIsRunningInput, kAudioProcessPropertyIsRunningOutput,
    kAudioProcessPropertyPID,
};

use super::tap::{SYSTEM, get, get_list, get_string};
use crate::{AudioProcess, CaptureError};

pub fn audio_processes() -> Result<Vec<AudioProcess>, CaptureError> {
    Ok(get_list(SYSTEM, kAudioHardwarePropertyProcessObjectList)?
        .into_iter()
        .filter_map(|process| {
            // A process can end between reading the list and reading its properties.
            let pid = get::<i32>(process, kAudioProcessPropertyPID).ok()?;
            let running = |selector| get::<u32>(process, selector).is_ok_and(|value| value != 0);
            Some(AudioProcess {
                pid,
                bundle_id: get_string(process, kAudioProcessPropertyBundleID).unwrap_or_default(),
                input: running(kAudioProcessPropertyIsRunningInput),
                output: running(kAudioProcessPropertyIsRunningOutput),
            })
        })
        .collect())
}
