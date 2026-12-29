<script lang="ts">
  import { modal } from "../modal";
  import { onMount } from "svelte";
  import { MAX_FONT_DELTA, MIN_FONT_DELTA, isMacPlatform } from "../fontSize";
  import { count, language, t } from "../i18n.svelte";
  import { opensWindow, setOpensWindow } from "../exhibit";
  import { ccauth, errorMessage, settingsIpc } from "../ipc";
  import type { LatexStore } from "../latex.svelte";
  import type { Preset, ProviderView, SettingsView, SkillInfo } from "../types";
  import { KIND_LABELS } from "../types";
  import LatexSection from "./LatexSection.svelte";
  import MaterialsSection from "./MaterialsSection.svelte";
  import PromptEditor from "./PromptEditor.svelte";
  import CcauthDialog from "./CcauthDialog.svelte";
  import ProviderForm from "./ProviderForm.svelte";
  import SkillSection from "./SkillSection.svelte";
  import StorageSection from "./StorageSection.svelte";
  import UpdateSection from "./UpdateSection.svelte";

  interface Props {
    settings: SettingsView;
    latex: LatexStore;
    /** Unsaved changes in the open document. */
    dirty: boolean;
    /** Scroll to a section when opening (e.g. "updates"). */
    focus?: string | null;
    fontDelta: number;
    fontSize: number;
    onfontsize: (delta: number) => void;
    onchange: (view: SettingsView) => void;
    docPath: string | null;
    onnote: (path: string | null, value: string) => void;
    onskill: (skill: SkillInfo) => void;
    onclose: () => void;
    onglossary: () => void;
  }

  let { settings, latex, dirty, focus = null, fontDelta, fontSize, onfontsize, onchange, onskill, onclose, onglossary, docPath, onnote }: Props = $props();
  const mod = isMacPlatform() ? "⌘" : "Ctrl+";
  let body = $state<HTMLElement>();

  let selectedId = $state<string | null>(null);
  let draftNew = $state<ProviderView | null>(null);
  let error = $state<string | null>(null);
  let note = $state("");
  let noteSaved = $state("");
  let notePath: string | null | undefined;

  // Track the document note coming from Rust (e.g. after opening a file).
  $effect(() => {
    const incoming = settings.docNote;
    if (notePath !== docPath || note === noteSaved) note = incoming;
    notePath = docPath;
    noteSaved = incoming;
  });

  const editing = $derived(
    draftNew ?? settings.providers.find((p) => p.id === (selectedId ?? settings.activeProvider)) ?? null,
  );

  async function run(f: () => Promise<SettingsView | void>): Promise<void> {
    error = null;
    try {
      const view = await f();
      if (view) onchange(view);
    } catch (err) {
      error = errorMessage(err);
    }
  }

  function startNew(preset: Preset): void {
    draftNew = {
      id: "",
      name: preset.name,
      kind: preset.kind,
      baseUrl: preset.baseUrl,
      model: preset.model,
      temperature: 0,
      effort: preset.effort,
      wireApi: preset.wireApi,
      serviceTier: preset.serviceTier,
      keyConcurrency: preset.keyConcurrency,
      maxRetries: preset.maxRetries,
      hasKey: false,
      keyCount: 0,
      keyNames: {},
      builtin: false,
      needsKey: true,
      squeezable: false,
    };
  }

  /** "OpenAI Responses · gpt-6-astra", "Anthropic · claude-opus-5-5". */
  function describe(p: ProviderView): string {
    const api = p.kind === "openai_compatible" && p.wireApi === "responses" ? "OpenAI Responses" : KIND_LABELS[p.kind];
    return `${api} · ${p.model}`;
  }

  const assistantChoices = $derived(settings.providers.filter((p) => !p.builtin));
  const active = $derived(settings.providers.find((p) => p.id === settings.activeProvider));

  function onPreset(e: Event): void {
    const select = e.currentTarget as HTMLSelectElement;
    const preset = settings.presets[Number(select.value)];
    select.value = "";
    if (preset) startNew(preset);
  }

  let noteQueue = Promise.resolve();
  let pendingNotes = 0;
  function saveNote(): void {
    if (!pendingNotes && note === noteSaved) return;
    const path = docPath;
    const value = note;
    pendingNotes++;
    noteQueue = noteQueue.then(() => run(async () => {
      if (path !== docPath) return;
      await settingsIpc.setDocNote(value);
      if (path !== docPath) return;
      noteSaved = value.trim();
      if (note === value) note = noteSaved;
      onnote(path, noteSaved);
    })).finally(() => pendingNotes--);
  }

  let importing = $state(false);
  const groups = ["official", "domestic", "platform", "local"] as const;

  function onKeydown(e: KeyboardEvent): void {
    if (!importing && e.key === "Escape") onclose();
  }

  onMount(() => {
    const scroller = body;
    const target = focus ? scroller?.querySelector<HTMLElement>(`#${focus}`) : null;
    if (!scroller || !target) return;
    // The sections above fill in after opening (the TeX status, the cache,
    // the logs) and push the section down. It is scrolled to again whenever
    // they change size, until the user scrolls or clicks or ten seconds pass.
    const show = () => target.scrollIntoView({ block: "start" });
    const sizes = new ResizeObserver(show);
    for (const section of scroller.children) sizes.observe(section);
    const user = ["wheel", "touchstart", "pointerdown", "keydown"];
    const stop = () => {
      sizes.disconnect();
      clearTimeout(timer);
      for (const name of user) scroller.removeEventListener(name, stop);
    };
    const timer = setTimeout(stop, 10_000);
    for (const name of user) scroller.addEventListener(name, stop, { passive: true });
    requestAnimationFrame(show);
    return stop;
  });
