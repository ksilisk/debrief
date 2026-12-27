//! ScreenCaptureKit records the microphone. System audio, of all apps or one,
//! comes from a Core Audio process tap on the same clock. Video, when on, is a
//! second ScreenCaptureKit stream.

mod join;
mod permissions;
mod processes;
mod tap;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use objc2_core_audio::{AudioConvertHostTimeToNanos, AudioGetCurrentHostTime};

use screencapturekit::error::SCStreamErrorCode;
use screencapturekit::prelude::*;
use screencapturekit::recording_output::{
    RecordingCallbacks, SCRecordingOutput, SCRecordingOutputCodec, SCRecordingOutputConfiguration,
    SCRecordingOutputFileType,
};
use screencapturekit::shareable_content::SCShareableContentInfo;
use screencapturekit::stream::StreamCallbacks;

use crate::{
    App, AudioChunk, CaptureError, CaptureInfo, Display, Handler, Microphone, MicrophoneSource,
    Options, Source, Sources, SystemAudio, Video, VideoTarget, Window,
};
use tap::Tap;

pub use join::join_videos;
pub use permissions::{access, request};

const SAMPLE_RATE: i32 = 48_000;
const VIDEO_FINISH_TIMEOUT: Duration = Duration::from_secs(10);

pub use processes::audio_processes;

pub fn sources() -> Result<Sources, CaptureError> {
    let microphones = AudioInputDevice::list()
        .into_iter()
        .map(|device| Microphone {
            id: device.id,
            name: device.name,
            is_default: device.is_default,
        })
        .collect();

    let content = SCShareableContent::get().map_err(map_error)?;

    let mut apps: Vec<App> = content
        .applications()
        .iter()
        .map(|app| App {
            name: app.application_name(),
            bundle_id: app.bundle_identifier(),
        })
        .filter(|app| !app.bundle_id.is_empty())
        .collect();
    apps.sort_by_cached_key(|app| (app.name.to_lowercase(), app.bundle_id.clone()));
    apps.dedup_by(|a, b| a.bundle_id == b.bundle_id);

    let displays = content
        .displays()
        .iter()
        .map(|display| Display {
            id: display.display_id(),
            width: display.width(),
            height: display.height(),
        })
        .collect();

    let windows = content
        .windows()
        .iter()
        .filter(|window| window.is_on_screen() && window.window_layer() == 0)
        .filter_map(|window| {
            let frame = window.frame();
            let title = window.title().filter(|title| !title.is_empty())?;
            Some(Window {
                id: window.window_id(),
                app: window
                    .owning_application()
                    .map(|app| app.application_name())
                    .unwrap_or_default(),
                title,
                width: frame.size.width as u32,
                height: frame.size.height as u32,
            })
        })
        .collect();

    Ok(Sources {
        microphones,
        apps,
        displays,
        windows,
    })
}

pub struct Capture {
    /// The microphone; `None` when it is not recorded.
    audio: Option<SCStream>,
    tap: Option<Tap>,
    video: Option<VideoCapture>,
    info: CaptureInfo,
}

struct VideoCapture {
    stream: SCStream,
    /// `None` while paused.
    file: Option<VideoFile>,
    finished_bytes: u64,
    handler: Arc<dyn Handler>,
}

struct VideoFile {
    output: SCRecordingOutput,
    path: PathBuf,
    finished: Arc<(Mutex<bool>, Condvar)>,
}

