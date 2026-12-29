//! One WASAPI stream: a microphone, or the sound of an output (loopback).

use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_E_UNSUPPORTED_FORMAT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Error, Result};

use super::{Com, activate, describe, devices, failed, now};
use crate::{AudioChunk, CaptureError, Handler, Source};

/// In units of 100 ns: one second, so a slow disk doesn't lose audio.
const BUFFER: i64 = 10_000_000;
/// An output that plays nothing sends no events, so the thread also wakes up
/// by itself to see whether it should stop.
const WAKE_UP_MS: u32 = 100;
/// A packet's time further than this from its arrival is wrong.
const LATEST_ARRIVAL_SECONDS: f64 = 2.0;
/// Packets without a time follow each other when they are at least this close.
const SAME_RUN_SECONDS: f64 = 0.2;

#[derive(Debug, Clone)]
pub enum Input {
    Microphone { id: String },
    Output { id: String },
    DefaultOutput,
    OtherApps,
}

impl Input {
    fn source(&self) -> Source {
        match self {
            Input::Microphone { .. } => Source::Microphone,
            Input::Output { .. } | Input::DefaultOutput | Input::OtherApps => Source::System,
        }
    }

    fn name(&self) -> &'static str {
        match self.source() {
            Source::Microphone => "The microphone",
            Source::System => "System audio",
        }
    }
}

/// Records on a thread of its own until dropped.
pub struct Stream {
    running: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Stream {
    /// Returns once the audio is running.
    pub fn start(
        input: Input,
        handler: Arc<dyn Handler>,
    ) -> std::result::Result<Self, CaptureError> {
        let running = Arc::new(AtomicBool::new(true));
        let keep_running = Arc::clone(&running);
        let (sender, started) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("debrief-audio".into())
            .spawn(move || {
                let _com = Com::start();
                let client = match Client::open(&input) {
                    Ok(client) => client,
                    Err(error) => {
                        let _ = sender.send(Err(start_error(&input, &error)));
                        return;
                    }
                };
                let _ = sender.send(Ok(()));
                if let Err(error) = client.record(&keep_running, input.source(), handler.as_ref()) {
                    handler.failed(format!("{} stopped: {}", input.name(), describe(&error)));
                }
            })
            .map_err(|error| CaptureError::Platform(error.to_string()))?;
        let stream = Self {
            running,
            worker: Some(worker),
        };
        started
            .recv()
            .unwrap_or_else(|_| Err(CaptureError::Platform("The audio thread ended".into())))?;
        Ok(stream)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn start_error(input: &Input, error: &Error) -> CaptureError {
    match input {
        Input::Microphone { .. } if error.code() == E_ACCESSDENIED => CaptureError::Platform(
            "Windows does not let apps use the microphone. In Settings > Privacy > Microphone, \
             turn on \"Allow desktop apps to access your microphone\""
                .into(),
        ),
        _ => failed(&format!("{}: starting", input.name()), error),
    }
}

/// 32-bit float samples, the only kind Debrief asks for.
#[derive(Debug, Clone, Copy)]
struct Format {
    sample_rate: u32,
    channels: usize,
}

struct Client {
    audio: IAudioClient,
    packets: IAudioCaptureClient,
    ready: Event,
    format: Format,
}

impl Client {
    fn open(input: &Input) -> Result<Self> {
        let (audio, format) = match input {
            Input::Microphone { id } => open_device(id, 0)?,
            Input::Output { id } => open_device(id, AUDCLNT_STREAMFLAGS_LOOPBACK)?,
            Input::DefaultOutput => open_shared(activate::default_output()?)?,
            Input::OtherApps => open_shared(activate::other_apps()?)?,
        };
        let ready = Event::new()?;
        let packets = unsafe {
            audio.SetEventHandle(ready.0)?;
            let packets = audio.GetService()?;
            audio.Start()?;
            packets
        };
        Ok(Self {
            audio,
            packets,
            ready,
            format,
        })
    }

    fn record(&self, running: &AtomicBool, source: Source, handler: &dyn Handler) -> Result<()> {
        // An output that plays nothing sends no packets, and the recording's
        // clock starts with the first chunk.
        handler.audio(AudioChunk {
            source,
            time: now(),
            sample_rate: self.format.sample_rate,
            samples: &[],
        });
        let mut previous_end = None;
        while running.load(Ordering::Relaxed) {
            unsafe { WaitForSingleObject(self.ready.0, WAKE_UP_MS) };
            self.read(source, handler, &mut previous_end)?;
        }
        unsafe { self.audio.Stop() }
    }

    /// Hands over every packet that is ready.
    fn read(
        &self,
        source: Source,
        handler: &dyn Handler,
        previous_end: &mut Option<f64>,
    ) -> Result<()> {
        let Format {
            sample_rate,
            channels,
        } = self.format;
        let scale = match source {
            Source::Microphone => 1.0 / channels as f32,
            // Windows plays stereo on the first two channels of a surround output.
            Source::System => 1.0 / channels.min(2) as f32,
        };
        while unsafe { self.packets.GetNextPacketSize()? } > 0 {
            let (mut data, mut frames, mut flags, mut stamp) = (std::ptr::null_mut(), 0, 0, 0);
            unsafe {
                self.packets.GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut flags,
                    None,
                    Some(&mut stamp),
                )?;
            }
            if frames == 0 {
                break;
            }
            let has = |flag: i32| flags & flag as u32 != 0;
            let samples = if has(AUDCLNT_BUFFERFLAGS_SILENT.0) || data.is_null() {
                vec![0.0; frames as usize]
            } else {
                // SAFETY: the packet has `frames` frames of `format`, until ReleaseBuffer.
                mono(
                    unsafe {
                        slice::from_raw_parts(data.cast::<f32>(), frames as usize * channels)
                    },
                    channels,
                    scale,
                )
            };
            unsafe { self.packets.ReleaseBuffer(frames)? };
            let stamp = (!has(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0)).then(|| stamp as f64 / 1e7);
            let seconds = f64::from(frames) / f64::from(sample_rate);
            let time = packet_time(stamp, now() - seconds, *previous_end);
            *previous_end = Some(time + seconds);
            handler.audio(AudioChunk {
                source,
                time,
                sample_rate,
                samples: &samples,
            });
        }
        Ok(())
    }
}

/// Records a device in the format that Windows mixes its sound in.
fn open_device(id: &str, flags: u32) -> Result<(IAudioClient, Format)> {
    unsafe {
        let audio: IAudioClient = devices::get(id)?.Activate(CLSCTX_ALL, None)?;
        let mix = audio.GetMixFormat()?;
        let opened = float_format(mix)
            .ok_or_else(|| Error::from(AUDCLNT_E_UNSUPPORTED_FORMAT))
            .and_then(|format| {
                let flags = flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
                audio.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, mix, None)?;
                Ok(format)
            });
        CoTaskMemFree(Some(mix.cast()));
        Ok((audio, opened?))
    }
}

/// Clients without a device have no format of their own: Windows converts to this one.
fn open_shared(audio: IAudioClient) -> Result<(IAudioClient, Format)> {
    const SAMPLE_RATE: u32 = 48_000;
    const CHANNELS: u16 = 2;
    const FRAME_BYTES: u16 = CHANNELS * size_of::<f32>() as u16;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: CHANNELS,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * u32::from(FRAME_BYTES),
        nBlockAlign: FRAME_BYTES,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
        | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    unsafe { audio.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &format, None)? };
    Ok((
        audio,
        Format {
            sample_rate: SAMPLE_RATE,
            channels: usize::from(CHANNELS),
        },
    ))
}

