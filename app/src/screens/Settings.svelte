<script lang="ts">
  import { onMount } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import InfoTip from "../lib/components/InfoTip.svelte";
  import Toggle from "../lib/components/Toggle.svelte";
  import { size } from "../lib/recording";
  import {
    age,
    chooseMeetingsFolder,
    destination,
    editSummaryPrompt,
    loadSettings,
    providers,
    removeServer,
    renameServer,
    saveSettings,
    setCleanup,
    showLog,
    summaryModels,
    tokens,
    useSummaryModel,
    type Changes,
    type Delete,
    type Hosted,
    type ModelView,
    type Provider,
    type SettingsView,
  } from "../lib/settings";
  import { anyMissing, loadPermissions } from "../lib/permissions";
  import {
    addCalendar,
    calendarEvents,
    calendarStatus,
    loadCalendars,
    removeCalendar,
    suggestCalls,
    suggestMeetings,
    type CalendarsView,
  } from "../lib/calendars";
  import { meetingEvents } from "../lib/meetings";
  import { checkForUpdates, installUpdate, type UpdateStatus } from "../lib/updates";
  import {
    cancelModelDownload,
    chooseModel as useSpeechModel,
    deleteModel,
    downloadModel,
    modelNames,
    timeLeft,
    type ModelInfo,
    type SpeechModels,
  } from "../lib/models";

  let {
    onPermissions,
    update,
    speechModels,
  }: { onPermissions: () => void; update: UpdateStatus | null; speechModels: SpeechModels | null } = $props();

  const CONTEXT_CHOICES = [8_000, 16_000, 32_000, 64_000, 128_000];
  const CLEANUP_DAYS = [30, 90, 365];

  let view = $state<SettingsView | null>(null);
  let loadError = $state<string | null>(null);
  let recordingError = $state<string | null>(null);
  let summaryError = $state<string | null>(null);
  /** null until checked. */
  let permissionsMissing = $state<boolean | null>(null);
  let updateError = $state<string | null>(null);
  let storageError = $state<string | null>(null);
  let logError = $state<string | null>(null);

  const updateText = $derived.by(() => {
    switch (update?.state) {
      case "checking":
        return "Checking…";
      case "upToDate":
        return "Up to date";
      case "available":
        return `Version ${update.version} is ready`;
      case "downloading":
        return `Downloading the update · ${update.percent}%`;
      case "installed":
        return "Opening the new version…";
      case "failed":
        return update.message;
      default:
        return "Not checked yet";
    }
  });

  /** "5", "10" or "off". */
  let video = $state("5");
  /** A hosted provider's id, "server:<id>", "new" for a server not saved yet, or "". */
  let choice = $state("");
  let serverUrl = $state("");
  let serverLabel = $state("");
  let keyInput = $state("");
  /** null until Test connection lists them. */
  let models = $state<ModelView[] | null>(null);
  let model = $state("");
  let contextTokens = $state(128_000);
  let choosingFolder = $state(false);
  let testing = $state(false);
  let connected = $state<string | null>(null);
  /** "never" or a number of days. */
  let cleanupAfter = $state("never");
  let cleanupDelete = $state<Delete>("recordings");
  let cleaning = $state(false);

  const saved = $derived(view?.summary ?? null);
  const hosted = $derived(providers.find((p) => p.id === choice) ?? null);
  const provider = $derived<Provider | null>(
    hosted ? hosted.id : choice === "new" || choice.startsWith("server:") ? "server" : null,
  );
  const serverId = $derived(choice.startsWith("server:") ? Number(choice.slice("server:".length)) : null);
  const savedServer = $derived(saved?.servers.find((s) => s.id === serverId) ?? null);
  const where = $derived(hosted ? destination(hosted.url) : provider === "server" ? destination(serverUrl) : null);
  /** A server's saved key only goes to the address it was saved for. */
  const savedKey = $derived(
    hosted
      ? (saved?.keys[hosted.id] ?? null)
      : savedServer && savedServer.url === serverUrl.trim().replace(/\/+$/, "")
        ? savedServer.key
        : null,
  );
  const isSaved = $derived(
    provider !== null && saved?.provider === provider && (provider !== "server" || saved.server === serverId),
  );
  /** The listed models, plus the saved one, which may no longer be listed. */
  const modelOptions = $derived.by(() => {
    const ids = models?.map((m) => m.id) ?? [];
    if (isSaved && saved && saved.model !== "" && !ids.includes(saved.model)) ids.unshift(saved.model);
    return ids;
  });
  const contextOptions = $derived([...new Set([...CONTEXT_CHOICES, contextTokens])].sort((a, b) => a - b));
  /** The choices, plus a saved number of days that isn't one of them. */
  const cleanupOptions = $derived(
    [...new Set([...CLEANUP_DAYS, view?.cleanup.afterDays ?? CLEANUP_DAYS[0]])].sort((a, b) => a - b),
  );
  const summaryStatus = $derived.by(() => {
    if (!saved?.provider) return "Not set up yet";
    const name =
      saved.provider === "server"
        ? (saved.servers.find((s) => s.id === saved.server)?.name ?? "Server")
        : providerLabel(saved.provider);
    return `${name} · ${saved.model}`;
  });

  onMount(() => {
    void load();
    void refreshCalendars();
    loadPermissions()
      .then((permissions) => (permissionsMissing = anyMissing(permissions)))
      .catch(() => {});
    const listening = [
      // Meetings can go to the Trash while Settings is open.
      listen(meetingEvents.changed, () => void loadUsage()),
      listen(calendarEvents.changed, () => void refreshCalendars()),
    ].map((promise) => promise.catch(() => undefined));
    // Keeps "Checked 2 min ago" current.
    const ticking = setInterval(() => (clock = Date.now()), 30_000);
    return () => {
      clearInterval(ticking);
      for (const stop of listening) void stop.then((unlisten) => unlisten?.());
    };
  });

  let calendars = $state<CalendarsView | null>(null);
  let calendarError = $state<string | null>(null);
  let clock = $state(Date.now());
  let adding = $state(false);
  let checkingLink = $state(false);
  let newLink = $state("");
  let newName = $state("");

  async function refreshCalendars() {
    try {
      calendars = await loadCalendars();
      clock = Date.now();
    } catch (e) {
      calendarError = String(e);
    }
  }

  async function changeSuggest() {
    if (!calendars) return;
    calendarError = null;
    try {
      await suggestMeetings(calendars.suggest);
    } catch (e) {
      calendarError = String(e);
      await refreshCalendars();
    }
  }

  async function changeCalls() {
    if (!calendars) return;
    calendarError = null;
    try {
      await suggestCalls(calendars.calls);
    } catch (e) {
      calendarError = String(e);
      await refreshCalendars();
    }
  }

  async function addLink() {
    checkingLink = true;
    calendarError = null;
    try {
      await addCalendar(newLink, newName);
      newLink = "";
      newName = "";
      adding = false;
      await refreshCalendars();
    } catch (e) {
      calendarError = String(e);
    } finally {
      checkingLink = false;
    }
  }

  function cancelAdding() {
    adding = false;
    newLink = "";
    newName = "";
    calendarError = null;
  }

  async function forgetCalendar(id: number) {
    calendarError = null;
    try {
      await removeCalendar(id);
      await refreshCalendars();
    } catch (e) {
      calendarError = String(e);
    }
  }

  async function load() {
    try {
      const loaded = await loadSettings();
      view = loaded;
      video = loaded.video ? String(loaded.fps) : "off";
      choice = savedChoice(loaded);
      showChoice();
      contextTokens = loaded.summary.contextTokens;
      showCleanup(loaded);
    } catch (e) {
      loadError = String(e);
    }
  }

  async function loadUsage() {
    try {
      const loaded = await loadSettings();
      if (view) view.cleanup.usage = loaded.cleanup.usage;
    } catch {
      // The next change shows the problem.
    }
  }

  function showCleanup(loaded: SettingsView) {
    cleanupAfter = loaded.cleanup.afterDays === null ? "never" : String(loaded.cleanup.afterDays);
    cleanupDelete = loaded.cleanup.delete;
  }

  async function changeCleanup() {
    cleaning = true;
    storageError = null;
    try {
      await setCleanup(cleanupAfter === "never" ? null : Number(cleanupAfter), cleanupDelete);
    } catch (e) {
      storageError = String(e);
    }
    // A "no" in the confirmation keeps the saved setting; show it again.
    try {
      view = await loadSettings();
      showCleanup(view);
    } catch (e) {
      storageError = String(e);
    } finally {
      cleaning = false;
    }
  }

  function providerLabel(id: Hosted): string {
    return providers.find((p) => p.id === id)?.label ?? id;
  }

  function savedChoice(loaded: SettingsView): string {
    const summary = loaded.summary;
    if (summary.provider === "server") return summary.server === null ? "" : `server:${summary.server}`;
    return summary.provider ?? "";
  }

  async function save(changes: Changes, onError: (message: string | null) => void) {
    try {
      await saveSettings(changes);
      onError(null);
    } catch (e) {
      onError(String(e));
    }
  }

  async function changeFolder() {
    choosingFolder = true;
    recordingError = null;
    try {
      const folder = await chooseMeetingsFolder();
      if (folder !== null && view) view.meetingsFolder = folder;
    } catch (e) {
      recordingError = String(e);
    } finally {
      choosingFolder = false;
    }
  }

  function changeVideo() {
    const on = video !== "off";
    void save(on ? { video: on, fps: Number(video) } : { video: on }, (e) => (recordingError = e));
  }

  /** Fills the rows for the chosen provider or server. */
  function showChoice() {
    models = null;
    connected = null;
    keyInput = "";
    serverUrl = savedServer?.url ?? "";
    serverLabel = savedServer?.label ?? "";
    model = isSaved ? (saved?.model ?? "") : "";
  }

  function changeChoice() {
    summaryError = null;
    showChoice();
  }

  function changeUrl() {
    models = null;
    connected = null;
  }

  async function testConnection() {
    if (provider === null) return;
    const chosen = choice;
    const key = keyInput.trim();
    const server = provider === "server" ? { id: serverId, label: serverLabel, url: serverUrl } : null;
    testing = true;
    connected = null;
    summaryError = null;
    try {
      const list = await summaryModels({ provider, server }, key === "" ? null : key);
      if (choice !== chosen) return;
      models = list.models;
      connected = `Connected · ${list.models.length} ${list.models.length === 1 ? "model" : "models"}`;
      keyInput = "";
      if (key !== "" || list.server !== null) view = await loadSettings();
      if (list.server !== null) {
        choice = `server:${list.server}`;
        serverUrl = savedServer?.url ?? serverUrl;
      }
      const first = list.models.find((m) => m.suggested) ?? (list.models.length === 1 ? list.models[0] : null);
      if (model === "" && first) {
        model = first.id;
        await chooseModel();
      }
    } catch (e) {
      summaryError = String(e);
    } finally {
      testing = false;
    }
  }

  async function chooseModel() {
    if (provider === null || model === "") return;
    if (provider === "server" && serverId === null) return;
    const info = models?.find((m) => m.id === model);
    if (info?.contextTokens) contextTokens = info.contextTokens;
    try {
      await useSummaryModel({
        provider,
        server: provider === "server" ? serverId : null,
        model,
        contextTokens,
        answerTokens: info?.answerTokens ?? null,
      });
      view = await loadSettings();
      summaryError = null;
    } catch (e) {
      summaryError = String(e);
    }
  }

  async function changeLabel() {
    if (serverId === null) return;
    try {
      await renameServer(serverId, serverLabel);
      view = await loadSettings();
      summaryError = null;
    } catch (e) {
      summaryError = String(e);
    }
  }

  async function forgetServer() {
    if (serverId === null) return;
    try {
      await removeServer(serverId);
      const loaded = await loadSettings();
      view = loaded;
      choice = savedChoice(loaded);
      summaryError = null;
      showChoice();
    } catch (e) {
      summaryError = String(e);
    }
  }

  function changeContext() {
    void save({ contextTokens }, (e) => (summaryError = e));
  }

  let modelError = $state<string | null>(null);

  function modelState(model: ModelInfo): string {
    const download = speechModels?.download;
    if (download?.model === model.name) {
      const percent = download.total > 0 ? Math.floor((download.done * 100) / download.total) : 0;
      const left = timeLeft(download.secondsLeft);
      return `Downloading · ${percent}%${left ? ` · ${left}` : ""}`;
    }
    if (model.name === speechModels?.chosen) return model.downloaded ? "In use" : "In use · not downloaded";
    if (model.downloaded) return "Downloaded";
    if (model.partialBytes > 0) return `${size(model.partialBytes)} of ${size(model.bytes)} downloaded`;
    return "Not downloaded";
  }

  async function modelAction(action: () => Promise<void>) {
    modelError = null;
    try {
      await action();
    } catch (e) {
      modelError = String(e);
    }
  }

  async function showLogFile() {
    logError = null;
    try {
      await showLog();
    } catch (e) {
      logError = String(e);
    }
  }

  async function checkUpdates() {
    updateError = null;
    try {
      await checkForUpdates();
    } catch (e) {
      updateError = String(e);
    }
  }

  async function install() {
    updateError = null;
    try {
      await installUpdate();
    } catch (e) {
      updateError = String(e);
    }
  }

  async function editPrompt() {
    try {
      await editSummaryPrompt();
      summaryError = null;
    } catch (e) {
      summaryError = String(e);
    }
  }