impl Capture {
    pub fn start(options: &Options, handler: Arc<dyn Handler>) -> Result<Self, CaptureError> {
        // System audio alone comes from the tap and needs no ScreenCaptureKit stream,
        // so it doesn't need the Screen Recording permission either.
        let content = match options.microphone.is_some() || options.video.is_some() {
            true => Some(SCShareableContent::get().map_err(map_error)?),
            false => None,
        };
        let microphone = options
            .microphone
            .as_ref()
            .map(find_microphone)
            .transpose()?;

        // Started first: creating its device can take a couple of seconds
        // (seen with AirPods), and the start of the call should not be lost.
        let (tap, system_audio) = match &options.system_audio {
            Some(SystemAudio::AllApps) => (
                Some(Tap::start_all(Arc::clone(&handler))?),
                Some("All apps".to_string()),
            ),
            Some(SystemAudio::App { bundle_id }) => (
                Some(Tap::start(bundle_id, Arc::clone(&handler))?),
                Some(app_name(content.as_ref(), bundle_id)),
            ),
            None => (None, None),
        };

        let audio = match (&content, &microphone) {
            (Some(content), Some((id, _))) => Some(microphone_stream(content, id, &handler)?),
            _ => None,
        };

        let (video, video_info) = match (&content, &options.video) {
            (Some(content), Some(video)) => {
                let displays = content.displays();
                let (capture, info) = VideoCapture::new(content, &displays, video, &handler)?;
                (Some(capture), Some(info))
            }
            _ => (None, None),
        };

        if let Some(audio) = &audio {
            audio.start_capture().map_err(map_error)?;
        }
        if let Some(video) = &video
            && let Err(error) = video.stream.start_capture()
        {
            if let Some(audio) = &audio {
                let _ = audio.stop_capture();
            }
            return Err(map_error(error));
        }

        Ok(Self {
            audio,
            tap,
            video,
            info: CaptureInfo {
                microphone: microphone.map(|(_, name)| name),
                system_audio,
                video: video_info,
            },
        })
    }

    pub fn info(&self) -> &CaptureInfo {
        &self.info
    }

    pub fn now(&self) -> f64 {
        unsafe { AudioConvertHostTimeToNanos(AudioGetCurrentHostTime()) as f64 / 1e9 }
    }

    pub fn video_bytes(&self) -> Option<u64> {
        self.video.as_ref().map(|video| {
            let current = video.file.as_ref().map_or(0, |file| {
                u64::try_from(file.output.recorded_file_size()).unwrap_or(0)
            });
            video.finished_bytes + current
        })
    }

    pub fn pause_video(&mut self) -> Result<(), CaptureError> {
        let Some(video) = &mut self.video else {
            return Ok(());
        };
        let Some(file) = video.file.take() else {
            return Ok(());
        };
        video
            .stream
            .remove_recording_output(&file.output)
            .map_err(map_error)?;
        file.wait_until_finished();
        video.finished_bytes += fs::metadata(&file.path).map_or(0, |meta| meta.len());
        Ok(())
    }

    pub fn resume_video(&mut self, path: &Path) -> Result<(), CaptureError> {
        let Some(video) = &mut self.video else {
            return Ok(());
        };
        if video.file.is_some() {
            return Ok(());
        }
        let file = VideoFile::new(path, &video.handler)?;
        video
            .stream
            .add_recording_output(&file.output)
            .map_err(map_error)?;
        video.file = Some(file);
        Ok(())
    }

    pub fn stop(self) -> Result<(), CaptureError> {
        let mut result = Ok(());
        if let Some(video) = &self.video {
            result = video.stream.stop_capture().map_err(map_error);
            if let Some(file) = &video.file {
                file.wait_until_finished();
            }
        }
        let audio = match &self.audio {
            Some(audio) => audio.stop_capture().map_err(map_error),
            None => Ok(()),
        };
        drop(self.tap);
        result.and(audio)
    }
}

/// The microphone's ID and name.
fn find_microphone(choice: &MicrophoneSource) -> Result<(String, String), CaptureError> {
    let microphones = AudioInputDevice::list();
    let device = match choice {
        MicrophoneSource::Device { id } => microphones
            .iter()
            .find(|device| &device.id == id)
            .ok_or_else(|| CaptureError::NotFound(format!("Microphone {id}")))?,
        MicrophoneSource::Default => microphones
            .iter()
            .find(|device| device.is_default)
            .or(microphones.first())
            .ok_or_else(|| CaptureError::NotFound("A microphone".into()))?,
    };
    Ok((device.id.clone(), device.name.clone()))
}

