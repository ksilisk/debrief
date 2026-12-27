//! Calendar links in the app: checks them in the background, offers to record
//! a meeting when it starts, reminds to stop a recording once its meeting has
//! ended, and shows the meeting that is on now in the menu bar.
//!
//! Links are secret and titles are private: the log names calendars by id and
//! host, and meetings by time.

use std::collections::{HashMap, HashSet};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use chrono::{DateTime, Local, TimeDelta, Utc};
use debrief_calendar::Meeting;
use debrief_summarize::config::{self, CalendarLink, Keys, Settings};
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::{Action, ActionPerformed, ActionType, NotificationExt};

use crate::settings::failed;
use crate::{recording, tray, window};

/// Tells the window that a calendar was checked, added or removed.
pub const CHANGED: &str = "calendars-changed";

/// How often the watcher looks at the clock.
const TICK: Duration = Duration::from_secs(15);
const CHECK_EVERY: TimeDelta = TimeDelta::minutes(5);
/// One more check this close before a meeting catches a last-minute change.
const CHECK_BEFORE_START: TimeDelta = TimeDelta::seconds(90);
const CHECK_AT_MOST_EVERY: TimeDelta = TimeDelta::minutes(1);
const ASK_EARLY: TimeDelta = TimeDelta::seconds(30);
/// A recording started this early belongs to the meeting.
const RECORD_EARLY: TimeDelta = TimeDelta::minutes(5);
const REMIND_AFTER_END: TimeDelta = TimeDelta::minutes(5);
const MENU_EARLY: TimeDelta = TimeDelta::minutes(1);
const BEHIND: TimeDelta = TimeDelta::days(1);
const AHEAD: TimeDelta = TimeDelta::days(7);
const MENU_TITLE_CHARS: usize = 40;

/// Notification extras: what the notification is about, and the meeting's title.
const KIND: &str = "kind";
const TITLE: &str = "title";
const STARTS: &str = "meeting-starts";
const ENDED: &str = "meeting-ended";

#[derive(Default)]
pub struct Calendars {
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    feeds: HashMap<u32, Feed>,
    /// Keys of the meetings already offered.
    asked: HashSet<String>,
    /// The recording in progress (its folder) and the meeting it belongs to.
    recording: Option<(String, Option<Meeting>)>,
    reminded: bool,
    /// The meeting on now, as the menu bar shows it.
    now: Option<Meeting>,
    woken: bool,
}

