//! Turns recordings into transcripts and summaries, one meeting at a time, on a
//! worker thread. The steps are the same as `debrief process`; the window and
//! the menu bar follow the progress.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use debrief_core::meeting::{self, Meeting, Step, StepStatus};
use debrief_core::process::{self, Event, ProcessError, Transcriber};
use debrief_core::recording::Track;
use debrief_core::repair::repair;
use debrief_core::summary::Summarizer;
use debrief_summarize::RemoteModel;
use debrief_transcribe::Whisper;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::library::{self, Queued, SHOWN_STEPS, Status};
use crate::phase::{self, Phase};
use crate::{notify, recording, speech_models, tray};

const PROGRESS: &str = "processing-progress";
const FINISHED: &str = "processing-finished";
/// The meeting list changed: a meeting started, finished or moved in the queue.
pub const MEETINGS_CHANGED: &str = "meetings-changed";
/// A meeting got a new title and maybe a new folder.
const RENAMED: &str = "meeting-renamed";

/// The window gets at most this many progress updates per second.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Everything that is not done yet, after a repair if the recording was cut off.
    Process,
    /// Only the summary, written again.
    Summarize,
}

struct Job {
    folder: PathBuf,
    kind: Kind,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub folder: String,
    pub title: String,
    pub steps: Vec<StepProgress>,
    /// The track being transcribed, and how much of it is done, from 0 to 1.
    pub track: Option<Track>,
    pub track_done: f32,
    pub percent: u8,
    pub seconds_left: Option<u64>,
    pub summary_characters: usize,
    pub transcribe_model: String,
    pub summary_model: Option<String>,
    /// The job writes the summary only.
    pub summary_only: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepProgress {
    pub step: Step,
    pub status: StepStatus,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finished {
    pub folder: String,
    pub title: String,
    /// What went wrong; `None` when everything that was asked for is done.
    pub problem: Option<String>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize)]
struct Renamed {
    from: String,
    to: String,
}

#[derive(Default)]
struct State {
    waiting: VecDeque<Job>,
    /// The meeting a job works on, from the moment it leaves `waiting`.
    running: Option<PathBuf>,
    current: Option<(PathBuf, Progress)>,
    worker: bool,
    /// Meetings that couldn't be transcribed because the model wasn't
    /// downloaded; they are processed once a download finishes.
    need_model: Vec<PathBuf>,
    /// New titles for meetings in the queue, saved once their jobs end.
    renames: HashMap<PathBuf, String>,
}

impl State {
    fn has(&self, folder: &Path) -> bool {
        self.waiting.iter().any(|job| job.folder == folder)
            || self.running.as_deref() == Some(folder)
    }

    /// Saves a waiting new title once the meeting has left the queue.
    fn rename_waiting(&mut self, folder: &Path) -> Option<Result<PathBuf, String>> {
        if self.has(folder) {
            return None;
        }
        let title = self.renames.remove(folder)?;
        Some(self.rename_now(folder, &title))
    }

