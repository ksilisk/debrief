//! Which apps hold calls, so Debrief can offer to record when one of them
//! takes the microphone: call apps, and browsers for calls on the web
//! (Kontur.Talk, Google Meet, Telemost).

/// A call app or a browser, with the name Debrief shows for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallApp {
    pub bundle_id: &'static str,
    pub name: &'static str,
}

const CALL_APPS: [(&str, &str); 25] = [
    ("us.zoom.xos", "Zoom"),
    ("com.microsoft.teams2", "Microsoft Teams"),
    ("com.microsoft.teams", "Microsoft Teams"),
    ("ru.keepcoder.Telegram", "Telegram"),
    ("org.telegram.desktop", "Telegram"),
    ("com.apple.FaceTime", "FaceTime"),
    ("com.tinyspeck.slackmacgap", "Slack"),
    ("com.hnc.Discord", "Discord"),
    ("com.skype.skype", "Skype"),
    ("net.whatsapp.WhatsApp", "WhatsApp"),
    ("desktop.WhatsApp", "WhatsApp"),
    ("Cisco-Systems.Spark", "Webex"),
    ("ru.mts-link.desktop", "MTS Link"),
    ("ru.oneme.desktop", "MAX"),
    ("com.google.Chrome", "Google Chrome"),
    ("com.apple.Safari", "Safari"),
    ("org.mozilla.firefox", "Firefox"),
    ("com.microsoft.edgemac", "Microsoft Edge"),
    ("company.thebrowser.Browser", "Arc"),
    ("ru.yandex.desktop.yandex-browser", "Yandex Browser"),
    ("com.brave.Browser", "Brave"),
    ("com.operasoftware.Opera", "Opera"),
    ("com.vivaldi.Vivaldi", "Vivaldi"),
    ("org.chromium.Chromium", "Chromium"),
    ("com.google.Chrome.canary", "Google Chrome Canary"),
];

/// System processes that record or play for an app: Safari's sound goes
/// through WebKit's processes, FaceTime's through avconferenced.
const STAND_INS: [(&str, &str); 3] = [
    ("com.apple.WebKit.GPU", "com.apple.Safari"),
    ("com.apple.WebKit.WebContent", "com.apple.Safari"),
    ("com.apple.avconferenced", "com.apple.FaceTime"),
];

/// The call app a process belongs to: the app itself, one of its helpers
/// (`com.google.Chrome.helper`), or a system process working for it.
pub fn call_app(bundle_id: &str) -> Option<CallApp> {
    let bundle_id = STAND_INS
        .iter()
        .find(|(stand_in, _)| stand_in.eq_ignore_ascii_case(bundle_id))
        .map_or(bundle_id, |(_, app)| app);
    CALL_APPS
        .iter()
        .filter(|(app, _)| belongs_to(bundle_id, app))
        // Chrome Canary's ID starts with Chrome's: the longest match wins.
        .max_by_key(|(app, _)| app.len())
        .map(|&(bundle_id, name)| CallApp { bundle_id, name })
}

fn belongs_to(bundle_id: &str, app: &str) -> bool {
    match (bundle_id.get(..app.len()), bundle_id.get(app.len()..)) {
        (Some(start), Some(rest)) => {
            start.eq_ignore_ascii_case(app) && (rest.is_empty() || rest.starts_with('.'))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(bundle_id: &str) -> Option<&'static str> {
        call_app(bundle_id).map(|app| app.name)
    }

    #[test]
    fn call_apps_and_their_helpers_count() {
        assert_eq!(name("us.zoom.xos"), Some("Zoom"));
        assert_eq!(name("com.google.Chrome.helper"), Some("Google Chrome"));
        assert_eq!(
            name("com.google.Chrome.canary.helper"),
            Some("Google Chrome Canary")
        );
        assert_eq!(name("com.microsoft.teams2.helper"), Some("Microsoft Teams"));
        assert_eq!(name("ru.mts-link.desktop"), Some("MTS Link"));
    }

    #[test]
    fn system_processes_count_for_the_app_they_work_for() {
        assert_eq!(name("com.apple.WebKit.GPU"), Some("Safari"));
        assert_eq!(name("com.apple.avconferenced"), Some("FaceTime"));
    }

    #[test]
    fn other_processes_do_not_count() {
        assert_eq!(name("com.apple.corespeechd"), None);
        assert_eq!(name("io.github.ksilisk.debrief"), None);
        assert_eq!(name("com.google.Chromecast"), None);
        assert_eq!(name(""), None);
    }
}
