//! `debrief audio-test`: records a call in every way Windows offers at once,
//! to find out which of them hears everyone (debrief-38). The report has only
//! numbers and device names.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::Context;
use chrono::Local;
use debrief_capture::{
    AudioChunk, Capture, Handler, MicrophoneSource, Options, SystemAudio, now, outputs,
};
use debrief_core::recording::{TrackStats, TrackWriter};

use crate::format::{clock, parse_duration};

const REPORT_FILE: &str = "report.txt";
/// Quieter than any speech.
const SOUND: f32 = 0.001;
/// An output this loud should be heard by the other ways too.
const CLEAR_SOUND: f32 = 0.005;
const SECONDS_PER_MARK: usize = 5;

#[derive(clap::Args)]
pub struct Args {
    /// New folder for the recordings and the report, for example "teams".
    folder: Option<PathBuf>,
    /// Stop after this much time, for example 90s or 5m. Default: when you press Ctrl+C.
    #[arg(long, value_parser = parse_duration)]
    duration: Option<Duration>,
}

pub fn run(args: Args) -> anyhow::Result<()> {
    let folder = args.folder.unwrap_or_else(|| {
        Local::now()
            .format("audio-test %Y-%m-%d %H-%M-%S")
            .to_string()
            .into()
    });
    fs::create_dir(&folder)
        .with_context(|| format!("could not create a new folder {}", folder.display()))?;

    let stop = Arc::new(AtomicBool::new(false));
    let on_ctrl_c = Arc::clone(&stop);
    ctrlc::set_handler(move || on_ctrl_c.store(true, Ordering::SeqCst))
        .context("could not catch Ctrl+C")?;

    let started = now();
    let ways = start(&folder, started)?;
    println!("Recording to {}", folder.display());
    for way in &ways {
        println!("  {:<8} {}", way.short, way.name);
        if let Some(problem) = &lock(&way.heard.0).problem {
            println!("           {problem}");
        }
    }
    println!("Press Ctrl+C to stop. # means there is sound now.");

    while !stop.load(Ordering::SeqCst)
        && args
            .duration
            .is_none_or(|duration| now() - started < duration.as_secs_f64())
    {
        thread::sleep(Duration::from_millis(500));
        let seconds = now() - started;
        let marks: Vec<String> = ways
            .iter()
            .map(|way| format!("{} {}", way.short, mark(way.peak_near(seconds))))
            .collect();
        print!("\r{}  {}  ", clock(seconds), marks.join("  "));
        let _ = io::stdout().flush();
    }
    println!("\n");

    let seconds = now() - started;
    let results = ways
        .into_iter()
        .map(Way::finish)
        .collect::<anyhow::Result<Vec<_>>>()?;
    let report = report(&results, seconds);
    fs::write(folder.join(REPORT_FILE), &report)
        .with_context(|| format!("could not write {REPORT_FILE}"))?;
    println!("{report}");
    println!("Saved to {}", folder.join(REPORT_FILE).display());
    Ok(())
}

/// One way to record, with its own file.
struct Way {
    kind: Kind,
    short: String,
    name: String,
    file: String,
    heard: Arc<Heard>,
    /// `None` when it could not start.
    capture: Option<Capture>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Microphone,
    /// One output device, which hears all that it plays.
    Output,
    /// A way that should hear what the outputs play.
    Candidate,
}

