<script lang="ts">
  import { ChangeSet, type Text } from "@codemirror/state";
  import type { ViewUpdate } from "@codemirror/view";
  import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
  import { onMount, untrack } from "svelte";
  import {
    type AssistJob,
    AssistStore,
    type DocPlace,
    askedAbout,
    asParagraph,
    insertionAt,
    newPreambleLines,
    preamblePlace,
    reapplyInstruction,
    revertChange,
    uniqueIndex,
  } from "./lib/assist.svelte";
  import AssistPanel from "./lib/components/AssistPanel.svelte";
  import ExhibitFrame from "./lib/components/ExhibitFrame.svelte";
  import GlossaryPanel from "./lib/components/GlossaryPanel.svelte";
  import LogPanel from "./lib/components/LogPanel.svelte";
  import PdfPane from "./lib/components/PdfPane.svelte";
  import SettingsPanel from "./lib/components/SettingsPanel.svelte";
  import Sidebar from "./lib/components/Sidebar.svelte";
  import { opensWindow, setOpensWindow, type Exhibit, type ExhibitAsk } from "./lib/exhibit";
  import { readSidebar, resolveInclude, saveSidebar } from "./lib/fileTree";
  import Splitter from "./lib/components/Splitter.svelte";
  import StatusBar from "./lib/components/StatusBar.svelte";
  import DiffSheet from "./lib/components/DiffSheet.svelte";
  import TemplatePanel from "./lib/components/TemplatePanel.svelte";
  import Toolbar from "./lib/components/Toolbar.svelte";
  import TranslationPane from "./lib/components/TranslationPane.svelte";
  import { SourceEditor } from "./lib/editor/editor";
  import { LANG_KEY, count, language, t } from "./lib/i18n.svelte";
  import {
    assistIpc,
    errorMessage,
    exhibitIpc,
    ipc,
    isChangedOnDisk,
    isStalePdf,
    latexIpc,
    logIpc,
    pairIpc,
    settingsIpc,
    subscribe,
    updateIpc,
  } from "./lib/ipc";
  import { LatexStore } from "./lib/latex.svelte";
  import { RequestLogStore } from "./lib/requestLog.svelte";
  import { ScrollSync, type Side } from "./lib/scrollSync";
  import { anchorsAgree, type Bounds, placeOf as sentencePlace, samePlace, sentenceAtCursor } from "./lib/sentences";
  import { differingStretches } from "./lib/stretch";
  import { Session } from "./lib/session.svelte";
  import {
    FONT_SIZE_KEY,
    applyFontDelta,
    editorFontSize,
    fontShortcutAction,
    isMacPlatform,
    loadFontDelta,
  } from "./lib/fontSize";
  import { THEME_KEY, applyTheme, loadTheme, nextTheme, type ThemePref } from "./lib/theme";
  import { EMPTY_WORD_COUNT, countWords, type WordCount } from "./lib/wordCount";
  import type {
    PaperView,
    AssistAction,
    AssistRequest,
    AssistScope,
    CheckResult,
    Tidied,
    Direction,
    Fill,
    IssueView,
    DiskView,
    Hunk,
    MirrorSaved,
    Mode,
    PdfBox,
    PdfLang,
    PdfMenu,
    PdfPick,
    ProjectCopy,
    ProjectTranslateView,
    SavedView,
    SentenceMark,
    SentencePick,
    SentencesView,
    SessionView,
    SettingsView,
    SkillInfo,
    SqueezeEvent,
  } from "./lib/types";

  /** Idle time after the last keystroke before the engine re-segments. */
  const DEBOUNCE_MS = 800;
  const SPLIT_KEY = "biwrite.split";
  const ASSIST_KEY = "biwrite.assist.open";
  const PANE_KEY = "biwrite.right";
  const PAPER_KEY = "biwrite.paper";
  const isMac = isMacPlatform();

  const session = new Session();
  const requestLog = new RequestLogStore();
  const blocks = new Map<number, HTMLElement>();

  let editor: SourceEditor | null = null;
  let editorHost: HTMLElement;
  let rightPane = $state<HTMLElement>();
  let panes = $state<HTMLElement>();
  let ratio = $state(loadRatio());
  let theme = $state<ThemePref>(loadTheme());
  let fontDelta = $state(loadFontDelta());
  let highlightTick = $state(0);
  let settings = $state<SettingsView | null>(null);
  let showSettings = $state(false);
  /** Section to show when Settings opens (e.g. "updates"). */
  let settingsFocus = $state<string | null>(null);
  /** A newer release found at startup. */
  let updateAvailable = $state<string | null>(null);
  /** Squeezes running in the background, and keys kept alive, by provider id. */
  let squeezes = $state<Record<string, SqueezeEvent>>({});
  /** Keep failure notices separate from transient status and file errors. */
  let keyStopNotices = $state<{
    id: string;
    name: string;
    number: number;
    failures: number;
    reason: string;
    rejoined: boolean;
  }[]>([]);
  const squeezeLabel = $derived.by(() => {
    const shown = Object.values(squeezes).filter((e) => e.running || (e.keeping && e.through > 0));
    if (shown.length === 0) return null;
    return {
      text: shown
        .map((e) => t(e.running ? "squeeze.status" : "squeeze.keeping", { through: e.through, total: e.total }))
        .join(" · "),
      title: shown.map((e) => e.providerName).join(" · "),
    };
  });

  /** A key got through: shown until dismissed, with the time since a key of
   * that provider was last answered, as a key left idle loses its place
   * within minutes. */
  let squeezeAlert = $state<{
    providerId: string;
    name: string;
    through: number;
    total: number;
    lastOk: number;
  } | null>(null);
  let alertNow = $state(Date.now());
  // Only a change of provider restarts the timer, not every event.
  const alertProvider = $derived(squeezeAlert?.providerId ?? null);
  $effect(() => {
    const id = alertProvider;
    if (!id) return;
    const timer = setInterval(() => void refreshAlert(id), 15_000);
    return () => clearInterval(timer);
  });
  // A provider removed meanwhile leaves nothing to switch to.
  $effect(() => {
    const id = alertProvider;
    if (id && settings && !settings.providers.some((p) => p.id === id)) squeezeAlert = null;
  });
  const alertAgo = $derived.by(() => {
    if (!squeezeAlert) return "";
    const minutes = Math.floor((alertNow - squeezeAlert.lastOk) / 60_000);
    if (minutes < 1) return t("squeeze.agoNow");
    if (minutes < 60) return t("squeeze.agoMin", { n: minutes });
    return t("squeeze.agoHour", { n: Math.floor(minutes / 60) });
  });

  /** The keys of the alert's provider as they are now. */
  async function refreshAlert(id: string): Promise<void> {
    alertNow = Date.now();
    try {
      const view = await settingsIpc.squeezeStatus(id);
      if (squeezeAlert?.providerId !== id) return;
      const through = view.keys.filter((k) => k.throughSince !== null);
      squeezeAlert =
        through.length === 0
          ? null
          : { ...squeezeAlert, through: through.length, lastOk: Math.max(...through.map((k) => k.lastOk ?? 0)) };
    } catch {
      // The next tick tries again.
    }
  }

  function onSqueeze(event: SqueezeEvent): void {
    squeezes = { ...squeezes, [event.providerId]: event };
    if (event.kind === "keyStopped") {
      const notice = {
        id: `${event.providerId}|${event.fingerprint}`,
        name: event.providerName,
        number: event.number,
        failures: event.failures,
        reason: event.reason,
        rejoined: event.rejoined,
      };
      keyStopNotices = [...keyStopNotices.filter((n) => n.id !== notice.id), notice];
    }
    if (event.kind === "through") {
      session.flash(t("squeeze.noticeThrough", { name: event.providerName, n: event.number }));
      alertNow = Date.now();
      squeezeAlert = {
        providerId: event.providerId,
        name: event.providerName,
        through: event.through,
        total: event.total,
        lastOk: alertNow,
      };
    } else if (squeezeAlert?.providerId === event.providerId) {
      squeezeAlert = event.through === 0 ? null : { ...squeezeAlert, through: event.through, total: event.total };
    }
    if (event.kind === "ended" && event.allThrough) {
      session.flash(
        event.through === event.total
          ? t("squeeze.noticeAll", { name: event.providerName })
          : count(event.through, "squeeze.noticeUsable.one", "squeeze.noticeUsable.many", { name: event.providerName }),
      );
    }
  }

  async function useSqueezed(): Promise<void> {
    if (!squeezeAlert) return;
    try {
      settingsChanged(await settingsIpc.setActive(squeezeAlert.providerId));
    } catch (err) {
      session.flash(errorMessage(err));
    }
  }
  /** Swap as soon as every paragraph is translated (the swap button was pressed early). */
  let swapWhenReady = $state(false);
  /** The swap button was pressed early, so the next press swaps at once. */
  let swapNowNext = false;
  /** The paired file waits for translations before it is written. */
  let mirrorWaiting = $state(false);
  let showGlossary = $state(false);
  let showLog = $state(false);
  let showAssist = $state(loadFlag(ASSIST_KEY));
  let showSidebar = $state(readSidebar("open") === "1");
  let sidebar = $state<Sidebar>();
  let source = $state.raw<Text>();
  let synced = $state.raw<Text>();
  let cursor = $state(0);

  function toggleSidebar(): void {
    showSidebar = !showSidebar;
    saveSidebar("open", showSidebar ? "1" : "0");
  }

  function gotoOutline(from: number): void {
    sync.driver = "left";
    editor?.focusAt(from, 32);
    sync.follow();
  }
  let skill = $state<SkillInfo | null>(null);
  /** Editor selection, for the assistant's target preview and word count. */
  let selection = $state({ from: 0, to: 0 });
  /** Mode-aware word count of the active editor document. */
  let wordCount = $state<WordCount>(EMPTY_WORD_COUNT);
  let wordCountTimer: ReturnType<typeof setTimeout> | undefined;
  let assistPanel = $state<{ focus(): void }>();
  const assist = new AssistStore();
  const latex = new LatexStore();
  /** Right pane of a LaTeX document: the translation or the PDF. */
  let rightTab = $state<"translation" | "pdf">(loadPane());
  /** The translation pane shows the whole paper of a project of several
   * files (the author's choice, remembered), and that paper as last read. */
  let wholePaper = $state(loadWholePaper());
  let paper = $state<PaperView | null>(null);
  let projectTranslate = $state<ProjectTranslateView | null>(null);
  let showTemplates = $state(false);
  let pdfMenu = $state<PdfMenu | null>(null);
  let pdfMarks = $state<{ lang: PdfLang; boxes: PdfBox[]; tick: number }>({ lang: "en", boxes: [], tick: 0 });
  /** The last click on the PDF, to find its words again in a file opened from there. */
  let lastPick: PdfPick | null = null;
  const isLatex = $derived(session.mode === "latex");
  const showPdf = $derived(isLatex && rightTab === "pdf");
  const severalFiles = $derived(isLatex && (latex.project?.files.length ?? 0) > 1);
  const activeProjectTranslate = $derived(
    isLatex && projectTranslate && latex.project && projectTranslate.projectDir === latex.project.folder
      ? projectTranslate
      : null,
  );
  const compilable = $derived(!!session.path && session.path.toLowerCase().endsWith(".tex"));

  const selectionCount = $derived.by(() => {
    void wordCount;
    if (!editor || selection.from === selection.to) return null;
    const len = editor.doc.length;
    const from = Math.max(0, Math.min(selection.from, len));
    const to = Math.max(from, Math.min(selection.to, len));
    if (from === to) return null;
    return countWords(editor.view.state.sliceDoc(from, to), session.mode);
  });

  function refreshWordCount(immediate = false): void {
    clearTimeout(wordCountTimer);
    wordCountTimer = undefined;
    const compute = () => {
      if (!editor) return;
      wordCount = countWords(editor.text(), session.mode);
    };
    if (immediate) compute();
    else wordCountTimer = setTimeout(compute, 150);
  }

  $effect(() => {
    void session.mode;
    untrack(() => refreshWordCount(true));
  });

  // Engine round-trip bookkeeping (not reactive).
  let savedDoc: Text | null = null;
  /** Edits made since the text was last sent to the engine. */
  let unsent: ChangeSet = ChangeSet.empty(0);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let inflight = false;
  let resend = false;
  let pendingMode: Mode | null = null;
  /** Bumped when a different document is loaded; stale responses are dropped. */
  let epoch = 0;
  /** Reactive: a swap waiting for translations goes ahead once a save is done. */
  let saving = $state(false);
  let opening = false;
  let swapping = $state(false);
  let exporting = false;
  /** Fills for paragraphs not known here yet (they came during a swap). */
  let pendingFills: Fill[] = [];
  /** A fill is being put in: not an edit that makes the file dirty. */
  let applyingFill = false;
  /** The document's text on disk is being put in: not an edit either. */
  let loadingDisk = false;
  /** Files are being loaded from disk: saving and swapping wait. */
  let reloading = false;

  /** The editor takes typing unless the files are being read again, the
   * panes swapped, or a card accepted or reverted (its edit is worked out
   * from the text as it is, so typing meanwhile waits for it). */
  function relock(): void {
    editor?.setEditable(!reloading && !swapping && !assist.adopting);
  }
  $effect(() => {
    // Reactive on the cards' state: locked while one is accepted or reverted.
    void assist.adopting;
    relock();
  });

  /** A card is being accepted or reverted: the document it works on stays
   * open (another file, the other language) until it is done. */
  function busyAdopting(): boolean {
    if (!assist.adopting) return false;
    session.flash(t("doc.busyAdopting"));
    return true;
  }
  /** An open file changed on disk elsewhere: `changed` asks whether to load
   * the versions there (`which`); `save`, the document's save was refused
   * over such a change; `mirror`, the paired file's write was. */
  let diskAlert = $state<
    | { kind: "changed"; which: DiskView }
    | { kind: "save" }
    | { kind: "mirror"; name: string }
    // Saved under a new name while the original had changed on disk.
    | { kind: "savedAs"; name: string; hunks: Hunk[] }
    | null
  >(null);
  let checkingDisk = false;
  let diskBar = $state<HTMLElement | null>(null);
  /** The changes made on disk elsewhere, shown (only to look at). */
  let diffFiles = $state<{ name: string; hunks: Hunk[] }[] | null>(null);

  /** Show how the document (and its paired file) changed on disk since the
   * app read or last wrote them. It decides nothing. */
  async function showDiff(which: { document: boolean; mirror: boolean }): Promise<void> {
    try {
      const files: { name: string; hunks: Hunk[] }[] = [];
      if (which.document) files.push({ name: session.name, hunks: await ipc.diskDiff("document") });
      if (which.mirror) files.push({ name: session.pair?.name ?? "", hunks: await ipc.diskDiff("mirror") });
      diffFiles = files;
    } catch (err) {
      fail(err);
    }
  }

  /** Answer the question about files on disk with nothing: Ignore, Cancel, Not now. */
  function dismissDisk(): void {
    const alert = diskAlert;
    if (alert?.kind === "changed") {
      void ignoreDisk(alert.which);
      return;
    }
    diskAlert = null;
    editor?.focus();
  }

  // Asked right after the author's own save: the answer takes the keys.
  $effect(() => {
    if (diskAlert && diskAlert.kind !== "changed") diskBar?.querySelector("button")?.focus();
  });

  /** "English" or "Chinese" (in the interface language), for the source of `direction`. */
  function langName(direction: Direction): string {
    return direction === "zh-en" ? t("lang.chinese") : t("lang.english");
  }
  /** Resolves when the in-flight engine update finishes. */
  let inflightDone: Promise<void> | null = null;

  const sync = new ScrollSync({
    editor: () => editor?.view ?? null,
    right: () => rightPane ?? null,
    block: (id) => blocks.get(id),
    active: () => session.activeId,
    index: session.index,
  });

  function loadRatio(): number {
    try {
      const v = parseFloat(localStorage.getItem(SPLIT_KEY) ?? "");
      return v >= 0.22 && v <= 0.78 ? v : 0.5;
    } catch {
      return 0.5;
    }
  }

  function loadPane(): "translation" | "pdf" {
    try {
      return localStorage.getItem(PANE_KEY) === "pdf" ? "pdf" : "translation";
    } catch {
      return "translation";
    }
  }

  function loadWholePaper(): boolean {
    try {
      return localStorage.getItem(PAPER_KEY) === "1";
    } catch {
      return false;
    }
  }

  function setWholePaper(on: boolean): void {
    wholePaper = on;
    try {
      localStorage.setItem(PAPER_KEY, on ? "1" : "0");
    } catch {
      // Not persisted; harmless.
    }
  }

  let paperTimer: ReturnType<typeof setTimeout> | undefined;
  /** Read the whole paper around the open document again (soon, after an
   * edit, which may add or drop an \input). */
  function refreshPaper(soon = false): void {
    clearTimeout(paperTimer);
    if (!wholePaper || !severalFiles || !editor) {
      paper = null;
      return;
    }
    const read = () => {
      if (!editor) return;
      const document = session.document;
      latexIpc
        .paper(editor.text())
        .then((view) => {
          if (session.document === document) paper = view;
        })
        .catch(() => (paper = null));
    };
    if (soon) paperTimer = setTimeout(read, 1500);
    else read();
  }
  $effect(() => {
    // Turned on or off, another file or project.
    void wholePaper;
    void severalFiles;
    void latex.project;
    void session.direction;
    refreshPaper();
  });

  // ── Whole-paper background translation ───────────────────────────

  let projectTranslateEventSeq = 0;
  let startingProjectTranslate = false;
  let startedAndNotifiedDone = false;
  let lastPaperRefreshAt = 0;
  let paperThrottleTimer: ReturnType<typeof setTimeout> | undefined;

  function scheduleWholePaperRefresh(immediate = false): void {
    if (!wholePaper || !severalFiles) return;
    const now = Date.now();
    const elapsed = now - lastPaperRefreshAt;
    if (immediate || elapsed >= 1200) {
      clearTimeout(paperThrottleTimer);
      paperThrottleTimer = undefined;
      lastPaperRefreshAt = now;
      refreshPaper();
    } else if (!paperThrottleTimer) {
      paperThrottleTimer = setTimeout(() => {
        paperThrottleTimer = undefined;
        lastPaperRefreshAt = Date.now();
        refreshPaper();
      }, 1200 - elapsed);
    }
  }

  async function refreshProjectTranslateStatus(): Promise<void> {
    const folder = latex.project?.folder;
    if (!folder) {
      projectTranslate = null;
      return;
    }
    try {
      const view = await latexIpc.projectTranslateStatus();
      if (latex.project?.folder !== folder) return;
      projectTranslate = view && view.projectDir === folder ? view : null;
    } catch {
      if (latex.project?.folder === folder) projectTranslate = null;
    }
  }

  function onProjectTranslate(view: ProjectTranslateView): void {
    if (!latex.project || view.projectDir !== latex.project.folder) return;
    const prev = projectTranslate && projectTranslate.projectDir === view.projectDir ? projectTranslate : null;
    const wasActive = prev?.status === "running" || prev?.status === "paused";
    const fileCountChanged = prev !== null && prev.completedFiles !== view.completedFiles;
    projectTranslateEventSeq++;
    projectTranslate = view;

    if (wholePaper && severalFiles) {
      if (view.status === "done" || view.status === "stopped" || fileCountChanged) {
        scheduleWholePaperRefresh(true);
      } else if (view.status === "running") {
        scheduleWholePaperRefresh(false);
      }
    }

    if (wasActive && view.status === "done") {
      startedAndNotifiedDone = true;
      const targetPdf: PdfLang = view.direction === "en-zh" ? "zh" : "en";
      latex.markStale(targetPdf);
      session.flash(
        view.failedSegments === 0
          ? t("projectTranslate.done", { files: view.totalFiles, segments: view.completedSegments })
          : t("projectTranslate.doneFailed", {
              done: view.completedSegments,
              total: view.totalSegments,
              failed: view.failedSegments,
            }),
      );
    } else if (wasActive && view.status === "stopped") {
      session.flash(t("projectTranslate.stopped"));
    }
  }

  async function startProjectTranslate(): Promise<void> {
    if (!editor || !severalFiles || !settings || swapping || startingProjectTranslate) return;
    startingProjectTranslate = true;
    startedAndNotifiedDone = false;
    const wasPaused = activeProjectTranslate?.status === "paused";
    const seqBefore = projectTranslateEventSeq;
    try {
      const view = await latexIpc.projectTranslateStart();
      if (!latex.project || view.projectDir !== latex.project.folder) return;
      const noEventsYet = projectTranslateEventSeq === seqBefore;
      if (noEventsYet) projectTranslate = view;
      const latest = noEventsYet ? view : (activeProjectTranslate ?? view);

      if (latest.status === "paused" && !session.autoTranslate) {
        session.autoTranslate = true;
        await ipc.setAutoTranslate(true);
      } else if (latest.status === "running" && !session.autoTranslate) {
        session.autoTranslate = true;
      }

      if (latest.status === "done") {
        if (!startedAndNotifiedDone) {
          const targetPdf: PdfLang = latest.direction === "en-zh" ? "zh" : "en";
          latex.markStale(targetPdf);
          session.flash(
            latest.failedSegments === 0
              ? t("projectTranslate.done", { files: latest.totalFiles, segments: latest.completedSegments })
              : t("projectTranslate.doneFailed", {
                  done: latest.completedSegments,
                  total: latest.totalSegments,
                  failed: latest.failedSegments,
                }),
          );
          if (wholePaper && severalFiles) scheduleWholePaperRefresh(true);
        }
      } else if (latest.status === "running" || latest.status === "paused") {
        session.flash(
          wasPaused
            ? t("projectTranslate.resumed", { files: latest.completedFiles, totalFiles: latest.totalFiles })
            : t(session.swapped ? "projectTranslate.startedSwapped" : "projectTranslate.started", {
                files: latest.totalFiles,
              }),
        );
        if (wholePaper && severalFiles) scheduleWholePaperRefresh(true);
      }
    } catch (err) {
      fail(err);
    } finally {
      startingProjectTranslate = false;
    }
  }

  async function stopProjectTranslate(): Promise<void> {
    const wasActive = activeProjectTranslate?.status === "running" || activeProjectTranslate?.status === "paused";
    const seqBefore = projectTranslateEventSeq;
    try {
      const view = await latexIpc.projectTranslateStop();
      if (projectTranslateEventSeq === seqBefore) {
        projectTranslate = view && latex.project && view.projectDir === latex.project.folder ? view : null;
        if (wasActive && view?.status === "stopped") {
          session.flash(t("projectTranslate.stopped"));
        }
      }
    } catch (err) {
      fail(err);
    }
  }

  function projectTranslateTooltip(pt: ProjectTranslateView): string {
    if (pt.status === "paused") {
      return t("paper.pausedTitle", {
        files: pt.completedFiles,
        totalFiles: pt.totalFiles,
        done: pt.completedSegments,
        total: pt.totalSegments,
      });
    }
    return pt.currentFile
      ? t("paper.translatingTitle", {
          files: pt.completedFiles,
          totalFiles: pt.totalFiles,
          done: pt.completedSegments,
          total: pt.totalSegments,
          file: pt.currentFile,
        })
      : t("paper.translatingTitleNoFile", {
          files: pt.completedFiles,
          totalFiles: pt.totalFiles,
          done: pt.completedSegments,
          total: pt.totalSegments,
        });
  }

  /** A paragraph of another file in the whole-paper view: that file opens
   * with the paragraph selected. */
  async function openPart(file: string, from: number, to: number): Promise<void> {
    if (busyAdopting()) return;
    const here = () => !!session.path && session.path.replaceAll("\\", "/").endsWith(`/${file}`);
    if (!here()) await openProjectFile(file);
    if (!editor || !here()) return;
    editor.select(from, to);
  }

  function setRightTab(tab: "translation" | "pdf"): void {
    rightTab = tab;
    pdfMenu = null;
    try {
      localStorage.setItem(PANE_KEY, tab);
    } catch {
      // Not persisted; harmless.
    }
    if (tab === "pdf") {
      // The hidden translation pane must not move the editor.
      sync.driver = "left";
      ensurePdf(latex.lang);
    } else {
      requestAnimationFrame(() => sync.schedule());
    }
  }

  function loadFlag(key: string): boolean {
    try {
      return localStorage.getItem(key) === "1";
    } catch {
      return false;
    }
  }

  function setAssistOpen(open: boolean): void {
    showAssist = open;
    try {
      localStorage.setItem(ASSIST_KEY, open ? "1" : "0");
    } catch {
      // Not persisted; harmless.
    }
    requestAnimationFrame(() => sync.schedule());
  }

  function setRatio(r: number): void {
    ratio = r;
    try {
      localStorage.setItem(SPLIT_KEY, String(r));
    } catch {
      // Not persisted; harmless.
    }
  }

  function fail(err: unknown): void {
    session.error = errorMessage(err);
  }

  function dismissError(): void {
    session.error = null;
  }

  // ── Editor → engine ──────────────────────────────────────────────

  function onChange(update: ViewUpdate): void {
    sidebar?.mapEdit(update.changes);
    source = update.state.doc;
    session.noteEdit(update.changes);
    assist.map(update.changes);
    unsent = unsent.compose(update.changes);
    if (!session.dirty && !applyingFill && !loadingDisk) setDirty(true);
    // An \input added or dropped changes what the whole paper holds.
    if (wholePaper && severalFiles) refreshPaper(true);
    highlightTick++;
    refreshWordCount();
    clearTimeout(timer);
    timer = setTimeout(flush, DEBOUNCE_MS);
  }

  /** Send the current text (and pending mode) to the engine; single-flight. */
  async function flush(): Promise<void> {
    clearTimeout(timer);
    timer = undefined;
    if (!editor) return;
    if (inflight) {
      resend = true;
      return;
    }
    inflight = true;
    let release = () => {};
    inflightDone = new Promise((resolve) => (release = resolve));
    const doc = editor.doc;
    const mode = pendingMode;
    const sentEpoch = epoch;
    pendingMode = null;
    unsent = ChangeSet.empty(doc.length);
    try {
      const text = doc.toString();
      const document = session.document;
      const snap = mode ? await ipc.setMode(mode, text, document) : await ipc.updateDocument(text, document);
      // Another file was opened (or a swap made) meanwhile.
      if (!snap || sentEpoch !== epoch) return;
      synced = doc;
      session.applySnapshot(snap, unsent);
      // Pasted or split text is a block of its own now: the cursor's is active.
      activateAt(editor.view.state.selection.main.head);
      session.notePreamble(text);
      highlightTick++;
      sync.schedule();
    } catch (err) {
      if (sentEpoch === epoch) fail(err);
    } finally {
      inflight = false;
      inflightDone = null;
      release();
    }
    refreshDirty();
    if (resend || pendingMode) {
      resend = false;
      void flush();
    }
  }

  /** Make sure the engine has the editor's current text (before save/swap). */
  async function settleEdits(): Promise<void> {
    clearTimeout(timer);
    timer = undefined;
    for (let i = 0; i < 8; i++) {
      if (inflightDone) await inflightDone;
      else if (!unsent.empty || pendingMode) await flush();
      else return;
    }
  }

  function setDirty(dirty: boolean): void {
    session.dirty = dirty;
    ipc.setDirty(dirty).catch(fail);
  }

  /** Clean again if the user undid back to the saved text. */
  function refreshDirty(): void {
    if (!editor) return;
    const dirty = !(savedDoc && editor.doc.eq(savedDoc));
    if (dirty !== session.dirty) setDirty(dirty);
  }

  function onCursor(head: number): void {
    cursor = head;
    const main = editor?.view.state.selection.main;
    if (main && (main.from !== selection.from || main.to !== selection.to)) {
      selection = { from: main.from, to: main.to };
    }
    activateAt(head);
    sync.follow();
  }

  function activateAt(head: number): void {
    const id = session.index.idContaining(head);
    if (id !== session.activeId) session.activeId = id;
  }

  // CodeMirror's own panels and the tray menu follow the interface language.
  $effect(() => {
    editor?.setInterfaceLanguage(language.current);
  });
  $effect(() => {
    ipc.setTrayLanguage(language.current).catch(() => {});
  });

  // Mirror the active block back into the editor (runs after CodeMirror's update).
  $effect(() => {
    const id = session.activeId;
    void highlightTick;
    editor?.highlightRange(id === null ? null : session.index.range(id));
  });

  // \input and \include in the editor open the project file they name.
  $effect(() => {
    const project = latex.project;
    void highlightTick;
    const files = new Set(project?.files ?? []);
    for (const source of latex.sources?.files ?? []) files.add(source.file);
    editor?.setIncludeLinks(
      project && files.size > 0
        ? {
            resolve: (name) => resolveInclude(name, files, project.current),
            open: (file) => void openProjectFile(file),
            title: (file) => t("editor.openInclude", { file }),
          }
        : null,
    );
  });

  // ── Files ────────────────────────────────────────────────────────

  /** Show `view`. `keep`: the same text paired anew, so the editor (cursor,
   * scroll, undo, assistant cards) stays as it is. */
  function loadView(view: SessionView, keep = false): void {
    if (!editor) return;
    epoch++;
    swapWhenReady = false;
    swapNowNext = false;
    mirrorWaiting = false;
    // Asked about the files of the document before.
    diskAlert = null;
    mirrorOverwrite = false;
    clearTimeout(timer);
    timer = undefined;
    resend = false;
    pendingMode = null;
    const same = keep && editor.text() === view.text;
    if (!same) {
      sync.reset();
      const before = editor.text();
      editor.setDocument(view.text, view.snapshot.mode, view.snapshot.direction);
      assist.newDocument(docPlaceOf(view), view.text, before);
      selection = { from: 0, to: 0 };
    }
    source = synced = editor.doc;
    cursor = editor.view.state.selection.main.head;
    savedDoc = view.dirty ? null : editor.doc;
    unsent = ChangeSet.empty(editor.doc.length);
    session.load(view);
    refreshWordCount(true);
    // Fills that came while this view was on its way.
    const waiting = pendingFills;
    pendingFills = [];
    if (waiting.length > 0) applyFills(waiting, false);
    if (rightPane && !same) rightPane.scrollTop = 0;
    pdfMenu = null;
    editor.focus();
    void refreshSettings(); // the document note follows the file
    void latex.loadProject().then(() => {
      void refreshProjectTranslateStatus();
      if (showPdf && compilable && latex.ready) void compile();
    });
  }

  /** The file `view` loads and the language edited, for the assistant's
   * cards: a card made on another file, or on the other side of a pair,
   * waits for it. */
  function docPlaceOf(view: SessionView): DocPlace {
    const direction = view.snapshot.direction;
    return docPlace(view.path ?? `untitled:${view.snapshot.document}`, view.name, direction, view.home, !!view.pair, view.path);
  }

  function docPlace(id: string, name: string, direction: Direction, home: Direction, paired: boolean, path: string | null = id): DocPlace {
    return {
      key: `${id}|${direction}`,
      path,
      direction,
      // A pair's side is named: both sides are the same file here.
      label: paired || direction !== home ? `${name} · ${langName(direction)}` : name,
    };
  }

  /** Load the document a card was made on: its file of the project, then
   * its side of a pair. */
  async function switchToJob(job: AssistJob): Promise<void> {
    const { path, direction } = job.doc;
    if (!path || !editor || busyAdopting()) return;
    // The other side of the pair open now: a swap.
    if (path !== session.path && session.pair?.path === path) {
      await swapLanguages();
      return;
    }
    if (path !== session.path) {
      const folder = latex.project?.folder;
      const file = folder && path.startsWith(`${folder}/`) ? path.slice(folder.length + 1) : null;
      if (!file || !latex.project?.files.includes(file)) {
        session.flash(t("assist.openFirst", { doc: job.doc.label }));
        return;
      }
      await openProjectFile(file);
      // Not loaded (unsaved changes kept, say).
      if (session.path !== path) return;
    }
    if (session.direction !== direction) await swapLanguages();
  }

  /** Settings changed in this window: the others read them again. */
  function settingsChanged(view: SettingsView): void {
    settings = view;
    ipc.announceSettings().catch(() => {});
  }

  /** The interface language, theme or text size chosen in another window. */
  function onStorage(e: StorageEvent): void {
    if (e.key === LANG_KEY) language.reload();
    if (e.key === THEME_KEY) {
      theme = loadTheme();
      applyTheme(theme);
    }
    if (e.key === FONT_SIZE_KEY) {
      fontDelta = applyFontDelta(loadFontDelta(), false);
      editor?.view.requestMeasure();
      sync.schedule();
    }
  }

  function changeFontDelta(next: number, announce = true): void {
    const clamped = applyFontDelta(next);
    const changed = clamped !== fontDelta;
    fontDelta = clamped;
    if (changed) {
      editor?.view.requestMeasure();
      sync.schedule();
    }
    if (announce) {
      const px = editorFontSize(session.mode, clamped);
      session.flash(t(clamped === 0 ? "editor.fontSizeDefault" : "editor.fontSize", { px }));
    }
  }

  function newWindow(): void {
    ipc.newWindow().catch(fail);
  }

  async function refreshSettings(): Promise<void> {
    try {
      settings = await settingsIpc.get();
      skill = await assistIpc.getSkill();
    } catch (err) {
      fail(err);
    }
  }

  async function open(): Promise<void> {
    if (opening || busyAdopting()) return;
    opening = true;
    // Don't let a debounced update for the old text race the new file.
    clearTimeout(timer);
    timer = undefined;
    try {
      const view = await ipc.openFile();
      if (view) loadView(view);
      else if (!unsent.empty) void flush();
    } catch (err) {
      fail(err);
      if (!unsent.empty) void flush();
    } finally {
      opening = false;
    }
  }

  /** Save, or Save As (`true`), or Save As into a new folder with the paper's files (`"project"`).
   * `overwrite`: also over a version changed on disk elsewhere (else the author is asked). */
  async function save(as: boolean | "project", overwrite = false): Promise<void> {
    if (!editor || saving || reloading) return;
    // The editor's text is for the document being swapped out.
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    saving = true;
    const sentEpoch = epoch;
    try {
      // While editing Chinese, Rust composes the English from the engine's state.
      await settleEdits();
      if (sentEpoch !== epoch) return;
      const wasUntitled = session.path === null;
      const oldPath = session.path;
      // Saved under a new name, the original is left as it is: when it changed
      // on disk meanwhile, the author hears so after the save.
      let elsewhere: { name: string; hunks: Hunk[] } | null = null;
      if (as && oldPath) {
        const hunks = await ipc.diskDiff("document").catch(() => [] as Hunk[]);
        // Another document was opened meanwhile: this one is not there to save.
        if (sentEpoch !== epoch) return;
        if (hunks.length > 0) elsewhere = { name: session.name, hunks };
        // What was typed meanwhile is saved with it.
        await settleEdits();
        if (sentEpoch !== epoch) return;
      }
      const doc = editor.doc;
      const text = doc.toString();
      let copy: ProjectCopy | null = null;
      let saved: SavedView | null;
      if (as === "project") {
        copy = await ipc.saveProjectAs(text, session.document, t("dialog.saveProject"));
        saved = copy?.saved ?? null;
      } else {
        saved = as
          ? await ipc.saveFileAs(text, session.document)
          : await ipc.saveFile(text, session.document, overwrite, mirrorOverwrite);
      }
      if (!saved || sentEpoch !== epoch) return;
      if (elsewhere) diskAlert = { kind: "savedAs", ...elsewhere };
      // Saved: what was asked about the save, or the paired file now
      // written, is over (a refusal asks again below).
      if (diskAlert?.kind === "save") diskAlert = null;
      if (saved.mirror?.written || !saved.mirror?.behind) {
        mirrorOverwrite = false;
        if (diskAlert?.kind === "mirror") diskAlert = null;
      }
      savedDoc = doc;
      session.path = saved.path;
      session.name = saved.name;
      // Its cards go on with it under the new name.
      if (saved.path !== oldPath) assist.renamed(docPlace(saved.path, saved.name, assist.doc.direction, session.home, !!session.pair));
      // Rust marked the file clean; re-report if the user kept typing meanwhile.
      session.dirty = !editor.doc.eq(doc);
      if (session.dirty) setDirty(true);
      const leftOut = copy && copy.leftOut.length > 0 ? [t("doc.projectLeftOut", { files: copy.leftOut.join(", ") })] : [];
      if (saved.noteSaveFailed) leftOut.push(t("doc.noteSaveFailed"));
      if (saved.figuresKept?.length) leftOut.push(t("doc.figuresKept", { files: saved.figuresKept.join(", ") }));
      reportMirror(saved.name, saved.mirror, saved.otherLanguage, leftOut);
      if (copy) session.flash(t("doc.projectSaved", { folder: copy.folder, n: copy.copied }));
      if (saved.notInRoot) session.error = t("doc.notInRoot", { root: saved.notInRoot, name: saved.name });
      if (wasUntitled && saved.suggestedMode !== session.mode) changeMode(saved.suggestedMode);
      if (saved.path.toLowerCase().endsWith(".tex")) {
        // Saved elsewhere, the PDFs on show belong to the old file.
        const moved = !wasUntitled && saved.path !== oldPath;
        if (wasUntitled || moved || showSidebar) {
          await latex.loadProject(moved);
          void refreshProjectTranslateStatus();
        }
        if (settings?.latex.compileOnSave && latex.ready) void compile(latex.lang);
        else if (moved && showPdf) ensurePdf(latex.lang);
      }
      // What was asked about the document on disk may be over now.
      if (diskAlert?.kind === "changed") setTimeout(() => void checkDisk(), 0);
    } catch (err) {
      // Changed on disk elsewhere: overwrite, save as, or leave it.
      if (isChangedOnDisk(err)) diskAlert = { kind: "save" };
      else fail(err);
    } finally {
      saving = false;
    }
  }

  // ── Files changed on disk elsewhere ──────────────────────────────

  /** Whether the open files changed on disk (when the window gains focus):
   * if so, the author is asked whether to load them. */
  async function checkDisk(): Promise<void> {
    if (!editor || checkingDisk || session.path === null) return;
    if (reloading || opening || saving || swapping || exporting) {
      // Looked at once that is done.
      setTimeout(() => void checkDisk(), 1000);
      return;
    }
    checkingDisk = true;
    const sentEpoch = epoch;
    try {
      const disk = await ipc.checkDisk(session.document);
      if (!disk || sentEpoch !== epoch) return;
      // A refused save or write is being asked about.
      if (diskAlert && diskAlert.kind !== "changed") return;
      const next = disk.document || disk.mirror ? { kind: "changed" as const, which: disk } : null;
      // Unchanged: not announced again.
      if (JSON.stringify(next) !== JSON.stringify(diskAlert)) diskAlert = next;
    } catch {
      // Looked at again the next time the window gains focus.
    } finally {
      checkingDisk = false;
    }
  }

  /** How loading `which` goes: the document in place (its own language
   * edited), the paired file alone (the editor keeps its text), or both by
   * opening the document again. */
  function loadWay(which: DiskView): "document" | "mirror" | "reopen" {
    if (which.document && !which.mirror && !session.swapped) return "document";
    if (which.mirror && !which.document) return "mirror";
    return "reopen";
  }

  /** Whether loading `which` lets unsaved changes go. */
  function loadLoses(which: DiskView): boolean {
    const pair = !!session.pair?.dirty;
    const way = loadWay(which);
    if (way === "document") return session.dirty;
    if (way === "mirror") return pair;
    return session.dirty || pair;
  }

  function diskChanged(which: DiskView): string {
    const mirror = session.pair?.name ?? "";
    if (which.document && which.mirror) return t("disk.changed.both", { name: session.name, mirror });
    if (which.mirror) return t("disk.changed.mirror", { mirror });
    return t("disk.changed.document", { name: session.name });
  }

  /** Load the versions on disk of `which`. */
  async function loadFromDisk(which: DiskView): Promise<void> {
    if (busyAdopting()) return;
    if (!editor || reloading) return;
    if (swapping || saving) {
      session.flash(t(swapping ? "doc.busySwapping" : "doc.busySaving"));
      return;
    }
    diskAlert = null;
    reloading = true;
    // Typing meanwhile would be lost.
    editor.setEditable(false);
    const way = loadWay(which);
    const sentEpoch = epoch;
    try {
      await settleEdits();
      if (!editor || sentEpoch !== epoch) return;
      if (way === "document") {
        const text = await ipc.reloadDocument(session.document);
        if (text === null || !editor || sentEpoch !== epoch) return;
        // Taken before it is shown: changed again meanwhile, it is asked
        // about once more instead.
        const lineEnding = await ipc.adoptDisk(session.document, text);
        if (!editor || sentEpoch !== epoch) return;
        if (lineEnding === null) {
          setTimeout(() => void checkDisk(), 0);
          return;
        }
        session.lineEnding = lineEnding;
        putSaved(text);
        await settleEdits();
        if (sentEpoch === epoch) session.flash(t("disk.loaded", { name: session.name }));
        return;
      }
      const view =
        way === "mirror"
          ? await ipc.reloadMirror(editor.text(), session.document)
          : await ipc.reopenFile(session.document);
      if (!view || sentEpoch !== epoch) return;
      latex.outdate();
      loadView(view, way === "mirror");
      // Paragraphs the paired file lacks go in once translated.
      if (view.pair?.dirty) mirrorWaiting = true;
      session.flash(t("disk.loaded", { name: way === "mirror" ? (view.pair?.name ?? view.name) : view.name }));
    } catch (err) {
      fail(err);
    } finally {
      reloading = false;
      relock();
      editor?.focus();
    }
  }

  /** Put `text`, the file's text on disk, in the editor as its saved text,
   * changing only the stretch that differs (the rest keeps its place). */
  function putSaved(text: string): void {
    if (!editor) return;
    const before = savedDoc?.toString() ?? null;
    const changes = differingStretches(editor.text(), text);
    if (changes.length > 0) {
      loadingDisk = true;
      try {
        editor.view.dispatch({ changes, userEvent: "input.reload" });
      } finally {
        loadingDisk = false;
      }
    }
    savedDoc = editor.doc;
    refreshDirty();
    // The paired file follows the document as saved: written once the
    // paragraphs that changed are translated.
    if (session.pair && before !== text) mirrorWaiting = true;
  }

  /** Leave the versions on disk of `which` as they are: not asked about again. */
  async function ignoreDisk(which: DiskView): Promise<void> {
    diskAlert = null;
    editor?.focus();
    try {
      await ipc.ignoreDisk(session.document, which);
    } catch (err) {
      fail(err);
    }
  }

  /** Bilingual Markdown export (English first, whichever side is edited). */
  async function exportBilingual(): Promise<void> {
    if (!editor || exporting) return;
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    exporting = true;
    await settleEdits();
    try {
      const done = await ipc.exportBilingual(editor.text(), session.document);
      if (!done) return;
      session.flash(
        done.missing > 0
          ? count(done.missing, "doc.exportedMissing.one", "doc.exportedMissing.many", { name: done.name })
          : t("doc.exported", { name: done.name }),
      );
    } catch (err) {
      fail(err);
    } finally {
      exporting = false;
    }
  }

  // ── Toolbar actions ──────────────────────────────────────────────

  function changeMode(mode: Mode): void {
    if (!editor || mode === session.mode) return;
    // Its links are paragraphs of the mode it was paired in.
    if (session.pair) {
      session.flash(t("pair.modeLocked"));
      return;
    }
    if (session.swapped) {
      session.flash(t("doc.swappedModeLocked"));
      return;
    }
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    session.mode = mode;
    editor.setMode(mode);
    requestAnimationFrame(() => editor?.view.requestMeasure());
    pendingMode = mode;
    void flush();
  }

  /**
   * Paragraphs left in the language of the translations by an early swap,
   * now translated: each replaces its text on the left, unless the user
   * changed it meanwhile. While the other language is edited without a
   * pair, the file's own text stays the same, so that is no unsaved change.
   * In the file's own language (a pair, or back home) it is: what a save
   * wrote is still in the other language. `keep`: hold fills for paragraphs
   * not known yet.
   */
  function applyFills(fills: Fill[], keep = true): void {
    if (!editor || swapping) {
      if (keep) pendingFills = [...pendingFills, ...fills].slice(-500);
      return;
    }
    const intoFile = session.pair !== null || !session.swapped;
    const clean = !session.dirty && !intoFile;
    let applied = false;
    for (const fill of fills) {
      const range = session.index.range(fill.id);
      if (!range) {
        if (keep) pendingFills = [...pendingFills, fill].slice(-500);
        continue;
      }
      applyingFill = true;
      try {
        applied = editor.replaceIf(range.from, range.to, fill.old, fill.new) || applied;
      } finally {
        applyingFill = false;
      }
    }
    if (applied && clean) savedDoc = editor.doc;
    else if (applied && intoFile && !session.dirty) setDirty(true);
  }

  /** The cursor's paragraph, by position, to find it again after a reload. */
  function cursorParagraph(): number {
    return session.activeId === null ? -1 : session.index.indexOf(session.activeId);
  }

  function restoreCursor(at: number): void {
    if (editor && at >= 0 && at < session.index.size) editor.focusAt(session.index.rangeAt(at).from, 120);
  }

  /** Swap languages: edit the translation, read the original on the right. */
  async function swapLanguages(): Promise<void> {
    if (!editor || swapping || reloading || busyAdopting()) return;
    // A save records its file when it ends: not on the document swapped in.
    if (saving) {
      session.flash(t("doc.busySaving"));
      return;
    }
    swapping = true;
    // Keystrokes during the round trip would be lost when the new text loads.
    editor.setEditable(false);
    try {
      await settleEdits();
      // Text plainly in the other language than taken (a Chinese document
      // read as English): read it as such instead of swapping, no waiting.
      if (!session.pair && !session.swapped && !swapNowNext) {
        const at = cursorParagraph();
        const view = await ipc.retargetLanguage(editor.text(), session.document, true);
        if (view) {
          latex.outdate();
          loadView(view);
          restoreCursor(at);
          session.flash(t("doc.retargetedAuto", { lang: langName(view.home), other: langName(view.home === "zh-en" ? "en-zh" : "zh-en") }));
          return;
        }
      }
      // Paragraphs edited moments ago still wait out the translation delay.
      // The swap needs their translations, so they are sent now.
      await ipc.translateHeld().catch(() => 0);
      const c = session.counts;
      const waiting = c.pending + c.translating + c.error;
      let keep = false;
      if (waiting > 0) {
        // The first press swaps by itself once the rest is translated. The
        // second press swaps now. Untranslated paragraphs go over as they
        // are and are put in the newly edited language as their
        // translations arrive. A save before then writes them as they are.
        if (!swapNowNext) {
          swapNowNext = true;
          swapWhenReady = true;
          const back = session.swapped && !session.pair;
          session.flash(
            back
              ? t("doc.swapBackWhenReady", { n: waiting, lang: langName(session.home) })
              : t("doc.swapWhenReady", { n: waiting }),
          );
          return;
        }
        keep = true;
      }
      swapWhenReady = false;
      swapNowNext = false;
      // Keep the cursor on the same paragraph across the swap.
      const at = cursorParagraph();
      // Skipped blocks are identical on both sides: keep expanded equations open.
      const expanded = session.expandedPositions();
      const paired = session.pair !== null;
      const view = await ipc.swapLanguages(editor.text(), session.document, keep);
      swapping = false;
      // A pair's PDFs are its two files and stay. Without a pair, the
      // editor now holds the other language than the PDFs were built for.
      if (!paired) latex.outdate();
      loadView(view);
      session.restoreExpanded(expanded);
      restoreCursor(at);
      const edited = view.snapshot.direction;
      const names = {
        edit: langName(edited),
        own: langName(view.home),
        // The paragraphs that went over as they are, in the language edited before.
        kept: langName(edited === "zh-en" ? "en-zh" : "zh-en"),
        n: waiting,
      };
      const left = view.otherLanguage;
      if (keep && left > 0) {
        // In the file's own language now: a save writes them as they are.
        const own = { ...names, n: left, file: view.name };
        session.flash(
          session.autoTranslate
            ? count(left, "doc.swappedFillingOwn.one", "doc.swappedFillingOwn.many", own)
            : count(left, "doc.swappedPausedOwn.one", "doc.swappedPausedOwn.many", own),
        );
      } else if (keep) {
        session.flash(
          session.autoTranslate
            ? count(waiting, "doc.swappedFilling.one", "doc.swappedFilling.many", names)
            : count(waiting, "doc.swappedPaused.one", "doc.swappedPaused.many", names),
        );
      } else {
        session.flash(session.swapped ? t("doc.editingOther", names) : t("doc.editingOwn", names));
      }
    } catch (err) {
      fail(err);
      // Refused over a paired file changed elsewhere, say: ask about it.
      setTimeout(() => void checkDisk(), 0);
    } finally {
      swapping = false;
      relock();
      releaseHeldFills();
    }
  }

  /** No new document after all (a swap that waits or failed): the fills held meanwhile belong to this one. */
  function releaseHeldFills(): void {
    if (pendingFills.length === 0) return;
    const held = pendingFills;
    pendingFills = [];
    applyFills(held);
  }

  function retranslateActive(): void {
    if (session.activeId !== null) ipc.retranslateSegment(session.activeId).catch(fail);
  }

  /** Translate what is left (and, swapped, what is still in the other language). */
  async function continueTranslation(): Promise<void> {
    if (!editor) return;
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    await settleEdits();
    try {
      const n = await ipc.continueTranslation(editor.text(), session.document);
      session.flash(n > 0 ? count(n, "doc.continued.one", "doc.continued.many") : t("doc.nothingLeft"));
    } catch (err) {
      fail(err);
    }
  }

  /** Read the document as written in the other language. */
  async function retargetLanguage(): Promise<void> {
    if (!editor || swapping || busyAdopting()) return;
    if (saving) {
      session.flash(t("doc.busySaving"));
      return;
    }
    swapping = true;
    editor.setEditable(false);
    try {
      await settleEdits();
      const at = cursorParagraph();
      const view = await ipc.retargetLanguage(editor.text(), session.document, false);
      swapping = false;
      if (!view) return;
      latex.outdate();
      loadView(view);
      restoreCursor(at);
      session.flash(t("doc.retargeted", { lang: langName(view.home), other: langName(view.home === "zh-en" ? "en-zh" : "zh-en") }));
    } catch (err) {
      fail(err);
    } finally {
      swapping = false;
      relock();
      releaseHeldFills();
    }
  }

  function toggleAuto(): void {
    const on = !session.autoTranslate;
    session.autoTranslate = on;
    ipc.setAutoTranslate(on).catch(fail);
  }

  function cycleTheme(): void {
    theme = nextTheme(theme);
    applyTheme(theme);
  }

  /** Click on a right block: cursor to the segment start, keeping the block
   * where it is, then the source sentence in the place of the clicked one of
   * the translation selected (when both have as many). */
  function activate(id: number, offsetY: number, sentence: SentencePick | null = null): void {
    const range = session.index.range(id);
    if (!editor || !range) return;
    sync.driver = "right";
    session.activeId = id;
    editor.focusAt(range.from, offsetY);
    const run = ++locating;
    if (sentence) void selectSourceSentence(run, range.from, sentence);
  }

  /** Counts the sentences looked up, either way: only the last one shows. */
  let locating = 0;

  async function selectSourceSentence(run: number, from: number, sentence: SentencePick): Promise<void> {
    if (!editor) return;
    const text = editor.text();
    const found = await ipc.sourceSentences(text, from).catch(() => null);
    // Another click, a cursor moved or an edit came first: it stands.
    if (!editor || run !== locating || editor.text() !== text) return;
    const { main } = editor.view.state.selection;
    if (!main.empty || main.head !== from) return;
    if (!found || found.sentences.length !== sentence.count) return;
    // As many sentences, split elsewhere: the paragraph is as far as it goes.
    if (!samePlace(sentencePlace(bounds(found), sentence.index), sentence.place)) return;
    const s = found.sentences[sentence.index];
    if (s && anchorsAgree(sentence.text, text.slice(s.from, s.to))) editor.selectNear(s.from, s.to);
  }

  /** The source sentences of `found` as bounds. */
  function bounds(found: SentencesView): Bounds[] {
    return found.sentences.map((s) => ({ start: s.from, end: s.to }));
  }

  /** The sentence ⌘⌥J shows in the translation. */
  let translationMark = $state<SentenceMark | null>(null);

  /** Show the cursor's sentence in the translation. */
  async function locateInTranslation(): Promise<void> {
    if (!editor) return;
    const head = editor.view.state.selection.main.head;
    const id = session.index.idContaining(head);
    const segment = id === null ? undefined : session.layout.find((s) => s.id === id);
    if (id === null || !segment || segment.kind.type === "skipped") {
      session.flash(t("pane.noTranslation"));
      return;
    }
    const text = editor.text();
    const run = ++locating;
    const found = await ipc.sourceSentences(text, head).catch(() => null);
    if (run !== locating || !session.layout.some((s) => s.id === id)) return;
    const sentences = found ? bounds(found) : [];
    const index = sentenceAtCursor(sentences, head);
    const place = sentencePlace(sentences, index);
    const s = sentences[index];
    translationMark = {
      id,
      index,
      count: sentences.length,
      place,
      text: s ? text.slice(s.start, s.end) : "",
      tick: (translationMark?.tick ?? 0) + 1,
    };
  }

  function preview(from: number, to: number): string {
    if (!editor) return "";
    const doc = editor.doc;
    const slice = doc.sliceString(Math.min(from, doc.length), Math.min(to, from + 240, doc.length));
    return slice.split("\n").find((l) => l.trim()) ?? "";
  }

  function slice(from: number, to: number): string {
    if (!editor) return "";
    const doc = editor.doc;
    return doc.sliceString(Math.min(from, doc.length), Math.min(to, doc.length));
  }

  // Translations arrived: a waiting swap goes ahead, a waiting paired file is written.
  $effect(() => {
    const c = session.counts;
    const busy = c.pending + c.translating;
    // A failed paragraph holds the paired file back until it is retried,
    // unless the paired file takes nothing from it.
    const ready = session.mirrorReady;
    // Read first, so a swap held back by a save goes ahead when it ends.
    if (saving) return;
    if (swapWhenReady && busy === 0) {
      if (c.error > 0) {
        // Failed paragraphs never finish by themselves, and the next press swaps now.
        swapWhenReady = false;
        session.flash(t("doc.swapBlocked", { n: c.error }));
      } else {
        void swapLanguages();
      }
    }
    if (mirrorWaiting && ready) void writeMirror();
  });

  /** Problems and left-out paragraphs of a paired-file write, after `notes`, as a sticky message. */
  function mirrorProblems(mirror: MirrorSaved | null, notes: string[] = []): void {
    // Changed elsewhere: overwrite it or not (asked).
    if (mirror?.problem === "changedOnDisk" && diskAlert?.kind !== "save") {
      diskAlert = { kind: "mirror", name: mirror.name };
    }
    if (mirror?.problem === "structure") notes.push(t("doc.mirrorStructure", { mirror: mirror.name }));
    if (mirror && mirror.leftOut > 0) notes.push(t("doc.mirrorLeftOut", { mirror: mirror.name, n: mirror.leftOut }));
    if (notes.length > 0) session.error = notes.join(" ");
  }

  /** The language of the translations, which paragraphs left by an early swap are still in. */
  function otherLanguageName(): string {
    return langName(session.direction === "zh-en" ? "en-zh" : "zh-en");
  }

  /** The sticky message of the last save, while it shows. */
  let saveNote: string | null = null;

  /**
   * What a save did with the paired file, and (sticky) the paragraphs it
   * wrote in the other language as they are (`otherLanguage`), then the
   * `after` notes. The next save's notes replace that message.
   */
  function reportMirror(name: string, mirror: MirrorSaved | null, otherLanguage = 0, after: string[] = []): void {
    if (saveNote !== null && session.error === saveNote) session.error = null;
    const notes =
      otherLanguage > 0
        ? [count(otherLanguage, "doc.savedOtherLanguage.one", "doc.savedOtherLanguage.many", { name, lang: otherLanguageName() })]
        : [];
    const shown = session.error;
    mirrorProblems(mirror, notes);
    if (after.length > 0) session.error = [...(session.error !== shown ? [session.error] : []), ...after].join(" ");
    saveNote = session.error !== shown ? session.error : null;
    if (!mirror) {
      session.flash(t("doc.saved", { name }));
    } else if (mirror.problem) {
      mirrorWaiting = false;
      session.flash(t("doc.saved", { name }));
    } else if (mirror.pending > 0 || mirror.deferred) {
      mirrorWaiting = true;
      // Not everything is on disk yet: closing or opening another file asks first.
      setDirty(true);
      session.flash(
        mirror.pending > 0
          ? t("doc.savedMirrorWaiting", { name, mirror: mirror.name, n: mirror.pending })
          : t("doc.savedMirrorDeferred", { name, mirror: mirror.name }),
      );
    } else {
      mirrorWaiting = false;
      session.flash(
        mirror.written
          ? t("doc.savedBoth", { name, mirror: mirror.name, n: mirror.changed })
          : t("doc.saved", { name }),
      );
    }
    if (session.pair) session.pair = { ...(mirror?.pair ?? session.pair), dirty: !!mirror?.behind };
  }

  /** A write of the paired file is on its way (not reactive: no effect loop). */
  let mirrorWriting = false;
  /** The author chose to write the paired file over changes made to it
   * elsewhere: holds until it is written (with the next save, if the write
   * is put off till then). */
  let mirrorOverwrite = false;
  /** Asked again while it was: try once more when it is done. */
  let mirrorAgain = false;

  /** Write the paired file; over changes made to it elsewhere while
   * `mirrorOverwrite` (the author chose to). */
  async function writeMirror(): Promise<void> {
    if (mirrorWriting) {
      mirrorAgain = true;
      return;
    }
    mirrorWriting = true;
    try {
      const done = await pairIpc.write(mirrorOverwrite);
      if (done?.written) mirrorOverwrite = false;
      if (session.pair && done) session.pair = { ...(done.pair ?? session.pair), dirty: done.behind };
      // Still waiting (translations, or a save of later edits): tried again
      // when the paragraphs change.
      if (done && !done.problem && (done.pending > 0 || done.deferred)) return;
      mirrorWaiting = false;
      if (done) mirrorProblems(done);
      if (done?.written) session.flash(t("doc.mirrorWritten", { mirror: done.name, n: done.changed }));
      refreshDirty();
    } catch (err) {
      mirrorWaiting = false;
      fail(err);
    } finally {
      mirrorWriting = false;
      if (mirrorAgain) {
        mirrorAgain = false;
        if (mirrorWaiting) void writeMirror();
      }
    }
  }

  /** Pair the open document with its translation: in a file the user picks, or (`save`) saved as a new one. */
  async function importMirror(save = false): Promise<void> {
    if (!editor || busyAdopting()) return;
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    if (saving || reloading) return;
    // Typed while the file is picked and read, it would be gone when the
    // pair loads.
    reloading = true;
    relock();
    try {
      await settleEdits();
      const asked = epoch;
      const view = await (save ? pairIpc.saveTranslation : pairIpc.importMirror)(editor.text(), session.document);
      if (!view || asked !== epoch) return;
      latex.outdate();
      loadView(view);
      if (view.pair?.dirty) mirrorWaiting = true;
      if (view.pair) session.flash(t("pair.imported", { name: view.pair.name, paired: view.pair.paired, units: view.pair.units }));
    } catch (err) {
      fail(err);
    } finally {
      reloading = false;
      relock();
    }
  }

  async function closeMirror(): Promise<void> {
    if (busyAdopting()) return;
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    try {
      await pairIpc.close();
      session.pair = null;
      mirrorWaiting = false;
      mirrorOverwrite = false;
      if (diskAlert?.kind === "mirror" || (diskAlert?.kind === "changed" && diskAlert.which.mirror)) diskAlert = null;
      latex.outdate();
      if (showPdf) ensurePdf(latex.lang);
      // A save that marked the pair as waiting no longer applies.
      refreshDirty();
    } catch (err) {
      fail(err);
    }
  }

  /** Rewrite a paragraph's translation in the assistant; the paragraph follows. */
  function editTranslation(id: number): void {
    const range = session.index.range(id);
    if (!editor || !range) return;
    session.activeId = id;
    editor.focusAt(range.from, 120);
    assist.setAction("mirror");
    setAssistOpen(true);
    requestAnimationFrame(() => assistPanel?.focus());
  }

  /** At startup, if allowed: is a newer release out? Quiet when offline. */
  async function checkForUpdate(): Promise<void> {
    // Once per start, not again in every window opened.
    if (!settings?.checkUpdates || getCurrentWebviewWindow().label !== "main") return;
    try {
      const view = await updateIpc.list();
      updateAvailable = view.releases.find((r) => r.relation === "newer" && !r.prerelease && r.asset)?.version ?? null;
    } catch {
      // No network or GitHub unavailable: try again next start.
    }
  }

  function openSettings(focus: string | null = null): void {
    settingsFocus = focus;
    showSettings = true;
  }

  // ── LaTeX: building, the PDF and SyncTeX ─────────────────────────

  /**
   * Build a PDF. Nothing is saved, since only Save writes the files: edits not
   * saved yet are built from copies in the project's .biwrite folder. When
   * they cannot be (a part its main file includes through a macro), the PDF
   * shows the files as saved, and the flash says so.
   */
  async function compile(lang: PdfLang = latex.lang): Promise<void> {
    if (!editor || !compilable || swapping) return;
    const source = async () => {
      await settleEdits();
      return editor && compilable && !swapping
        ? { text: editor.text(), document: session.document, path: session.path }
        : null;
    };
    await latex.compile(lang, source, (build) => {
      if (build.unsavedLeftOut) session.flash(t("pdf.unsavedNotBuilt"));
    });
    void checkImages();
  }

  /** Pictures the document names that are not on disk yet, with the web
   * addresses it gives for them. */
  async function checkImages(): Promise<void> {
    if (!editor || !isLatex || !compilable) {
      latex.missingImages = [];
      return;
    }
    latex.missingImages = await latexIpc.missingImages(editor.text()).catch(() => []);
  }

  let downloading = $state(false);
  /** Download them into the paper's folder (new files only), then build. */
  async function downloadImages(): Promise<void> {
    if (!editor || downloading) return;
    downloading = true;
    try {
      const done = await latexIpc.downloadImages(editor.text());
      const failed = done.filter((d) => d.error);
      const got = done.length - failed.length;
      if (failed.length > 0) {
        session.error = failed.map((d) => t("pdf.imageFailed", { file: d.file, error: d.error ?? "" })).join(" ");
      }
      if (got > 0) {
        session.flash(t("pdf.imagesDownloaded", { n: got }));
        void compile(latex.lang);
      } else {
        void checkImages();
      }
    } catch (err) {
      fail(err);
    } finally {
      downloading = false;
    }
  }

  /** Build the PDF of `lang` when there is none yet, or again when it is stale. */
  function ensurePdf(lang: PdfLang): void {
    if (!compilable || !latex.ready || latex.building[lang]) return;
    if (!latex.builds[lang] || latex.stale[lang]) void compile(lang);
  }

  /** A click or the cursor met a PDF built before a pairing or a swap. */
  function rebuildStale(lang: PdfLang): void {
    latex.markStale(lang);
    pdfMenu = null;
    session.flash(t("pdf.staleRebuilding"));
    ensurePdf(lang);
  }

  function showPdfTab(): void {
    if (rightTab !== "pdf") setRightTab("pdf");
  }

  /** A click is being followed into another file (no second hop). */
  let reopening = false;

  /** A click on the PDF: select the source behind it. */
  async function pickInPdf(pick: PdfPick): Promise<void> {
    if (!editor) return;
    lastPick = pick;
    // The editor follows the clicks: the hidden translation pane must not
    // scroll it back.
    sync.driver = "left";
    const lang = latex.lang;
    if (latex.stale[lang]) {
      rebuildStale(lang);
      return;
    }
    const near = { page: pick.page, x: pick.x, y: pick.y };
    try {
      const hit = await latexIpc.inverse(
        lang,
        pick.page,
        pick.x,
        pick.y,
        pick.span,
        pick.click,
        editor.text(),
        session.document,
      );
      if (!hit) {
        pdfMenu = { ...near, here: false, paragraph: false, file: "", line: 0 };
      } else if (hit.here && hit.range) {
        editor.select(hit.range.from, hit.range.to, false);
        pdfMenu = { ...near, here: true, paragraph: hit.paragraph, file: hit.file, line: hit.line };
      } else if (hit.open && !session.dirty && !reopening && !assist.adopting) {
        // Another file of the project: open it, then find the click in it.
        reopening = true;
        try {
          const view = await latexIpc.open(hit.open);
          if (view) {
            loadView(view);
            await pickInPdf(pick);
          }
        } finally {
          reopening = false;
        }
      } else {
        pdfMenu = { ...near, here: false, paragraph: false, file: hit.open ?? hit.file, line: hit.line };
      }
    } catch (err) {
      if (isStalePdf(err)) rebuildStale(lang);
      else fail(err);
    }
  }

  /** The PDF menu's actions run on the selection the click made ("edit":
   * polishing as the author writes in the instruction box). */
  function pdfAction(action: "polish" | "edit" | "ask"): void {
    pdfMenu = null;
    if (action === "polish") {
      void runAssist({ action: "polish", instruction: "" });
      return;
    }
    assist.setAction(action === "edit" ? "polish" : action);
    setAssistOpen(true);
    requestAnimationFrame(() => assistPanel?.focus());
  }

  /** Open another file of the project and select `line` (or the clicked words on it). */
  async function openProjectFile(file: string, line = 0, pick: PdfPick | null = null, outline = false): Promise<void> {
    pdfMenu = null;
    if (busyAdopting()) return;
    try {
      const view = await latexIpc.open(file);
      if (!view || !editor) return;
      loadView(view);
      if (outline && line > 0) gotoOutline(lineRange(line).from);
      else if (line > 0) {
        const r = pick
          ? await latexIpc.locate(editor.text(), line, pick.span, pick.click)
          : lineRange(line);
        editor.select(r.from, r.to);
      }
    } catch (err) {
      fail(err);
    }
  }

  /** "Open" in the PDF menu (unsaved changes are asked about first). */
  async function openFromMenu(file: string, line: number): Promise<void> {
    pdfMenu = null;
    if (busyAdopting()) return;
    const pick = lastPick;
    try {
      const view = await latexIpc.open(file);
      if (!view) return;
      loadView(view);
      if (pick) await pickInPdf(pick);
      else if (line > 0 && editor) {
        const r = lineRange(line);
        editor.select(r.from, r.to);
      }
    } catch (err) {
      fail(err);
    }
  }

  /** The figure or table shown above the right pane (not in a window of its own). */
  let exhibit = $state.raw<Exhibit | null>(null);
  let exhibitAsked = 0;
  const projectFolder = $derived(latex.project?.folder);
  $effect(() => {
    void projectFolder;
    // Of the paper before.
    untrack(() => closeExhibit());
  });

  /** Show a figure or table on its own, after building the PDF if only that has it. */
  async function showExhibit(ask: ExhibitAsk): Promise<void> {
    const asked = ++exhibitAsked;
    const opened = epoch;
    const current = () => asked === exhibitAsked && opened === epoch;
    const show = async () => {
      await settleEdits();
      return editor && current() ? exhibitIpc.show(ask, opensWindow(), editor.text(), session.document) : null;
    };
    try {
      let shown = await show();
      if (shown?.needsPdf && current() && compilable && latex.ready) {
        session.flash(t("exhibit.building"));
        await compile(session.direction === "zh-en" ? "zh" : "en");
        shown = await show();
      }
      if (!shown || !current()) return;
      if (shown.needsPdf) session.flash(t("exhibit.none"));
      else exhibit = shown.here;
    } catch (err) {
      if (current()) fail(err);
    }
  }

  function closeExhibit(): void {
    if (!exhibit) return;
    exhibit = null;
    exhibitIpc.closeWindow().catch(fail);
  }

  function popExhibit(): void {
    setOpensWindow(true);
    exhibitIpc.pop().then(() => (exhibit = null), fail);
  }

  /** Show the other PDF: built now if it never was. */
  function switchPdfLang(lang: PdfLang): void {
    latex.setLang(lang);
    pdfMenu = null;
    ensurePdf(lang);
  }

  /** Export the translation as a .tex file, or (`project`) into a new folder with the paper's files. */
  async function exportTranslatedTex(project = false): Promise<void> {
    if (!editor) return;
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    await settleEdits();
    try {
      if (project) {
        const copy = await latexIpc.exportProject(editor.text(), session.document, t("dialog.exportProject"));
        if (!copy) return;
        session.flash(t("pdf.projectExported", { folder: copy.folder, n: copy.copied }));
        if (copy.leftOut.length > 0) session.error = t("doc.projectLeftOut", { files: copy.leftOut.join(", ") });
        return;
      }
      const path = await latexIpc.exportTex(editor.text(), session.document);
      if (path) session.flash(t("pdf.texExported", { path }));
    } catch (err) {
      fail(err);
    }
  }

  /** The whole paper of a project of several files as one .tex file. */
  async function saveFlat(): Promise<void> {
    if (!editor) return;
    try {
      await settleEdits();
      const path = await latexIpc.saveFlat(editor.text(), session.document);
      if (path) session.flash(t("doc.flatSaved", { path }));
    } catch (err) {
      fail(err);
    }
  }

  function lineRange(line: number): { from: number; to: number } {
    const doc = editor!.doc;
    const l = doc.line(Math.min(Math.max(1, line), doc.lines));
    return { from: l.from, to: l.to };
  }

  async function gotoIssue(issue: IssueView): Promise<void> {
    if (!editor || issue.line === null) return;
    if (issue.here) {
      const lang = latex.lang;
      let r: Awaited<ReturnType<typeof latexIpc.goto>> = null;
      try {
        r = await latexIpc.goto(lang, issue.line, editor.text());
      } catch (err) {
        if (isStalePdf(err)) {
          rebuildStale(lang);
          return;
        }
      }
      // Another file was opened since the build: the line is not one of its.
      const built = latex.builtFor[lang];
      const file = issue.file ?? latex.builds[lang]?.root;
      if (!r && built !== session.path && file) {
        await openProjectFile(file, issue.line);
        return;
      }
      const range = r ?? lineRange(issue.line);
      editor.select(range.from, range.to);
    } else if (issue.file) {
      await openProjectFile(issue.file, issue.line);
    }
  }

  /** Show the cursor's place in the PDF. */
  async function locateInPdf(): Promise<void> {
    if (!editor || !isLatex) return;
    showPdfTab();
    const lang = latex.lang;
    if (latex.stale[lang]) {
      rebuildStale(lang);
      return;
    }
    try {
      const head = editor.view.state.selection.main.head;
      const boxes = await latexIpc.forward(lang, head, editor.text(), session.document);
      if (boxes.length === 0) {
        session.flash(t("pdf.noSource"));
        return;
      }
      pdfMarks = { lang, boxes, tick: pdfMarks.tick + 1 };
    } catch (err) {
      if (isStalePdf(err)) rebuildStale(lang);
      else fail(err);
    }
  }

  function onKeydown(e: KeyboardEvent): void {
    if (e.defaultPrevented) return;
    const zoom = fontShortcutAction(e, isMac);
    if (zoom) {
      e.preventDefault();
      if (zoom === "in") changeFontDelta(fontDelta + 1);
      else if (zoom === "out") changeFontDelta(fontDelta - 1);
      else if (!e.repeat) changeFontDelta(0);
      return;
    }
    const primary = isMac ? e.metaKey : e.ctrlKey;
    // They act on the text or the assistant, which an open panel covers.
    if (primary && panelOpen && (/^Key[JK]$/.test(e.code) || (e.code === "KeyP" && e.shiftKey))) {
      e.preventDefault();
      return;
    }
    if (primary && e.altKey && e.code === "KeyJ") {
      e.preventDefault();
      // In the pane on show: the PDF, else the translation.
      if (!e.repeat) void (showPdf ? locateInPdf() : locateInTranslation());
      return;
    }
    if (!primary || e.altKey) return;
    const key = e.key.toLowerCase();
    if (key === ",") {
      e.preventDefault();
      if (!showGlossary) {
        settingsFocus = null;
        showSettings = !showSettings;
      }
    } else if (key === "s") {
      e.preventDefault();
      if (!e.repeat) void save(e.shiftKey);
    } else if (key === "o" && !e.shiftKey) {
      e.preventDefault();
      if (!e.repeat) void open();
    } else if (key === "n" && e.shiftKey) {
      e.preventDefault();
      if (!e.repeat) newWindow();
    } else if (key === "e" && e.shiftKey) {
      e.preventDefault();
      if (!e.repeat) toggleSidebar();
    } else if (key === "l" && e.shiftKey) {
      e.preventDefault();
      if (!e.repeat) showLog = !showLog;
    } else if (key === "j" && !e.shiftKey) {
      e.preventDefault();
      if (!e.repeat) setAssistOpen(!showAssist);
    } else if (key === "p" && e.shiftKey) {
      e.preventDefault();
      if (!e.repeat) void runAssist({ action: "polish", instruction: "" });
    } else if (key === "b" && !e.shiftKey) {
      e.preventDefault();
      if (!e.repeat && isLatex) {
        showPdfTab();
        void compile();
      }
    } else if (key === "k" && !e.shiftKey) {
      e.preventDefault();
      setAssistOpen(true);
      requestAnimationFrame(() => assistPanel?.focus());
    }
  }

  /** A panel covers the window: what is behind it takes no keys. */
  const panelOpen = $derived(!!((showSettings && settings) || showGlossary || showLog || showTemplates || diffFiles));
  let typedIn: Element | null = null;
  $effect.pre(() => {
    // Before the page changes: where the keyboard is now.
    if (panelOpen) typedIn = document.activeElement;
  });
  $effect(() => {
    if (panelOpen || !typedIn) return;
    // Back to the field it was in (the assistant's, say), else the editor.
    const field = typedIn instanceof HTMLElement && typedIn.isConnected && typedIn.matches("input, textarea") ? typedIn : null;
    typedIn = null;
    if (field) field.focus({ preventScroll: true });
    else editor?.focus();
  });

  // ── Writing assistant ────────────────────────────────────────────

  /** What the next assistant run acts on: the selection or the paragraph. */
  const composerTarget = $derived.by(() => {
    void highlightTick;
    if (!editor) return null;
    const doc = editor.doc;
    const { from, to } = selection;
    if (to > from) {
      return {
        label: t("assist.target.selection"),
        text: doc.sliceString(from, Math.min(to, from + 400)),
        key: null,
        translation: null,
      };
    }
    const id = session.activeId;
    const seg = id === null ? undefined : session.layout.find((s) => s.id === id);
    const range = id === null ? null : session.index.range(id);
    if (!seg || !range || seg.kind.type === "skipped") return null;
    const state = session.states.get(seg.id);
    return {
      label: t("assist.target.paragraph", { n: session.index.indexOf(seg.id) + 1 }),
      text: doc.sliceString(range.from, Math.min(range.to, range.from + 400)),
      key: `${seg.id}:${session.direction}`,
      translation: state?.status === "translated" && state.text ? state.text : null,
    };
  });

  interface RunOptions {
    action?: AssistAction;
    scope?: AssistScope;
    /** The target, read once edits are flushed (a job's mapped range);
     * null when its text was deleted. */
    at?: () => { from: number; to: number } | null;
    instruction?: string;
    history?: [string, string][];
    reapplies?: number;
  }

  /** Start an assistant job on the selection or the paragraph at the cursor.
   * `true` once it started. */
  async function runAssist(o: RunOptions = {}): Promise<boolean> {
    if (!editor) return false;
    await settleEdits();
    if (!editor) return false;
    // Positions and text of the same moment: nothing waits from here on.
    const sel = editor.view.state.selection.main;
    const at = o.at ? o.at() : { from: sel.from, to: sel.to };
    // Never the paragraph that took the deleted text's place.
    if (!at) {
      session.flash(t("assist.targetGone"));
      return false;
    }
    const request: AssistRequest = {
      action: o.action ?? assist.action,
      scope: o.scope ?? assist.scope,
      text: editor.text(),
      from: at.from,
      to: at.to,
      instruction: o.instruction ?? assist.instruction.trim(),
      references: assist.samples.map((s) => s.text),
      images: assist.attachments.map((a) => a.id),
      imageUses: assist.attachments.map((a) => a.use),
      history: o.history ?? [],
      figure: isLatex ? assist.figureFormat : "latex",
    };
    const typed = { action: assist.action, text: assist.instruction };
    try {
      await assist.start(request, o.reapplies ?? null, session.document);
      // Via translation keeps the edited translation, to change and run again.
      if (o.instruction === undefined && request.action !== "mirror") assist.sent(typed.action, typed.text);
      if (!showAssist) setAssistOpen(true);
      return true;
    } catch (err) {
      fail(err);
      return false;
    }
  }

  /** Trigger translated-PDF diagnosis & safe translation-only repair from the PDF pane. */
  async function diagnoseMirrorPdf(): Promise<void> {
    if (!editor || !isLatex || !compilable) return;
    if (!settings?.assistantReady) {
      session.flash(t("assist.mirrorFix.needModel"));
      openSettings("providers");
      return;
    }
    if (session.direction !== session.home) {
      session.flash(t("assist.mirrorFix.needSourceSide"));
      return;
    }
    assist.setAction("fix_mirror");
    if (!showAssist) setAssistOpen(true);
    await runAssist({ action: "fix_mirror", instruction: "" });
  }

  /** Jump to a segment patch's source paragraph in the open editor, or open
   * its project file at that line. */
  function focusSegmentPatch(file: string, line: number, segmentId?: number): void {
    if (!editor) return;
    if (segmentId !== undefined) {
      const range = session.index.range(segmentId);
      if (range) {
        editor.select(range.from, range.to);
        return;
      }
    }
    if (latex.project && file === latex.project.current) {
      const r = lineRange(line);
      editor.select(r.from, r.to);
    } else if (file) {
      void openProjectFile(file, line);
    }
  }

  /** Where an approved answer goes in the document as it is now: what it
   * replaces (an empty range where it is inserted), the text put there (the
   * blank lines around a new paragraph included) and those lines. A target
   * that moved (its place is gone) is found again if it occurs once; `null`
   * when it was edited, a conflict the model can re-apply. */
  function placeOf(
    job: AssistJob,
    revision: string,
  ): { from: number; to: number; insert: string; lead: string; trail: string } | null {
    if (!editor) return null;
    const doc = editor.doc;
    const whole = doc.toString();
    let from = Math.min(job.from, doc.length);
    let to = Math.min(job.to, doc.length);
    if (job.target.insert) {
      from = to = insertionAt(whole, from);
      const core = revision.trim();
      const insert = asParagraph(whole.slice(0, from), whole.slice(from), core);
      const k = insert.indexOf(core);
      return { from, to, insert, lead: insert.slice(0, k), trail: insert.slice(k + core.length) };
    }
    if (doc.sliceString(from, to) !== job.target.text) {
      // Moved (its place is gone): found again if it occurs once, and is a
      // paragraph or long enough not to be a common phrase.
      const findable = job.target.wholeParagraph || job.target.text.trim().length >= 24;
      const at = to === from && findable ? uniqueIndex(whole, job.target.text) : -1;
      if (at < 0) {
        job.conflict = true;
        return null;
      }
      from = at;
      to = at + job.target.text.length;
    }
    return { from, to, insert: revision, lead: "", trail: "" };
  }

  /** The lines a figure needs before \begin{document}: the packages and the
   * TikZ libraries the document does not load, when its preamble is here. */
  function figureLines(job: AssistJob): string {
    const r = job.result;
    if (job.action !== "figure" || !r?.preambleHere) return "";
    const packages = r.missingPackages.map((p) => `\\usepackage{${p}}\n`).join("");
    const libraries = r.libraries.length ? `\\usetikzlibrary{${r.libraries.join(",")}}\n` : "";
    return packages + libraries;
  }

  /** The lines a figure of a part needs in the main file's preamble. */
  function rootLines(job: AssistJob): string {
    const r = job.result;
    if (job.action !== "figure" || !r || r.preambleHere) return "";
    const packages = r.missingPackages.map((p) => `\\usepackage{${p}}\n`).join("");
    const libraries = r.libraries.length ? `\\usetikzlibrary{${r.libraries.join(",")}}\n` : "";
    return packages + libraries;
  }

  /** Where lines go before \begin{document}: at its line, when that comes
   * before `from`. */
  function preambleAt(whole: string, from: number): number | null {
    const at = whole.search(/^[ \t]*\\begin\{document\}/m);
    return at >= 0 && at < from ? at : null;
  }

  /** Apply an approved revision where its target is now (for a fix, its
   * changes; after the check of Accept, the checked answer and its lines).
   * Translations are handed over first; the edit is then worked out from
   * the document as it is at that moment and made in one go. */
  async function acceptJob(job: AssistJob, checked: CheckResult | null = null): Promise<void> {
    if (job.action === "fix") {
      applyFix(job);
      return;
    }
    if (job.action === "fix_mirror") {
      await applyMirrorFix(job);
      return;
    }
    const r = job.result;
    if (!editor || !r?.revision || job.state !== "done" || job.applying || job.restarting || job.checking) return;
    if (job.epoch !== assist.epoch) return;
    // The editor is about to be replaced by the other language.
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    const revision = checked?.revision ?? r.revision;
    tidyRuns.delete(job);
    job.tidy = null;
    job.applying = true;
    try {
      await settleEdits();
      // A check that changed nothing leaves the translation as good as it was.
      const asAnswered = !checked || checked.revision === r.revision;
      if (!job.target.insert && job.target.wholeParagraph && r.translation && r.translationMatches && asAnswered) {
        // Else the paragraph is translated again.
        await assistIpc.offer(revision, r.translation).catch(() => {});
      }
      // New paragraphs come with their translation, paragraph for paragraph.
      if (job.action === "write" && r.translation && asAnswered) {
        const paragraphs = (s: string) => s.trim().split(/\n\s*\n/).map((p) => p.trim());
        const [en, zh] = [paragraphs(revision), paragraphs(r.translation)];
        if (en.length === zh.length) {
          await Promise.all(en.map((p, i) => assistIpc.offer(p, zh[i]).catch(() => {})));
        }
      }
      // From here on nothing waits: positions are those of this document.
      if (!editor || job.state !== "done" || job.epoch !== assist.epoch) return;
      if (swapping) {
        session.flash(t("doc.busySwapping"));
        return;
      }
      const place = placeOf(job, revision);
      if (!place) return;
      const { from, to, insert } = place;
      const whole = editor.doc.toString();
      const changes = [{ from, to, insert }];
      // The lines the answer needs go before \begin{document}, when it is
      // here: those a Revert left there are loaded already, and after Smart
      // apply the lines as checked (left out there already).
      let shift = 0;
      const at = preambleAt(whole, from);
      const lines = checked
        ? checked.preamble
        : at === null
          ? figureLines(job)
          : newPreambleLines(whole.slice(0, at), figureLines(job));
      if (lines) {
        if (at !== null) {
          changes.unshift({ from: at, to: at, insert: lines });
          shift = lines.length;
        } else {
          session.flash(t("assist.packagesNotAdded", { packages: lines.trim().split("\n").join(" ") }));
        }
      }
      editor.view.dispatch({
        changes,
        selection: { anchor: from + shift, head: from + shift + insert.length },
        scrollIntoView: true,
        userEvent: "input.assist",
      });
      // From now on the job stands for the text it put in: a click on its
      // card selects that text, and a follow-up asks about it.
      job.from = from + shift;
      job.to = from + shift + insert.length;
      job.applied = { text: insert, preamble: lines && at !== null ? lines : undefined };
      job.tidy = null;
      if (checked) job.plainly = false;
      job.state = "applied";
      editor.focus();
      void flush();
    } finally {
      job.applying = false;
    }
  }

  /** Accept: in a LaTeX project, with the model's help on, the answer is
   * fitted and checked first, elsewhere applied as it is. A fix applies its
   * changes. */
  function adoptJob(job: AssistJob): void {
    // One at a time (the buttons wait too).
    if (assist.adopting) return;
    const assisted = settings?.assistedApply !== false;
    if (assisted && job.action !== "fix" && job.action !== "fix_mirror" && job.action !== "ask" && isLatex && compilable) {
      void smartApplyJob(job);
    } else {
      void acceptJob(job);
    }
  }

  /** Accept with the model's help: the model fits the answer to the
   * document, which is then built with it put in (in the project's .biwrite
   * folder, nothing saved), and when that brings errors the model repairs
   * the answer and the lines it needs before \begin{document}. What
   * compiles is applied once the check is back, and what still does not, or
   * could not be fitted or checked, as it is. */
  async function smartApplyJob(job: AssistJob): Promise<void> {
    const r = job.result;
    if (!editor || !r?.revision || job.state !== "done" || job.applying || job.restarting || job.checking) return;
    if (job.epoch !== assist.epoch) return;
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    await settleEdits();
    if (!editor || job.state !== "done" || job.epoch !== assist.epoch) return;
    const revision = job.check?.revision ?? r.revision;
    const place = placeOf(job, revision);
    if (!place) return;
    const whole = editor.doc.toString();
    job.check = null;
    job.checkError = null;
    job.plainly = false;
    // A revert's check of the preamble lines no longer counts.
    tidyRuns.delete(job);
    job.tidy = null;
    job.checking = { fixing: false, round: 0 };
    try {
      await assistIpc.check({
        id: job.id,
        text: whole,
        from: place.from,
        to: place.to,
        lead: place.lead,
        trail: place.trail,
        revision: job.target.insert ? revision.trim() : revision,
        preambleAt: preambleAt(whole, place.from),
        // As they will be applied: none the preamble has already.
        preamble: newPreambleLines(whole.slice(0, preambleAt(whole, place.from) ?? 0), figureLines(job)),
        // A part's figure: what the main file's preamble needs, in the
        // check's copy of it (the card asks the author to add the lines).
        rootLines: rootLines(job),
        // The model fits it to the document first.
        fit: true,
      });
    } catch (err) {
      job.checking = null;
      fail(err);
    }
  }

  /** A check came back: what compiles is applied. When it still does not
   * compile, or the check could not be done (the model unreachable), the
   * answer is inserted as it is, as Insert does. */
  function onChecked(id: number): void {
    const job = assist.find(id);
    if (!job || job.state !== "done") return;
    if (job.check?.passed) {
      void acceptJob(job, job.check);
    } else if (job.check || job.checkError) {
      job.plainly = true;
      void acceptJob(job);
    }
  }

  /** Make a fix's changes, each found by the lines around it in the document
   * as it is now, all in one go. One whose place is gone is a conflict. */
  function applyFix(job: AssistJob): void {
    const r = job.result;
    if (!editor || !r?.hunks.length || job.state !== "done" || job.applying) return;
    if (job.epoch !== assist.epoch) return;
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    const whole = editor.doc.toString();
    const changes: { from: number; to: number; insert: string; old: string }[] = [];
    for (const h of r.hunks) {
      const around = uniqueIndex(whole, h.before + h.old + h.after);
      let at = around >= 0 ? around + h.before.length : -1;
      if (at < 0 && h.old) at = uniqueIndex(whole, h.old);
      if (at < 0) {
        job.conflict = true;
        return;
      }
      changes.push({ from: at, to: at + h.old.length, insert: h.new, old: h.old });
    }
    changes.sort((a, b) => a.from - b.from);
    if (changes.some((c, i) => i > 0 && c.from < changes[i - 1].to)) {
      job.conflict = true;
      return;
    }
    editor.view.dispatch({
      changes: changes.map(({ from, to, insert }) => ({ from, to, insert })),
      selection: { anchor: changes[0].from },
      scrollIntoView: true,
      userEvent: "input.assist",
    });
    // Where each change is now, for Revert.
    let shift = 0;
    const hunks = changes.map((c) => {
      const from = c.from + shift;
      shift += c.insert.length - (c.to - c.from);
      return { from, to: from + c.insert.length, text: c.insert, old: c.old };
    });
    job.from = hunks[0].from;
    job.to = hunks[0].to;
    job.applied = { text: "", hunks };
    job.state = "applied";
    editor.focus();
    void flush();
  }

  /** Apply user-selected translated-PDF fixes to engine/cache (never touches
   * the editor or source files), then automatically rebuild the translated PDF. */
  async function applyMirrorFix(job: AssistJob): Promise<void> {
    const mf = job.result?.mirrorFix;
    if (!mf || job.state !== "done" || job.applying) return;
    if (job.epoch !== assist.epoch) return;
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    const selectedPatches = mf.segmentPatches
      .filter((p) => job.mirrorSelected[p.slotId])
      .map((p) => ({
        slotId: p.slotId,
        segmentId: p.segmentId,
        sourceHash: p.sourceHash,
        original: p.original,
        newTranslation: p.newTranslation,
      }));
    const preamble = mf.preamblePatch && job.mirrorPreambleSelected ? mf.preamblePatch.newPreamble : null;
    if (selectedPatches.length === 0 && preamble === null) return;
    job.applying = true;
    try {
      const applied = await assistIpc.applyMirrorFix({
        direction: mf.direction,
        patches: selectedPatches,
        preamble,
      });
      job.mirrorApplied = applied;
      job.state = "applied";
      if (applied.appliedSegments > 0) {
        session.flash(t("assist.mirrorFix.appliedNote", { n: applied.appliedSegments }));
      } else if (applied.previousPreamble !== undefined && applied.previousPreamble !== null) {
        session.flash(t("assist.mirrorFix.appliedPreamble"));
      }
      if (applied.skippedStale.length > 0) {
        session.error = t("assist.mirrorFix.skippedStale", {
          n: applied.skippedStale.length,
          slots: applied.skippedStale.join(", "),
        });
      }
      latex.markStale(mf.lang);
      if (isLatex && compilable && latex.ready) {
        latex.setLang(mf.lang);
        void compile(mf.lang);
      }
    } catch (err) {
      fail(err);
    } finally {
      job.applying = false;
    }
  }

  /** Revert previously applied translated-PDF fixes back to their prior
   * translations/preamble and rebuild the translated PDF. */
  async function revertMirrorFix(job: AssistJob): Promise<void> {
    const mf = job.result?.mirrorFix;
    const applied = job.mirrorApplied;
    if (!mf || !applied || job.state !== "applied" || job.applying) return;
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    job.applying = true;
    try {
      await assistIpc.revertMirrorFix({
        direction: mf.direction,
        records: applied.revertRecords,
        restorePreamble: applied.previousPreamble ?? null,
      });
      job.mirrorApplied = null;
      job.state = "done";
      session.flash(t("assist.mirrorFix.reverted"));
      latex.markStale(mf.lang);
      if (isLatex && compilable && latex.ready) {
        void compile(mf.lang);
      }
    } catch (err) {
      fail(err);
    } finally {
      job.applying = false;
    }
  }

  /** Put back the text an applied job replaced (or take out what it
   * inserted; for a fix, the lines it changed), when what it put in is
   * still as it was. The package lines it added stay: other text may have
   * come to need them. The card can then be accepted again. */
  function revertJob(job: AssistJob): void {
    if (job.action === "fix_mirror") {
      void revertMirrorFix(job);
      return;
    }
    const applied = job.applied;
    if (!editor || job.state !== "applied" || !applied || assist.adopting) return;
    if (job.epoch !== assist.epoch) {
      session.flash(t("assist.stale"));
      return;
    }
    if (swapping) {
      session.flash(t("doc.busySwapping"));
      return;
    }
    const doc = editor.doc;
    if (applied.hunks) {
      if (applied.hunks.some((h) => h.to > doc.length || doc.sliceString(h.from, h.to) !== h.text)) {
        job.revertBlocked = true;
        session.flash(t("assist.revertEdited"));
        return;
      }
      editor.view.dispatch({
        changes: applied.hunks.map((h) => ({ from: h.from, to: h.to, insert: h.old })),
        selection: { anchor: applied.hunks[0].from },
        scrollIntoView: true,
        userEvent: "input.assist",
      });
      job.applied = null;
      job.revertBlocked = false;
      job.conflict = false;
      job.state = "done";
      editor.focus();
      void flush();
      return;
    }
    const original = job.target.insert ? "" : job.target.text;
    const preamble = applied.preamble;
    const change = revertChange(doc, job, applied.text, original);
    if (!change) {
      // Not overwritten: the card lists the text from before instead.
      job.revertBlocked = true;
      session.flash(t(job.target.insert ? "assist.revertEditedInsert" : "assist.revertEdited"));
      return;
    }
    const { from } = change;
    editor.view.dispatch({
      changes: change,
      selection: { anchor: from, head: from + original.length },
      scrollIntoView: true,
      userEvent: "input.assist",
    });
    job.from = from;
    job.to = from + original.length;
    job.applied = null;
    job.revertBlocked = false;
    job.touched = false;
    job.conflict = false;
    job.state = "done";
    editor.focus();
    void flush();
    // The lines it added before \begin{document} go only when the rest of
    // the document does without them.
    if (preamble && isLatex && settings?.assistedApply !== false) void tidyPreamble(job, preamble);
  }

  /** Most tries of the check of the preamble lines after a revert, when
   * the text changes while it runs. */
  const TIDY_TRIES = 3;
  /** The latest check of each job's preamble lines. */
  const tidyRuns = new WeakMap<AssistJob, number>();

  /** After a revert, take out the lines the job added before
   * \begin{document} that the model judges no longer needed (the backend
   * builds the document without them first). When the model cannot decide,
   * the lines stay, as a plain revert leaves them. */
  async function tidyPreamble(job: AssistJob, lines: string): Promise<void> {
    // (Compared by number: the state holds a proxy of what it is given.)
    const run = (tidyRuns.get(job) ?? 0) + 1;
    tidyRuns.set(job, run);
    job.tidy = { checking: true, removed: [], kept: [], failed: false };
    const epoch = assist.epoch;
    // Still the same revert, in the same document.
    // (Accepted again meanwhile, even while that is being checked, it is not.)
    const current = () =>
      tidyRuns.get(job) === run &&
      // Not stopped from the card.
      !!job.tidy?.checking &&
      job.state === "done" &&
      !job.checking &&
      !job.applying &&
      job.epoch === epoch &&
      assist.epoch === epoch;
    const allKept = () => {
      if (current()) job.tidy = { checking: false, removed: [], kept: [lines.trim()], failed: true };
    };
    try {
      await tidyLoop();
    } finally {
      // Every way out ends the check (typing waits while it runs), unless a
      // later revert of the card owns it.
      if (tidyRuns.get(job) === run && job.tidy?.checking) job.tidy = null;
    }

    async function tidyLoop(): Promise<void> {
      for (let tries = 1; tries <= TIDY_TRIES; tries++) {
        if (!editor || !current()) return;
        const text = editor.doc.toString();
        let result: Tidied;
        try {
          result = await assistIpc.tidy(text, lines);
        } catch {
          // The model could not decide (after its own retries): a plain revert.
          break;
        }
        if (!editor || !current()) return;
        // Written into while it ran: checked again on the text as it is.
        if (swapping || editor.doc.toString() !== text) continue;
        const places = result.remove
          .map((s) => preamblePlace(text, s))
          .filter((p): p is { from: number; to: number } => p !== null)
          .sort((a, b) => a.from - b.from);
        if (places.length > 0) {
          editor.view.dispatch({ changes: places, userEvent: "input.assist" });
          void flush();
        }
        job.tidy = { checking: false, removed: result.remove, kept: result.kept, failed: false };
        return;
      }
      allKept();
    }
  }

  /** Once a job's rerun started: the old card goes, unless it was applied meanwhile. */
  function replaced(job: AssistJob, started: boolean): void {
    job.restarting = false;
    if (started && (job.state === "done" || job.state === "failed")) assist.discard(job);
  }

  function againJob(job: AssistJob): void {
    if (job.restarting) return;
    // Its place is in a document that is no longer open.
    if (job.epoch !== assist.epoch) {
      session.flash(t("assist.stale"));
      return;
    }
    job.restarting = true;
    void runAssist({
      action: job.action,
      scope: job.scope,
      // A fix is about the whole document, not a place in it.
      at: () =>
        job.action === "fix" || job.action === "fix_mirror"
          ? { from: job.from, to: job.to }
          : job.target.insert
            ? { from: job.from, to: job.from }
            : askedPlace(job),
      instruction: job.instruction,
      history: job.history,
    }).then((started) => replaced(job, started));
  }

  function reapplyJob(job: AssistJob): void {
    if (!job.result?.revision || job.to <= job.from || job.restarting) return;
    if (job.epoch !== assist.epoch) {
      session.flash(t("assist.stale"));
      return;
    }
    const revision = job.result.revision;
    job.restarting = true;
    void runAssist({
      action: "edit",
      scope: job.scope,
      at: () => ({ from: job.from, to: job.to }),
      instruction: reapplyInstruction(job.target.text, revision),
      reapplies: job.id,
    }).then((started) => replaced(job, started));
  }

  /** Ask about a job's text again. Resolves whether the question was sent. */
  function followUp(job: AssistJob, question: string): Promise<boolean> {
    if (job.epoch !== assist.epoch) {
      session.flash(t(assist.lost(job) ? "assist.lost" : "assist.stale"));
      return Promise.resolve(false);
    }
    return runAssist({
      action: "ask",
      scope: job.scope,
      at: () => askedPlace(job),
      instruction: question,
      history: [...job.history, [job.instruction, job.result?.answer ?? ""]],
    });
  }

  /** What a follow-up or a rerun asks about: the job's text where it is,
   * else found again by its words (deleted, then brought back by an undo),
   * else null. */
  function askedPlace(job: AssistJob): { from: number; to: number } | null {
    const place = askedAbout(job);
    if (place || !editor || job.applied) return place;
    const at = uniqueIndex(editor.text(), job.target.text);
    return at < 0 ? null : { from: at, to: at + job.target.text.length };
  }

  /** Show a job's target in the editor. */
  function focusJob(job: AssistJob): void {
    if (!editor || job.epoch !== assist.epoch) return;
    // A fix stands for the whole document until its changes are made.
    if ((job.action === "fix" && job.state !== "applied") || job.action === "fix_mirror") return;
    const doc = editor.doc;
    const from = Math.min(job.from, doc.length);
    const to = Math.min(job.to, doc.length);
    editor.view.dispatch({ selection: { anchor: from, head: to }, scrollIntoView: true });
    editor.focus();
  }

  function drive(side: Side) {
    return () => {
      sync.driver = side;
    };
  }

  /** Wheel, scrollbar or keyboard scrolling: stop pulling the active block into view. */
  function scrollManually(side: Side) {
    return () => {
      sync.driver = side;
      sync.unfollow();
    };
  }

  onMount(() => {
    editor = new SourceEditor(editorHost, {
      onChange,
      onCursor,
      onGeometry: () => sync.schedule(),
    });
    // `editor` isn't reactive: what was derived before it existed (the
    // assistant's target, with the dock open at startup) is worked out again.
    highlightTick++;
    const scroller = editor.view.scrollDOM;
    const onEditorScroll = () => sync.onScroll("left");
    scroller.addEventListener("scroll", onEditorScroll, { passive: true });
    // Window resize or splitter drag changes what each pane shows.
    const resized = new ResizeObserver(() => sync.schedule());
    resized.observe(scroller);

    let unlisten: (() => void) | undefined;
    let disposed = false;
    (async () => {
      try {
        const off = await subscribe({
          onStates: (states) => {
            session.applyStates(states);
            sync.schedule();
          },
          onUsage: (usage) => {
            session.usage = usage;
          },
          onNotice: (message) => session.flash(message),
          onRequest: (record) => requestLog.apply(record),
          onAssist: (event) => {
            assist.onEvent(event);
            if (event.kind === "checked" || (event.kind === "check_failed" && event.message !== "cancelled")) {
              onChecked(event.id);
            }
          },
          onFills: (fills) => applyFills(fills),
          onSqueeze: (event) => onSqueeze(event),
          onProjectTranslate: (view) => onProjectTranslate(view),
          onSettings: () => void refreshSettings(),
          onOpened: (view) => loadView(view),
          onDocked: () => void exhibitIpc.get().then((shown) => (exhibit = shown), fail),
        });
        if (disposed) off();
        else unlisten = off;
        // A file the system opened may have come first (`onOpened`): an
        // older document does not replace it.
        const first = await ipc.getSession();
        if (first.snapshot.document >= session.document) loadView(first);
        requestLog.load(await logIpc.get());
        await latex.loadStatus();
        if (showPdf && compilable && latex.ready && !latex.builds[latex.lang]) void compile();
        void checkForUpdate();
      } catch (err) {
        fail(err);
      }
    })();

    return () => {
      disposed = true;
      unlisten?.();
      clearTimeout(timer);
      clearTimeout(wordCountTimer);
      clearTimeout(paperTimer);
      clearTimeout(paperThrottleTimer);
      scroller.removeEventListener("scroll", onEditorScroll);
      resized.disconnect();
      editor?.destroy();
      sync.reset();
      editor = null;
    };
  });