</script>

<div class="screen">
  <h2>Settings</h2>

  {#if loadError}
    <p class="error" role="alert">{loadError}</p>
  {:else if view}
    <section class="group">
      <h3>Recording</h3>
      <div class="row">
        <span class="k"
          >Save meetings to<InfoTip
            label="Save meetings to"
            text="Any local folder. Each meeting gets its own subfolder with its audio, video and text files. Meetings saved before stay where they are."
          /></span
        >
        <span class="v">
          <span class="mono">{view.meetingsFolder}</span>
          <button type="button" class="btn small" onclick={changeFolder} disabled={choosingFolder}>Change…</button>
        </span>
      </div>
      <div class="row">
        <span class="k"
          >Start or stop recording<InfoTip
            label="Start or stop recording"
            text="A global shortcut. It works from any app, even when the Debrief window is closed."
          /></span
        >
        <span class="v"><kbd>⌃</kbd> <kbd>⌘</kbd> <kbd>R</kbd></span>
      </div>
      <div class="row">
        <span class="k"
          >macOS permissions<InfoTip
            label="macOS permissions"
            text="What macOS allows Debrief: the microphone, screen and system audio recording, and the meetings folder."
          /></span
        >
        <span class="v">
          {#if permissionsMissing !== null}
            <span class="status" class:warn={permissionsMissing}>
              {permissionsMissing ? "Some are not allowed" : "All allowed"}
            </span>
          {/if}
          <button type="button" class="btn small" onclick={onPermissions}>Review</button>
        </span>
      </div>
      <div class="row">
        <label class="k" for="video">Screen video for new recordings</label>
        <span class="v">
          <span class="select"
            ><select id="video" bind:value={video} onchange={changeVideo}>
              <option value="5">On, 5 fps</option>
              <option value="10">On, 10 fps</option>
              <option value="off">Off (audio only)</option>
            </select></span
          >
        </span>
      </div>
    </section>
    {#if recordingError}
      <p class="error" role="alert">{recordingError}</p>
    {/if}

    {#if calendars}
      <section class="group">
        <h3>Suggestions</h3>
        <div class="row">
          <span class="k"
            >Calendar meetings<InfoTip
              label="Calendar meetings"
              text="When a meeting from your calendars starts, or when you open your Mac in the middle of one, Debrief shows a notification with a Start recording button, and the menu bar menu offers to record it. If you are still recording 5 minutes after the meeting ends, Debrief reminds you to stop. Events shown as free, all-day events and cancelled ones are left out."
            /></span
          >
          <span class="v" onchange={changeSuggest}>
            <Toggle bind:checked={calendars.suggest} label="Suggest recording calendar meetings" />
            {#if calendars.calendars.length === 0}
              <span class="status">Add a calendar below to get suggestions</span>
            {/if}
          </span>
        </div>
        <div class="row">
          <span class="k"
            >Calls<InfoTip
              label="Calls"
              text="When Zoom, Teams, Telegram, FaceTime, another call app or a browser holds a call, that is, it uses the microphone and plays sound, Debrief offers to record it. A minute after the call ends, it reminds you to stop. Debrief only sees which apps use the microphone, never what they hear."
            /></span
          >
          <span class="v" onchange={changeCalls}>
            <Toggle bind:checked={calendars.calls} label="Suggest recording calls" />
          </span>
        </div>
        <div class="row top">
          <span class="k"
            >Calendars<InfoTip
              label="Calendars"
              text="Add a calendar by its iCal link. Google Calendar: open the calendar's settings and copy Secret address in iCal format. Outlook: Settings, Calendar, Shared calendars, publish the calendar and copy the ICS link. iCloud: make the calendar public and copy its link. The link works like a password: Debrief keeps it in a file only your user can read, sends it only to the calendar's own server, and checks it every 5 minutes."
            /></span
          >
          <div class="models">
            {#each calendars.calendars as calendar (calendar.id)}
              <div class="model">
                <span class="model-name">
                  <b>{calendar.name}</b>
                  {#if calendar.error}
                    <span class="status warn">{calendar.host}: {calendar.error}</span>
                  {:else}
                    <span class="status">{calendar.host}, {calendarStatus(calendar, clock)}</span>
                  {/if}
                </span>
                <span class="model-actions">
                  <button type="button" class="btn small" onclick={() => forgetCalendar(calendar.id)}>Remove</button>
                </span>
              </div>
            {/each}
            {#if adding}
              <div class="add-calendar">
                <input
                  class="text mono"
                  type="password"
                  aria-label="Calendar link"
                  placeholder="https://… or webcal://…"
                  bind:value={newLink}
                  autocomplete="off"
                  spellcheck="false"
                />
                <input
                  class="text"
                  type="text"
                  aria-label="Calendar name"
                  placeholder="Name, optional"
                  bind:value={newName}
                  autocomplete="off"
                  spellcheck="false"
                />
                <span class="model-actions">
                  <button
                    type="button"
                    class="btn small primary"
                    onclick={addLink}
                    disabled={checkingLink || newLink.trim() === ""}
                  >
                    {checkingLink ? "Checking…" : "Add"}
                  </button>
                  <button type="button" class="btn small" onclick={cancelAdding} disabled={checkingLink}>Cancel</button>
                </span>
              </div>
            {:else}
              <span class="add-button">
                <button type="button" class="btn small" onclick={() => (adding = true)}>Add calendar link…</button>
              </span>
            {/if}
          </div>
        </div>
      </section>
      {#if calendarError}
        <p class="error" role="alert">{calendarError}</p>
      {/if}
    {/if}

    <section class="group">
      <h3>Transcription, on this Mac</h3>
      <div class="row top">
        <span class="k"
          >Model<InfoTip
            label="Transcription model"
            text="Speech recognition runs on this Mac; audio is never sent anywhere. Larger models are more accurate but slower. Each model is downloaded once from Hugging Face."
          /></span
        >
        <div class="models">
          {#each speechModels?.models ?? [] as model (model.name)}
            {@const busy = speechModels?.download?.model === model.name}
            <div class="model" class:chosen={model.name === speechModels?.chosen}>
              <span class="model-name">
                <b>{modelNames[model.name]?.label ?? model.name}</b>
                <span class="status">{size(model.bytes)} · {modelState(model)}</span>
                <span class="note">{modelNames[model.name]?.note ?? ""}</span>
              </span>
              <span class="model-actions">
                {#if busy}
                  <button type="button" class="btn small" onclick={() => modelAction(cancelModelDownload)}>Stop</button>
                {:else if !model.downloaded}
                  <button
                    type="button"
                    class="btn small"
                    disabled={speechModels?.download !== null}
                    onclick={() => modelAction(() => downloadModel(model.name))}
                  >
                    {model.partialBytes > 0 ? "Resume download" : "Download"}
                  </button>
                {:else if model.name !== speechModels?.chosen}
                  <button type="button" class="btn small" onclick={() => modelAction(() => useSpeechModel(model.name))}>Use</button>
                  <button type="button" class="btn small" onclick={() => modelAction(() => deleteModel(model.name))}>Delete</button>
                {/if}
              </span>
            </div>
          {/each}
          {#if modelError ?? speechModels?.error}
            <p class="model-error">{modelError ?? speechModels?.error}</p>
          {/if}
        </div>
      </div>
    </section>

    <section class="group">
      <h3>Summaries, on request</h3>
      <div class="row">
        <span class="k"
          >Summaries<InfoTip
            label="Summaries"
            text="A summary is written when you click Write summary on a meeting's Summary tab, with the prompt below or the meeting's own."
          /></span
        >
        <span class="v"><span class="status">{summaryStatus}</span></span>
      </div>
      <div class="row">
        <span class="k"
          ><label for="provider">Provider</label><InfoTip
            label="Provider"
            text="Who writes the summaries. Only the transcript text is sent; audio and video stay on this Mac. An OpenAI-compatible server can run on this Mac (Ollama, LM Studio, llama.cpp) or somewhere else. OpenRouter passes the text on to the provider of the model you choose."
          /></span
        >
        <span class="v">
          <span class="select"
            ><select id="provider" bind:value={choice} onchange={changeChoice}>
              {#if choice === ""}
                <option value="" disabled>Choose a provider</option>
              {/if}
              {#each providers as option (option.id)}
                <option value={option.id}>{option.label}</option>
              {/each}
              {#if saved && saved.servers.length > 0}
                <optgroup label="Your servers">
                  {#each saved.servers as server (server.id)}
                    <option value={`server:${server.id}`}>{server.name}</option>
                  {/each}
                </optgroup>
              {/if}
              <option value="new">Add an OpenAI-compatible server…</option>
            </select></span
          >
          {#if provider !== null}
            {#if where === null}
              <span class="chip warn">Enter the server's address</span>
            {:else if where.local}
              <span class="chip ok">Local — transcripts stay on this Mac</span>
            {:else}
              <span class="chip warn"
                >Remote — transcripts are sent to {where.host}{where.encrypted ? "" : " unencrypted"}</span
              >
            {/if}
          {/if}
        </span>
      </div>
      {#if provider === "server"}
        <div class="row">
          <span class="k"
            ><label for="server-url">Base URL</label><InfoTip
              label="Base URL"
              text="The server's API address, usually ending in /v1: for example http://localhost:11434/v1 for Ollama or http://localhost:1234/v1 for LM Studio."
            /></span
          >
          <span class="v">
            <input
              class="text mono"
              id="server-url"
              type="text"
              bind:value={serverUrl}
              oninput={changeUrl}
              placeholder="http://localhost:11434/v1"
              autocomplete="off"
              spellcheck="false"
            />
          </span>
        </div>
        <div class="row">
          <span class="k"
            ><label for="server-label">Name</label><InfoTip
              label="Server name"
              text="How the server is shown in the Provider list. Leave it empty to show its address."
            /></span
          >
          <span class="v">
            <input
              class="text"
              id="server-label"
              type="text"
              bind:value={serverLabel}
              onchange={changeLabel}
              placeholder={where?.host ?? "For example, Ollama"}
              autocomplete="off"
              spellcheck="false"
            />
            {#if serverId !== null}
              <button type="button" class="btn small" onclick={forgetServer}>Remove server</button>
            {/if}
          </span>
        </div>
      {/if}
      {#if provider !== null}
        <div class="row">
          <span class="k"
            ><label for="key">API key</label><InfoTip
              label="API key"
              text={provider === "server"
                ? "Saved on this Mac in a file only your user can read, and sent only to this server. Local servers usually don't need one."
                : "Saved on this Mac in a file only your user can read, never in meeting files. Test connection checks it."}
            /></span
          >
          <span class="v">
            <input
              class="text mono"
              id="key"
              type="password"
              bind:value={keyInput}
              placeholder={savedKey
                ? `Saved: ${savedKey}`
                : provider === "server"
                  ? "Optional, only if the server needs one"
                  : "Paste an API key"}
              autocomplete="off"
              spellcheck="false"
            />
          </span>
        </div>
        <div class="row">
          <span class="k"
            ><label for="model">Model</label><InfoTip
              label="Summary model"
              text={provider === "server"
                ? "The model that writes summaries. Test connection lists the models the server offers."
                : "The model that writes summaries. Test connection lists the models your key can use."}
            /></span
          >
          <span class="v">
            <span class="select"
              ><select id="model" bind:value={model} onchange={chooseModel} disabled={modelOptions.length === 0}>
                {#if model === ""}
                  <option value="" disabled>{models === null ? "Test the connection first" : "Choose a model"}</option>
                {/if}
                {#each modelOptions as id (id)}
                  <option value={id}>{id}</option>
                {/each}
              </select></span
            >
            <button type="button" class="btn small" onclick={testConnection} disabled={testing}>
              {testing ? "Testing…" : "Test connection"}
            </button>
            {#if connected}
              <span class="status ok">{connected}</span>
            {/if}
          </span>
        </div>
        <div class="row">
          <span class="k"
            ><label for="context">Model context</label><InfoTip
              label="Model context"
              text="How much text the model reads at once, prompt and transcript together. A longer transcript isn't sent. For a local server, choose the context the server runs with: Ollama, for example, quietly cuts longer text."
            /></span
          >
          <span class="v">
            <span class="select"
              ><select id="context" bind:value={contextTokens} onchange={changeContext}>
                {#each contextOptions as option (option)}
                  <option value={option}>{tokens(option)}</option>
                {/each}
              </select></span
            >
          </span>
        </div>
      {/if}
      <div class="row">
        <span class="k"
          >Summary instructions<InfoTip
            label="Summary instructions"
            text="What the model is asked to write: a summary, decisions, action items and open questions. Edit the text to change new summaries."
          /></span
        >
        <span class="v"><button type="button" class="btn small" onclick={editPrompt}>Open in text editor</button></span>
      </div>
    </section>
    {#if summaryError}
      <p class="error" role="alert">{summaryError}</p>
    {/if}

    <section class="group">
      <h3>Storage</h3>
      <div class="row">
        <span class="k"
          ><label for="cleanup-delete">What to delete</label><InfoTip
            label="What to delete"
            text="Audio and video: the recordings go, the transcript and summary stay. Whole meeting: the meeting folder goes, transcript and summary included."
          /></span
        >
        <span class="v">
          <span class="select"
            ><select
              id="cleanup-delete"
              bind:value={cleanupDelete}
              onchange={changeCleanup}
              disabled={cleaning}
            >
              <option value="recordings">Audio and video</option>
              <option value="meeting">Whole meeting</option>
            </select></span
          >
        </span>
      </div>
      <div class="row">
        <span class="k"
          ><label for="cleanup-after">Delete after</label><InfoTip
            label="Delete after"
            text="Meetings older than this go to the Trash, counted from the day they were recorded. Debrief checks at launch and every 12 hours. A meeting that isn’t transcribed yet is never deleted."
          /></span
        >
        <span class="v">
          <span class="select"
            ><select id="cleanup-after" bind:value={cleanupAfter} onchange={changeCleanup} disabled={cleaning}>
              <option value="never">Never</option>
              {#each cleanupOptions as days (days)}
                <option value={String(days)}>{age(days)}</option>
              {/each}
            </select></span
          >
          <span class="status">
            {view.cleanup.usage.meetings === 1 ? "1 meeting takes" : `${view.cleanup.usage.meetings} meetings take`}
            {size(view.cleanup.usage.bytes)}
          </span>
        </span>
      </div>
    </section>
    {#if storageError}
      <p class="error" role="alert">{storageError}</p>
    {/if}

    <section class="group">
      <h3>Updates</h3>
      <div class="row">
        <span class="k"
          >Debrief {update?.current ?? ""}<InfoTip
            label="Updates"
            text="Debrief checks GitHub for a new version at launch and every 12 hours. It installs only when you click, never during a recording or processing."
          /></span
        >
        <span class="v">
          <span class="status" class:ok={update?.state === "upToDate"} class:warn={update?.state === "failed"}>{updateText}</span>
          {#if update?.state === "available"}
            <button type="button" class="btn small primary" onclick={install}>Install and restart</button>
          {:else if update?.state !== "downloading" && update?.state !== "installed"}
            <button type="button" class="btn small" onclick={checkUpdates} disabled={update?.state === "checking"}>
              Check for updates
            </button>
          {/if}
        </span>
      </div>
    </section>
    {#if updateError}
      <p class="error" role="alert">{updateError}</p>
    {/if}

    <section class="group">
      <h3>Bug reports</h3>
      <div class="row">
        <span class="k"
          >Log file<InfoTip
            label="Log file"
            text="Debrief writes down what it does and what goes wrong: recordings starting and stopping, processing steps, errors. Never what was said, and meetings appear by date and time, not by title. Attach the file to a bug report."
          /></span
        >
        <span class="v">
          <span class="mono">~/Library/Logs/Debrief</span>
          <button type="button" class="btn small" onclick={showLogFile}>Show in Finder</button>
        </span>
      </div>
    </section>
    {#if logError}
      <p class="error" role="alert">{logError}</p>
    {/if}
  {/if}
</div>

<style>
  .screen {
    max-width: 760px;
  }

  h2 {
    margin: 0;
    font-size: 22px;
    font-weight: 700;
    letter-spacing: -0.01em;
  }

  .group {
    margin-top: 16px;
    border: 1px solid var(--line);
    border-radius: 10px;
  }

  h3 {
    margin: 0;
    padding: 9px 14px;
    border-radius: 9px 9px 0 0;
    border-bottom: 1px solid var(--line);
    background: var(--soft);
    font-size: 11px;
    font-weight: 700;
    color: var(--muted);
    text-transform: uppercase;
    letter-spacing: 0.07em;
  }

  .row {
    display: grid;
    grid-template-columns: 190px minmax(0, 1fr);
    gap: 14px;
    align-items: center;
    padding: 10px 14px;
  }

  .row + .row {
    border-top: 1px solid var(--line);
  }

  .k {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    font-size: 13px;
    font-weight: 600;
  }

  .v {
    display: flex;
    gap: 8px;
    align-items: center;
    flex-wrap: wrap;
    min-width: 0;
    font-size: 13px;
  }

  .row.top {
    align-items: start;
  }

  .models {
    display: grid;
    gap: 2px;
    min-width: 0;
  }

  .model {
    display: flex;
    gap: 10px;
    align-items: center;
    justify-content: space-between;
    padding: 6px 8px;
    border-radius: 7px;
    font-size: 13px;
  }

  .model.chosen {
    background: var(--soft);
  }

  .model-name {
    display: grid;
    gap: 1px;
    min-width: 0;
  }

  .note {
    font-size: 12px;
    color: var(--muted);
  }

  .model-actions {
    display: flex;
    gap: 6px;
    flex: none;
  }

  .add-calendar {
    display: grid;
    grid-template-columns: minmax(0, 2fr) minmax(0, 1fr) auto;
    gap: 8px;
    align-items: center;
    padding: 6px 8px;
  }

  .add-button {
    padding: 4px 8px;
  }

  .model-error {
    margin: 4px 8px 0;
    font-size: 12px;
    color: var(--rec);
  }

  .mono {
    font-family: var(--font-mono);
    font-size: 12px;
  }

  .status {
    font-size: 12px;
    color: var(--muted);
  }

  .status.ok {
    color: var(--ok);
  }

  .status.warn {
    color: var(--warn);
  }

  .chip {
    padding: 2px 8px;
    border-radius: 999px;
    border: 1px solid;
    font-size: 11px;
    font-weight: 600;
    white-space: nowrap;
  }

  .chip.warn {
    color: var(--warn);
    border-color: color-mix(in srgb, var(--warn) 45%, transparent);
  }

  .chip.ok {
    color: var(--ok);
    border-color: color-mix(in srgb, var(--ok) 40%, transparent);
  }

  kbd {
    padding: 0 5px;
    border: 1px solid var(--line);
    border-bottom-width: 2px;
    border-radius: 4px;
    background: var(--surface);
    color: var(--ink);
    font: 500 11px var(--font-mono);
  }

  .text {
    flex: 1 1 220px;
    min-width: 0;
    padding: 5px 8px;
    border: 1px solid var(--line);
    border-radius: 7px;
    background: var(--surface);
    color: var(--ink);
  }

  .select {
    position: relative;
    display: inline-flex;
    max-width: 300px;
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
    max-width: 300px;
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

  .btn {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    padding: 8px 14px;
    border-radius: 8px;
    border: 1px solid var(--line);
    background: var(--surface);
    color: var(--ink);
    font: inherit;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
  }

  .btn:hover:not(:disabled) {
    background: var(--soft);
  }

  .btn:disabled {
    opacity: 0.55;
    cursor: default;
  }

  .btn.primary {
    background: var(--ink);
    border-color: var(--ink);
    color: var(--surface);
  }

  .btn.primary:hover:not(:disabled) {
    opacity: 0.9;
    background: var(--ink);
  }

  .btn.small {
    padding: 4px 10px;
    font-size: 12px;
  }

  .error {
    margin: 10px 0 0;
    padding: 10px 12px;
    border-radius: 8px;
    border: 1px solid color-mix(in srgb, var(--rec) 40%, var(--line));
    background: color-mix(in srgb, var(--rec) 7%, var(--surface));
    font-size: 13px;
  }

  @media (max-width: 600px) {
    .row {
      grid-template-columns: minmax(0, 1fr);
      gap: 6px;
    }
  }
</style>
