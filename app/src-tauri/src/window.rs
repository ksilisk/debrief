//! The main window. Closing it only hides it; the app keeps running in the menu bar.

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

pub const MAIN: &str = "main";

/// Tells the window which screen to show. The payload is a [`Screen`].
const NAVIGATE: &str = "navigate";

/// Screens the Rust side can open. Names match `Screen` in `src/lib/screens.ts`.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Screen {
    New,
    Settings,
}

/// Waits until the alert is closed, so it must not run on the main thread.
pub fn alert(app: &AppHandle, problem: &str, detail: &str) {
    let dialog = app
        .dialog()
        .message(detail)
        .title(problem)
        .kind(MessageDialogKind::Error);
    match app.get_webview_window(MAIN) {
        Some(main) => dialog.parent(&main).blocking_show(),
        None => dialog.blocking_show(),
    };
}

/// Tells the window to open a meeting. The payload is the meeting folder.
const OPEN_MEETING: &str = "open-meeting";

pub fn open_meeting(app: &AppHandle, folder: &str) {
    show(app, None);
    if let Some(window) = app.get_webview_window(MAIN)
        && let Err(error) = window.emit(OPEN_MEETING, folder)
    {
        log::warn!("Could not open the meeting: {error}");
    }
}

/// Gives New recording a title to fill in. The payload is the title.
const SUGGEST_TITLE: &str = "suggest-title";

/// Opens New recording with `title` filled in, for a calendar meeting.
pub fn suggest_title(app: &AppHandle, title: &str) {
    show(app, Some(Screen::New));
    if let Some(window) = app.get_webview_window(MAIN)
        && let Err(error) = window.emit(SUGGEST_TITLE, title)
    {
        log::warn!("Could not fill in the title: {error}");
    }
}

/// Brings the main window to the front, on `screen` when one is given.
pub fn show(app: &AppHandle, screen: Option<Screen>) {
    let Some(window) = app.get_webview_window(MAIN) else {
        return;
    };
    let shown = window
        .unminimize()
        .and_then(|()| window.show())
        .and_then(|()| window.set_focus());
    if let Err(error) = shown {
        log::warn!("Could not show the window: {error}");
    }
    if let Some(screen) = screen
        && let Err(error) = window.emit(NAVIGATE, screen)
    {
        log::warn!("Could not open the {screen:?} screen: {error}");
    }
}