fn start(folder: &Path, started: f64) -> anyhow::Result<Vec<Way>> {
    let system = |system_audio| Options {
        microphone: None,
        system_audio: Some(system_audio),
        video: None,
    };
    let mut plans = vec![
        (
            Kind::Microphone,
            "mic".to_string(),
            "Microphone".to_string(),
            Options {
                microphone: Some(MicrophoneSource::Default),
                system_audio: None,
                video: None,
            },
        ),
        (
            Kind::Candidate,
            "apps".to_string(),
            "All apps but Debrief".to_string(),
            system(SystemAudio::OtherApps),
        ),
        (
            Kind::Candidate,
            "default".to_string(),
            "The default output, also after it changes".to_string(),
            system(SystemAudio::DefaultOutput),
        ),
    ];
    for (index, output) in outputs()?.into_iter().enumerate() {
        let default = match (output.is_default, output.is_default_for_calls) {
            (true, true) => " (default, also for calls)",
            (true, false) => " (default)",
            (false, true) => " (default for calls)",
            (false, false) => "",
        };
        plans.push((
            Kind::Output,
            format!("output{}", index + 1),
            format!("{}{default}", output.name),
            system(SystemAudio::Output { id: output.id }),
        ));
    }
    plans
        .into_iter()
        .map(|(kind, short, name, options)| {
            let file = format!("{short}.wav");
            let heard = Arc::new(Heard(Mutex::new(Track {
                started,
                writer: Some(TrackWriter::create(&folder.join(&file))?),
                peaks: Vec::new(),
                delays: None,
                problem: None,
            })));
            let handler: Arc<dyn Handler> = Arc::clone(&heard) as _;
            let (name, capture) = match Capture::start(&options, handler) {
                Ok(capture) => {
                    let name = match &capture.info().microphone {
                        Some(microphone) => format!("{name}: {microphone}"),
                        None => name,
                    };
                    (name, Some(capture))
                }
                Err(error) => {
                    lock(&heard.0).problem = Some(error.to_string());
                    (name, None)
                }
            };
            Ok(Way {
                kind,
                short,
                name,
                file,
                heard,
                capture,
            })
        })
        .collect()
}

impl Way {
    /// The loudest sample in the last second or so.
    fn peak_near(&self, seconds: f64) -> f32 {
        let track = lock(&self.heard.0);
        let second = seconds as usize;
        (second.saturating_sub(1)..=second)
            .filter_map(|second| track.peaks.get(second))
            .fold(0.0, |peak, &value| peak.max(value))
    }

    fn finish(self) -> anyhow::Result<Result> {
        if let Some(capture) = self.capture {
            capture.stop()?;
        }
        let mut track = lock(&self.heard.0);
        let stats = match track.writer.take() {
            Some(writer) => writer.finish()?,
            None => TrackStats::default(),
        };
        Ok(Result {
            kind: self.kind,
            name: self.name,
            file: self.file,
            stats,
            peaks: std::mem::take(&mut track.peaks),
            delays: track.delays,
            problem: track.problem.take(),
        })
    }
}

struct Heard(Mutex<Track>);

struct Track {
    started: f64,
    writer: Option<TrackWriter>,
    /// The loudest sample in each second.
    peaks: Vec<f32>,
    /// The shortest and longest time from a packet's end to its arrival.
    delays: Option<(f64, f64)>,
    problem: Option<String>,
}

impl Handler for Heard {
    fn audio(&self, chunk: AudioChunk<'_>) {
        if chunk.samples.is_empty() {
            return;
        }
        let arrived = now();
        let mut track = lock(&self.0);
        let at = chunk.time - track.started;
        let end = chunk.time + chunk.samples.len() as f64 / f64::from(chunk.sample_rate);
        let delay = arrived - end;
        track.delays = Some(match track.delays {
            Some((shortest, longest)) => (delay.min(shortest), delay.max(longest)),
            None => (delay, delay),
        });
        let second = at.max(0.0) as usize;
        if track.peaks.len() <= second {
            track.peaks.resize(second + 1, 0.0);
        }
        track.peaks[second] = chunk
            .samples
            .iter()
            .fold(track.peaks[second], |peak, sample| peak.max(sample.abs()));
        let written = track
            .writer
            .as_mut()
            .map(|writer| writer.write(at, chunk.sample_rate, chunk.samples));
        if let Some(Err(error)) = written {
            track.problem.get_or_insert(error.to_string());
        }
    }

    fn failed(&self, message: String) {
        lock(&self.0).problem.get_or_insert(message);
    }
}

struct Result {
    kind: Kind,
    name: String,
    file: String,
    stats: TrackStats,
    peaks: Vec<f32>,
    delays: Option<(f64, f64)>,
    problem: Option<String>,
}