fn microphone_stream(
    content: &SCShareableContent,
    microphone_id: &str,
    handler: &Arc<dyn Handler>,
) -> Result<SCStream, CaptureError> {
    let displays = content.displays();
    let main_display = displays
        .first()
        .ok_or_else(|| CaptureError::NotFound("A display".into()))?;
    let filter = SCContentFilter::create()
        .with_display(main_display)
        .with_excluding_windows(&[])
        .build()
        .map_err(map_error)?;

    // The stream needs a video size even for audio only; these frames are dropped.
    let config = SCStreamConfiguration::new()
        .with_width(16)
        .with_height(16)
        .with_fps(1)
        .with_captures_audio(false)
        .with_sample_rate(SAMPLE_RATE)
        .with_channel_count(1)
        .with_captures_microphone(true)
        .and_then(|config| config.with_microphone_capture_device_id(microphone_id))
        .map_err(map_error)?;

    let on_error = Arc::clone(handler);
    let mut audio = SCStream::new_with_delegate(
        &filter,
        &config,
        StreamCallbacks::new()
            .on_error(move |error| on_error.failed(format!("Audio stopped: {error}"))),
    )
    .map_err(map_error)?;
    audio
        .add_output_handler(|_, _| {}, SCStreamOutputType::Screen)
        .map_err(map_error)?;
    let mic = Arc::clone(handler);
    audio
        .add_output_handler(
            move |sample, _| deliver(mic.as_ref(), Source::Microphone, &sample),
            SCStreamOutputType::Microphone,
        )
        .map_err(map_error)?;
    Ok(audio)
}

/// Without ScreenCaptureKit's list of apps (system audio only), the bundle ID.
fn app_name(content: Option<&SCShareableContent>, bundle_id: &str) -> String {
    let Some(content) = content else {
        return bundle_id.to_string();
    };
    content
        .applications()
        .iter()
        .find(|app| app.bundle_identifier() == bundle_id)
        .map(|app| format!("{} ({bundle_id})", app.application_name()))
        .unwrap_or_else(|| format!("{bundle_id} (not running yet)"))
}

impl VideoCapture {
    fn new(
        content: &SCShareableContent,
        displays: &[SCDisplay],
        video: &Video,
        handler: &Arc<dyn Handler>,
    ) -> Result<(Self, String), CaptureError> {
        let display_filter = |display: &SCDisplay| {
            SCContentFilter::create()
                .with_display(display)
                .with_excluding_windows(&[])
                .build()
        };
        let find_display = |id: u32| {
            displays
                .iter()
                .find(|display| display.display_id() == id)
                .ok_or_else(|| CaptureError::NotFound(format!("Display {id}")))
        };
        let (filter, target) = match video.target {
            VideoTarget::MainDisplay => {
                let display = displays
                    .first()
                    .ok_or_else(|| CaptureError::NotFound("A display".into()))?;
                (
                    display_filter(display),
                    format!("display {}", display.display_id()),
                )
            }
            VideoTarget::Display(id) => {
                (display_filter(find_display(id)?), format!("display {id}"))
            }
            VideoTarget::Window(id) => {
                let window = content
                    .windows()
                    .into_iter()
                    .find(|window| window.window_id() == id)
                    .ok_or_else(|| CaptureError::NotFound(format!("Window {id}")))?;
                let app = window
                    .owning_application()
                    .map(|app| app.application_name())
                    .unwrap_or_default();
                (
                    SCContentFilter::create().with_window(&window).build(),
                    format!("window {id} ({app})"),
                )
            }
        };
        let filter = filter.map_err(map_error)?;
        let (width, height) = SCShareableContentInfo::for_filter(&filter)
            .map(|info| info.pixel_size())
            .filter(|&(width, height)| width > 0 && height > 0)
            .ok_or_else(|| CaptureError::Platform(format!("could not get the size of {target}")))?;

        let config = SCStreamConfiguration::new()
            .with_width(width)
            .with_height(height)
            .with_fps(video.fps)
            .with_shows_cursor(true)
            .with_captures_audio(false);

        let file = VideoFile::new(&video.path, handler)?;

        let on_error = Arc::clone(handler);
        let mut stream = SCStream::new_with_delegate(
            &filter,
            &config,
            StreamCallbacks::new()
                .on_error(move |error| on_error.failed(format!("Video stopped: {error}"))),
        )
        .map_err(map_error)?;
        // Keeps the stream running when the recording output is removed for a pause.
        stream
            .add_output_handler(|_, _| {}, SCStreamOutputType::Screen)
            .map_err(map_error)?;
        stream
            .add_recording_output(&file.output)
            .map_err(map_error)?;

        let info = format!("{target}, {width} × {height}, {} fps", video.fps);
        Ok((
            Self {
                stream,
                file: Some(file),
                finished_bytes: 0,
                handler: Arc::clone(handler),
            },
            info,
        ))
    }
}