    /// Runs with the lock held, so no job starts on the old folder meanwhile.
    fn rename_now(&mut self, folder: &Path, title: &str) -> Result<PathBuf, String> {
        let renamed = debrief_core::rename::rename(folder, title).map_err(|error| {
            log::warn!("Could not rename {}: {error}", folder.display());
            capitalized(&debrief_core::error_text(&error))
        })?;
        for waiting in &mut self.need_model {
            if waiting == folder {
                *waiting = renamed.clone();
            }
        }
        Ok(renamed)
    }
}

/// Kept in Tauri's managed state.
#[derive(Default)]
pub struct Queue {
    state: Mutex<State>,
    cancelled: Arc<AtomicBool>,
}

/// A meeting is being processed or waiting for it.
pub fn is_busy(app: &AppHandle) -> bool {
    lock(&app.state::<Queue>().state).worker
}

pub fn process(app: &AppHandle, folder: &Path) {
    enqueue(app, folder, Kind::Process);
}

/// A model finished downloading: processes the meetings that were waiting for one.
pub fn model_ready(app: &AppHandle) {
    let folders = std::mem::take(&mut lock(&app.state::<Queue>().state).need_model);
    for folder in folders {
        enqueue(app, &folder, Kind::Process);
    }
}

pub fn summarize(app: &AppHandle, folder: &Path) {
    enqueue(app, folder, Kind::Summarize);
}

/// The meeting went to the Trash, so it no longer waits for a model.
pub fn forget(app: &AppHandle, folder: &Path) {
    let folder = canonical(folder);
    lock(&app.state::<Queue>().state)
        .need_model
        .retain(|waiting| *waiting != folder);
}

/// Stops the meeting's processing, or takes it out of the queue. The steps that
/// are done stay done, so processing it again continues from there.
pub fn stop(app: &AppHandle, folder: &Path) {
    let queue = app.state::<Queue>();
    let folder = canonical(folder);
    let mut state = lock(&queue.state);
    state.waiting.retain(|job| job.folder != folder);
    if state.running.as_ref() == Some(&folder) {
        queue.cancelled.store(true, Ordering::SeqCst);
    }
    let renamed = state.rename_waiting(&folder);
    drop(state);
    if renamed_after_queue(app, &folder, renamed).is_some() {
        tray::refresh_recent(app);
    }
    emit(app, MEETINGS_CHANGED, ());
}

/// Gives the meeting a new title now, or once its jobs end when it is in the
/// queue: a running job saves `meeting.json` and needs its folder.
pub fn rename(app: &AppHandle, folder: &Path, title: &str) -> Result<(), String> {
    let folder = canonical(folder);
    let queue = app.state::<Queue>();
    let mut state = lock(&queue.state);
    let renamed = if state.has(&folder) {
        state
            .renames
            .insert(folder.clone(), title.trim().to_string());
        log::info!("{}: the new title waits for processing", folder.display());
        None
    } else {
        Some(state.rename_now(&folder, title)?)
    };
    drop(state);
    if let Some(renamed) = renamed {
        announce(app, &folder, &renamed);
    }
    emit(app, MEETINGS_CHANGED, ());
    tray::refresh_recent(app);
    Ok(())
}

/// What the queue knows about a meeting, for the meeting list.
pub fn queued(app: &AppHandle, folder: &Path) -> Queued {
    let folder = canonical(folder);
    let queue = app.state::<Queue>();
    let state = lock(&queue.state);
    Queued {
        status: status_of(&state, &folder),
        title: state.renames.get(&folder).cloned(),
    }
}

/// `Processing`, `Waiting` or `Summarizing` for a meeting in the queue.
fn status_of(state: &State, folder: &Path) -> Option<Status> {
    if let Some((_, progress)) = state
        .current
        .as_ref()
        .filter(|(current, _)| current == folder)
    {
        Some(if progress.summary_only {
            Status::Summarizing
        } else {
            Status::Processing
        })
    } else {
        state
            .waiting
            .iter()
            .find(|job| job.folder == folder)
            .map(|job| match job.kind {
                Kind::Process => Status::Waiting,
                Kind::Summarize => Status::Summarizing,
            })
    }
}

pub fn current(app: &AppHandle) -> Option<Progress> {
    lock(&app.state::<Queue>().state)
        .current
        .as_ref()
        .map(|(_, progress)| progress.clone())
}

fn enqueue(app: &AppHandle, folder: &Path, kind: Kind) {
    let queue = app.state::<Queue>();
    let folder = canonical(folder);
    let mut state = lock(&queue.state);
    if !state.has(&folder) {
        state.waiting.push_back(Job { folder, kind });
    }
    let start_worker = !state.worker;
    state.worker = true;
    drop(state);
    emit(app, MEETINGS_CHANGED, ());
    if start_worker {
        let app = app.clone();
        thread::spawn(move || work(&app));
    }
}

/// Runs the jobs until the queue is empty. Whisper is loaded once per run.
fn work(app: &AppHandle) {
    let queue = app.state::<Queue>();
    let mut whisper: Option<Whisper> = None;
    loop {
        let job = {
            let mut state = lock(&queue.state);
            match state.waiting.pop_front() {
                Some(job) => {
                    state.running = Some(job.folder.clone());
                    queue.cancelled.store(false, Ordering::SeqCst);
                    job
                }
                None => {
                    state.worker = false;
                    state.current = None;
                    break;
                }
            }
        };
        let started = Instant::now();
        let mut finished = run(app, &job, &mut whisper, &queue.cancelled);
        let seconds = started.elapsed().as_secs();
        match (&finished.problem, finished.cancelled) {
            (_, true) => log::info!("{}: stopped after {seconds} s", job.folder.display()),
            (Some(problem), false) => log::warn!("{}: {problem}", job.folder.display()),
            (None, false) => log::info!("{}: finished in {seconds} s", job.folder.display()),
        }
        let renamed = {
            let mut state = lock(&queue.state);
            state.running = None;
            state.current = None;
            state.rename_waiting(&job.folder)
        };
        if let Some(folder) = renamed_after_queue(app, &job.folder, renamed) {
            if let Ok(meeting) = Meeting::load(&folder) {
                finished.title = library::title(&folder, &meeting);
            }
            finished.folder = folder.display().to_string();
        }
        if finished.problem.is_none() && !finished.cancelled {
            notify::meeting_ready(
                app,
                &finished.folder,
                &finished.title,
                job.kind == Kind::Summarize,
            );
        }
        emit(app, FINISHED, finished);
        emit(app, MEETINGS_CHANGED, ());
        tray::refresh_recent(app);
    }
    if !recording::is_active(app) {
        phase::set(app, Phase::Idle);
    }
}

fn run(
    app: &AppHandle,
    job: &Job,
    whisper: &mut Option<Whisper>,
    cancelled: &Arc<AtomicBool>,
) -> Finished {
    let folder = &job.folder;
    let title = Meeting::load(folder)
        .map(|meeting| library::title(folder, &meeting))
        .unwrap_or_else(|_| folder.display().to_string());
    let finished = |problem: Option<String>, cancelled: bool| Finished {
        folder: folder.display().to_string(),
        title: title.clone(),
        problem,
        cancelled,
    };

    let (mut summarizer, setup_problem) = match job.kind {
        Kind::Process => (None, None),
        Kind::Summarize => match RemoteModel::from_settings() {
            Ok(model) => (model, None),
            Err(error) => (None, Some(error.to_string())),
        },
    };
    let mut tracker = Tracker::new(
        app,
        folder,
        &title,
        job.kind,
        summarizer.as_ref().map(|model| model.model().to_string()),
    );
    tracker.send(true);
    emit(app, MEETINGS_CHANGED, ());

    let result = match job.kind {
        Kind::Process => {
            if let Err(problem) = repair_if_needed(folder) {
                return finished(Some(problem), false);
            }
            let transcriber = match loaded(whisper) {
                Ok(transcriber) => transcriber,
                Err(Missing::Model(problem)) => {
                    let queue = app.state::<Queue>();
                    let mut state = lock(&queue.state);
                    if !state.need_model.contains(folder) {
                        state.need_model.push(folder.clone());
                    }
                    return finished(Some(problem), false);
                }
                Err(Missing::Other(problem)) => return finished(Some(problem), false),
            };
            tracker.progress.transcribe_model = transcriber.model().to_string();
            log::info!(
                "{}: processing with {}",
                folder.display(),
                transcriber.model()
            );
            process::process(folder, transcriber, cancelled, &mut |event| {
                tracker.event(event)
            })
        }
        Kind::Summarize => match summarizer.as_mut() {
            Some(model) => {
                log::info!(
                    "{}: writing a summary with {}",
                    folder.display(),
                    model.model()
                );
                process::summarize_now(folder, model, cancelled, &mut |event| tracker.event(event))
            }
            None => Err(ProcessError::NoSummaryProvider),
        },
    };
    match result {
        Ok(_) => finished(None, false),
        Err(ProcessError::Cancelled) => finished(None, true),
        Err(ProcessError::NoSummaryProvider) => {
            let reason = setup_problem.unwrap_or_else(|| {
                "summaries are not set up; choose a provider in Settings".into()
            });
            finished(Some(format!("No summary was written: {reason}.")), false)
        }
        Err(error) => finished(Some(capitalized(&debrief_core::error_text(&error))), false),
    }
}

fn announce(app: &AppHandle, from: &Path, to: &Path) {
    log::info!(
        "{}: renamed, the folder is now {}",
        from.display(),
        to.display()
    );
    emit(
        app,
        RENAMED,
        Renamed {
            from: from.display().to_string(),
            to: to.display().to_string(),
        },
    );
}

/// Tells the window about a title saved after the meeting's jobs ended, and
/// returns the meeting's folder.
fn renamed_after_queue(
    app: &AppHandle,
    from: &Path,
    renamed: Option<Result<PathBuf, String>>,
) -> Option<PathBuf> {
    match renamed? {
        Ok(to) => {
            announce(app, from, &to);
            Some(to)
        }
        Err(problem) => {
            log::warn!("Could not rename the meeting: {problem}");
            None
        }
    }
}

enum Missing {
    /// The chosen model isn't downloaded.
    Model(String),
    Other(String),
}

/// The chosen Whisper model, loaded the first time a job needs it and again
/// when another one is chosen.
fn loaded(whisper: &mut Option<Whisper>) -> Result<&mut Whisper, Missing> {
    let model = speech_models::chosen();
    if whisper
        .as_ref()
        .is_some_and(|loaded| loaded.model() != model.name)
    {
        *whisper = None;
    }
    if whisper.is_none() {
        let downloaded = model
            .is_downloaded()
            .map_err(|error| Missing::Other(error.to_string()))?;
        if !downloaded {
            return Err(Missing::Model(format!(
                "The speech model {} isn't downloaded. Download it on the New recording screen or in Settings; the meeting is processed when it finishes.",
                model.name
            )));
        }
        let path = model
            .path()
            .map_err(|error| Missing::Other(error.to_string()))?;
        *whisper = Some(
            Whisper::load(&path, model.name).map_err(|error| Missing::Other(error.to_string()))?,
        );
    }
    whisper
        .as_mut()
        .ok_or_else(|| Missing::Other("Whisper did not load".into()))
}

/// Like `debrief repair`: fixes a recording that was cut off before processing it.
fn repair_if_needed(folder: &Path) -> Result<(), String> {
    let Some(mut repaired) = repair(folder).map_err(|error| error.to_string())? else {
        return Ok(());
    };
    // A failed join keeps the parts; the transcript doesn't need the video.
    let _ = meeting::finish_video(folder, &mut repaired.meeting, debrief_capture::join_videos);
    repaired
        .meeting
        .save(folder)
        .map_err(|error| error.to_string())
}

/// Follows the events of one job for the window and the menu bar.
struct Tracker<'a> {
    app: &'a AppHandle,
    progress: Progress,
    started: Instant,
    step_started: Instant,
    /// Where transcribing stood at the first progress event, for the time left.
    first_fraction: Option<f32>,
    last_sent: Instant,
    /// The tracks that get transcribed, in order.
    tracks: Vec<Track>,
}

