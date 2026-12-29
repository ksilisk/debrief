//! WASAPI records the microphone and the system audio. Windows stamps every
//! packet with the performance counter, so both are on the same clock.

mod activate;
mod devices;
mod stream;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use windows::Win32::Media::Audio::{AUDCLNT_E_DEVICE_INVALIDATED, eCapture, eRender};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::{Error, PWSTR};

use crate::{
    Access, AudioProcess, CaptureError, CaptureInfo, Handler, Microphone, MicrophoneSource,
    Options, Output, Permission, Sources, SystemAudio,
};
use stream::{Input, Stream};

pub fn access(_permission: Permission) -> Access {
    Access::Unknown
}

pub fn request(_permission: Permission) -> Access {
    Access::Unknown
}

/// Only the microphones for now.
pub fn sources() -> Result<Sources, CaptureError> {
    Ok(Sources {
        microphones: microphones()?,
        apps: Vec::new(),
        displays: Vec::new(),
        windows: Vec::new(),
    })
}

pub fn outputs() -> Result<Vec<Output>, CaptureError> {
    let _com = Com::start();
    let devices = devices::list(eRender).map_err(|error| failed("Listing the outputs", &error))?;
    Ok(devices
        .into_iter()
        .map(|device| Output {
            id: device.id,
            name: device.name,
            is_default: device.is_default,
            is_default_for_calls: device.is_default_for_calls,
        })
        .collect())
}

pub fn audio_processes() -> Result<Vec<AudioProcess>, CaptureError> {
    Err(CaptureError::Unsupported)
}

pub fn join_videos(_parts: &[(PathBuf, f64)], _output: &Path) -> Result<(), CaptureError> {
    Err(CaptureError::Unsupported)
}

/// The performance counter in seconds.
pub fn now() -> f64 {
    let (mut ticks, mut per_second) = (0, 0);
    // Neither call can fail since Windows XP.
    unsafe {
        let _ = QueryPerformanceCounter(&mut ticks);
        let _ = QueryPerformanceFrequency(&mut per_second);
    }
    ticks as f64 / per_second.max(1) as f64
}

pub struct Capture {
    streams: Vec<Stream>,
    info: CaptureInfo,
}

impl Capture {
    pub fn start(options: &Options, handler: Arc<dyn Handler>) -> Result<Self, CaptureError> {
        if options.video.is_some() {
            return Err(CaptureError::Platform(
                "Screen video is not supported on Windows yet. Record audio only (--no-video)"
                    .into(),
            ));
        }
        let microphone = options
            .microphone
            .as_ref()
            .map(find_microphone)
            .transpose()?;
        let system_audio = options.system_audio.as_ref().map(find_output).transpose()?;

        let mut streams = Vec::new();
        if let Some((input, _)) = &system_audio {
            streams.push(Stream::start(input.clone(), Arc::clone(&handler))?);
        }
        if let Some(microphone) = &microphone {
            let input = Input::Microphone {
                id: microphone.id.clone(),
            };
            streams.push(Stream::start(input, handler)?);
        }
        Ok(Self {
            streams,
            info: CaptureInfo {
                microphone: microphone.map(|microphone| microphone.name),
                system_audio: system_audio.map(|(_, name)| name),
                video: None,
            },
        })
    }

    pub fn info(&self) -> &CaptureInfo {
        &self.info
    }

    pub fn now(&self) -> f64 {
        now()
    }

    pub fn video_bytes(&self) -> Option<u64> {
        None
    }

    pub fn pause_video(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }

    pub fn resume_video(&mut self, _path: &Path) -> Result<(), CaptureError> {
        Ok(())
    }

    pub fn stop(self) -> Result<(), CaptureError> {
        drop(self.streams);
        Ok(())
    }
}

fn microphones() -> Result<Vec<Microphone>, CaptureError> {
    let _com = Com::start();
    let devices =
        devices::list(eCapture).map_err(|error| failed("Listing the microphones", &error))?;
    Ok(devices
        .into_iter()
        .map(|device| Microphone {
            id: device.id,
            name: device.name,
            is_default: device.is_default,
        })
        .collect())
}

fn find_microphone(choice: &MicrophoneSource) -> Result<Microphone, CaptureError> {
    let mut microphones = microphones()?;
    let found = match choice {
        MicrophoneSource::Device { id } => microphones
            .iter()
            .position(|microphone| &microphone.id == id)
            .ok_or_else(|| CaptureError::NotFound(format!("Microphone {id}")))?,
        MicrophoneSource::Default if microphones.is_empty() => {
            return Err(CaptureError::NotFound("A microphone".into()));
        }
        MicrophoneSource::Default => microphones
            .iter()
            .position(|microphone| microphone.is_default)
            .unwrap_or(0),
    };
    Ok(microphones.swap_remove(found))
}

/// What to record for `choice`, and its name.
fn find_output(choice: &SystemAudio) -> Result<(Input, String), CaptureError> {
    let find = |wanted: &dyn Fn(&Output) -> bool, name: String| {
        outputs()?
            .into_iter()
            .find(wanted)
            .ok_or(CaptureError::NotFound(name))
    };
    match choice {
        // The output device and not `OtherApps`, which is known to miss the
        // voices of Teams calls:
        // https://github.com/microsoft/Windows-classic-samples/issues/414
        SystemAudio::AllApps => {
            let output = find(&|output| output.is_default, "A sound output".into())?;
            Ok((
                Input::Output { id: output.id },
                format!("All apps ({})", output.name),
            ))
        }
        SystemAudio::App { .. } => Err(CaptureError::Platform(
            "Recording one app is not supported on Windows yet. Record all apps instead".into(),
        )),
        SystemAudio::OtherApps => Ok((Input::OtherApps, "All apps but Debrief".into())),
        SystemAudio::DefaultOutput => Ok((Input::DefaultOutput, "The default output".into())),
        SystemAudio::Output { id } => {
            let output = find(&|output| &output.id == id, format!("Output {id}"))?;
            Ok((Input::Output { id: output.id }, output.name))
        }
    }
}

/// COM on this thread, for as long as this lives.
struct Com {
    started: bool,
}

impl Com {
    fn start() -> Self {
        // It fails when the thread already uses COM in another mode, which works too.
        let started = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        Self { started }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.started {
            unsafe { CoUninitialize() };
        }
    }
}

/// Copies a string that Windows allocated for the caller, and frees it.
fn take_string(text: PWSTR) -> String {
    unsafe {
        let copy = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

fn failed(what: &str, error: &Error) -> CaptureError {
    CaptureError::Platform(format!("{what} failed: {}", describe(error)))
}

/// Windows has no texts for the audio errors, so the code is always shown.
fn describe(error: &Error) -> String {
    let code = error.code();
    let text = match code {
        AUDCLNT_E_DEVICE_INVALIDATED => {
            "the device was unplugged or its settings changed".to_string()
        }
        _ => error.message().trim().to_string(),
    };
    format!("{text} ({:#010x})", code.0)
}
