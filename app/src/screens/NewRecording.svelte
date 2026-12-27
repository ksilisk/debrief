<script lang="ts">
  import { onMount } from "svelte";
  import InfoTip from "../lib/components/InfoTip.svelte";
  import Toggle from "../lib/components/Toggle.svelte";
  import {
    diskSpace,
    gigabytes,
    recordingDefaults,
    recordingSources,
    startRecording,
    type DiskSpace,
    type Language,
    type SourceList,
    type VideoSource,
  } from "../lib/recording";
  import { isMissing, loadPermissions, shortNames, type Permissions } from "../lib/permissions";
  import ModelDownload from "../lib/components/ModelDownload.svelte";
  import type { SpeechModels } from "../lib/models";

  let {
    error = $bindable(),
    suggestedTitle = $bindable(null),
    onPermissions,
    models,
    onSettings,
  }: {
    error: string | null;
    /** A calendar meeting's title to fill in once. */
    suggestedTitle?: string | null;
    onPermissions: () => void;
    models: SpeechModels | null;
    onSettings: () => void;
  } = $props();

  let title = $state("");

  $effect(() => {
    if (suggestedTitle !== null) {
      title = suggestedTitle;
      suggestedTitle = null;
    }
  });
  let recordMicrophone = $state(true);
  /** "" uses the system default. */
  let microphone = $state("");
  let recordSystemAudio = $state(true);
  /** "" records all apps. */
  let app = $state("");
  let video = $state(true);
  let fps = $state(5);
  /** "main", "screen:<id>" or "window:<id>". */
  let videoSource = $state("main");
  let language = $state<Language>("ru");
  let sources = $state<SourceList | null>(null);
  let loading = $state(false);
  let starting = $state(false);
  let permissions = $state<Permissions | null>(null);
  let disk = $state<DiskSpace | null>(null);

  const permissionLine = $derived(
    permissions === null
      ? []
      : (Object.keys(shortNames) as (keyof Permissions)[]).map((key) => {
          const status = permissions![key];
          return {
            key,
            dot: status === "allowed" ? "ok" : isMissing(status) ? "warn" : "off",
            text: `${shortNames[key]} ${status === "allowed" ? "allowed" : isMissing(status) ? "not allowed" : "can't be checked"}`,
          };
        }),
  );
  /** What this recording needs; ScreenCaptureKit carries the microphone and the video. */
  const needed: Record<keyof Permissions, boolean> = $derived({
    microphone: recordMicrophone,
    screenRecording: recordMicrophone || video,
    systemAudio: recordSystemAudio,
  });
  /** For example "Microphone and System audio are not allowed." */
  const missingText = $derived.by(() => {
    const names = permissionLine
      .filter((item) => item.dot === "warn" && needed[item.key])
      .map((item) => shortNames[item.key]);
    if (names.length === 0) return null;
    const list = names.length === 1 ? names[0] : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;
    return `${list} ${names.length === 1 ? "is" : "are"} not allowed`;
  });

  /** A remembered app that is not running now still works: its sound is recorded once it starts. */
  const appNotRunning = $derived(app !== "" && sources !== null && !sources.apps.some((a) => a.id === app));

  onMount(() => {
    void load();
    void checkStatus();
    const onFocus = () => void checkStatus();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  });

  async function checkStatus() {
    try {
      permissions = await loadPermissions();
      disk = await diskSpace();
    } catch {
      // Opened in a plain browser (npm run dev) instead of the Tauri window.
    }
  }

  async function load() {
    try {
      const defaults = await recordingDefaults();
      recordMicrophone = defaults.recordMicrophone;
      microphone = defaults.microphone ?? "";
      recordSystemAudio = defaults.recordSystemAudio;
      app = defaults.app ?? "";
      video = defaults.video;
      fps = defaults.fps;
      videoSource = defaults.videoSource ? `${defaults.videoSource.kind}:${defaults.videoSource.id}` : "main";
      language = defaults.language;
    } catch {
      // Opened in a plain browser (npm run dev) instead of the Tauri window.
      return;
    }
    await refresh();
  }

  async function refresh() {
    loading = true;
    try {
      const list = await recordingSources();
      sources = list;
      if (microphone !== "" && !list.microphones.some((m) => m.id === microphone)) microphone = "";
      if (videoSource !== "main" && !hasVideoSource(list, videoSource)) videoSource = "main";
    } catch (e) {
      error = String(e);
    } finally {
      loading = false;
    }
  }

  function hasVideoSource(list: SourceList, value: string): boolean {
    const source = parseVideoSource(value);
    if (source === null) return true;
    const choices = source.kind === "screen" ? list.screens : list.windows;
    return choices.some((c) => c.id === source.id);
  }

  function parseVideoSource(value: string): VideoSource | null {
    const [kind, id] = value.split(":");
    if ((kind === "screen" || kind === "window") && id !== undefined) return { kind, id: Number(id) };
    return null;
  }

  async function start() {
    starting = true;
    error = null;
    try {
      await startRecording({
        title,
        recordMicrophone,
        microphone: microphone === "" ? null : microphone,
        recordSystemAudio,
        app: app === "" ? null : app,
        video,
        fps,
        videoSource: parseVideoSource(videoSource),
        language,
      });
      title = "";
    } catch (e) {
      error = String(e);
    } finally {
      starting = false;
    }
  }