impl<'a> Tracker<'a> {
    fn new(
        app: &'a AppHandle,
        folder: &Path,
        title: &str,
        kind: Kind,
        summary_model: Option<String>,
    ) -> Self {
        let meeting = Meeting::load(folder).ok();
        let summary_only = kind == Kind::Summarize;
        let steps = SHOWN_STEPS
            .iter()
            .filter(|&&step| (step == Step::Summary) == summary_only)
            .map(|&step| StepProgress {
                step,
                status: match &meeting {
                    Some(_) if summary_only => StepStatus::Pending,
                    Some(meeting) => match meeting.status(step) {
                        StepStatus::Running => StepStatus::Pending,
                        status => status,
                    },
                    None => StepStatus::Pending,
                },
            })
            .collect();
        Self {
            app,
            progress: Progress {
                folder: folder.display().to_string(),
                title: title.to_string(),
                steps,
                track: None,
                track_done: 0.0,
                percent: 0,
                seconds_left: None,
                summary_characters: 0,
                transcribe_model: speech_models::chosen().name.to_string(),
                summary_model,
                summary_only,
            },
            started: Instant::now(),
            step_started: Instant::now(),
            first_fraction: None,
            last_sent: Instant::now(),
            tracks: match &meeting {
                Some(meeting) => meeting.tracks.recorded().map(|(track, _)| track).collect(),
                None => vec![Track::Me, Track::Them],
            },
        }
    }

