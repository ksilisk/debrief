//! Recording of the microphone, system audio and screen. Each OS gets its own
//! module behind this interface.

use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use crate::windows as platform;

#[cfg(not(any(target_os = "macos", windows)))]
mod unsupported;
#[cfg(not(any(target_os = "macos", windows)))]
use unsupported as platform;

mod calls;
mod recorder;

pub use calls::{CallApp, call_app};

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("recording is not supported on this system yet")]
    Unsupported,
    #[error(
        "no permission to record the screen and system audio: {0}. Allow the app you run \
         `debrief` from (for example Terminal) in System Settings > Privacy & Security > \
         Screen & System Audio Recording, then restart that app"
    )]
    Permission(String),
    #[error("{0} was not found. Run `debrief sources` to see what is available")]
    NotFound(String),
    #[error("{0}")]
    Platform(String),
}

#[derive(Debug, Clone)]
pub struct Microphone {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone)]
pub struct App {
    pub name: String,
    pub bundle_id: String,
}

#[derive(Debug, Clone)]
pub struct Display {
    pub id: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct Window {
    pub id: u32,
    pub app: String,
    pub title: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct Sources {
    pub microphones: Vec<Microphone>,
    pub apps: Vec<App>,
    pub displays: Vec<Display>,
    pub windows: Vec<Window>,
}

pub fn sources() -> Result<Sources, CaptureError> {
    platform::sources()
}

/// A device that plays sound, such as speakers or headphones.
#[cfg(windows)]
#[derive(Debug, Clone)]
pub struct Output {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    /// The default that call apps use; Windows keeps it apart.
    pub is_default_for_calls: bool,
}

#[cfg(windows)]
pub fn outputs() -> Result<Vec<Output>, CaptureError> {
    platform::outputs()
}

/// Seconds on the clock that audio chunk times use, before a capture starts.
#[cfg(windows)]
pub fn now() -> f64 {
    platform::now()
}

/// A process that uses sound through Core Audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioProcess {
    pub pid: i32,
    /// Empty for a process that has none.
    pub bundle_id: String,
    /// Records now: has the microphone or another input open.
    pub input: bool,
    /// Plays sound now.
    pub output: bool,
}

/// The processes that use sound. Reading the list needs no permission and
/// hears nothing.
pub fn audio_processes() -> Result<Vec<AudioProcess>, CaptureError> {
    platform::audio_processes()
}

/// What the system must allow before a recording works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// The Me track.
    Microphone,
    /// The capture stream, which the microphone and the video need.
    ScreenRecording,
    /// The Them track.
    SystemAudio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Allowed,
    Denied,
    /// [`request`] can show the system prompt.
    NotAsked,
    /// The system gives no answer.
    Unknown,
}

pub fn access(permission: Permission) -> Access {
    platform::access(permission)
}

/// Shows the system prompt when the user hasn't answered it yet, waits for the
/// answer and returns the access after it. Blocks, so call it off the main thread.
pub fn request(permission: Permission) -> Access {
    platform::request(permission)
}

/// Joins video files into one without re-encoding. Each part is placed at its
/// start in seconds; a gap before a part stays empty.
pub fn join_videos(parts: &[(PathBuf, f64)], output: &Path) -> Result<(), CaptureError> {
    platform::join_videos(parts, output)
}

#[derive(Debug, Clone)]
pub enum SystemAudio {
    AllApps,
    /// Also includes the app's helper processes (bundle IDs that start with
    /// `bundle_id.`). The app may start after the recording does.
    App {
        bundle_id: String,
    },
    /// Every app but this one, on any output.
    #[cfg(windows)]
    OtherApps,
    /// What the default output plays, also after the default changes.
    #[cfg(windows)]
    DefaultOutput,
    /// What one output plays, by its ID from [`outputs`].
    #[cfg(windows)]
    Output {
        id: String,
    },
}

#[derive(Debug, Clone, Copy)]
pub enum VideoTarget {
    MainDisplay,
    Display(u32),
    Window(u32),
}

#[derive(Debug, Clone)]
pub struct Video {
    pub target: VideoTarget,
    pub fps: u32,
    /// The first file; after a pause, [`Capture::resume_video`] names the next one.
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub enum MicrophoneSource {
    /// The system default, or the first microphone when there is none.
    Default,
    /// A microphone ID from [`sources`].
    Device { id: String },
}

#[derive(Debug, Clone)]
pub struct Options {
    /// `None` records no microphone.
    pub microphone: Option<MicrophoneSource>,
    /// `None` records no system audio.
    pub system_audio: Option<SystemAudio>,
    pub video: Option<Video>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Microphone,
    System,
}

/// Mono audio. `time` is in seconds on a clock shared by both sources.
#[derive(Debug)]
pub struct AudioChunk<'a> {
    pub source: Source,
    pub time: f64,
    pub sample_rate: u32,
    pub samples: &'a [f32],
}

/// Called from capture threads.
pub trait Handler: Send + Sync + 'static {
    fn audio(&self, chunk: AudioChunk<'_>);
    fn failed(&self, message: String);
}

/// What the capture actually uses, after defaults and lookups.
#[derive(Debug, Clone)]
pub struct CaptureInfo {
    /// `None` when the microphone is not recorded.
    pub microphone: Option<String>,
    /// `None` when the system audio is not recorded.
    pub system_audio: Option<String>,
    pub video: Option<String>,
}

pub struct Capture(platform::Capture);

impl Capture {
    pub fn start(options: &Options, handler: Arc<dyn Handler>) -> Result<Self, CaptureError> {
        platform::Capture::start(options, handler).map(Self)
    }

    pub fn info(&self) -> &CaptureInfo {
        self.0.info()
    }

    /// Seconds on the clock that audio chunk times use.
    pub fn now(&self) -> f64 {
        self.0.now()
    }

    /// Total size of the video files so far.
    pub fn video_bytes(&self) -> Option<u64> {
        self.0.video_bytes()
    }

    /// Closes the current video file. The screen is not recorded until
    /// [`Capture::resume_video`].
    pub fn pause_video(&mut self) -> Result<(), CaptureError> {
        self.0.pause_video()
    }

    /// Continues the video in a new file.
    pub fn resume_video(&mut self, path: &Path) -> Result<(), CaptureError> {
        self.0.resume_video(path)
    }

    /// Stops recording and waits until the video file is complete.
    pub fn stop(self) -> Result<(), CaptureError> {
        self.0.stop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_can_be_shared_between_threads() {
        fn shareable<T: Send + Sync>() {}
        shareable::<Capture>();
    }
}