</script>

<svelte:window onkeydown={onKeydown} />

<div class="scrim" role="presentation" onclick={onclose}></div>
<aside use:modal class="drawer" aria-label={t("settings.title")}>
  <header>
    <h2 class="smallcaps">{t("settings.title")}</h2>
    <button class="close" onclick={onclose} aria-label={t("common.close")}>✕</button>
  </header>

  <div class="body" bind:this={body}>
    <section>
      <h3 class="smallcaps">{t("settings.language")}</h3>
      <div class="row">
        <div class="langs" role="radiogroup" aria-label={t("settings.language")}>
          <button
            class="lang smallcaps"
            class:on={language.current === "en"}
            role="radio"
            aria-checked={language.current === "en"}
            onclick={() => language.set("en")}>English</button
          >
          <button
            class="lang"
            class:on={language.current === "zh"}
            role="radio"
            aria-checked={language.current === "zh"}
            lang="zh-CN"
            onclick={() => language.set("zh")}>中文</button
          >
        </div>
        <p class="explain grow">{t("settings.languageHint")}</p>
      </div>
    </section>

    <section id="window">
      <h3 class="smallcaps">{t("settings.window")}</h3>
      <div class="field size-field">
        <span class="label">{t("settings.textSize")}</span>
        <div class="row">
          <div class="stepper" role="group" aria-label={t("settings.textSize")}>
            <button
              class="step-btn"
              onclick={() => onfontsize(fontDelta - 1)}
              disabled={fontDelta <= MIN_FONT_DELTA}
              aria-label={t("pdf.zoomOut")}>−</button
            >
            <span class="size-value">{fontSize} px</span>
            <button
              class="step-btn"
              onclick={() => onfontsize(fontDelta + 1)}
              disabled={fontDelta >= MAX_FONT_DELTA}
              aria-label={t("pdf.zoomIn")}>+</button
            >
          </div>
          {#if fontDelta !== 0}
            <button class="btn" onclick={() => onfontsize(0)}>{t("settings.textSizeReset")}</button>
          {/if}
        </div>
        <span class="hint">
          {t("settings.textSizeHint", { inKey: `${mod}+`, outKey: `${mod}-`, resetKey: `${mod}0` })}
        </span>
      </div>
      <label class="check">
        <input
          type="checkbox"
          checked={settings.closeToTray}
          onchange={(e) => run(() => settingsIpc.setCloseToTray(e.currentTarget.checked))}
        />
        <span>{t("settings.closeToTray")}</span>
      </label>
      <p class="explain">{t("settings.closeToTrayHint")}</p>
      <label class="check">
        <input type="checkbox" checked={opensWindow()} onchange={(e) => setOpensWindow(e.currentTarget.checked)} />
        <span>{t("settings.exhibitWindow")}</span>
      </label>
      <label class="check">
        <input
          type="checkbox"
          checked={settings.keysInFile}
          onchange={(e) => run(() => settingsIpc.setKeysInFile(e.currentTarget.checked))}
        />
        <span>{t("settings.keysInFile")}</span>
      </label>
      <p class="explain">{t("settings.keysInFileHint")}</p>
    </section>

    <section>
      <h3 class="smallcaps">{t("settings.provider")}</h3>
      <ul class="providers" role="radiogroup" aria-label={t("settings.provider")}>
        {#each settings.providers as p (p.id)}
          <li class:selected={!draftNew && editing?.id === p.id}>
            <input
              type="radio"
              name="active-provider"
              checked={settings.activeProvider === p.id}
              aria-label={t("settings.useProvider", { name: p.name })}
              onchange={() => run(() => settingsIpc.setActive(p.id))}
            />
            <button
              class="pick"
              onclick={() => {
                draftNew = null;
                selectedId = p.id;
              }}
            >
              <span class="name">{p.name}</span>
              <span class="meta">
                {p.builtin ? t("settings.offline") : describe(p)}
                {#if p.needsKey && !p.hasKey}<span class="nokey"> · {t("settings.noKey")}</span>{:else if p.keyCount > 1}
                  · {count(p.keyCount, "keys.count.one", "keys.count.many")}{/if}
              </span>
            </button>
          </li>
        {/each}
      </ul>
      <div class="add">
        <select class="select" onchange={onPreset} aria-label={t("settings.addProvider")}>
          <option value="" selected>{t("settings.addProvider")}</option>
          {#each groups as group}
            <optgroup label={t(`cc.${group}`)}>
              {#each settings.presets as preset, i (preset.name)}
                {#if preset.group === group}<option value={i}>{preset.name}</option>{/if}
              {/each}
            </optgroup>
          {/each}
        </select>
        <button class="btn" onclick={() => (importing = true)}>{t("cc.open")}</button>
        {#if settings.providers.every((p) => p.kind === "mock")}
          <button class="download" onclick={() => ccauth.link("download")}>{t("cc.download")}</button>
        {/if}
      </div>

      {#if editing && !editing.builtin}
        <ProviderForm
          provider={editing}
          onsaved={(view, id) => {
            onchange(view);
            if (id === null) return;
            draftNew = null;
            selectedId = id;
          }}
          ondeleted={(view) => {
            onchange(view);
            selectedId = null;
          }}
        />
      {:else if editing?.builtin}
        <p class="explain">{t("settings.mockHint")}</p>
      {/if}
    </section>

    <section>
      <h3 class="smallcaps">{t("settings.assistant")}</h3>
      <label class="field">
        <span class="label">{t("settings.assistantModel")}</span>
        <select
          class="select"
          value={settings.assistantProvider}
          onchange={(e) => run(() => settingsIpc.setAssistantProvider(e.currentTarget.value))}
        >
          <option value="">{t("settings.assistantSame", { label: settings.activeLabel })}</option>
          {#each assistantChoices as p (p.id)}
            <option value={p.id}>{p.name} · {p.model}</option>
          {/each}
        </select>
        <span class="hint">
          {settings.assistantReady
            ? t("settings.assistantUses", { label: settings.assistantLabel })
            : t("settings.assistantMock")}
        </span>
      </label>
      <label class="check assisted" title={t("settings.assistedApplyHint")}>
        <input
          type="checkbox"
          checked={settings.assistedApply}
          onchange={(e) => run(() => settingsIpc.setAssistedApply(e.currentTarget.checked))}
        />
        <span>{t("settings.assistedApply")}</span>
      </label>
    </section>

    <SkillSection onchange={onskill} />

    <MaterialsSection />

    <LatexSection {latex} {settings} {onchange} />

    <section>
      <h3 class="smallcaps">{t("settings.document")}</h3>
      <label class="field">
        <span class="label">{t("settings.note")}</span>
        <textarea
          class="textarea"
          rows="2"
          bind:value={note}
          onblur={saveNote}
          placeholder={t("settings.notePlaceholder")}
        ></textarea>
        <span class="hint">{t("settings.noteHint")}</span>
      </label>
    </section>

    <section>
      <h3 class="smallcaps">{t("settings.pacing")}</h3>
      <label class="field">
        <span class="label">{t("settings.delay", { n: settings.translateDelay })}</span>
        <input
          type="range"
          min="0"
          max="60"
          step="1"
          value={settings.translateDelay}
          onchange={(e) => run(() => settingsIpc.setTranslateDelay(Number(e.currentTarget.value)))}
        />
        <span class="hint">{t("settings.delayHint")}</span>
      </label>
      <label class="field">
        <span class="label">{t("settings.batch", { n: settings.batchSize })}</span>
        <input
          type="range"
          min="1"
          max="8"
          step="1"
          value={settings.batchSize}
          onchange={(e) => run(() => settingsIpc.setBatchSize(Number(e.currentTarget.value)))}
        />
        <span class="hint">{t("settings.batchHint")}</span>
      </label>
      <label class="field">
        <span class="label">{t("settings.parallel", { n: settings.effectiveConcurrency })}</span>
        <input
          type="range"
          min="1"
          max="32"
          step="1"
          value={settings.concurrency}
          disabled={settings.poolConcurrency != null && settings.matchPool}
          onchange={(e) => run(() => settingsIpc.setConcurrency(Number(e.currentTarget.value)))}
        />
        {#if settings.poolConcurrency != null}
          <label class="check">
            <input
              type="checkbox"
              checked={settings.matchPool}
              onchange={(e) => run(() => settingsIpc.setMatchPool(e.currentTarget.checked))}
            />
            <span>{t("settings.matchPool", { keys: settings.usableKeyCount, per: active?.keyConcurrency ?? 1, n: settings.poolConcurrency })}</span>
          </label>
        {/if}
      </label>
    </section>

    <section>
      <h3 class="smallcaps">{t("glossary.title")}</h3>
      <div class="row glossary">
        <p class="explain grow">{t("settings.glossaryHint")}</p>
        <button class="btn" onclick={onglossary}>{t("settings.glossaryEdit")}</button>
      </div>
    </section>

    <section>
      <h3 class="smallcaps">{t("settings.prompt")}</h3>
      <PromptEditor />
    </section>

    <StorageSection logDir={settings.logDir} />

    <UpdateSection {settings} {onchange} {dirty} />

    {#if error}<p class="error">{error}</p>{/if}
  </div>
</aside>

{#if importing}
  <CcauthDialog {onchange} onclose={() => (importing = false)} />
{/if}

<style>
  .scrim {
    position: fixed;
    inset: 0;
    background: rgba(20, 18, 14, 0.18);
    z-index: 40;
    animation: fade 160ms var(--ease);
  }
  .drawer {
    position: fixed;
    top: 0;
    right: 0;
    bottom: 0;
    width: min(460px, 92vw);
    z-index: 50;
    display: flex;
    flex-direction: column;
    background: var(--paper);
    border-left: 1px solid var(--rule-strong);
    box-shadow: -18px 0 40px -24px rgba(0, 0, 0, 0.35);
    animation: slide 220ms var(--ease);
  }
  header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    height: 44px;
    padding: 0 16px;
    border-bottom: 1px solid var(--rule);
    background: var(--chrome);
  }
  h2 {
    margin: 0;
    font-size: 17px;
    font-weight: 600;
  }
  .close {
    border: 0;
    background: transparent;
    font-size: 15px;
    color: var(--muted);
    cursor: pointer;
  }
  .body {
    flex: 1;
    overflow-y: auto;
    padding: 6px 18px 30px;
  }
  section {
    padding: 14px 0 6px;
    border-bottom: 1px solid var(--rule);
  }
  h3 {
    margin: 0 0 10px;
    font-size: 14px;
    font-weight: 600;
    color: var(--seal);
  }
  .providers {
    list-style: none;
    margin: 0 0 8px;
    padding: 0;
  }
  .providers li {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 4px 8px;
    border-radius: 4px;
  }
  .providers li.selected {
    background: var(--accent-wash);
  }
  .providers input {
    accent-color: var(--seal);
  }
  .pick {
    flex: 1;
    display: grid;
    text-align: left;
    border: 0;
    background: transparent;
    padding: 2px 0;
    font: inherit;
    cursor: pointer;
    min-width: 0;
  }
  .name {
    font-size: 14.5px;
    color: var(--ink);
  }
  .meta {
    font-size: 12px;
    color: var(--muted);
    font-family: var(--font-mono);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .nokey {
    color: var(--error);
  }
  .download { color: var(--muted); font: inherit; border: 0; background: none; cursor: pointer; text-decoration: underline; }
  .add select { min-width: 0; flex: 1 1 150px; }
  .add {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
    margin-bottom: 12px;
  }
  .glossary {
    margin-bottom: 10px;
  }
  .langs {
    display: inline-flex;
    padding: 2px;
    border: 1px solid var(--rule);
    border-radius: 5px;
    background: var(--paper);
    margin: 0 10px 10px 0;
  }
  .lang {
    border: 0;
    background: transparent;
    padding: 1px 10px 3px;
    border-radius: 3px;
    font-size: 13.5px;
    color: var(--muted);
    cursor: pointer;
  }
  .lang:lang(zh-CN) {
    font-family: var(--font-zh);
  }
  .lang.on {
    background: var(--ink);
    color: var(--paper);
  }
  .size-field {
    margin-bottom: 12px;
  }
  .stepper {
    display: inline-flex;
    align-items: center;
    border: 1px solid var(--rule-strong);
    border-radius: 4px;
    background: var(--paper);
    height: 27px;
  }
  .step-btn {
    width: 28px;
    height: 100%;
    border: 0;
    background: transparent;
    color: var(--ink-2);
    font-size: 15px;
    line-height: 1;
    cursor: pointer;
  }
  .step-btn:hover:not(:disabled) {
    color: var(--accent);
    background: var(--accent-wash);
  }
  .step-btn:disabled {
    opacity: 0.35;
    cursor: default;
  }
  .size-value {
    min-width: 56px;
    padding: 0 8px;
    text-align: center;
    font-family: var(--font-mono);
    font-size: 12.5px;
    color: var(--ink);
    border-left: 1px solid var(--rule);
    border-right: 1px solid var(--rule);
  }
  .check {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 13px;
    color: var(--ink-2);
    cursor: pointer;
  }
  .check input {
    accent-color: var(--seal);
  }
  .explain.grow {
    flex: 1;
    margin: 0;
  }
  .explain {
    margin: 0 0 12px;
    font-size: 13px;
    font-style: italic;
    color: var(--muted);
  }
  input[type="range"] {
    width: 100%;
    accent-color: var(--accent);
  }
  .error {
    margin: 12px 0 0;
    color: var(--error);
    font-size: 13px;
  }
  @keyframes slide {
    from {
      transform: translateX(24px);
      opacity: 0;
    }
  }
  @keyframes fade {
    from {
      opacity: 0;
    }
  }
</style>