fn report(results: &[Result], seconds: f64) -> String {
    let mut text = format!(
        "Debrief {} audio test, Windows {}\nRecorded {}. In the lines below, # is sound and . is silence, {SECONDS_PER_MARK} seconds each.\n",
        env!("CARGO_PKG_VERSION"),
        windows_version(),
        clock(seconds),
    );
    let outputs: Vec<&[f32]> = results
        .iter()
        .filter(|result| result.kind == Kind::Output)
        .map(|result| result.peaks.as_slice())
        .collect();
    for result in results {
        let with_sound = result.peaks.iter().filter(|&&peak| peak >= SOUND).count();
        let stats = &result.stats;
        let _ = write!(
            text,
            "\n{} ({})\n  sound in {with_sound} s, loudest {:.4}, {} timing fixes, {:.1} s of silence added, rates {:?}\n",
            result.name,
            result.file,
            stats.peak,
            stats.gaps_filled + stats.overlaps_trimmed,
            stats.silence_added_ms / 1000.0,
            stats.source_rates,
        );
        if let Some((shortest, longest)) = result.delays {
            let _ = writeln!(
                text,
                "  packets arrive {:.0} to {:.0} ms after their time",
                shortest * 1000.0,
                longest * 1000.0
            );
        }
        if result.kind == Kind::Candidate {
            let missed = missed(&result.peaks, &outputs);
            let _ = writeln!(text, "  missed {missed} s that an output played");
        }
        if let Some(problem) = &result.problem {
            let _ = writeln!(text, "  problem: {problem}");
        }
        let _ = writeln!(text, "  {}", strip(&result.peaks, seconds));
    }
    text
}

/// Seconds in which an output played and this way heard nothing, not even in
/// the seconds next to it: the ways don't hear a sound at exactly the same time.
fn missed(heard: &[f32], outputs: &[&[f32]]) -> usize {
    let silent = |second: usize| heard.get(second).is_none_or(|&peak| peak < SOUND);
    let seconds = outputs.iter().map(|peaks| peaks.len()).max().unwrap_or(0);
    (0..seconds)
        .filter(|&second| {
            outputs
                .iter()
                .any(|peaks| peaks.get(second).is_some_and(|&peak| peak >= CLEAR_SOUND))
        })
        .filter(|&second| (second.saturating_sub(1)..=second + 1).all(silent))
        .count()
}

fn strip(peaks: &[f32], seconds: f64) -> String {
    let marks = (seconds / SECONDS_PER_MARK as f64).ceil() as usize;
    (0..marks)
        .map(|index| {
            let from = index * SECONDS_PER_MARK;
            let loudest = peaks
                .iter()
                .skip(from)
                .take(SECONDS_PER_MARK)
                .fold(0.0, |peak: f32, &value| peak.max(value));
            mark(loudest)
        })
        .collect()
}

fn mark(peak: f32) -> char {
    if peak >= SOUND { '#' } else { '.' }
}

/// For example "10.0.19045.3803".
fn windows_version() -> String {
    let output = Command::new("cmd").args(["/C", "ver"]).output();
    let text = output
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .find(|part| part.contains('.'))
        .unwrap_or("unknown")
        .to_string()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_silence_during_a_sound_counts_as_missed() {
        let output = [0.0, 0.2, 0.2, 0.2, 0.2, 0.0];
        assert_eq!(missed(&output, &[&output]), 0);
        assert_eq!(missed(&[0.0; 6], &[&output]), 4);
        // One second late is still heard; the rest of the sound isn't.
        assert_eq!(missed(&[0.0, 0.0, 0.2], &[&output]), 1);
        assert_eq!(missed(&[], &[&[0.0, 0.2], &output]), 4);
    }

    #[test]
    fn a_strip_has_a_mark_for_every_five_seconds() {
        let mut peaks = vec![0.0; 12];
        peaks[6] = 0.1;
        assert_eq!(strip(&peaks, 12.0), ".#.");
        assert_eq!(strip(&[], 7.0), "..");
    }
}
