<script lang="ts">
  import { untrack } from "svelte";
  import type { ChangeDesc, Text } from "@codemirror/state";
  import { askFor, isPicture, type ExhibitAsk } from "../exhibit";
  import { buildFileTree, readSidebar, saveHidden, saveSidebar, type FileNode } from "../fileTree";
  import { t } from "../i18n.svelte";
  import { latexIpc } from "../ipc";
  import type { LatexStore } from "../latex.svelte";
  import { activeEntry, buildOutline, findEntry, twinEntry, updatedEntry, type OutlineEntry, type OutlineScope } from "../outline";
  import type { Direction, Mode, OtherSources, PdfLang, ProjectView } from "../types";
  import SidebarSplitter from "./SidebarSplitter.svelte";
  import SidebarTree from "./SidebarTree.svelte";

  interface Props {
    latex: LatexStore;
    project: ProjectView | null;
    mode: Mode;
    direction: Direction;
    document: number;
    /** Translations there: the outline in the other language follows them. */
    translated: number;
    source?: Text;
    synced?: Text;
    cursor: number;
    onfile: (file: string, line?: number) => void | Promise<void>;
    /** Show a figure, a table or a picture on its own. */
    onexhibit: (ask: ExhibitAsk) => void;
    ongoto: (from: number) => void;
    onerror: (error: unknown) => void;
  }
  let { latex, project, mode, direction, document, translated, source, synced, cursor, onfile, onexhibit, ongoto, onerror }: Props = $props();

  function size(key: string, min: number, max: number, fallback: number): number {
    const n = Number(readSidebar(key));
    return n >= min && n <= max ? n : fallback;
  }

  let panel = $state<HTMLElement>();
  let windowWidth = $state(window.innerWidth);
  let width = $state(size("width", 180, 420, 240));
  let split = $state(size("split", 15, 85, 50));
  let filesClosed = $state(readSidebar("filesClosed") === "1");
  let outlineClosed = $state(readSidebar("outlineClosed") === "1");
  const SCOPES: OutlineScope[] = ["all", "sections", "floats"];
  let scope = $state<OutlineScope>(SCOPES.find(item => item === readSidebar("scope")) ?? "all");
  const maxWidth = $derived(Math.min(420, Math.floor(windowWidth * 0.32)));
  const actualWidth = $derived(Math.min(maxWidth, width));
  const divided = $derived(project && !filesClosed && !outlineClosed);
  const view = $derived<OutlineScope>(mode === "latex" ? scope : "sections");
  const folder = $derived(project?.folder ?? "");
  const current = $derived(project?.current ?? "");
  const identity = $derived(JSON.stringify([folder, project?.root, mode]));

  $effect(() => saveSidebar("width", String(width)));
  $effect(() => saveSidebar("split", String(split)));
  $effect(() => saveSidebar("filesClosed", filesClosed ? "1" : "0"));
  $effect(() => saveSidebar("outlineClosed", outlineClosed ? "1" : "0"));
  $effect(() => saveSidebar("paperOnly", latex.paperOnly ? "1" : "0"));
  $effect(() => saveSidebar("scope", scope));

  let refresh = $state(0);
  const hidden = $derived(latex.hidden);
  let listing = $state.raw<{ identity: string; paths: string[]; paperOnly: boolean }>();
  const tree = $derived(project && listing?.identity === identity
    ? buildFileTree(listing.paths, project, listing.paperOnly)
    : []);

  function hide(path: string): void {
    latex.hidden = hidden.includes(path) ? hidden.filter(item => item !== path) : [...hidden, path];
    saveHidden(folder, latex.hidden);
  }

  $effect(() => {
    if (!project || latex.loadingProject) return;
    void refresh;
    const key = identity;
    const only = latex.paperOnly;
    let valid = true;
    latexIpc.files(only, [...hidden]).then(result => {
      if (valid && result?.folder === folder) listing = { identity: key, paths: result.files, paperOnly: only };
    }).catch(err => { if (valid) onerror(err); });
    return () => { valid = false; };
  });

  $effect(() => {
    if (!project || latex.loadingProject || outlineClosed) return;
    void refresh;
    let valid = true;
    latexIpc.sources().then(result => {
      if (valid && result?.folder === folder && result.root === project?.root) latex.sources = result;
    }).catch(err => { if (valid) onerror(err); });
    return () => { valid = false; };
  });

  // Keep the last tree mounted while another file in the project loads.
  let parsed = $state.raw<ReturnType<typeof buildOutline>>();
  let parsedDoc = $state.raw<Text>();
  let parsedProject: ProjectView | null | undefined;
  let parsedMode: Mode | undefined;
  let parsedCursor = $state(0);
  let lastIncludes: string | undefined;
  let edits: ChangeDesc | undefined;

  export function mapEdit(change: ChangeDesc): void {
    if (outlineClosed || latex.loadingProject || !parsedDoc) return;
    if ((edits?.newLength ?? parsedDoc.length) !== change.length) {
      edits = undefined;
      return;
    }
    edits = edits ? edits.composeDesc(change) : change;
  }

  function compute(): void {
    if (!source) return;
    const next = buildOutline(source.toString(), mode, project, project ? latex.sources : null);
    edits = undefined;
    parsed = next;
    parsedDoc = source;
    parsedCursor = cursor;
    if (parsedProject !== project || parsedMode !== mode) {
      lastIncludes = synced === source ? next.includes : undefined;
    }
    parsedMode = mode;
    parsedProject = project;
  }

  $effect(() => {
    if (outlineClosed || !source || (project && latex.loadingProject)) return;
    const doc = source;
    const p = project;
    const m = mode;
    void latex.sources;
    return untrack(() => {
      if (parsedProject !== p || parsedMode !== m || doc === parsedDoc) {
        compute();
        return;
      }
      const timer = setTimeout(compute, 200);
      return () => clearTimeout(timer);
    });
  });

  // The backend follows includes in the engine's copy of the live document.
  $effect(() => {
    if (!project || latex.loadingProject || outlineClosed || !parsed || synced !== parsedDoc) return;
    if (lastIncludes !== parsed.includes) {
      lastIncludes = parsed.includes;
      untrack(() => refresh++);
    }
  });

  // The outline in the language not edited: of its own file, or of the
  // translation. Another paper starts in the language edited.
  const own = $derived<PdfLang>(direction === "zh-en" ? "zh" : "en");
  let wanted = $state<PdfLang>();
  const shown = $derived(wanted ?? own);
  let others = $state.raw<OtherSources>();
  /** Requests sent, and the last one whose answer is shown. */
  let sent = 0;
  let answered = 0;
  /** When the next one goes out. */
  let due = 0;
  const paper = $derived(folder || String(document));
  $effect(() => {
    void paper;
    untrack(() => {
      wanted = undefined;
      others = undefined;
      answered = sent;
    });
  });

  function switchLang(): void {
    const next = shown === "zh" ? "en" : "zh";
    wanted = next === own ? undefined : next;
    // Kept from before the languages were swapped, they are in this one.
    others = undefined;
    answered = sent;
  }

  $effect(() => {
    if (shown === own || outlineClosed || latex.loadingProject) {
      due = 0;
      return;
    }
    void refresh;
    void synced;
    void translated;
    // At once the first time, then at most twice a second.
    due ||= performance.now() + (untrack(() => others) ? 500 : 0);
    const timer = setTimeout(() => {
      due = 0;
      const id = ++sent;
      latexIpc.otherSources().then(result => {
        if (id <= answered) return;
        answered = id;
        others = result;
      }).catch(err => { if (id > answered) onerror(err); });
    }, Math.max(0, due - performance.now()));
    return () => clearTimeout(timer);
  });
  const other = $derived.by(() => {
    if (shown === own || !others) return undefined;
    const { current, text, project: sources } = others;
    const files = sources && { root: sources.root, current, files: sources.files.map(item => item.file) };
    return buildOutline(text, mode, files, sources);
  });

  const mine = $derived(parsed?.[view] ?? []);
  const entries = $derived(other?.[view] ?? mine);
  // While opening another file, the new cursor has no position in the old tree.
  const here = $derived(activeEntry(mine, current, latex.loadingProject ? parsedCursor : cursor, view));
  const active = $derived((here && other ? twinEntry(mine, entries, here) : here)?.id ?? null);
  $effect(() => {
    if (!latex.loadingProject) parsedCursor = cursor;
  });

  async function activate(node: FileNode | OutlineEntry, plain = true): Promise<void> {
    if (latex.loadingProject) return;
    if (!("file" in node)) {
      if (node.id === current) return;
      if (node.kind === "tex") void onfile(node.id);
      else if (plain && isPicture(node.id)) onexhibit({ kind: "file", file: node.id });
      else if (node.kind === "file") latexIpc.revealFile(node.id).catch(onerror);
      return;
    }
    if (other && others) {
      const ask = askFor(node, others.project?.files.find(item => item.file === node.file)?.text ?? others.text);
      const theirs = entries;
      if (source !== parsedDoc) compute();
      const target = twinEntry(theirs, mine, node);
      if (target) await goto(target);
      if (ask) onexhibit(ask);
      return;
    }
    const pending = edits;
    if (source !== parsedDoc) compute();
    const target = pending && node.file === current
      ? updatedEntry(entries, node, pending)
      : findEntry(entries, node.id);
    if (!target) return;
    await goto(target);
    const ask = askFor(target);
    if (ask) onexhibit(ask);
  }

  async function goto(target: OutlineEntry): Promise<void> {
    if (target.file !== current) await onfile(target.file, target.kind === "include" ? 0 : target.line);
    else if (target.kind !== "include") ongoto(target.from);
  }
