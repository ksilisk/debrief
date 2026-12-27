//! Checking a link and downloading the calendar behind it.

use std::io::Read;
use std::time::Duration;

use reqwest::blocking::Client;

use crate::CalendarError;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const MAX_BYTES: u64 = 20_000_000;

#[derive(Debug, thiserror::Error)]
#[error("paste the whole link, which starts with https or webcal")]
pub struct BadLink;

/// The link as an address Debrief can download: trimmed, with `webcal://`
/// (Apple's name for an iCal link) turned into `https://`.
pub fn link(text: &str) -> Result<String, BadLink> {
    let text = text.trim();
    let url = match text.get(..9) {
        Some(scheme) if scheme.eq_ignore_ascii_case("webcal://") => {
            format!("https://{}", &text[9..])
        }
        _ => text.to_string(),
    };
    let parsed = reqwest::Url::parse(&url).map_err(|_| BadLink)?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none_or(str::is_empty) {
        return Err(BadLink);
    }
    Ok(url)
}

/// The server's name, the only part of a link that is safe to show.
pub fn host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_default()
}

pub fn download(url: &str) -> Result<String, CalendarError> {
    let client = Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TIMEOUT)
        .user_agent(concat!("Debrief/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(network)?;
    let response = client.get(url).send().map_err(network)?;
    let status = response.status();
    if !status.is_success() {
        return Err(CalendarError::Status(status.to_string()));
    }
    let mut bytes = Vec::new();
    // The read error may name the link, so it isn't passed on.
    response
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CalendarError::Network("the download broke off".into()))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(CalendarError::TooLarge);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// reqwest names the link in its own message; the reason is in its sources.
fn network(error: reqwest::Error) -> CalendarError {
    let error = error.without_url();
    let mut reason: &dyn std::error::Error = &error;
    while let Some(source) = reason.source() {
        reason = source;
    }
    CalendarError::Network(reason.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_need_http_or_webcal_and_a_host() {
        assert_eq!(
            link(" webcal://p01-caldav.icloud.com/published/2/abc ").ok(),
            Some("https://p01-caldav.icloud.com/published/2/abc".to_string())
        );
        assert_eq!(
            link("WEBCAL://example.com/a.ics").ok(),
            Some("https://example.com/a.ics".to_string())
        );
        assert!(link("https://calendar.google.com/calendar/ical/x/basic.ics").is_ok());
        assert!(link("ftp://example.com/a.ics").is_err());
        assert!(link("calendar.google.com/a.ics").is_err());
        assert!(link("").is_err());
    }

    #[test]
    fn the_host_is_all_that_is_shown() {
        assert_eq!(
            host("https://calendar.google.com/calendar/ical/secret/basic.ics"),
            "calendar.google.com"
        );
        assert_eq!(host("not a link"), "");
    }
}
