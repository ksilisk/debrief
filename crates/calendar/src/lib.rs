//! Calendar links: iCal feeds such as Google Calendar's secret address or a
//! published Outlook calendar. Debrief downloads them and finds the meetings in
//! them, so it can offer to record a meeting when it starts.
//!
//! A link works like a password: anyone who has it can read the calendar. No
//! error here contains it.

mod fetch;
mod read;

use chrono::{DateTime, Utc};

pub use fetch::{BadLink, download, host, link};
pub use read::{Calendar, read};

/// One occurrence of an event that looks like a meeting: timed, not cancelled
/// and not shown as free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meeting {
    /// The same on every download: the event's UID and the occurrence's start.
    pub key: String,
    /// `None` when the calendar shows only that the time is busy.
    pub title: Option<String>,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

#[derive(Debug, thiserror::Error)]
pub enum CalendarError {
    #[error("could not reach the server: {0}")]
    Network(String),
    #[error("the server answered {0}")]
    Status(String),
    #[error("the calendar is larger than {} MB", fetch::MAX_BYTES / 1_000_000)]
    TooLarge,
    #[error("the link doesn't lead to a calendar")]
    NotCalendar,
}

/// This Mac's time zone, for times a calendar gives without one; UTC when it
/// can't be read.
pub fn local_zone() -> chrono_tz::Tz {
    iana_time_zone::get_timezone()
        .ok()
        .and_then(|name| name.parse().ok())
        .unwrap_or(chrono_tz::UTC)
}