</script>

<div class="screen">
  <label class="field-label" for="title">Meeting title</label>
  <input
    class="title-input"
    id="title"
    type="text"
    bind:value={title}
    placeholder="Leave empty to use the date and time"
    autocomplete="off"
  />

  <div class="sources">
    <div class="src">
      <span class="src-ic me" aria-hidden="true">
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="3" width="6" height="11" rx="3" /><path d="M5 11a7 7 0 0 0 14 0M12 18v3" /></svg>
      </span>
      <div class="src-txt">
        <span class="src-title"
          ><b>Microphone</b><InfoTip
            label="Microphone"
            text="Your voice. Saved as its own track and labelled Me in the transcript. Turn it off for a talk you only listen to. One of Microphone and System audio stays on."
          /></span
        >
      </div>
      <div class="src-ctl">
        <span class="select"><select bind:value={microphone} disabled={!recordMicrophone} aria-label="Microphone">
          <option value="">System default</option>
          {#each sources?.microphones ?? [] as mic (mic.id)}
            <option value={mic.id}>{mic.label}</option>
          {/each}
        </select></span>
        <Toggle bind:checked={recordMicrophone} label="Record the microphone" disabled={recordMicrophone && !recordSystemAudio} />
      </div>
    </div>

    <div class="src">
      <span class="src-ic them" aria-hidden="true">
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 9v6h4l5 4V5L8 9H4z" /><path d="M16.5 8.5a5 5 0 0 1 0 7M19 6a8.5 8.5 0 0 1 0 12" /></svg>
      </span>
      <div class="src-txt">
        <span class="src-title"
          ><b>System audio</b><InfoTip
            label="System audio"
            text="Everyone else: the sound your Mac plays. Saved as its own track and labelled Them. Record all apps, or pick one from the apps running now. Turn it off for a meeting in the room or a recording on your own; with one track on, the transcript doesn't say who spoke."
          /></span
        >
      </div>
      <div class="src-ctl">
        <span class="select"><select bind:value={app} disabled={!recordSystemAudio} aria-label="Record sound from">
          <option value="">All apps</option>
          {#if appNotRunning}
            <option value={app}>{app} (not running)</option>
          {/if}
          {#each sources?.apps ?? [] as a (a.id)}
            <option value={a.id}>{a.label}</option>
          {/each}
        </select></span>
        <Toggle bind:checked={recordSystemAudio} label="Record system audio" disabled={recordSystemAudio && !recordMicrophone} />
      </div>
    </div>

    <div class="src">
      <span class="src-ic" aria-hidden="true">
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="12" rx="2" /><path d="M8 20h8M12 16v4" /></svg>
      </span>
      <div class="src-txt">
        <span class="src-title"
          ><b>Screen video</b><InfoTip
            label="Screen video"
            text="Records one screen or one window. 5 fps is enough for slides; 10 fps suits live demos. Turn it off for audio only."
          /></span
        >
      </div>
      <div class="src-ctl">
        <span class="select"><select bind:value={videoSource} disabled={!video} aria-label="What to record">
          <option value="main">Main screen</option>
          {#if sources && sources.screens.length > 1}
            <optgroup label="Screens">
              {#each sources.screens as screen (screen.id)}
                <option value={`screen:${screen.id}`}>{screen.label}</option>
              {/each}
            </optgroup>
          {/if}
          {#if sources && sources.windows.length > 0}
            <optgroup label="Windows">
              {#each sources.windows as window (window.id)}
                <option value={`window:${window.id}`}>{window.label}</option>
              {/each}
            </optgroup>
          {/if}
        </select></span>
        <div class="seg" role="group" aria-label="Frame rate" aria-disabled={!video}>
          {#each [5, 10] as rate (rate)}
            <button type="button" aria-pressed={fps === rate} disabled={!video} onclick={() => (fps = rate)}>{rate} fps</button>
          {/each}
        </div>
        <Toggle bind:checked={video} label="Record screen video" />
      </div>
    </div>

    <div class="src">
      <span class="src-ic" aria-hidden="true">
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9" /><path d="M3 12h18M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18" /></svg>
      </span>
      <div class="src-txt">
        <span class="src-title"
          ><b>Language</b><InfoTip
            label="Language"
            text="Auto finds one language for each track from its first 30 seconds, so each side can speak its own language. Pick a language when the whole meeting is in it."
          /></span
        >
      </div>
      <div class="src-ctl">
        <span class="select"><select bind:value={language} aria-label="Language">
          <option value="auto">Auto</option>
          <option value="ru">Russian</option>
          <option value="en">English</option>
        </select></span>
      </div>
    </div>
  </div>

  <div class="refresh">
    <button type="button" class="link" onclick={refresh} disabled={loading}>
      {loading ? "Looking for microphones, apps and windows…" : "Refresh the lists"}
    </button>
  </div>

  {#if error}
    <p class="error" role="alert">{error}</p>
  {/if}

  <ModelDownload {models} {onSettings} />

  {#if missingText}
    <div class="perm-alert" role="alert">
      <div class="alert-text">
        <b><span class="alert-dot"></span>{missingText}</b>
        <span>A recording can fail or miss a track.</span>
      </div>
      <button type="button" class="btn" onclick={onPermissions}>Fix permissions</button>
    </div>
  {/if}

  {#if disk?.low}
    <div class="perm-alert" role="alert">
      <div class="alert-text">
        <b><span class="alert-dot"></span>Only {gigabytes(disk.freeBytes)} is free on this disk</b>
        <span>A long meeting with video can fill it. Debrief stops the recording before the disk is full.</span>
      </div>
    </div>
  {/if}

  <div class="rec-row">
    <button type="button" class="rec-btn" aria-label="Start recording" onclick={start} disabled={starting}><span></span></button>
    <div>
      <b>{starting ? "Starting…" : "Start recording"}</b>
      <span class="hint">or press <kbd>⌃</kbd> <kbd>⌘</kbd> <kbd>R</kbd> from any app</span>
    </div>
  </div>

  {#if permissionLine.length > 0 || disk}
    <p class="perm">
      {#each permissionLine as item (item.key)}
        <span><span class="dot {item.dot}"></span>{item.text}</span>
      {/each}
      {#if disk}
        <span><span class="dot {disk.low ? 'warn' : 'ok'}"></span>{gigabytes(disk.freeBytes)} free</span>
      {/if}
    </p>
  {/if}
</div>

<style>
  .screen {
    max-width: 760px;
  }

  .field-label {
    display: block;
    margin-bottom: 4px;
    font-size: 12px;
    font-weight: 600;
    color: var(--muted);
  }

  .title-input {
    width: 100%;
    padding: 4px 0 8px;
    border: 0;
    border-bottom: 1px solid var(--line);
    background: transparent;
    color: var(--ink);
    font: inherit;
    font-size: 22px;
    font-weight: 700;
    outline: none;
  }

  .title-input:focus-visible {
    border-bottom-color: var(--me);
  }

  .sources {
    margin-top: 20px;
    border: 1px solid var(--line);
    border-radius: 10px;
  }

  .src {
    display: grid;
    grid-template-columns: 36px minmax(150px, 1fr) auto;
    gap: 14px;
    align-items: center;
    padding: 12px 14px;
  }

  .src + .src {
    border-top: 1px solid var(--line);
  }

  .src-ic {
    width: 36px;
    height: 36px;
    border-radius: 9px;
    display: grid;
    place-items: center;
    background: var(--soft);
    color: var(--muted);
  }

  .src-ic.me {
    color: var(--me);
    background: color-mix(in srgb, var(--me) 13%, transparent);
  }

  .src-ic.them {
    color: var(--them);
    background: color-mix(in srgb, var(--them) 13%, transparent);
  }

  .src-txt {
    display: grid;
    gap: 1px;
    min-width: 0;
  }

  .src-txt > span:not(.src-title) {
    font-size: 12px;
    color: var(--muted);
  }

  .src-title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 14px;
  }

  .src-ctl {
    display: flex;
    gap: 8px;
    align-items: center;
    justify-content: flex-end;
    flex-wrap: wrap;
  }

  /* A flat field with a chevron, as in the design, instead of the macOS pop-up button. */
  .select {
    position: relative;
    display: inline-flex;
    max-width: 260px;
  }

  .select::after {
    content: "";
    position: absolute;
    top: 50%;
    right: 10px;
    width: 5px;
    height: 5px;
    border-right: 1.5px solid var(--muted);
    border-bottom: 1.5px solid var(--muted);
    transform: translateY(-75%) rotate(45deg);
    pointer-events: none;
  }

  select {
    appearance: none;
    -webkit-appearance: none;
    min-width: 0;
    max-width: 260px;
    padding: 5px 26px 5px 8px;
    text-overflow: ellipsis;
    border: 1px solid var(--line);
    border-radius: 7px;
    background: var(--surface);
    color: var(--ink);
    font: inherit;
    font-size: 13px;
  }

  select:disabled,
  .select:has(select:disabled)::after {
    opacity: 0.45;
  }

  .seg {
    display: inline-flex;
    border: 1px solid var(--line);
    border-radius: 7px;
    overflow: hidden;
  }

  .seg[aria-disabled="true"] {
    opacity: 0.45;
  }

  .seg button {
    padding: 5px 10px;
    border: 0;
    background: var(--surface);
    color: var(--muted);
    font: inherit;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
  }

  .seg button + button {
    border-left: 1px solid var(--line);
  }

  .seg button[aria-pressed="true"] {
    background: var(--soft);
    color: var(--ink);
  }

  .refresh {
    margin-top: 6px;
    text-align: right;
  }

  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--muted);
    font: inherit;
    font-size: 12px;
    cursor: pointer;
  }

  .link:hover:not(:disabled) {
    color: var(--ink);
    text-decoration: underline;
  }

  .perm-alert {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    gap: 10px 16px;
    align-items: center;
    margin: 14px 0 0;
    padding: 12px 14px;
    border-radius: 10px;
    border: 1px solid color-mix(in srgb, var(--warn) 45%, var(--line));
    background: color-mix(in srgb, var(--warn) 8%, var(--surface));
  }

  .alert-text {
    display: grid;
    gap: 2px;
    min-width: 0;
  }

  .alert-text b {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 13px;
  }

  .alert-text span:not(.alert-dot) {
    padding-left: 15px;
    font-size: 12px;
    color: var(--muted);
  }

  .alert-dot {
    width: 7px;
    height: 7px;
    flex: none;
    border-radius: 50%;
    background: var(--warn);
  }

  .btn {
    white-space: nowrap;
    padding: 6px 12px;
    border-radius: 8px;
    border: 1px solid var(--line);
    background: var(--surface);
    color: var(--ink);
    font: inherit;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
  }

  .btn:hover {
    background: var(--soft);
  }

  .error {
    margin: 18px 0 0;
    padding: 10px 12px;
    border-radius: 8px;
    border: 1px solid color-mix(in srgb, var(--rec) 40%, var(--line));
    background: color-mix(in srgb, var(--rec) 7%, var(--surface));
    font-size: 13px;
  }

  .rec-row {
    display: flex;
    align-items: center;
    gap: 16px;
    margin-top: 24px;
  }

  .rec-btn {
    width: 66px;
    height: 66px;
    flex: none;
    border-radius: 50%;
    display: grid;
    place-items: center;
    padding: 0;
    cursor: pointer;
    border: 3px solid color-mix(in srgb, var(--rec) 28%, var(--line));
    background: var(--surface);
  }

  .rec-btn span {
    width: 42px;
    height: 42px;
    border-radius: 50%;
    background: var(--rec);
    transition: transform 0.15s;
  }

  .rec-btn:hover:not(:disabled) span {
    transform: scale(1.07);
  }

  .rec-btn:disabled {
    cursor: default;
    opacity: 0.6;
  }

  .rec-row b {
    display: block;
    font-size: 16px;
  }

  .hint {
    font-size: 12px;
    color: var(--muted);
  }

  .perm {
    display: flex;
    gap: 16px;
    flex-wrap: wrap;
    align-items: center;
    margin: 22px 0 0;
    font-size: 12px;
    color: var(--muted);
  }

  .dot {
    display: inline-block;
    width: 7px;
    height: 7px;
    margin-right: 6px;
    border-radius: 50%;
    vertical-align: 1px;
  }

  .dot.ok {
    background: var(--ok);
  }

  .dot.warn {
    background: var(--warn);
  }

  .dot.off {
    background: var(--line);
  }

  kbd {
    font: 500 11px var(--font-mono);
    padding: 0 5px;
    border-radius: 4px;
    border: 1px solid var(--line);
    border-bottom-width: 2px;
    background: var(--surface);
    color: var(--ink);
  }
</style>