</script>

<svelte:window bind:innerWidth={windowWidth} onfocus={() => refresh++} />

<aside bind:this={panel} style:width={actualWidth + "px"} aria-label={t("sidebar.outline")}>
  {#if project}
    <section class:closed={filesClosed} class:fixed={divided} style:flex-basis={divided ? split + "%" : undefined}>
      <header>
        <button class="heading smallcaps" aria-expanded={!filesClosed} onclick={() => (filesClosed = !filesClosed)}>
          <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M6 3l5 5-5 5" /></svg>
          {t("sidebar.files")}
        </button>
        <label title={t("sidebar.paperHint")}>
          <input type="checkbox" bind:checked={latex.paperOnly} />
          {t("sidebar.paper")}
        </label>
      </header>
      {#key identity}
        <SidebarTree closed={filesClosed} nodes={tree} selected={current} main={project.root} {hidden}
          label={t("sidebar.files")} onhide={hide} onactivate={activate} />
      {/key}
    </section>
    {#if divided}
      <SidebarSplitter {panel} value={split} min={15} max={85} reset={50} onchange={n => (split = n)} />
    {:else}
      <div class="rule"></div>
    {/if}
  {/if}

  <section class:closed={outlineClosed}>
    <header>
      <button class="heading smallcaps" aria-expanded={!outlineClosed} onclick={() => (outlineClosed = !outlineClosed)}>
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M6 3l5 5-5 5" /></svg>
        {t("sidebar.outline")}
      </button>
      {#if mode !== "plain"}
        <button class="lang" lang={shown === "zh" ? "zh-CN" : "en"} onclick={switchLang}
          title={t(shown === "zh" ? "sidebar.inEnglish" : "sidebar.inChinese")}
          aria-label={t(shown === "zh" ? "sidebar.inEnglish" : "sidebar.inChinese")}>{shown === "zh" ? "中" : "EN"}</button>
      {/if}
      {#if mode === "latex"}
        <div class="scope" role="group" aria-label={t("sidebar.outline")}>
          <button aria-pressed={scope === "all"} title={t("sidebar.allTitle")} onclick={() => (scope = "all")}>{t("sidebar.all")}</button>
          <button aria-pressed={scope === "sections"} onclick={() => (scope = "sections")}>{t("sidebar.sections")}</button>
          <button aria-pressed={scope === "floats"} title={t("sidebar.floatsTitle")} onclick={() => (scope = "floats")}>{t("sidebar.floats")}</button>
        </div>
      {/if}
    </header>
    {#key identity}
      {#if entries.length}
        <SidebarTree closed={outlineClosed} nodes={entries} selected={active} label={t("sidebar.outline")} onactivate={activate} />
      {:else}
        <div class="empty">{t(view === "floats" ? "sidebar.noFloats" : "sidebar.empty")}</div>
      {/if}
    {/key}
  </section>
</aside>
<SidebarSplitter {panel} vertical value={actualWidth} min={Math.min(180, maxWidth)} max={maxWidth}
  reset={240} onchange={n => (width = Math.max(180, n))} />

<style>
  aside, section {
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
  }
  aside { flex: none; background: var(--paper-2); overflow: hidden; container-type: inline-size; }
  section { flex: 1 1 0; overflow: hidden; }
  section.fixed { flex-grow: 0; flex-shrink: 0; }
  section.closed { flex: none; }
  .closed > :global(.tree), .closed .empty { display: none; }
  /* What does not fit beside the title goes to a second row, in any font. */
  header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    flex: none;
    background: var(--chrome);
    min-height: 32px;
    padding: 0 7px;
    border-bottom: 1px solid var(--rule);
  }
  .rule { height: 1px; background: var(--rule-strong); }
  button {
    border: 0;
    background: transparent;
    cursor: pointer;
    padding: 0;
    color: var(--ink-2);
  }
  .heading {
    display: flex;
    align-items: center;
    gap: 3px;
    flex: 1 0 auto;
    height: 31px;
    font-weight: 600;
    font-size: 13px;
    white-space: nowrap;
  }
  .heading svg {
    flex: none;
    height: 12px;
    width: 12px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.5;
  }
  .heading[aria-expanded="true"] svg { transform: rotate(90deg); }
  .heading:hover, label:hover { color: var(--accent); }
  label {
    cursor: pointer;
    display: flex;
    align-items: center;
    gap: 4px;
    color: var(--muted);
    font-size: 12px;
  }
  input { margin: 0; accent-color: var(--accent); }
  .lang {
    flex: none;
    min-width: 24px;
    margin-right: 4px;
    padding: 1px 3px;
    border: 1px solid var(--rule);
    border-radius: 5px;
    background: var(--paper);
    font-size: 12px;
  }
  .lang:hover { background: var(--accent-wash); color: var(--accent); }
  .scope {
    display: flex;
    flex: none;
    margin: 3px 0 3px auto;
    border: 1px solid var(--rule);
    border-radius: 5px;
    padding: 1px;
    background: var(--paper);
  }
  .scope button { padding: 1px 5px; font-size: 12px; border-radius: 3px; color: var(--muted); white-space: nowrap; }
  .scope button[aria-pressed="true"] { background: var(--paper-2); color: var(--ink); }
  @container (max-width: 280px) {
    :global(:root:lang(en)) .scope button { font-size: 11px; padding: 2px 3px; }
    .lang { margin-right: 2px; }
  }
  @container (max-width: 232px) {
    .scope button { padding: 1px 3px; }
    .lang { min-width: 20px; padding: 1px 2px; }
    :global(:root:lang(en)) .scope button { font-size: 11px; padding: 2px 1px; }
    :global(:root:lang(en)) header { padding: 0 3px; }
    :global(:root:lang(en)) .heading { font-size: 12px; letter-spacing: 0; gap: 1px; }
  }
  .empty { font-size: 13px; color: var(--muted); padding: 9px 12px; }
</style>
