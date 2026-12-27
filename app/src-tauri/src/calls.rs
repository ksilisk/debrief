//! Call detection: offers to record when a call app or a browser holds a call,
//! and reminds to stop a recording once its call has ended. A call is an app
//! that uses the microphone and plays sound at once: a voice message only
//! records. Debrief sees which apps use sound, never what they hear.

use std::collections::HashMap;
use std::thread;
use std::time::{Duration, Instant};

use debrief_capture::{AudioProcess, CallApp, audio_processes, call_app};
use debrief_summarize::config::{self, Settings};
use tauri::AppHandle;

use crate::{calendar, prompts, recording};

const TICK: Duration = Duration::from_secs(2);
/// Recording and playing this long makes a call.
const CALL_AFTER: Duration = Duration::from_secs(5);
/// A call has ended once its app has left the microphone alone this long.
/// Muting keeps the microphone in use (checked with Safari and Zoom).
const ENDED_AFTER: Duration = Duration::from_secs(60);

pub fn start(app: &AppHandle) {
    let app = app.clone();
    let started = thread::Builder::new()
        .name("calls".into())
        .spawn(move || watch(&app));
    if let Err(error) = started {
        log::error!("Could not start watching for calls: {error}");
    }
}

fn watch(app: &AppHandle) {
    let mut calls = Calls::default();
    let mut failing = false;
    loop {
        thread::sleep(TICK);
        let on = config::folder()
            .and_then(|folder| Settings::load(&folder))
            .is_ok_and(|settings| settings.calls.suggest);
        if !on {
            calls = Calls::default();
            continue;
        }
        let processes = match audio_processes() {
            Ok(processes) => processes,
            Err(error) => {
                if !failing {
                    log::warn!("Could not see which apps use sound: {error}");
                }
                failing = true;
                continue;
            }
        };
        failing = false;
        let recording = recording::live(app).map(|live| live.folder);
        let plan = calls.step(&heard(&processes), recording.as_deref(), Instant::now());
        for call in plan.offer {
            offer(app, call);
        }
        if let (Some(call), Some(folder)) = (plan.remind, &recording)
            && prompts::remind(app, folder, &format!("The call in {} ended.", call.name))
        {
            log::info!("Reminded that the call in {} ended", call.name);
        }
    }
}

fn offer(app: &AppHandle, call: CallApp) {
    let meeting = calendar::meeting_now(app);
    let meeting_title = meeting
        .as_ref()
        .and_then(|meeting| meeting.title.as_deref());
    let title = meeting_title.map_or_else(|| format!("A call in {}", call.name), str::to_string);
    let mut body = format!("{} is using the microphone.", call.name);
    if let Some(meeting) = &meeting {
        body.push_str(&format!(
            " The meeting ends at {}.",
            calendar::local_time(meeting.end)
        ));
    }
    if prompts::offer(app, &title, &body, meeting_title) {
        log::info!("Offered to record a call in {}", call.name);
    }
}

/// What a call app does now, over all its processes: Chrome, for one, records
/// and plays in helpers.
#[derive(Debug, Clone, Copy)]
struct Heard {
    app: CallApp,
    microphone: bool,
    sound: bool,
}

fn heard(processes: &[AudioProcess]) -> Vec<Heard> {
    let own = i32::try_from(std::process::id()).unwrap_or(-1);
    let mut apps: Vec<Heard> = Vec::new();
    for process in processes.iter().filter(|process| process.pid != own) {
        let Some(app) = call_app(&process.bundle_id) else {
            continue;
        };
        match apps.iter_mut().find(|heard| heard.app == app) {
            Some(heard) => {
                heard.microphone |= process.input;
                heard.sound |= process.output;
            }
            None => apps.push(Heard {
                app,
                microphone: process.input,
                sound: process.output,
            }),
        }
    }
    apps
}

