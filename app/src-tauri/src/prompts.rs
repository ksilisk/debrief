//! The notifications that offer to start a recording or remind to stop one,
//! for calendar meetings and calls, and the clicks on them.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::{Action, ActionPerformed, ActionType, NotificationExt};

use crate::{notify, recording, window};

/// After an offer, others wait this long, so a calendar meeting and the call
/// that goes with it don't both pop up.
const QUIET_AFTER_OFFER: Duration = Duration::from_secs(120);

/// Notification extras: what the notification is for, and the recording's title.
const KIND: &str = "kind";
const TITLE: &str = "title";
const OFFER: &str = "offer-recording";
const REMIND: &str = "remind-to-stop";

#[derive(Default)]
pub struct Prompts(Mutex<Shown>);

#[derive(Default)]
struct Shown {
    offered_at: Option<Instant>,
    /// The recording (its folder) that has had its reminder.
    reminded: Option<String>,
}

/// Sets up the notification buttons and takes the clicks on all notifications.
pub fn register(app: &AppHandle) {
    let notifications = app.notification();
    let types = [
        (OFFER, "start", "Start recording"),
        (REMIND, "stop", "Stop and process"),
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
}

/// Offers to start a recording that gets `recording_title`, unless another
/// offer came less than two minutes ago. `false` when it wasn't shown.
pub fn offer(app: &AppHandle, title: &str, body: &str, recording_title: Option<&str>) -> bool {
    {
        let prompts = app.state::<Prompts>();
        let mut shown = lock(&prompts.0);
        if shown
            .offered_at
            .is_some_and(|at| at.elapsed() < QUIET_AFTER_OFFER)
        {
            return false;
        }
        shown.offered_at = Some(Instant::now());
    }
    let mut body = body.to_string();
    if let Some(off) = recording::switched_off() {
        body.push_str(&format!(" Debrief records with the {off}."));
    }
    show(app, OFFER, title, &body, recording_title);
    true
}

/// Reminds to stop the recording in `folder`. A recording gets one reminder,
/// whether its meeting or its call ended first; `false` when it had it already.
pub fn remind(app: &AppHandle, folder: &str, body: &str) -> bool {
    {
        let prompts = app.state::<Prompts>();
        let mut shown = lock(&prompts.0);
        if shown.reminded.as_deref() == Some(folder) {
            return false;
        }
        shown.reminded = Some(folder.to_string());
    }
    show(app, REMIND, "Still recording", body, None);
    true
}

fn show(app: &AppHandle, kind: &str, title: &str, body: &str, recording_title: Option<&str>) {
    let mut builder = app
        .notification()
        .builder()
        .title(title)
        .body(body)
        .action_type_id(kind)
        .extra(KIND, kind);
    if let Some(recording_title) = recording_title {
        builder = builder.extra(TITLE, recording_title);
    }
    if let Err(error) = builder.show() {
        log::warn!("Could not show a notification: {error}");
    }
}

/// A click on a notification's button starts or stops the recording; a click
/// on an offer itself opens New recording with the title filled in, and on a
/// "files are ready" notification opens the meeting.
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
        (Some(OFFER), true) => {
            let title = text(TITLE).unwrap_or_default();
            in_background(app, move |app| recording::start_with_defaults(app, title));
        }
        (Some(OFFER), false) => window::suggest_title(app, &text(TITLE).unwrap_or_default()),
        (Some(REMIND), true) => in_background(app, |app| recording::stop(app, true)),
        _ => match text(notify::FOLDER) {
            Some(folder) => window::open_meeting(app, &folder),
            None => window::show(app, None),
        },
    }
}

fn in_background(app: &AppHandle, work: impl FnOnce(&AppHandle) + Send + 'static) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || work(&app));
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
