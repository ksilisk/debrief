# Debrief architecture

Status: agreed plan, November 2026.

## Tech stack

| Layer | Choice | Notes |
|---|---|---|
| App shell | Tauri 2 (stable) | Tauri 3 is still alpha; move when it is stable |
| Window UI | Svelte 5 + TypeScript + Vite; plain CSS tokens; bits-ui for accessible popovers, tooltips and lists | bits-ui is added with the first screen that needs it (M2) |
| Core | Rust (stable), tokio for background work | One engine for every OS |
| macOS capture | `screencapturekit` crate, feature `macos_15_0` | Microphone and all-apps system audio in one stream on the same clock; video in a second stream with recording output (HEVC) |
| System audio | Core Audio process tap through `objc2-core-audio` | All apps, or one app with its helper processes, which ScreenCaptureKit's app filter misses (Chrome plays sound from those); ScreenCaptureKit's own system audio went silent mid-recording after volume key presses; same clock as ScreenCaptureKit |
| Video after pauses | AVFoundation through `objc2-av-foundation` | Joins the video parts into one file without re-encoding |
| Windows capture | WASAPI through the `windows` crate | In progress, command line only: the microphone, and all apps through what the default output plays (loopback). Windows can also record every app but Debrief (process loopback), but that is known to miss the voices of Teams calls; `debrief audio-test` compares the ways on a real call |
| Linux capture | PipeWire module | Later, same interface |
| Audio files | `hound` writes WAV while recording | WAV survives a crash best. Compression (m4a or other) and sizes are decided later |
| Resampling | `rubato` → 16 kHz mono for Whisper | |
| Speech to text | `whisper-rs` 0.16 (whisper.cpp 1.8.3, Metal); large-v3-turbo by default, or its 5-bit version or large-v3; Silero VAD 5.1.2 (whisper.cpp's, built into the app) | One pass per track over its speech only (chosen in M0.3: on silence Whisper invents lines), each speech segment at the same level and 128 tokens of carried text (chosen on an in-person meeting recorded by one microphone). Called through whisper.cpp's C API (`raw-api`), because whisper-rs has no wrapper for the speech detector. No names-and-terms prompt: it helped spelling a little but put names into unclear speech (M0.3). Parakeet (`transcribe-rs`) is not tested yet |
| Model files | `reqwest` (blocking, native TLS) + `sha2` | Downloaded from Hugging Face with one click (New recording, Meeting or Settings) or `debrief model download`, into `~/Library/Application Support/io.github.ksilisk.debrief/models`. A stopped download continues from its `.part` file (HTTP range); the result is checked by size and SHA-256. The download first checks free space as Finder counts it (`volumeAvailableCapacityForImportantUsage`) |
| Summaries | `reqwest` + serde, streaming | OpenAI chat completions and Anthropic's Messages API (`anthropic-version: 2026-10-21`). OpenRouter and the user's OpenAI-compatible servers (Ollama, LM Studio, llama.cpp, vLLM or remote ones) use the chat completions client with their own base URL; a server's key is optional. Requests carry only the model, the messages and `stream`: no `max_tokens` (vLLM refuses one larger than what is left of its context) and no temperature. A leading `<think>…</think>` block from local reasoning models is dropped |
| Calendars | `calcard` (pinned exactly) + `reqwest` | iCal links (Google's secret address, a published Outlook calendar, iCloud, Yandex and others), checked every 5 minutes. calcard reads repeating events, moved and cancelled occurrences, and Outlook's Windows zone names; Debrief works around what calcard 0.3.14 gets wrong (see “Calendars”) |
| API keys | A file in the app's folder, mode 600 | `keys.json`, readable only by the owner; never in meeting files. A server's key is kept under its id and dropped when its address changes, so it never goes to another address |
| Tauri plugins | global-shortcut, notification, dialog, opener, single-instance, log, clipboard-manager | Added with the features that need them; tray icon is built into Tauri |
| Signing | A self-signed code-signing certificate, hardened runtime, `Entitlements.plist` | macOS keeps permissions across builds signed with the same certificate; see “Building and signing” |
| macOS permissions | AVFoundation, CoreGraphics, and the private TCC framework loaded at run time | Microphone, Screen & System Audio Recording, System Audio Recording (the process tap, which has no public check) and the meetings folder. The Permissions screen opens at launch when one is missing; screen recording needs Debrief to quit and reopen after it is turned on. A recording of system audio only, without video, needs neither the microphone nor screen recording. The app's Info.plist needs `NSAudioCaptureUsageDescription` for the process tap |
| CLI | `clap` | `debrief sources / record / process / summarize` |
| Logging, errors | `tracing`, `thiserror`, `anyhow` | |

Minimum macOS: **15.0**. Identifier: `io.github.ksilisk.debrief`.

## Repository layout

```
debrief/
├── Cargo.toml          Rust workspace
├── crates/
│   ├── core/           meeting model, pipeline, merge, export, summaries
│   ├── capture/        capture interface + macOS module
│   ├── transcribe/     Whisper and its model files
│   ├── summarize/      OpenAI-style and Anthropic clients, settings and the API key file
│   ├── calendar/       calendar links: downloads iCal feeds and finds the meetings
│   └── cli/            the `debrief` command
├── app/
│   ├── src-tauri/      Tauri shell: window, menu bar icon, hotkey, settings, permissions
│   └── src/            Svelte screens and components
└── docs/               this file; docs/local/ holds private notes and test results (not in git)
```

## How a meeting flows

**Recording.** A ScreenCaptureKit stream delivers the microphone. System audio comes from a Core Audio process tap whose timestamps use the same host clock: a global tap that leaves out only Debrief's own sound, or, when one app is recorded, a tap that follows the app and its helper processes, even ones that start during the recording. Audio is written to `me.wav` and `them.wav` (48 kHz mono), and each chunk is placed by its timestamp, so a gap becomes silence and the tracks stay aligned. With video on, a second stream writes the video.

**One track.** Either source can be switched off on New recording (or with `--no-mic` / `--no-system-audio`): the microphone for a talk heard only through the Mac, the system audio for a meeting in the room or a recording on your own. One of them always stays on. A switched-off source isn't captured and gets no file; without the microphone and video, no ScreenCaptureKit stream is started at all. The switches are remembered like the other choices, and the menu bar says "Ready to record · microphone off" while one is off, so a talk's setting doesn't silently carry into a call.

**Pause and marks.** Paused time is cut out of the recording, using the same clock as the audio timestamps: audio captured during a pause is dropped, and later audio moves back by the pause's length on both tracks. The video file is closed on Pause and a new one starts on Resume (`screen-1.mp4`, `screen-2.mp4`, …); on Stop they are joined into `screen.mp4`, each at its position in the audio. Marked moments and pauses go into `meeting.json` as positions in the recorded audio.

**After a crash.** A lock file (`.recording.lock`) is held while recording, and the OS releases it when the process ends. A meeting whose lock is free but whose `stopped_at` is empty was cut off. Repair sets the WAV headers to the audio actually in the files (they are rewritten only every 5 seconds while recording), fills in `meeting.json`, and joins the video parts. The video survives too: ScreenCaptureKit's MP4 stays playable when the process is killed.

**Processing** is a background job. Each step saves its status in `meeting.json`, so a crash or quit resumes from the last finished step:

1. **Transcribe** each track: converted to 16 kHz mono in memory; Silero VAD finds the speech, and Whisper gets only that, each speech segment brought to −20 dBFS (raised by at most 30 dB) and joined with 0.1 s gaps the way whisper.cpp's own VAD joins it, in one pass in the meeting's language. The even level lets Whisper hear a voice far from the microphone as well as a near one, which matters when one microphone records a room. Whisper carries only its latest 128 tokens of text into the next window: with the default 224, a quick back-and-forth on one track filled it with short replies, Whisper looped on them, and whole minutes came out empty. Line times are mapped back to the track; a line edge Whisper put on the wrong side of a pause moves to the speech, and lines Whisper is known to invent (subtitle credits, sound tags, three identical lines in a row) are dropped. A track without speech gets no lines. Each track's result is kept in `.work/`, so a resume redoes only an unfinished track.
2. **Merge** both tracks by time into `transcript.json`, marking echo lines: a Me line that overlaps Them lines within a second and shares at least 60% of its three-letter chunks with them, so the microphone heard the speakers. Lines under 8 letters are never marked.
3. **Export** `transcript.md`, `transcript.txt`, `transcript.srt`: lines that aren't echo, in time order, with marked moments and pauses where they happened, and a count of the echo lines left out. Lines say Me or Them only when both tracks have lines. With one track switched off or silent, they carry no label: "Me" would be wrong for a room recorded by one microphone, and "Them" adds nothing to a talk; the details line says "Microphone only" or "System audio only" when a source was switched off. Each subtitle holds at most two lines of 42 characters; a longer line is split and its time shared by length.
4. **Summary**, only on request: processing stops after the transcript files, and the summary is written when the user clicks Write summary on the meeting's Summary tab (or runs `debrief summarize`). The transcript as plain text, without echo lines (and, when the lines carry no label, a sentence saying that one microphone or the computer's sound recorded everyone), goes to the chosen model with the meeting's own prompt (`summary-prompt.txt` in the meeting folder) or the default one, and the answer is saved as `summary.md` and, without Markdown, `summary.txt`; a rewrite replaces them only once the new summary is complete. Before sending, the size is estimated (characters ÷ 3, plus room for the answer); a transcript that doesn't fit the model's context is refused, not split. Writing the summary on request means it can already use the meeting's own prompt, and a meeting nobody summarizes sends nothing.
5. **Compress** the audio: not done yet; the tracks stay WAV for now.

The language is set per meeting, Russian by default. Auto lets Whisper detect one language per track from the first 30 seconds of its speech; since Me and Them are separate tracks, a meeting where each side speaks its own language works, but a track that switches language midway does not (see M0.3).

Audio and video never leave the computer. Only the transcript text is sent, only when the user asks for a summary, and only to the summary provider the user chose.

## Meeting folder

Each meeting gets its own folder inside the folder chosen in Settings (default `~/Documents/Debrief`), named after the date, time and title, for example `2026-11-04 14-30 Product sync`. Characters that a file system rejects are dropped from the title. A taken name gets ` (2)`, ` (3)` and so on.

```
2026-11-04 14-30 Product sync/
├── meeting.json     title, times, settings, tracks, marked moments, processing steps
├── transcript.json  every line from both tracks, with times, speaker, language and echo flag
├── me.wav           microphone, unless it was switched off
├── them.wav         system audio, unless it was switched off
├── screen.mp4       only when video is on; screen-1.mp4, screen-2.mp4, … until joined
├── transcript.md    Me and Them with timecodes, marks and pauses
├── transcript.txt   the same as plain text
├── transcript.srt   subtitles for screen.mp4 (or the audio)
├── summary.md       after Write summary
├── summary.txt
└── summary-prompt.txt  the meeting's own summary prompt, when it has one
```

`meeting.json` is written when recording starts and saved again after each change, through a temporary file and a rename, so a crash never leaves half a file:

- `format`: 1. It changes only when an older Debrief would read a field wrong; new optional fields keep the number. Debrief refuses a meeting with a newer format. Until v0.1 ships, format 1 may still change.
- `recording`: `started_at`, `stopped_at` (empty while recording or after a crash), `duration_seconds`, `error`, and `files_deleted_at` once the storage cleanup has deleted the audio and video.
- `settings`: `language` (`ru`, `en` or `auto`; `ru` by default). Older meetings may also have `summary`, which is ignored.
- `tracks.me`, `tracks.them`: file name, source (the microphone, or the app or apps), recorder diagnostics; `null` for a source that was switched off. Debrief 0.3 and older can't open such a meeting.
- `video`: file, source, frame rate, size, and `parts` (file and start position) while they aren't joined yet.
- `marks`: marked moments, in seconds from the start of the audio.
- `pauses`: where each pause happened in the audio and how long it lasted, so the real clock time of any moment can be worked out.
- `steps`: the status of each processing step (`transcribe`, `merge`, `export`, `summary`, `compress`): `pending`, `running`, `done`, `skipped` or `failed`, with start and finish times, an error if it failed, and the `model` it used. Processing resumes at the first step that isn't done or skipped.

`transcript.json` (format 1) holds `segments`, sorted by time. Each has `start` and `end` (seconds in the recorded audio, the same timeline as the marks), `speaker` (`me` or `them`), `language`, `text` and `echo`. Echo lines stay in the file; the exports and the summary leave them out.

## Calendars

So a meeting isn't forgotten, Settings takes any number of calendars by their iCal link: Google Calendar's secret address, a published Outlook calendar, an iCloud public calendar, Yandex's export link, and so on. A link works like a password, so it is kept in `keys.json` (as `calendar-<id>`); `settings.json` keeps only the calendar's name and host, and only the host is ever shown or logged. Adding a calendar downloads it once to check the link. The name is the one typed, or the one the calendar gives itself, or the host.

A background thread checks each calendar every 5 minutes, and once more about 90 seconds before a meeting starts, to catch a last-minute change. Google's secret address showed a change within seconds in a test, so the check interval is the real delay. Google sends no ETag or Last-Modified, so each check downloads the whole file (about 300 KB for a busy calendar with years of history). A failed check keeps the meetings from the last one, and Settings shows the reason. Downloaded calendars stay in memory and are never written to disk: they hold meeting titles.

A meeting is an event that has a time (not all-day), isn't cancelled, isn't shown as free (`TRANSP:TRANSPARENT`, or Outlook's busy status `FREE`) and lasts longer than zero. "Busy", "Tentative" and "Free" as a title, which busy-only exports put in, count as no title. A meeting found in two calendars at the same times counts once, with a title if either has one.

- **When a meeting starts** (from 30 seconds before), or later while it is on, as when you join late or open the Mac in the middle of it, a notification offers to record it: the title, when it started if that was more than a minute ago, when it ends, and which source is switched off, if one is. Its **Start recording** button starts with the last choices and the meeting's title; a click on the notification opens New recording with the title filled in. Each meeting is offered once. When several meetings are on at once, only the one that started last is offered and the others count as offered, so a long busy block doesn't come up later in the day. Nothing is offered while recording; a meeting that starts meanwhile is offered when the recording stops, if it is still on.
- **While a meeting is on**, the menu bar menu shows it (“Now: Weekly sync, until 10:30”) with **Record this meeting**.
- **When a meeting has ended**: a recording that started while the meeting was on (or up to 5 minutes before) gets one reminder 5 minutes after the meeting ends, with a **Stop and process** button.

Settings has a switch for all of this (Suggestions, Calendar meetings), on by default; with it off, calendars aren't checked.

calcard 0.3.14 does the parsing and the expansion of repeating events. Debrief works around three things, each with a test: a repeating series whose start is in UTC (`DTSTART:…Z` without a TZID) is read in the local zone, so Debrief names UTC as its zone; zones are known only by name, so a zone Outlook defines by its offsets (“Customized Time Zone”) with no daylight saving time gets the matching `Etc/GMT` name (other unknown zones are read as the Mac's zone); and the expansion has one limit for the whole calendar and no window, so a series without an end is ended a day after the window (now minus a day to now plus 7 days).

## Calls

Debrief also notices calls, for a call that isn't in a calendar or one joined late. Every 2 seconds it reads Core Audio's list of processes that use sound (`kAudioHardwarePropertyProcessObjectList`, with each process's bundle ID and whether it records or plays now). Reading it needs no permission and hears nothing.

- **Which apps:** known call apps (Zoom, Microsoft Teams, Telegram, FaceTime, Slack, Discord, Skype, WhatsApp, Webex, MTS Link, MAX) and browsers, for calls on the web (Kontur.Talk, Google Meet, Telemost). A helper counts for its app (`com.google.Chrome.helper` for Chrome), and so do system processes working for one: Safari's sound goes through `com.apple.WebKit.GPU`, FaceTime's through `avconferenced`. Every app with a web view has its own WebKit process, Debrief's window included, so a WebKit process counts as Safari. Debrief's own process is left out.
- **A call** is one of these apps using the microphone and playing sound at once for 5 seconds. A voice message (Telegram, MAX, WhatsApp) or dictation only records, so it doesn't count. In a test, Telegram, Zoom and a call in Safari first played sound (ringing or joining), then took the microphone; both stopped within seconds of hanging up, and muting kept the microphone in use.
- **When a call starts**, a notification offers to record it: “A call in Zoom”, or the title of the calendar meeting on now, with **Start recording**. Each call is offered once; nothing is offered while recording, and a call still on when the recording stops is offered then. An offer waits until two minutes after the one before, so a meeting and its call don't both pop up.
- **When a call has ended**, which is once its app has left the microphone alone for a minute, a recording made during the call gets a reminder with **Stop and process**. Together with the calendar's reminder, a recording gets one reminder, whichever comes first.

Settings has a switch for this (Suggestions, Calls), on by default. `debrief calls --watch`, a hidden command, prints when apps start and stop using the microphone and when call apps play sound, to check what macOS reports for an app.

## Storage cleanup

Settings can delete old meetings after 30 days, 90 days or a year, counted from the start of the recording: either their audio and video (the transcript and summary stay) or the whole meeting folder. It is off by default. Debrief checks a minute after launch, every 12 hours and when the setting changes; a change that would delete something right away asks first. A meeting without a transcript, one being recorded and one in the processing queue are never touched.

Everything goes to the Trash, through NSFileManager rather than Finder (which would ask for permission to control Finder), so it can be taken back; the space comes back when the Trash is emptied. A meeting can also be moved to the Trash by hand, from the Meeting screen or the sidebar's right-click menu, after a confirmation.

## App settings

The app's own files live in `~/Library/Application Support/io.github.ksilisk.debrief/`, never in Documents (which macOS may sync to iCloud):

- `settings.json`: the meetings folder (left out for `~/Documents/Debrief`), the model for Whisper, the last choices on the New recording screen (video and frame rate among them), the summary provider (or the chosen server), model, model context and answer limit, the OpenAI-compatible servers the user added (an id, an optional name and the base URL), the storage cleanup (what to delete and after how many days; never by default), and the calendars (id, name and host; the links are in `keys.json`) with the switch for meeting suggestions (on by default).
- `summary-prompt.txt`: the default instructions for summaries, plain text anyone can edit. It starts with a default that asks for a summary, decisions, action items and open questions in the meeting's language. A meeting with its own `summary-prompt.txt` uses that one instead.
- `keys.json`: API keys by provider, `server-<id>` for a server's key and `calendar-<id>` for a calendar link, created with mode 600 so only the owner can read it.
- `models/`: the downloaded Whisper models; `settings.json` names the one in use (left out for the default). When a download finishes and the model in use isn't downloaded, Debrief switches to the new one. Meetings that couldn't be transcribed for want of a model are processed when a download finishes (only those from the running session; older ones have Process now).

`debrief config summaries` asks for the provider (or a server: a saved one or the address of a new one) and the key (hidden input), checks them by listing the models, and saves the choice. OpenRouter lists its models without checking the key, so its key is checked first with `GET /key`. The app's Settings screen writes the same files: a key is saved only after Test connection lists the models with it, a new server only once it answers, and the provider and model only once a model is chosen. Settings and the Meeting tab say whether the transcript stays on this Mac (a server at `localhost`, `*.localhost`, `127.x.x.x` or `[::1]`) or goes to another host, and Settings warns when it would go to a remote host without encryption.

Before sending, the app checks that the prompt and transcript fit the model context, keeping room for the answer: the answer limit, but at most a quarter of the context, so a small local context isn't used up by the default 32k answer limit. A transcript that doesn't fit isn't sent; summarizing it in parts is not built. Changing the meetings folder doesn't move meetings saved before; the app refuses it while a recording or processing runs.

## Logs and disk space

The app logs to `~/Library/Logs/Debrief/debrief.log` (2 MB, one older file kept): the versions at launch, recordings starting and stopping, processing steps with their times, renames, downloads, updates and every error. It never logs transcript or summary text. Each line passes through one filter that cuts the title from meeting folders in paths (`…/2026-11-17 14-30 Sprint planning/…` becomes `…/2026-11-17 14-30/…`) and turns the home folder into `~`. Settings > Bug reports shows the file in Finder.

A recording needs free space on the disk with the meetings folder. The New recording screen shows it and warns below 2 GB; the Recording screen shows it too, checked every 5 seconds, and warns when less than 15 minutes are left at the current rate. Below 0.5 GB a recording doesn't start, and one under way stops and saves, with the reason on the Meeting screen. A full disk reads as "the disk is full" rather than an OS error code.

## Building and signing

macOS ties permissions (Microphone, Screen & System Audio Recording) to an app's designated requirement. An ad-hoc signed build's requirement is its own hash, so every rebuild looks like a new app and loses them. A build signed with a certificate gets `identifier "io.github.ksilisk.debrief" and certificate leaf = H"…"`, which every later build signed with the same certificate meets, so permissions stay (checked 2026-11-09 with two builds whose code hashes differed).

- The certificate is self-signed, made once in Keychain Access (Certificate Assistant → Create a Certificate…, Self Signed Root, Code Signing, a long validity). It does not have to be trusted for `codesign` to use it. Its private key is backed up as a password-protected `.p12` outside the repo; a new certificate means granting permissions once more.
- `APPLE_SIGNING_IDENTITY="<certificate name>" npm run tauri build` signs `Debrief.app` and the DMG. Without the variable the build is ad-hoc, which still runs, so the repo needs no certificate.
- Signing turns on the hardened runtime, which blocks the microphone unless `Entitlements.plist` grants `com.apple.security.device.audio-input`.
- Gatekeeper does not trust a self-signed certificate (`spctl` rejects it). Builds made on this Mac open normally because they are not quarantined; a downloaded copy needs “Open Anyway” once in Privacy & Security.
- Releases and updates: see “Releasing”. A paid Developer ID with notarization would remove the first-launch warning; switching to it means granting permissions once more.

## Releasing

`.github/workflows/release.yml` runs when a tag like `v0.1.1` is pushed, on a GitHub macOS 26 runner (Apple silicon only; `screencapturekit` needs the Xcode 26 SDK). It refuses a tag that doesn't match `version` in the root `Cargo.toml`, imports the certificate into a keychain of its own, builds with `app/src-tauri/tauri.release.conf.json` (which turns on the updater files, so local builds don't need the updater key), signs everything, and creates a **draft** release with the DMG, `Debrief.app.tar.gz`, its `.sig` and `latest.json`. Nothing reaches installed copies until the draft is published.

Repository secrets (Settings → Secrets and variables → Actions): `APPLE_CERTIFICATE` (the `.p12`, base64), `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY` (the certificate's name), `TAURI_SIGNING_PRIVATE_KEY` (the content of `~/.tauri/debrief.key`) and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Every action in the workflow is pinned to a commit, since the job sees these secrets.

To release: set `version` in `[workspace.package]` of the root `Cargo.toml`, build once so `Cargo.lock` follows, commit, push a `vX.Y.Z` tag, check the draft and publish it.

In the app, `tauri-plugin-updater` reads `releases/latest/download/latest.json` ten seconds after launch and every 12 hours, and on Check for Updates… in the app menu (development builds don't check). It shows a new version in the sidebar and in Settings and installs only on a click, never during a recording or processing. It checks the download against the public key in `tauri.conf.json`, and `requireSignedVersion` rejects a release whose signed version isn't the one `latest.json` names, so an old signed release can't be passed off as new. After installing, Debrief quits and opens the new copy a second later; Tauri's own restart would start the new copy while the old one still runs, and the single-instance guard would close it.

An update downloaded by the app isn't quarantined, so only the first install from a DMG needs “Open Anyway”, and permissions stay because every release is signed with the same certificate (tested on 2026-11-09 with a throwaway key and a local server: 0.1.0 updated itself to 0.1.1 and kept all permissions). If the updater key is lost, installed copies can't update any more and have to be reinstalled from a release made with a new key.

## Main risks

- ScreenCaptureKit details: choosing the microphone, audio-only mode (the stream still needs a display; it gets a tiny one that is ignored). Covered by M0.2. M0.2 also showed that the app filter misses Chrome's helper processes, so one-app audio uses a Core Audio process tap. All-app audio moved to a tap too (M2.2), after ScreenCaptureKit's system audio turned to silence mid-recording when the volume keys were pressed.
- Quality of mixed Russian and English transcription. M0.3 chose the defaults on a real Russian meeting (large-v3-turbo, speech only, fixed language); a meeting that mixes both languages is still to be checked.
- Local servers often run with a small context and cut longer input without an error (Ollama does, through its OpenAI-compatible API, whatever the request says). The app can't see a server's real context, so Model context is the user's to set. The app doesn't recommend a local model. The OpenAI-compatible path was checked against a stand-in server (debrief-33); a check against Ollama or LM Studio is still to be done.
- The `screencapturekit` crate releases major versions often; pin it exactly.
