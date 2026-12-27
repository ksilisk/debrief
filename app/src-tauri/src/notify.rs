//! System notifications.

use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;

/// The notification extra with the meeting folder; a click opens the meeting.
pub const FOLDER: &str = "folder";

/// Tells the user that a meeting's files are ready, since processing often ends while they work elsewhere.
pub fn meeting_ready(app: &AppHandle, folder: &str, meeting_title: &str, summary: bool) {
    let shown = app
        .notification()
        .builder()
        .extra(FOLDER, folder)
        .title(meeting_title)
        .body(if summary {
            "The summary is ready."
        } else {
            "The transcript and files are ready."
        })
        .show();
    if let Err(error) = shown {
        log::warn!("Could not show a notification: {error}");
    }
}
