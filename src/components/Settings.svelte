<script lang="ts">
  import type { Api } from "../lib/api";
  import { errorText } from "../lib/api";
  import type { Settings, UpdateInfo, UpdateProgress } from "../lib/types";
  import Icon from "./Icon.svelte";

  let {
    api,
    initialTab = "followups",
    onclose,
    onsaved,
  }: {
    api: Api;
    initialTab?: Tab;
    onclose: () => void;
    onsaved: (s: Settings) => void;
  } = $props();

  type Tab = "followups" | "voice" | "recording" | "ai" | "wellsky" | "privacy" | "updates";
  const TABS: { key: Tab; label: string }[] = [
    { key: "followups", label: "Follow-ups" },
    { key: "voice", label: "Voice memos" },
    { key: "recording", label: "Call recording" },
    { key: "ai", label: "Local AI" },
    { key: "wellsky", label: "WellSky link" },
    { key: "privacy", label: "Privacy" },
    { key: "updates", label: "Updates" },
  ];

  // svelte-ignore state_referenced_locally
  let tab = $state<Tab>(initialTab);
  let s = $state<Settings | null>(null);
  let mics = $state<string[]>([]);
  let error = $state("");
  let saving = $state(false);
  let testMsg = $state<Record<string, string>>({});

  $effect(() => {
    api.getSettings().then((v) => (s = v)).catch((e) => (error = errorText(e)));
    api.listMicrophones().then((v) => (mics = v)).catch(() => (mics = []));
  });

  async function save() {
    if (!s) return;
    saving = true;
    error = "";
    try {
      onsaved(await api.saveSettings($state.snapshot(s)));
    } catch (e) {
      error = errorText(e);
    } finally {
      saving = false;
    }
  }

  let update = $state<UpdateInfo | null>(null);
  let updateMsg = $state("");
  let checking = $state(false);
  let installing = $state(false);
  let progress = $state<UpdateProgress | null>(null);

  async function checkUpdate() {
    checking = true;
    updateMsg = "";
    try {
      update = await api.checkForUpdate();
      if (!update.available) updateMsg = `You have the newest version (${update.current}).`;
    } catch (e) {
      updateMsg = errorText(e);
    } finally {
      checking = false;
    }
  }

  async function installUpdate() {
    installing = true;
    updateMsg = "";
    const stop = await api.on<UpdateProgress>("update-progress", (p) => (progress = p));
    try {
      await api.installUpdate();
    } catch (e) {
      updateMsg = errorText(e);
      installing = false;
    } finally {
      stop();
    }
  }

  function percent(p: UpdateProgress): string {
    return p.total ? `${Math.round((p.downloaded / p.total) * 100)}%` : `${Math.round(p.downloaded / 1024)} KB`;
  }

  // Saying the greeting instead of typing it. The words are turned into
  // text on this computer with whisper.cpp and the audio is deleted.
  let phraseRecording = $state(false);
  let phraseBusy = $state(false);
  let phraseMsg = $state("");

  async function togglePhrase() {
    if (!s || phraseBusy) return;
    phraseMsg = "";
    phraseBusy = true;
    try {
      if (!phraseRecording) {
        await api.startPhraseRecording($state.snapshot(s));
        phraseRecording = true;
      } else {
        phraseRecording = false;
        phraseMsg = "Turning it into text…";
        const heard = await api.stopPhraseRecording($state.snapshot(s), true);
        if (heard) {
          s.greeting_phrase = heard;
          phraseMsg = "Filled in. Edit it if a word is off, then Save.";
        } else {
          phraseMsg = "";
        }
      }
    } catch (e) {
      phraseRecording = false;
      phraseMsg = errorText(e);
    } finally {
      phraseBusy = false;
    }
  }

  function close() {
    if (phraseRecording && s) api.stopPhraseRecording($state.snapshot(s), false).catch(() => {});
    onclose();
  }

  async function test(key: string, action: () => Promise<string>) {
    testMsg[key] = "Checking…";
    try {
      testMsg[key] = await action();
    } catch (e) {
      testMsg[key] = errorText(e);
    }
  }
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && close()} />