</script>

<svelte:window onkeydown={onKeydown} onfocus={() => void checkDisk()} onstorage={onStorage} />
<svelte:document onvisibilitychange={() => document.visibilityState === "visible" && void checkDisk()} />

<div class="app" inert={panelOpen}>
  <Toolbar
    {session}
    {theme}
    project={latex.project}
    paperOnly={latex.paperOnly}
    hidden={latex.hidden}
    projectTranslate={activeProjectTranslate}
    onprojecttranslate={() => void startProjectTranslate()}
    onstopprojecttranslate={() => void stopProjectTranslate()}
    onimportmirror={() => importMirror()}
    onsavetranslation={() => importMirror(true)}
    onclosemirror={closeMirror}
    swapWaiting={swapWhenReady}
    onnew={() => {
      if (!busyAdopting()) showTemplates = true;
    }}
    onfile={(file) => openProjectFile(file)}
    onopen={open}
    onnewwindow={newWindow}
    onsave={() => save(false)}
    onsaveas={() => save(true)}
    onsaveproject={() => save("project")}
    onsaveflat={() => void saveFlat()}
    saveAsChoice={compilable}
    onhelp={() => ipc.openManual(language.current).catch(fail)}
    onexport={exportBilingual}
    onmode={changeMode}
    onretranslate={retranslateActive}
    onretranslateall={() => ipc.retranslateAll().catch(fail)}
    oncontinue={continueTranslation}
    onretarget={retargetLanguage}
    onswap={swapLanguages}
    onglossary={() => {
      showSettings = false;
      showGlossary = true;
    }}
    onsettings={() => openSettings()}
    onlog={() => {
      showLog = true;
    }}
    inflight={requestLog.inFlight}
    sidebarOpen={showSidebar}
    onsidebar={toggleSidebar}
    assistOpen={showAssist}
    assistBusy={assist.running}
    assistReady={assist.ready}
    onassistant={() => setAssistOpen(!showAssist)}
    ontoggleauto={toggleAuto}
    ontheme={cycleTheme}
  />

  <div class="work">
  {#if showSidebar}
    <Sidebar
      bind:this={sidebar}
      {latex} {source} {synced} {cursor}
      mode={session.mode}
      project={isLatex && compilable ? latex.project : null}
      onfile={(file, line) => openProjectFile(file, line, null, true)}
      onexhibit={(ask) => void showExhibit(ask)}
      ongoto={gotoOutline}
      onerror={fail}
    />
  {/if}
  <main class="panes" bind:this={panes} style:--split={ratio}>
    <section
      class="source"
      data-mode={session.mode}
      data-lang={session.direction === "zh-en" ? "zh" : "en"}
      aria-label={t("pane.source")}
      onpointerenter={drive("left")}
      onwheelcapture={scrollManually("left")}
      onkeydowncapture={drive("left")}
      onpointerdowncapture={scrollManually("left")}
    >
      <div class="editor-host" bind:this={editorHost}></div>
    </section>

    <Splitter {ratio} container={panes} onchange={setRatio} />

    <div class="target" class:tabbed={isLatex} class:exhibited={!!exhibit}>
      {#if isLatex}
        <div class="tabs" role="tablist" aria-label={t("pane.pdf")}>
          <button
            class="tab smallcaps"
            class:on={!showPdf}
            role="tab"
            aria-selected={!showPdf}
            onclick={() => setRightTab("translation")}>{t("pane.translation")}</button
          >
          <button class="tab smallcaps" class:on={showPdf} role="tab" aria-selected={showPdf} onclick={() => setRightTab("pdf")}
            >{t("pane.pdf")}{#if latex.building.en || latex.building.zh}<span class="busy" aria-hidden="true"></span>{/if}</button
          >
          {#if severalFiles && !showPdf}
            <div class="scope-group">
              <div class="scope" role="radiogroup" aria-label={t("pane.scope")}>
                <button class="smallcaps" class:on={!wholePaper} role="radio" aria-checked={!wholePaper} onclick={() => setWholePaper(false)}
                  >{t("pane.thisFile")}</button
                >
                <button class="smallcaps" class:on={wholePaper} role="radio" aria-checked={wholePaper} onclick={() => setWholePaper(true)}
                  >{t("pane.wholePaper")}</button
                >
              </div>
              {#if activeProjectTranslate && (activeProjectTranslate.status === "running" || activeProjectTranslate.status === "paused")}
                {@const pt = activeProjectTranslate}
                {@const progressLabel =
                  pt.totalSegments > 0
                    ? `${pt.completedFiles}/${pt.totalFiles} · ${pt.completedSegments}/${pt.totalSegments}`
                    : `${pt.completedFiles}/${pt.totalFiles}`}
                <span class="pt-pill" class:paused={pt.status === "paused"} title={projectTranslateTooltip(pt)}>
                  {#if pt.status === "running"}
                    <span class="pt-spin" aria-hidden="true"></span>
                    <span class="pt-count">{progressLabel}</span>
                  {:else}
                    <button
                      class="pt-resume"
                      onclick={() => void startProjectTranslate()}
                      disabled={!settings || swapping}
                      title={projectTranslateTooltip(pt)}
                    >
                      <span class="pt-dot" aria-hidden="true"></span>
                      <span class="pt-count">{progressLabel}</span>
                    </button>
                  {/if}
                  <button
                    class="pt-stop"
                    onclick={() => void stopProjectTranslate()}
                    aria-label={t("paper.stopTranslate")}
                    title={t("paper.stopTranslate")}
                  >✕</button>
                </span>
              {:else}
                <button
                  class="pt-btn smallcaps"
                  onclick={() => void startProjectTranslate()}
                  disabled={!settings || swapping}
                  title={t("paper.translateAllTitle", { n: latex.project?.files.length ?? 0 })}
                >
                  {t("paper.translateAll")}
                </button>
              {/if}
            </div>
          {/if}
        </div>
      {/if}
      {#if exhibit}
        <section class="exhibit-host" aria-label={exhibit.title}>
          <ExhibitFrame {exhibit} own={false} onmove={popExhibit} onclose={closeExhibit} onerror={fail} />
        </section>
      {/if}
      <div
        class="right"
        class:hidden={showPdf}
        role="presentation"
        onpointerenter={drive("right")}
        onwheelcapture={scrollManually("right")}
        onkeydowncapture={scrollManually("right")}
      >
        <TranslationPane
          {session}
          {blocks}
          {preview}
          {slice}
          bind:pane={rightPane}
          onactivate={activate}
          mark={translationMark}
          onretry={(id) => ipc.retranslateSegment(id).catch(fail)}
          onedit={editTranslation}
          onscroll={() => sync.onScroll("right")}
          onresize={() => sync.schedule()}
          paper={wholePaper && severalFiles ? paper : null}
          onopenpart={(file, from, to) => void openPart(file, from, to)}
        />
      </div>
      {#if showPdf}
        <div class="right">
          <PdfPane
            store={latex}
            marks={pdfMarks}
            menu={pdfMenu}
            {compilable}
            oncompile={(lang) => compile(lang)}
            ondownloadimages={() => void downloadImages()}
            {downloading}
            onpick={pickInPdf}
            onlocate={locateInPdf}
            onissue={gotoIssue}
            onaction={pdfAction}
            onopenfile={(file, line) => openFromMenu(file, line)}
            onlang={switchPdfLang}
            fileLang={session.home === "zh-en" ? "zh" : "en"}
            onexporttex={() => exportTranslatedTex(false)}
            onexportproject={() => exportTranslatedTex(true)}
            ondiagnosemirror={() => void diagnoseMirrorPdf()}
            projectTranslate={activeProjectTranslate}
            onclosemenu={() => (pdfMenu = null)}
          />
        </div>
      {/if}
    </div>
  </main>
  {#if showAssist}
    <div class="dock-host">
      <AssistPanel
        bind:this={assistPanel}
        store={assist}
        target={composerTarget}
        ready={settings?.assistantReady ?? false}
        model={settings?.assistantLabel ?? ""}
        skill={skill ? `${skill.name} ${skill.version}` : "research-builder"}
        latex={isLatex && compilable}
        latexDoc={isLatex}
        onrun={() => runAssist()}
        onaccept={adoptJob}
        onrevert={revertJob}
        onagain={againJob}
        onreapply={reapplyJob}
        onswitch={(j) => void switchToJob(j)}
        onopenfile={(file, line) => void openProjectFile(file, line)}
        onfocussegment={focusSegmentPatch}
        onfollowup={followUp}
        onfocus={focusJob}
        onclose={() => setAssistOpen(false)}
      />
    </div>
  {/if}
  </div>


  {#if squeezeAlert}
    <div class="squeeze-alert" role="status" class:stale={alertNow - squeezeAlert.lastOk > 5 * 60_000}>
      <span>{t("squeeze.alert", { name: squeezeAlert.name, through: squeezeAlert.through, total: squeezeAlert.total })}</span>
      <span class="ago" title={t("squeeze.lastOk", { ago: alertAgo })}>{alertAgo}</span>
      {#if settings && settings.activeProvider !== squeezeAlert.providerId}
        <button class="btn primary" onclick={useSqueezed}>{t("squeeze.use")}</button>
      {/if}
      <button class="btn" onclick={() => (squeezeAlert = null)}>{t("squeeze.dismiss")}</button>
    </div>
  {/if}

  {#if diskAlert}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div class="disk-alert" role="alert" bind:this={diskBar} onkeydown={(e) => e.key === "Escape" && dismissDisk()}>
      {#if diskAlert.kind === "changed"}
        {@const which = diskAlert.which}
        <span>{diskChanged(which)}</span>
        <button class="link" onclick={() => showDiff(which)}>{t("disk.viewDiff")}</button>
        <button class="btn primary" onclick={() => loadFromDisk(which)}>
          {t(loadLoses(which) ? "disk.loadDiscard" : "disk.load")}
        </button>
        <button class="btn" onclick={() => ignoreDisk(which)}>{t("disk.ignore")}</button>
      {:else if diskAlert.kind === "save"}
        <span>{t("disk.saveRefused", { name: session.name })}</span>
        <button class="link" onclick={() => showDiff({ document: true, mirror: false })}>{t("disk.viewDiff")}</button>
        <button
          class="btn primary"
          onclick={() => {
            diskAlert = null;
            void save(false, true);
          }}>{t("disk.overwrite")}</button
        >
        <button
          class="btn"
          onclick={() => {
            diskAlert = null;
            void save(true);
          }}>{t("disk.saveAs")}</button
        >
        <button class="btn" onclick={dismissDisk}>{t("common.cancel")}</button>
      {:else if diskAlert.kind === "savedAs"}
        {@const savedAs = diskAlert}
        <span>{t("disk.savedAsElsewhere", { name: savedAs.name })}</span>
        <button class="link" onclick={() => (diffFiles = [{ name: savedAs.name, hunks: savedAs.hunks }])}>{t("disk.viewDiff")}</button>
        <button class="btn" onclick={() => (diskAlert = null)}>{t("disk.gotIt")}</button>
      {:else}
        <span>{t("disk.mirrorRefused", { mirror: diskAlert.name })}</span>
        <button class="link" onclick={() => showDiff({ document: false, mirror: true })}>{t("disk.viewDiff")}</button>
        <button
          class="btn primary"
          onclick={() => {
            diskAlert = null;
            mirrorOverwrite = true;
            mirrorWaiting = true;
            editor?.focus();
            void writeMirror();
          }}>{t("disk.overwrite")}</button
        >
        <button class="btn" onclick={dismissDisk}>{t("disk.notNow")}</button>
      {/if}
    </div>
  {/if}

  <StatusBar
    {session}
    {wordCount}
    {selectionCount}
    squeezing={squeezeLabel}
    projectTranslate={activeProjectTranslate}
    onopenprojectfile={(file) => void openProjectFile(file)}
    provider={settings?.activeLabel ?? ""}
    update={updateAvailable}
    onupdate={() => openSettings("updates")}
    ondismisserror={dismissError}
  />
</div>

  {#if keyStopNotices.length > 0}
    <div class="key-stop-alerts" class:with-through={!!squeezeAlert}>
      {#each keyStopNotices as notice (notice.id)}
        <div class="key-stop-alert" role="alert" data-rejoined={notice.rejoined}>
          <div>
            <span>{t(notice.rejoined ? "squeeze.rejoinNotice" : "squeeze.stopNotice", { name: notice.name, n: notice.number, failures: notice.failures })}</span>
            <p class="reason">{notice.reason}</p>
          </div>
          <button class="btn" onclick={() => (keyStopNotices = keyStopNotices.filter((n) => n.id !== notice.id))}>
            {t("squeeze.dismiss")}
          </button>
        </div>
      {/each}
    </div>
  {/if}


{#if diffFiles}
  <DiffSheet files={diffFiles} onclose={() => (diffFiles = null)} />
{/if}

{#if showSettings && settings}
  <SettingsPanel
    docPath={session.path}
    onnote={(path, value) => {
      if (settings && session.path === path) settings.docNote = value;
    }}
    {settings}
    {latex}
    dirty={session.dirty}
    focus={settingsFocus}
    {fontDelta}
    fontSize={editorFontSize(session.mode, fontDelta)}
    onfontsize={(next) => changeFontDelta(next, false)}
    onchange={(view) => settingsChanged(view)}
    onskill={(next) => {
      skill = next;
    }}
    onclose={() => {
      showSettings = false;
      editor?.focus();
    }}
    onglossary={() => {
      showSettings = false;
      showGlossary = true;
    }}
  />
{/if}

{#if showGlossary}
  <GlossaryPanel
    onclose={() => {
      showGlossary = false;
      editor?.focus();
    }}
  />
{/if}

{#if showTemplates}
  <TemplatePanel
    canExport={!!latex.project}
    onopened={(view) => {
      showTemplates = false;
      loadView(view);
      if (latex.ready) setRightTab("pdf");
    }}
    onclose={() => {
      showTemplates = false;
      editor?.focus();
    }}
  />
{/if}

{#if showLog}
  <LogPanel
    log={requestLog}
    onclose={() => {
      showLog = false;
      editor?.focus();
    }}
  />
{/if}

<style>
  .key-stop-alerts {
    position: fixed;
    left: 16px;
    bottom: 34px;
    z-index: 80;
    display: grid;
    gap: 8px;
    width: min(560px, calc(100vw - 32px));
    max-height: 45vh;
    overflow-y: auto;
  }
  .key-stop-alerts.with-through {
    bottom: 100px;
  }
  .key-stop-alert {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 9px 12px;
    background: var(--paper);
    border: 1px solid var(--error);
    border-radius: 6px;
    box-shadow: 0 12px 32px -18px rgba(0, 0, 0, 0.45);
    font-size: 13.5px;
    color: var(--ink);
  }
  .key-stop-alert > div {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .key-stop-alert .reason {
    margin: 4px 0 0;
    color: var(--muted);
    font-size: 12.5px;
  }
  .key-stop-alert .btn {
    flex-shrink: 0;
  }
  .squeeze-alert {
    position: fixed;
    right: 16px;
    bottom: 34px;
    z-index: 50;
    display: flex;
    align-items: center;
    gap: 10px;
    max-width: min(560px, calc(100vw - 32px));
    padding: 9px 12px;
    background: var(--paper);
    border: 1px solid #3f8f5a;
    border-radius: 6px;
    box-shadow: 0 12px 32px -18px rgba(0, 0, 0, 0.45);
    font-size: 13.5px;
    color: var(--ink);
  }
  .disk-alert {
    position: fixed;
    top: 56px;
    left: 50%;
    transform: translateX(-50%);
    /* Under dialogs and panels (50). */
    z-index: 40;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px;
    max-width: min(720px, calc(100vw - 32px));
    padding: 9px 12px;
    background: var(--paper);
    border: 1px solid var(--accent);
    border-radius: 6px;
    box-shadow: 0 12px 32px -18px rgba(0, 0, 0, 0.45);
    font-size: 13.5px;
    color: var(--ink);
  }
  .squeeze-alert .ago {
    color: #3f8f5a;
    white-space: nowrap;
  }
  .squeeze-alert.stale {
    border-color: var(--accent);
  }
  .squeeze-alert.stale .ago {
    color: var(--accent);
  }
  .app {
    display: grid;
    grid-template-rows: auto 1fr auto;
    height: 100%;
    animation: settle 420ms var(--ease) both;
  }
  .work {
    display: flex;
    min-height: 0;
  }
  .panes {
    flex: 1;
    display: flex;
    min-height: 0;
    min-width: 0;
  }
  .dock-host {
    flex: none;
    width: clamp(320px, 30vw, 430px);
    min-height: 0;
    overflow: hidden;
  }
  .source {
    flex: none;
    width: calc(var(--split) * 100%);
    min-width: 0;
    background: var(--paper);
    user-select: text;
    -webkit-user-select: text;
    cursor: text;
  }
  .source[data-mode="latex"] {
    --font-source: var(--font-mono);
    --source-size: calc(14px + var(--font-delta));
    --source-leading: 1.75;
  }
  .source[data-lang="zh"] {
    --font-source: var(--font-zh-edit);
    --source-leading: 1.85;
  }
  .source[data-lang="zh"][data-mode="latex"] {
    --font-source: var(--font-mono-zh);
  }
  .editor-host {
    height: 100%;
  }
  .target {
    flex: 1;
    min-width: 0;
    display: grid;
    grid-template-rows: minmax(0, 1fr);
    grid-template-columns: minmax(0, 1fr);
    box-shadow: inset 8px 0 14px -12px rgba(0, 0, 0, 0.18);
  }
  .target.tabbed {
    grid-template-rows: auto minmax(0, 1fr);
  }
  .target.exhibited {
    grid-template-rows: auto minmax(0, 1fr);
  }
  .target.tabbed.exhibited {
    grid-template-rows: auto auto minmax(0, 1fr);
  }
  /* The room left after the last paragraph follows the shorter pane. */
  .target.exhibited .right {
    --tail: 45cqh;
    container-type: size;
  }
  .right {
    min-height: 0;
    min-width: 0;
  }
  .right.hidden {
    display: none;
  }
  .exhibit-host {
    display: flex;
    flex-direction: column;
    height: 40vh;
    min-height: 120px;
    max-height: 60vh;
    overflow: hidden;
    resize: vertical;
    border-bottom: 1px solid var(--rule-strong);
    background: var(--paper-2);
  }
  .tabs {
    container-type: inline-size;
    display: flex;
    flex-wrap: wrap;
    gap: 2px;
    padding: 4px 10px 0;
    background: var(--chrome);
    border-bottom: 1px solid var(--rule);
  }
  .tab {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    border: 1px solid transparent;
    border-bottom: 0;
    border-radius: 5px 5px 0 0;
    background: transparent;
    padding: 3px 12px 5px;
    font-size: 13.5px;
    color: var(--muted);
    cursor: pointer;
    margin-bottom: -1px;
  }
  .tab:hover {
    color: var(--ink);
  }
  .tab.on {
    background: var(--paper-2);
    border-color: var(--rule);
    color: var(--ink);
  }
  .scope-group {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    justify-content: flex-end;
    margin: 0 0 4px auto;
    min-width: 0;
  }
  .scope {
    display: inline-flex;
    flex-wrap: wrap;
    border: 1px solid var(--rule);
    border-radius: 5px;
    overflow: hidden;
    min-width: 0;
  }
  .scope button {
    border: 0;
    background: transparent;
    padding: 1px 9px 2px;
    font-size: 12.5px;
    color: var(--muted);
    cursor: pointer;
  }
  .scope button.on {
    background: var(--paper-2);
    color: var(--ink);
  }
  .pt-btn {
    border: 1px solid var(--rule);
    border-radius: 5px;
    background: transparent;
    padding: 1px 9px 2px;
    font-size: 12.5px;
    color: var(--ink-2);
    cursor: pointer;
    white-space: nowrap;
    flex: none;
    transition:
      background-color 120ms var(--ease),
      border-color 120ms var(--ease),
      color 120ms var(--ease);
  }
  @container (max-width: 460px) {
    .tab {
      padding: 3px 8px 5px;
    }
    .scope button,
    .pt-btn {
      padding: 1px 6px 2px;
      font-size: 12px;
    }
  }
  .pt-btn:hover:not(:disabled) {
    background: var(--accent-wash);
    border-color: var(--accent-soft);
    color: var(--accent);
  }
  .pt-btn:disabled {
    opacity: 0.45;
    cursor: default;
  }
  .pt-pill {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 1px 4px 2px 8px;
    border: 1px solid var(--accent-soft);
    border-radius: 5px;
    background: var(--accent-wash);
    color: var(--accent);
    font-size: 12px;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    flex: none;
  }
  .pt-pill.paused {
    border-color: var(--seal);
    background: var(--seal-wash);
    color: var(--seal);
  }
  .pt-resume {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    border: 0;
    background: transparent;
    padding: 0;
    color: inherit;
    font: inherit;
    cursor: pointer;
  }
  .pt-resume:hover:not(:disabled) {
    text-decoration: underline;
  }
  .pt-resume:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .pt-spin {
    width: 9px;
    height: 9px;
    border: 1.5px solid var(--accent-soft);
    border-top-color: var(--accent);
    border-radius: 50%;
    animation: spin 800ms linear infinite;
    flex: none;
  }
  .pt-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--seal);
    flex: none;
  }
  .pt-count {
    line-height: 1.3;
  }
  .pt-stop {
    border: 0;
    background: transparent;
    color: var(--muted);
    font-size: 10px;
    line-height: 1;
    cursor: pointer;
    padding: 2px 3px;
    border-radius: 3px;
  }
  .pt-stop:hover {
    color: var(--error);
    background: var(--paper);
  }
  .tab .busy {
    width: 8px;
    height: 8px;
    border: 1.5px solid var(--accent-soft);
    border-top-color: var(--accent);
    border-radius: 50%;
    animation: spin 800ms linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  @keyframes settle {
    from {
      opacity: 0;
    }
  }
</style>