/// The calls in progress, or about to be, by app.
#[derive(Default)]
struct Calls(HashMap<&'static str, Call>);

#[derive(Debug)]
struct Call {
    app: CallApp,
    /// Since when the app records and plays at once.
    both_since: Option<Instant>,
    /// Since when the app has left the microphone alone.
    quiet_since: Option<Instant>,
    on: bool,
    offered: bool,
    /// The recording (its folder) made while the call was on.
    recorded: Option<String>,
}

#[derive(Debug, Default, PartialEq)]
struct Plan {
    offer: Vec<CallApp>,
    /// The call whose end the recording in progress should hear about.
    remind: Option<CallApp>,
}

impl Calls {
    /// Follows each call app given what it does now and the recording in
    /// progress (its folder); says what to offer and whether to remind.
    fn step(&mut self, heard: &[Heard], recording: Option<&str>, now: Instant) -> Plan {
        for heard in heard {
            self.0.entry(heard.app.bundle_id).or_insert_with(|| Call {
                app: heard.app,
                both_since: None,
                quiet_since: None,
                on: false,
                offered: false,
                recorded: None,
            });
        }
        let mut plan = Plan::default();
        for call in self.0.values_mut() {
            let (microphone, sound) = heard
                .iter()
                .find(|heard| heard.app == call.app)
                .map_or((false, false), |heard| (heard.microphone, heard.sound));
            if microphone && sound {
                call.both_since.get_or_insert(now);
            } else {
                call.both_since = None;
            }
            if microphone {
                call.quiet_since = None;
            } else {
                call.quiet_since.get_or_insert(now);
            }
            let lasted = |since: Option<Instant>, length| {
                since.is_some_and(|since| now.duration_since(since) >= length)
            };
            if !call.on && lasted(call.both_since, CALL_AFTER) {
                call.on = true;
            }
            if call.on && lasted(call.quiet_since, ENDED_AFTER) {
                call.on = false;
                call.offered = false;
                if call.recorded.take().as_deref() == recording && recording.is_some() {
                    plan.remind = Some(call.app);
                }
            }
            if call.on {
                // Nothing is offered while recording; a call still on when the
                // recording stops is offered then.
                match recording {
                    Some(folder) => call.recorded = Some(folder.to_string()),
                    None if !call.offered => {
                        call.offered = true;
                        plan.offer.push(call.app);
                    }
                    None => {}
                }
            }
        }
        self.0
            .retain(|_, call| call.on || call.both_since.is_some());
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZOOM: CallApp = CallApp {
        bundle_id: "us.zoom.xos",
        name: "Zoom",
    };

    /// Steps through `seconds` of the same state, one tick at a time, and
    /// collects what was offered and reminded.
    fn run(
        calls: &mut Calls,
        clock: &mut Instant,
        seconds: u64,
        microphone: bool,
        sound: bool,
        recording: Option<&str>,
    ) -> (usize, usize) {
        let heard = [Heard {
            app: ZOOM,
            microphone,
            sound,
        }];
        let (mut offered, mut reminded) = (0, 0);
        for _ in 0..seconds / TICK.as_secs() {
            *clock += TICK;
            let plan = calls.step(&heard, recording, *clock);
            offered += plan.offer.len();
            reminded += usize::from(plan.remind.is_some());
        }
        (offered, reminded)
    }

    #[test]
    fn a_voice_message_is_not_a_call() {
        let (mut calls, mut clock) = (Calls::default(), Instant::now());
        assert_eq!(run(&mut calls, &mut clock, 30, true, false, None), (0, 0));
    }

    #[test]
    fn a_call_is_offered_once_after_a_few_seconds() {
        let (mut calls, mut clock) = (Calls::default(), Instant::now());
        // Seen first at the first check, a call counts from there.
        assert_eq!(run(&mut calls, &mut clock, 6, true, true, None), (0, 0));
        assert_eq!(run(&mut calls, &mut clock, 2, true, true, None), (1, 0));
        assert_eq!(run(&mut calls, &mut clock, 600, true, true, None), (0, 0));
        // Muted: the microphone stays in use, the other side may be silent.
        assert_eq!(run(&mut calls, &mut clock, 120, true, false, None), (0, 0));
    }

    #[test]
    fn a_recording_hears_once_that_its_call_ended() {
        let (mut calls, mut clock) = (Calls::default(), Instant::now());
        run(&mut calls, &mut clock, 10, true, true, Some("a"));
        assert_eq!(
            run(&mut calls, &mut clock, 60, false, false, Some("a")),
            (0, 0)
        );
        assert_eq!(
            run(&mut calls, &mut clock, 2, false, false, Some("a")),
            (0, 1)
        );
        assert_eq!(
            run(&mut calls, &mut clock, 120, false, false, Some("a")),
            (0, 0)
        );
    }

    #[test]
    fn a_recording_stopped_before_the_call_ended_is_not_reminded() {
        let (mut calls, mut clock) = (Calls::default(), Instant::now());
        run(&mut calls, &mut clock, 10, true, true, Some("a"));
        // Stopped during the call: the call is offered again, being still on.
        assert_eq!(run(&mut calls, &mut clock, 10, true, true, None), (1, 0));
        assert_eq!(run(&mut calls, &mut clock, 90, false, false, None), (0, 0));
    }

    #[test]
    fn the_next_call_is_offered_again() {
        let (mut calls, mut clock) = (Calls::default(), Instant::now());
        assert_eq!(run(&mut calls, &mut clock, 10, true, true, None), (1, 0));
        run(&mut calls, &mut clock, 90, false, false, None);
        assert_eq!(run(&mut calls, &mut clock, 10, true, true, None), (1, 0));
    }

    #[test]
    fn a_short_break_does_not_end_the_call() {
        let (mut calls, mut clock) = (Calls::default(), Instant::now());
        run(&mut calls, &mut clock, 10, true, true, Some("a"));
        assert_eq!(
            run(&mut calls, &mut clock, 30, false, false, Some("a")),
            (0, 0)
        );
        assert_eq!(
            run(&mut calls, &mut clock, 120, true, true, Some("a")),
            (0, 0)
        );
    }
}