/// `None` when the samples aren't 32-bit floats, which Windows always mixes in.
///
/// SAFETY: `format` comes from `GetMixFormat`.
unsafe fn float_format(format: *const WAVEFORMATEX) -> Option<Format> {
    let basic = unsafe { *format };
    let tag = u32::from(basic.wFormatTag);
    let is_float = tag == WAVE_FORMAT_IEEE_FLOAT
        || tag == WAVE_FORMAT_EXTENSIBLE && {
            let extended = unsafe { *format.cast::<WAVEFORMATEXTENSIBLE>() };
            let kind = extended.SubFormat;
            kind == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        };
    (is_float && basic.wBitsPerSample == 32 && basic.nChannels > 0).then_some(Format {
        sample_rate: basic.nSamplesPerSec,
        channels: usize::from(basic.nChannels),
    })
}

/// The packet's own time in seconds. When that is missing or wrong, the packet
/// follows the previous one, or counts from its arrival after a break.
fn packet_time(stamp: Option<f64>, arrived: f64, previous_end: Option<f64>) -> f64 {
    let near = |time: &f64, seconds: f64| (time - arrived).abs() < seconds;
    stamp
        .filter(|stamp| near(stamp, LATEST_ARRIVAL_SECONDS))
        .or(previous_end.filter(|end| near(end, SAME_RUN_SECONDS)))
        .unwrap_or(arrived)
}

fn mono(samples: &[f32], channels: usize, scale: f32) -> Vec<f32> {
    samples
        .chunks_exact(channels)
        .map(|frame| (frame.iter().sum::<f32>() * scale).clamp(-1.0, 1.0))
        .collect()
}

struct Event(HANDLE);

impl Event {
    fn new() -> Result<Self> {
        unsafe { CreateEventW(None, false, false, None) }.map(Self)
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_become_one() {
        assert_eq!(mono(&[0.5, 0.25, -1.0, 0.0], 2, 0.5), [0.375, -0.5]);
        assert_eq!(mono(&[0.5, 0.5, 0.0, 0.0], 4, 0.5), [0.5]);
        assert_eq!(mono(&[1.0, 1.0, 1.0, 1.0], 4, 0.5), [1.0]);
    }

    #[test]
    fn a_wrong_packet_time_is_replaced() {
        assert_eq!(packet_time(Some(99.98), 100.0, Some(99.9)), 99.98);
        assert_eq!(packet_time(Some(0.0), 100.0, Some(99.9)), 99.9);
        assert_eq!(packet_time(None, 100.0, Some(90.0)), 100.0);
        assert_eq!(packet_time(None, 100.0, None), 100.0);
    }
}