    /// How much of the transcribing is done, from 0 to 1, over all tracks.
    fn transcribed(&self, track: Track, done: f32) -> f32 {
        let index = self.tracks.iter().position(|&t| t == track).unwrap_or(0);
        (index as f32 + done) / self.tracks.len().max(1) as f32
    }

    fn event(&mut self, event: Event) {
        let mut urgent = false;
        match event {
            Event::Started(step) => {
                self.set_status(step, StepStatus::Running);
                self.step_started = Instant::now();
                urgent = true;
            }
            Event::Finished(step) => {
                self.set_status(step, StepStatus::Done);
                log::info!(
                    "{step:?} done in {:.0} s",
                    self.step_started.elapsed().as_secs_f32()
                );
                urgent = true;
            }
            Event::Transcribing { track, done } => {
                self.progress.track = Some(track);
                self.progress.track_done = done;
                let fraction = self.transcribed(track, done);
                let first = *self.first_fraction.get_or_insert(fraction);
                let elapsed = self.started.elapsed().as_secs_f32();
                self.progress.seconds_left = (fraction - first > 0.02)
                    .then(|| (elapsed * (1.0 - fraction) / (fraction - first)) as u64);
            }
            Event::Summarizing { characters } => self.progress.summary_characters = characters,
        }
        self.progress.percent = self.percent();
        self.send(urgent);
    }