<div class="scrim"></div>
<div class="modal settings" role="dialog" aria-modal="true" aria-labelledby="settings-title">
  <header>
    <h2 id="settings-title">Settings</h2>
    <button class="btn ghost icon" onclick={close} aria-label="Close"><Icon name="x" /></button>
  </header>
  <div class="layout">
    <nav>
      {#each TABS as t (t.key)}
        <button class:on={tab === t.key} onclick={() => (tab = t.key)}>{t.label}</button>
      {/each}
    </nav>
    <div class="pane">
      {#if !s}
        <p class="muted">{error || "Loading…"}</p>
      {:else if tab === "followups"}
        <h3>Follow-up timing</h3>
        <p class="muted">The rules use these when you log a call or text and don't set a time yourself.</p>
        <div class="grid-2">
          <label class="field">
            <span>Follow up after a text or voicemail</span>
            <div class="unit"><input type="number" min="5" max="240" bind:value={s.followup_min} /> min</div>
          </label>
          <label class="field">
            <span>When the shift is close</span>
            <div class="unit"><input type="number" min="5" max="120" bind:value={s.urgent_followup_min} /> min</div>
          </label>
          <label class="field">
            <span>"Close" means the shift starts within</span>
            <div class="unit"><input type="number" min="1" max="48" bind:value={s.urgent_window_hours} /> hours</div>
          </label>
          <label class="field">
            <span>Someone says they'll call back</span>
            <div class="unit"><input type="number" min="5" max="240" bind:value={s.callback_min} /> min</div>
          </label>
        </div>
        <label class="check">
          <input type="checkbox" bind:checked={s.notifications_enabled} />
          <span>Show a Windows notification when a follow-up is due</span>
        </label>
      {:else if tab === "voice"}
        <h3>Voice memos</h3>
        <p class="muted">
          Hold the push-to-talk keys, say what happened, let go. Your voice is turned into text on this
          computer with whisper.cpp, then the recording is deleted.
        </p>
        <div class="grid-2">
          <label class="field">
            <span>Push to talk (hold)</span>
            <input type="text" bind:value={s.ptt_shortcut} />
          </label>
          <label class="field">
            <span>Type a memo</span>
            <input type="text" bind:value={s.type_shortcut} />
          </label>
        </div>
        <label class="field">
          <span>Microphone</span>
          <select bind:value={s.mic_device}>
            <option value="">Windows default</option>
            {#each mics as m (m)}<option value={m}>{m}</option>{/each}
          </select>
        </label>
        <label class="field">
          <span>whisper.cpp program (whisper-cli.exe)</span>
          <input type="text" bind:value={s.whisper_cli_path} placeholder="C:\whisper\whisper-cli.exe" />
        </label>
        <label class="field">
          <span>Speech model file</span>
          <input type="text" bind:value={s.whisper_model_path} placeholder="C:\whisper\ggml-base.en.bin" />
          <small>Leave both empty to use typed memos only.</small>
        </label>
      {:else if tab === "recording"}
        <h3>Call recording</h3>
        <div class="notice">
          <Icon name="alert" size={16} />
          <p>
            Recording calls has legal and HIPAA rules. Turn this on only after the agency has said yes in
            writing and callers are told the call may be recorded.
          </p>
        </div>
        <label class="check">
          <input type="checkbox" bind:checked={s.agency_approved_recording} />
          <span>My agency has approved recording calls on this computer</span>
        </label>
        <fieldset disabled={!s.agency_approved_recording}>
          <label class="check">
            <input type="checkbox" bind:checked={s.greeting_recording_enabled} />
            <span>Start recording when I say my greeting</span>
          </label>
          <div class="field">
            <label class="label" for="greeting-phrase">Greeting</label>
            <div class="testrow">
              <input id="greeting-phrase" class="grow" type="text" bind:value={s.greeting_phrase} />
              <button class="btn small" class:recording={phraseRecording} onclick={togglePhrase} disabled={phraseBusy}>
                <Icon name={phraseRecording ? "stop" : "mic"} size={14} />
                {phraseRecording ? "Stop" : "Say it"}
              </button>
            </div>
            <small>
              {phraseMsg ||
                "Type it, or press Say it, say your greeting the way you answer the phone, and press Stop."}
            </small>
          </div>
          <label class="field">
            <span>Greeting listener command</span>
            <input type="text" bind:value={s.wake_command} placeholder="Program that prints WAKE when it hears the greeting" />
            <small>Without one, start a recording with the Record call button or the push-to-talk keys.</small>
          </label>
          <label class="field narrow">
            <span>Stop after this much silence</span>
            <div class="unit"><input type="number" min="10" max="600" bind:value={s.silence_stop_secs} /> sec</div>
          </label>
        </fieldset>
        <p class="muted small">
          A red Recording badge stays on top while a call is recorded, with Stop and Discard. The audio is deleted
          as soon as it's transcribed.
        </p>
      {:else if tab === "ai"}
        <h3>Local AI (optional)</h3>
        <p class="muted">
          Ollama on this computer can fill in memo fields more reliably than the keyword reader. Nothing is sent
          anywhere else; only addresses on this computer are allowed.
        </p>
        <label class="check">
          <input type="checkbox" bind:checked={s.ollama_enabled} />
          <span>Use Ollama to read memos</span>
        </label>
        <div class="grid-2">
          <label class="field">
            <span>Address</span>
            <input type="text" bind:value={s.ollama_url} />
          </label>
          <label class="field">
            <span>Model</span>
            <input type="text" bind:value={s.ollama_model} />
          </label>
        </div>
        <div class="testrow">
          <button
            class="btn small"
            onclick={() =>
              test("ai", async () => {
                const d = await api.testOllama($state.snapshot(s!));
                return d.warning ?? `Works: read “${d.transcript}” as ${d.kind ?? "a note"}.`;
              })}>Test</button
          >
          {#if testMsg.ai}<span class="muted">{testMsg.ai}</span>{/if}
        </div>
      {:else if tab === "wellsky"}
        <h3>WellSky link</h3>
        <p class="muted">
          Optional. Point at a local copy or export of WellSky data so names match caregivers and clients. The
          tracker only reads it, and keeps its own tickets in a separate file.
        </p>
        <label class="field">
          <span>Database file</span>
          <input type="text" bind:value={s.wellsky_db_path} placeholder="C:\Exports\wellsky.db" />
        </label>
        <label class="field">
          <span>People query</span>
          <textarea rows="3" bind:value={s.wellsky_people_query} placeholder="SELECT full_name AS name, phone, 'caregiver' AS role FROM ..."></textarea>
          <small>Must return a <code>name</code> column. <code>ref</code>, <code>phone</code> and <code>role</code> are optional.</small>
        </label>
        <div class="testrow">
          <button
            class="btn small"
            onclick={() =>
              test("ws", async () => `Found ${await api.testWellsky(s!.wellsky_db_path, s!.wellsky_people_query)} people.`)}
            >Test</button
          >
          {#if testMsg.ws}<span class="muted">{testMsg.ws}</span>{/if}
        </div>
      {:else if tab === "updates"}
        <h3>Updates</h3>
        <p class="muted">
          Checks for a newer version only when you press the button. Updates are signed, and the app won't install
          one whose signature doesn't match. Your tickets and settings stay as they are.
        </p>
        <div class="testrow">
          <button class="btn small" onclick={checkUpdate} disabled={checking || installing}>
            {checking ? "Checking…" : "Check for updates"}
          </button>
          {#if updateMsg}<span class="muted">{updateMsg}</span>{/if}
        </div>
        {#if update?.available}
          <div class="notice">
            <Icon name="download" />
            <div>
              <strong>Version {update.available} is ready</strong> (you have {update.current}).
              {#if update.notes}<p class="small">{update.notes}</p>{/if}
              <p class="small">The app closes, installs it and opens again. Unsaved settings on this screen are lost.</p>
            </div>
          </div>
          <div class="testrow">
            <button class="btn primary small" onclick={installUpdate} disabled={installing}>
              {installing ? "Installing…" : `Install ${update.available}`}
            </button>
            {#if installing && progress}<span class="muted">Downloading {percent(progress)}</span>{/if}
          </div>
        {/if}
      {:else}
        <h3>Privacy</h3>
        <ul class="facts">
          <li>Tickets live in one file on this computer, outside OneDrive.</li>
          <li>Recordings are deleted right after they're turned into text.</li>
          <li>The app talks to Ollama on this computer, if you turn it on, and to the update address when you press Check for updates. Nothing else.</li>
        </ul>
        <label class="field narrow">
          <span>Delete transcripts after</span>
          <div class="unit"><input type="number" min="1" max="365" bind:value={s.transcript_retention_days} /> days</div>
          <small>The log entry and your note stay; only the word-for-word transcript goes.</small>
        </label>
      {/if}
      {#if error}<p class="error">{error}</p>{/if}
    </div>
  </div>
  <footer>
    <span class="spacer"></span>
    <button class="btn ghost" onclick={close}>Cancel</button>
    <button class="btn primary" onclick={save} disabled={!s || saving}>Save</button>
  </footer>
</div>

<style>
  .settings {
    width: min(820px, calc(100vw - 48px));
    height: min(620px, calc(100vh - 64px));
  }
  .layout {
    flex: 1;
    display: grid;
    grid-template-columns: 180px 1fr;
    min-height: 0;
    border-top: 1px solid var(--line);
  }
  nav {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 12px 8px;
    border-right: 1px solid var(--line);
    background: var(--surface-2);
  }
  nav button {
    text-align: left;
    padding: 7px 10px;
    border: 0;
    border-radius: var(--radius-sm);
    background: none;
    color: var(--ink-2);
    cursor: pointer;
  }
  nav button:hover {
    background: rgba(31, 38, 34, 0.05);
  }
  nav button.on {
    background: var(--teal-soft);
    color: var(--teal);
    font-weight: 600;
  }
  .pane {
    overflow-y: auto;
    padding: 18px 24px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  h3 {
    font-size: 15px;
    font-weight: 600;
  }
  .pane > .muted {
    margin-top: -8px;
  }
  .unit {
    display: flex;
    align-items: center;
    gap: 8px;
    color: var(--ink-2);
  }
  .unit input {
    width: 80px;
  }
  .narrow {
    max-width: 260px;
  }
  fieldset {
    border: 0;
    margin: 0;
    padding: 0 0 0 26px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  fieldset:disabled {
    opacity: 0.5;
  }
  .notice {
    display: flex;
    gap: 10px;
    padding: 10px 12px;
    border-radius: var(--radius-sm);
    background: var(--amber-soft);
    color: #7a4c0c;
  }
  .notice :global(svg) {
    flex: none;
    margin-top: 2px;
  }
  .small {
    font-size: 12.5px;
  }
  .testrow {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .grow {
    flex: 1;
  }
  .label {
    font-size: 12px;
    font-weight: 500;
    color: var(--ink-2);
  }
  .recording {
    color: var(--red);
  }
  .facts {
    margin: 0;
    padding-left: 18px;
    display: flex;
    flex-direction: column;
    gap: 6px;
    color: var(--ink-2);
  }
  code {
    font-size: 12px;
  }
  .error {
    color: var(--red);
  }
</style>