#[derive(Default)]
struct Feed {
    /// The last check, whether it worked or not.
    tried_at: Option<DateTime<Utc>>,
    checked_at: Option<DateTime<Utc>>,
    error: Option<String>,
    meetings: Vec<Meeting>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub suggest: bool,
    pub calendars: Vec<CalendarView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarView {
    pub id: u32,
    pub name: String,
    pub host: String,
    /// The last check that worked, in milliseconds since 1970.
    pub checked_at: Option<i64>,
    /// Why the last check failed.
    pub error: Option<String>,
    /// In the next seven days.
    pub meetings: usize,
}

/// Starts the watcher and takes the clicks on its notifications.
pub fn start(app: &AppHandle) {
    let notifications = app.notification();
    let types = [
        (STARTS, "start", "Start recording"),
        (ENDED, "stop", "Stop and process"),
    ]
    .map(|(kind, id, title)| {
        ActionType::builder(kind)
            .actions(vec![Action::builder(id, title).build()])
            .build()
    });
    if let Err(error) = notifications.register_action_types(types.to_vec()) {
        log::warn!("Could not set up the notification buttons: {error}");
    }
    let handle = app.clone();
    if let Err(error) = notifications.on_action(move |performed| clicked(&handle, performed)) {
        log::warn!("Could not listen to notification clicks: {error}");
    }
    let app = app.clone();
    let started = thread::Builder::new()
        .name("calendars".into())
        .spawn(move || watch(&app));
    if let Err(error) = started {
        log::error!("Could not start checking calendars: {error}");
    }
}

pub fn view(app: &AppHandle) -> Result<View, String> {
    let settings = load()?.calendar;
    let calendars = app.state::<Calendars>();
    let state = lock(&calendars.state);
    let now = Utc::now();
    Ok(View {
        suggest: settings.suggest,
        calendars: settings
            .calendars
            .into_iter()
            .map(|calendar| {
                let feed = state.feeds.get(&calendar.id);
                CalendarView {
                    checked_at: feed
                        .and_then(|feed| feed.checked_at)
                        .map(|at| at.timestamp_millis()),
                    error: feed.and_then(|feed| feed.error.clone()),
                    meetings: feed.map_or(0, |feed| {
                        feed.meetings
                            .iter()
                            .filter(|meeting| meeting.end > now && meeting.start < now + AHEAD)
                            .count()
                    }),
                    id: calendar.id,
                    name: calendar.name,
                    host: calendar.host,
                }
            })
            .collect(),
    })
}

/// Checks the link by reading the calendar, then saves it.
pub fn add(app: &AppHandle, link: &str, name: &str) -> Result<(), String> {
    let url = debrief_calendar::link(link).map_err(|error| sentence(&error.to_string()))?;
    let folder = config::folder().map_err(failed)?;
    let mut keys = Keys::load(&folder).map_err(failed)?;
    let mut settings = Settings::load(&folder).map_err(failed)?;
    if let Some(same) = settings
        .calendar
        .calendars
        .iter()
        .find(|calendar| keys.get(&calendar.key_name()) == Some(url.as_str()))
    {
        return Err(format!("This calendar is already added as {}.", same.name));
    }
    let now = Utc::now();
    let calendar = debrief_calendar::download(&url)
        .and_then(|text| {
            debrief_calendar::read(
                &text,
                debrief_calendar::local_zone(),
                now - BEHIND,
                now + AHEAD,
            )
        })
        .map_err(|error| format!("Couldn't read the calendar: {error}."))?;
    let host = debrief_calendar::host(&url);
    let name = match name.trim() {
        "" => calendar.name.unwrap_or_else(|| host.clone()),
        name => name.to_string(),
    };
    let added = settings.calendar.add(&name, &host);
    // The link first, so a saved calendar always has one.
    keys.set(&added.key_name(), url);
    keys.save(&folder).map_err(failed)?;
    settings.save(&folder).map_err(failed)?;
    log::info!("Added calendar {} ({host})", added.id);

    let calendars = app.state::<Calendars>();
    lock(&calendars.state).feeds.insert(
        added.id,
        Feed {
            tried_at: Some(now),
            checked_at: Some(now),
            error: None,
            meetings: calendar.meetings,
        },
    );
    changed(app);
    Ok(())
}

pub fn remove(app: &AppHandle, id: u32) -> Result<(), String> {
    let folder = config::folder().map_err(failed)?;
    let mut settings = Settings::load(&folder).map_err(failed)?;
    let Some(removed) = settings.calendar.remove(id) else {
        return Ok(());
    };
    settings.save(&folder).map_err(failed)?;
    let mut keys = Keys::load(&folder).map_err(failed)?;
    keys.remove(&removed.key_name());
    keys.save(&folder).map_err(failed)?;
    log::info!("Removed calendar {} ({})", removed.id, removed.host);
    let calendars = app.state::<Calendars>();
    lock(&calendars.state).feeds.remove(&id);
    changed(app);
    Ok(())
}

pub fn set_suggest(app: &AppHandle, on: bool) -> Result<(), String> {
    let folder = config::folder().map_err(failed)?;
    let mut settings = Settings::load(&folder).map_err(failed)?;
    settings.calendar.suggest = on;
    settings.save(&folder).map_err(failed)?;
    changed(app);
    Ok(())
}

/// Records the meeting on now, from the menu bar.
pub fn record_now(app: &AppHandle) {
    let calendars = app.state::<Calendars>();
    let title = lock(&calendars.state)
        .now
        .as_ref()
        .and_then(|meeting| meeting.title.clone());
    recording::start_with_defaults(app, title.unwrap_or_default());
}

/// Tells the window, and has the watcher look again at once.
fn changed(app: &AppHandle) {
    if let Err(error) = app.emit(CHANGED, ()) {
        log::warn!("Could not tell the window: {error}");
    }
    let calendars = app.state::<Calendars>();
    lock(&calendars.state).woken = true;
    calendars.wake.notify_all();
}

fn watch(app: &AppHandle) {
    loop {
        if let Some(settings) = load_quietly() {
            decide(app, &settings);
            if check_due(app, &settings) {
                decide(app, &settings);
            }
        }
        let calendars = app.state::<Calendars>();
        let mut state = lock(&calendars.state);
        if !state.woken {
            state = calendars
                .wake
                .wait_timeout(state, TICK)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        state.woken = false;
    }
}

/// Settings for the watcher, which can't show an error; a broken file is
/// reported once by every screen that reads it.
fn load_quietly() -> Option<Settings> {
    config::folder()
        .and_then(|folder| Settings::load(&folder))
        .ok()
}

fn load() -> Result<Settings, String> {
    let folder = config::folder().map_err(failed)?;
    Settings::load(&folder).map_err(failed)
}

/// Checks the calendars whose turn it is; `true` when any was checked.
fn check_due(app: &AppHandle, settings: &Settings) -> bool {
    if !settings.calendar.suggest {
        return false;
    }
    let now = Utc::now();
    let due: Vec<&CalendarLink> = {
        let calendars = app.state::<Calendars>();
        let state = lock(&calendars.state);
        settings
            .calendar
            .calendars
            .iter()
            .filter(|calendar| {
                state
                    .feeds
                    .get(&calendar.id)
                    .is_none_or(|feed| is_due(feed, now))
            })
            .collect()
    };
    if due.is_empty() {
        return false;
    }
    let keys = config::folder()
        .and_then(|folder| Keys::load(&folder))
        .unwrap_or_default();
    for calendar in due {
        check(app, calendar, keys.get(&calendar.key_name()));
    }
    true
}

fn is_due(feed: &Feed, now: DateTime<Utc>) -> bool {
    let Some(tried_at) = feed.tried_at else {
        return true;
    };
    let since = now - tried_at;
    since >= CHECK_EVERY
        || (since >= CHECK_AT_MOST_EVERY
            && feed
                .meetings
                .iter()
                .any(|meeting| meeting.start > now && meeting.start - now <= CHECK_BEFORE_START))
}

fn check(app: &AppHandle, calendar: &CalendarLink, url: Option<&str>) {
    let now = Utc::now();
    let result = match url {
        Some(url) => debrief_calendar::download(url)
            .and_then(|text| {
                debrief_calendar::read(
                    &text,
                    debrief_calendar::local_zone(),
                    now - BEHIND,
                    now + AHEAD,
                )
            })
            .map(|read| read.meetings)
            .map_err(|error| sentence(&error.to_string())),
        None => Err("The link is missing. Remove the calendar and add it again.".to_string()),
    };
    let calendars = app.state::<Calendars>();
    let mut state = lock(&calendars.state);
    let feed = state.feeds.entry(calendar.id).or_default();
    feed.tried_at = Some(now);
    match result {
        Ok(meetings) => {
            if feed.error.take().is_some() {
                log::info!(
                    "Calendar {} ({}) can be read again",
                    calendar.id,
                    calendar.host
                );
            }
            feed.checked_at = Some(now);
            feed.meetings = meetings;
        }
        Err(message) => {
            if feed.error.as_deref() != Some(message.as_str()) {
                log::warn!(
                    "Could not check calendar {} ({}): {message}",
                    calendar.id,
                    calendar.host
                );
            }
            feed.error = Some(message);
        }
    }
    drop(state);
    if let Err(error) = app.emit(CHANGED, ()) {
        log::warn!("Could not tell the window: {error}");
    }
}

/// What to do now, worked out from the meetings known.
#[derive(Debug, Default, PartialEq)]
struct Plan {
    ask: Vec<Meeting>,
    remind: Option<Meeting>,
}

fn decide(app: &AppHandle, settings: &Settings) {
    let recording = recording::live(app).map(|live| live.folder);
    let calendars = app.state::<Calendars>();
    let mut state = lock(&calendars.state);
    let known = &settings.calendar.calendars;
    state
        .feeds
        .retain(|id, _| known.iter().any(|calendar| calendar.id == *id));
    let meetings = if settings.calendar.suggest {
        merged(&state)
    } else {
        Vec::new()
    };
    let now = Utc::now();
    let plan = plan(&mut state, &meetings, recording.as_deref(), now);
    let on_now = if recording.is_none() {
        on_now(&meetings, now, MENU_EARLY).cloned()
    } else {
        None
    };
    let menu_changed = state.now != on_now;
    state.now = on_now.clone();
    drop(state);

    if menu_changed {
        tray::set_meeting(app, on_now.as_ref().map(menu_line));
    }
    for meeting in &plan.ask {
        log::info!(
            "Offered to record the meeting at {}",
            local_time(meeting.start)
        );
        offer(app, meeting, now);
    }
    if let Some(meeting) = &plan.remind {
        log::info!(
            "Reminded that the meeting at {} has ended",
            local_time(meeting.start)
        );
        remind(app, meeting);
    }
}

/// The meetings of all calendars by start. A meeting found in two calendars
/// is kept once, with a title if either has one.
fn merged(state: &State) -> Vec<Meeting> {
    let mut meetings: Vec<Meeting> = state
        .feeds
        .values()
        .flat_map(|feed| feed.meetings.iter().cloned())
        .collect();
    meetings.sort_by_key(|meeting| (meeting.start, meeting.end, meeting.title.is_none()));
    meetings.dedup_by_key(|meeting| (meeting.start, meeting.end));
    meetings
}

/// The latest-starting meeting that is on at `now`, counting from `early` before its start.
fn on_now(meetings: &[Meeting], now: DateTime<Utc>, early: TimeDelta) -> Option<&Meeting> {
    meetings
        .iter()
        .filter(|meeting| meeting.start - early <= now && now < meeting.end)
        .max_by_key(|meeting| meeting.start)
}

/// Which meetings to offer and whether to remind, given the recording in
/// progress (its folder). Remembers what it decided in `state`.
fn plan(
    state: &mut State,
    meetings: &[Meeting],
    recording: Option<&str>,
    now: DateTime<Utc>,
) -> Plan {
    let mut plan = Plan::default();
    match recording {
        None => {
            state.recording = None;
            state.reminded = false;
        }
        Some(folder)
            if state.recording.as_ref().map(|(known, _)| known.as_str()) != Some(folder) =>
        {
            let meeting = on_now(meetings, now, RECORD_EARLY).cloned();
            state.recording = Some((folder.to_string(), meeting));
            state.reminded = false;
        }
        Some(_) => {}
    }
    if let Some((_, Some(meeting))) = &state.recording
        && !state.reminded
        && now >= meeting.end + REMIND_AFTER_END
    {
        state.reminded = true;
        plan.remind = Some(meeting.clone());
    }
    // A meeting is offered while it is on, so joining late or opening the Mac
    // in the middle still gets the offer. While recording, nothing is offered;
    // a meeting that starts meanwhile is offered once the recording stops.
    if recording.is_none() {
        let on: Vec<&Meeting> = meetings
            .iter()
            .filter(|meeting| meeting.start - ASK_EARLY <= now && now < meeting.end)
            .collect();
        // Of meetings on at once, only the latest is offered; the others count
        // as offered, so a long busy block doesn't come up later in the day.
        if let Some(latest) = on.iter().max_by_key(|meeting| meeting.start)
            && !state.asked.contains(&latest.key)
        {
            plan.ask.push((*latest).clone());
        }
        for meeting in on {
            state.asked.insert(meeting.key.clone());
        }
    }
    state
        .asked
        .retain(|key| meetings.iter().any(|meeting| &meeting.key == key));
    plan
}

fn offer(app: &AppHandle, meeting: &Meeting, now: DateTime<Utc>) {
    let title = meeting
        .title
        .clone()
        .unwrap_or_else(|| "A meeting from your calendar".to_string());
    let mut body = if now > meeting.start + TimeDelta::minutes(1) {
        format!(
            "Started at {}, ends at {}.",
            local_time(meeting.start),
            local_time(meeting.end)
        )
    } else {
        format!("Starts now, ends at {}.", local_time(meeting.end))
    };
    if let Some(off) = recording::switched_off() {
        body.push_str(&format!(" Debrief records with the {off}."));
    }
    notify(app, STARTS, &title, &body, meeting.title.as_deref());
}

fn remind(app: &AppHandle, meeting: &Meeting) {
    let body = format!(
        "{} ended at {}.",
        meeting.title.as_deref().unwrap_or("The meeting"),
        local_time(meeting.end)
    );
    notify(app, ENDED, "Still recording", &body, None);
}

fn notify(app: &AppHandle, kind: &str, title: &str, body: &str, meeting_title: Option<&str>) {
    let mut builder = app
        .notification()
        .builder()
        .title(title)
        .body(body)
        .action_type_id(kind)
        .extra(KIND, kind);
    if let Some(meeting_title) = meeting_title {
        builder = builder.extra(TITLE, meeting_title);
    }
    if let Err(error) = builder.show() {
        log::warn!("Could not show a notification: {error}");
    }
}

/// A click on a notification's button starts or stops the recording; a click
/// on the notification itself opens the window, with the meeting's title on
/// New recording.
fn clicked(app: &AppHandle, performed: &ActionPerformed) {
    let extra = performed
        .notification()
        .map(|notification| notification.extra());
    let text = |key: &str| {
        extra
            .and_then(|extra| extra.get(key))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let button = performed.action_id() != "tap";
    match (text(KIND).as_deref(), button) {
        (Some(STARTS), true) => {
            let title = text(TITLE).unwrap_or_default();
            in_background(app, move |app| recording::start_with_defaults(app, title));
        }
        (Some(STARTS), false) => window::suggest_title(app, &text(TITLE).unwrap_or_default()),
        (Some(ENDED), true) => in_background(app, |app| recording::stop(app, true)),
        _ => match text(crate::notify::FOLDER) {
            Some(folder) => window::open_meeting(app, &folder),
            None => window::show(app, None),
        },
    }
}

fn in_background(app: &AppHandle, work: impl FnOnce(&AppHandle) + Send + 'static) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || work(&app));
}

/// "Now: Weekly sync, until 10:30", or "Now: a meeting until 16:00".
fn menu_line(meeting: &Meeting) -> String {
    let end = local_time(meeting.end);
    match &meeting.title {
        Some(title) => format!("Now: {}, until {end}", shortened(title)),
        None => format!("Now: a meeting until {end}"),
    }
}

fn shortened(title: &str) -> String {
    if title.chars().count() <= MENU_TITLE_CHARS {
        return title.to_string();
    }
    let kept: String = title.chars().take(MENU_TITLE_CHARS - 1).collect();
    format!("{}…", kept.trim_end())
}

fn local_time(time: DateTime<Utc>) -> String {
    time.with_timezone(&Local).format("%H:%M").to_string()
}

/// "Couldn't…" from "couldn't…", with a full stop.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let mut sentence: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    };
    if !sentence.ends_with('.') {
        sentence.push('.');
    }
    sentence
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-18T10:00:00Z")
            .expect("time")
            .with_timezone(&Utc)
            + TimeDelta::minutes(minutes)
    }

    fn meeting(key: &str, start: i64, end: i64) -> Meeting {
        Meeting {
            key: key.to_string(),
            title: Some(key.to_string()),
            start: at(start),
            end: at(end),
        }
    }

    fn asked(plan: &Plan) -> Vec<&str> {
        plan.ask
            .iter()
            .map(|meeting| meeting.key.as_str())
            .collect()
    }

    #[test]
    fn a_meeting_is_offered_once_when_it_starts() {
        let mut state = State::default();
        let meetings = [meeting("sync", 0, 30)];
        assert!(plan(&mut state, &meetings, None, at(-1)).ask.is_empty());
        assert_eq!(asked(&plan(&mut state, &meetings, None, at(0))), ["sync"]);
        assert!(plan(&mut state, &meetings, None, at(1)).ask.is_empty());
    }

    #[test]
    fn a_meeting_already_on_is_offered_until_it_ends() {
        let meetings = [meeting("sync", 0, 60)];
        let mut late = State::default();
        assert_eq!(asked(&plan(&mut late, &meetings, None, at(45))), ["sync"]);
        let mut over = State::default();
        assert!(plan(&mut over, &meetings, None, at(60)).ask.is_empty());
    }

    #[test]
    fn of_meetings_on_at_once_only_the_latest_is_offered() {
        let mut state = State::default();
        let meetings = [meeting("block", -240, 240), meeting("sync", 0, 30)];
        assert_eq!(asked(&plan(&mut state, &meetings, None, at(10))), ["sync"]);
        assert!(plan(&mut state, &meetings, None, at(40)).ask.is_empty());
    }

    #[test]
    fn nothing_is_offered_while_recording_until_the_recording_stops() {
        let mut state = State::default();
        let meetings = [meeting("first", 0, 30), meeting("second", 30, 60)];
        assert!(
            plan(&mut state, &meetings, Some("a"), at(31))
                .ask
                .is_empty()
        );
        assert_eq!(
            asked(&plan(&mut state, &meetings, None, at(33))),
            ["second"]
        );
    }

    #[test]
    fn a_recording_is_reminded_once_after_its_meeting_ended() {
        let mut state = State::default();
        let meetings = [meeting("sync", 0, 30)];
        plan(&mut state, &meetings, Some("a"), at(-2));
        assert_eq!(plan(&mut state, &meetings, Some("a"), at(34)).remind, None);
        assert_eq!(
            plan(&mut state, &meetings, Some("a"), at(35)).remind,
            Some(meetings[0].clone())
        );
        assert_eq!(plan(&mut state, &meetings, Some("a"), at(40)).remind, None);
    }

    #[test]
    fn a_recording_started_outside_a_meeting_gets_no_reminder() {
        let mut state = State::default();
        let meetings = [meeting("sync", 0, 30)];
        plan(&mut state, &meetings, Some("a"), at(-20));
        assert_eq!(plan(&mut state, &meetings, Some("a"), at(60)).remind, None);
    }

    #[test]
    fn a_meeting_in_two_calendars_is_kept_once_with_its_title() {
        let mut state = State::default();
        let mut busy = meeting("work", 0, 30);
        busy.title = None;
        state.feeds.insert(
            1,
            Feed {
                meetings: vec![busy],
                ..Feed::default()
            },
        );
        state.feeds.insert(
            2,
            Feed {
                meetings: vec![meeting("home", 0, 30)],
                ..Feed::default()
            },
        );
        let merged = merged(&state);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].title.as_deref(), Some("home"));
    }

    #[test]
    fn long_titles_are_shortened_in_the_menu() {
        assert_eq!(shortened("Weekly sync"), "Weekly sync");
        let long = "Quarterly planning with the whole product and design team";
        let short = shortened(long);
        assert_eq!(short.chars().count(), MENU_TITLE_CHARS);
        assert!(short.ends_with('…'));
    }
}