impl VideoFile {
    fn new(path: &Path, handler: &Arc<dyn Handler>) -> Result<Self, CaptureError> {
        let recording = SCRecordingOutputConfiguration::new()
            .map_err(map_error)?
            .with_output_url(path)
            .map_err(|error| CaptureError::Platform(error.to_string()))?
            .with_video_codec(SCRecordingOutputCodec::HEVC)
            .with_output_file_type(SCRecordingOutputFileType::MP4);

        let finished = Arc::new((Mutex::new(false), Condvar::new()));
        let on_finish = Arc::clone(&finished);
        let on_fail = Arc::clone(&finished);
        let fail_handler = Arc::clone(handler);
        let output = SCRecordingOutput::new_with_delegate(
            &recording,
            RecordingCallbacks::new()
                .on_finish(move || mark_finished(&on_finish))
                .on_fail(move |error| {
                    fail_handler.failed(format!("Video recording failed: {error}"));
                    mark_finished(&on_fail);
                }),
        )
        .ok_or_else(|| CaptureError::Platform("could not create the video recording".into()))?;
        Ok(Self {
            output,
            path: path.to_path_buf(),
            finished,
        })
    }

    fn wait_until_finished(&self) {
        let (lock, condvar) = &*self.finished;
        let done = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = condvar
            .wait_timeout_while(done, VIDEO_FINISH_TIMEOUT, |done| !*done)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

fn mark_finished(finished: &(Mutex<bool>, Condvar)) {
    let (lock, condvar) = finished;
    *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
    condvar.notify_all();
}

fn deliver(handler: &dyn Handler, source: Source, sample: &CMSampleBuffer) {
    let Some(time) = sample.presentation_timestamp().as_seconds() else {
        return;
    };
    if let Some((sample_rate, samples)) = mono_samples(sample) {
        handler.audio(AudioChunk {
            source,
            time,
            sample_rate,
            samples: &samples,
        });
    }
}

fn mono_samples(sample: &CMSampleBuffer) -> Option<(u32, Vec<f32>)> {
    let format = sample.format_description()?;
    let sample_rate = format.audio_sample_rate()?.round() as u32;
    let bits = format.audio_bits_per_channel()?;
    let is_float = format.audio_is_float();
    let frames = usize::try_from(sample.num_samples()).ok()?;
    let buffers = sample.audio_buffer_list().ok()?;

    let mut mono = vec![0.0f32; frames];
    let mut channels = 0;
    for buffer in buffers.iter() {
        let count = buffer.number_channels as usize;
        if count == 0 {
            continue;
        }
        let values = decode(buffer.data(), bits, is_float)?;
        for (frame, values) in mono.iter_mut().zip(values.chunks_exact(count)) {
            *frame += values.iter().sum::<f32>();
        }
        channels += count;
    }
    if channels == 0 {
        return None;
    }
    let scale = 1.0 / channels as f32;
    mono.iter_mut().for_each(|value| *value *= scale);
    Some((sample_rate, mono))
}

fn decode(bytes: &[u8], bits: u32, is_float: bool) -> Option<Vec<f32>> {
    match (is_float, bits) {
        (true, 32) => Some(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_ne_bytes(*b))
                .collect(),
        ),
        (false, 16) => Some(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| f32::from(i16::from_ne_bytes(*b)) / 32_768.0)
                .collect(),
        ),
        (false, 32) => Some(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| i32::from_ne_bytes(*b) as f32 / 2_147_483_648.0)
                .collect(),
        ),
        _ => None,
    }
}

fn map_error(error: SCError) -> CaptureError {
    match &error {
        SCError::NoShareableContent(_) | SCError::PermissionDenied(_) => {
            CaptureError::Permission(error.to_string())
        }
        _ if error.stream_error_code() == Some(SCStreamErrorCode::UserDeclined) => {
            CaptureError::Permission(error.to_string())
        }
        _ => CaptureError::Platform(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_float_and_integer_samples() {
        let float: Vec<u8> = [0.5f32, -0.25]
            .iter()
            .flat_map(|v| v.to_ne_bytes())
            .collect();
        assert_eq!(decode(&float, 32, true), Some(vec![0.5, -0.25]));
        let int: Vec<u8> = [16_384i16, -32_768]
            .iter()
            .flat_map(|v| v.to_ne_bytes())
            .collect();
        assert_eq!(decode(&int, 16, false), Some(vec![0.5, -1.0]));
        assert_eq!(decode(&int, 24, false), None);
    }
}
