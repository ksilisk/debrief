//! `debrief calls`: which apps use the microphone, to check what call
//! detection sees during a real call.

use std::collections::BTreeMap;
use std::thread;
use std::time::{Duration, Instant};

use chrono::Local;
use debrief_capture::{AudioProcess, audio_processes, call_app};

use crate::format::table;

const EVERY: Duration = Duration::from_secs(2);

#[derive(clap::Args)]
pub struct Args {
    /// Keep checking, and print when an app starts or stops using the microphone.
    #[arg(long)]
    watch: bool,
    /// List every process that uses sound, not only those using the microphone.
    #[arg(long, conflicts_with = "watch")]
    all: bool,
}

pub fn run(args: Args) -> anyhow::Result<()> {
    if args.watch { watch() } else { list(args.all) }
}

fn list(all: bool) -> anyhow::Result<()> {
    let processes: Vec<AudioProcess> = others(audio_processes()?)
        .filter(|process| all || process.input)
        .collect();
    if processes.is_empty() {
        println!(
            "{}",
            if all {
                "No process uses sound now."
            } else {
                "No app is using the microphone now."
            }
        );
        return Ok(());
    }
    let mut rows = vec![
        ["PID", "Bundle ID", "Microphone", "Plays sound", "Call app"]
            .map(str::to_string)
            .to_vec(),
    ];
    rows.extend(processes.iter().map(|process| {
        vec![
            process.pid.to_string(),
            bundle_label(&process.bundle_id),
            yes_no(process.input),
            yes_no(process.output),
            call_app(&process.bundle_id).map_or("-".to_string(), |app| app.name.to_string()),
        ]
    }));
    println!("{}", table(&rows));
    Ok(())
}

/// What the watch last saw of a process: since when it records, and since
/// when it plays sound (followed for call apps only).
struct Seen {
    bundle_id: String,
    input: Option<Instant>,
    output: Option<Instant>,
}

fn watch() -> anyhow::Result<()> {
    println!(
        "Checking every {} s which apps use the microphone, and when call apps play sound. \
         Join a call; Ctrl+C stops.",
        EVERY.as_secs()
    );
    let mut seen: BTreeMap<i32, Seen> = BTreeMap::new();
    let mut first = true;
    loop {
        let now: BTreeMap<i32, AudioProcess> = others(audio_processes()?)
            .map(|process| (process.pid, process))
            .collect();
        for (pid, process) in &now {
            let call = call_app(&process.bundle_id).is_some();
            let entry = seen.entry(*pid).or_insert_with(|| Seen {
                bundle_id: process.bundle_id.clone(),
                input: None,
                output: None,
            });
            change(
                &mut entry.input,
                process.input,
                first,
                "using the microphone",
                &process.bundle_id,
            );
            change(
                &mut entry.output,
                call && process.output,
                first,
                "playing sound",
                &process.bundle_id,
            );
        }
        seen.retain(|pid, entry| {
            if now.contains_key(pid) {
                return true;
            }
            change(
                &mut entry.input,
                false,
                false,
                "using the microphone",
                &entry.bundle_id,
            );
            change(
                &mut entry.output,
                false,
                false,
                "playing sound",
                &entry.bundle_id,
            );
            false
        });
        if first && !now.values().any(|process| process.input) {
            println!("{}  No app is using the microphone now.", clock());
        }
        first = false;
        thread::sleep(EVERY);
    }
}

/// Prints a start or a stop of `what`, with how long it lasted.
fn change(since: &mut Option<Instant>, on: bool, first: bool, what: &str, bundle_id: &str) {
    match (since.as_ref(), on) {
        (None, true) => {
            let verb = if first { "is" } else { "started" };
            println!("{}  {} {verb} {what}", clock(), describe(bundle_id));
            *since = Some(Instant::now());
        }
        (Some(start), false) => {
            println!(
                "{}  {} stopped {what} after {}",
                clock(),
                describe(bundle_id),
                took(start.elapsed())
            );
            *since = None;
        }
        _ => {}
    }
}

/// Every process but this one.
fn others(processes: Vec<AudioProcess>) -> impl Iterator<Item = AudioProcess> {
    let own = i32::try_from(std::process::id()).unwrap_or(-1);
    processes
        .into_iter()
        .filter(move |process| process.pid != own)
}

fn describe(bundle_id: &str) -> String {
    match call_app(bundle_id) {
        Some(app) => format!("{} ({bundle_id}, a call app)", app.name),
        None => format!("{} (not a call app)", bundle_label(bundle_id)),
    }
}

fn bundle_label(bundle_id: &str) -> String {
    if bundle_id.is_empty() {
        "a process without a bundle ID".to_string()
    } else {
        bundle_id.to_string()
    }
}

fn yes_no(value: bool) -> String {
    if value { "yes" } else { "no" }.to_string()
}

fn clock() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

fn took(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min {} s", seconds / 60, seconds % 60),
        _ => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
    }
}