    fn set_status(&mut self, step: Step, status: StepStatus) {
        if let Some(entry) = self
            .progress
            .steps
            .iter_mut()
            .find(|entry| entry.step == step)
        {
            entry.status = status;
        }
    }

    fn percent(&self) -> u8 {
        let status = |step| {
            self.progress
                .steps
                .iter()
                .find(|entry| entry.step == step)
                .map_or(StepStatus::Pending, |entry| entry.status)
        };
        let finished = |step| matches!(status(step), StepStatus::Done | StepStatus::Skipped);
        let share = if !finished(Step::Transcribe) {
            match self.progress.track {
                Some(track) => self.transcribed(track, self.progress.track_done) * 0.9,
                None => 0.0,
            }
        } else if !finished(Step::Export) {
            0.92
        } else {
            1.0
        };
        (share * 100.0).round().clamp(0.0, 100.0) as u8
    }

    /// Sends the progress now when `urgent`, otherwise at most every [`PROGRESS_INTERVAL`].
    fn send(&mut self, urgent: bool) {
        if !urgent && self.last_sent.elapsed() < PROGRESS_INTERVAL {
            return;
        }
        self.last_sent = Instant::now();
        let folder = canonical(Path::new(&self.progress.folder));
        lock(&self.app.state::<Queue>().state).current = Some((folder, self.progress.clone()));
        emit(self.app, PROGRESS, self.progress.clone());
        if !recording::is_active(self.app) {
            phase::set(
                self.app,
                Phase::Processing {
                    title: self.progress.title.clone(),
                    step: step_label(&self.progress).into(),
                    percent: (!self.progress.summary_only).then_some(self.progress.percent),
                },
            );
        }
    }
}

/// For the menu bar: what is happening now.
fn step_label(progress: &Progress) -> &'static str {
    let running = progress
        .steps
        .iter()
        .find(|entry| entry.status == StepStatus::Running)
        .map(|entry| entry.step);
    match running {
        Some(Step::Merge) => "Merging",
        Some(Step::Export) => "Saving files",
        Some(Step::Summary) => "Writing the summary",
        _ => "Transcribing",
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn canonical(folder: &Path) -> PathBuf {
    folder
        .canonicalize()
        .unwrap_or_else(|_| folder.to_path_buf())
}

fn emit<S: Serialize + Clone>(app: &AppHandle, event: &str, payload: S) {
    if let Err(error) = app.emit(event, payload) {
        log::warn!("Could not send {event} to the window: {error}");
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
