<script lang="ts">
  import { flushSync, onMount, tick, untrack } from "svelte";
  import type { PDFDocumentProxy, RenderTask, TextLayer } from "pdfjs-dist/legacy/build/pdf.mjs";
  import { count, t } from "../i18n.svelte";
  import { errorMessage, latexIpc } from "../ipc";
  import type { LatexStore } from "../latex.svelte";
  import { formatDuration } from "../logFormat";
  import { caretOffset, openPdf, pdfjs } from "../pdf";
  import { pagesOutsideRenderWindow } from "../pdfRenderWindow";
  import {
    IDENTITY_PREVIEW,
    PDF_ZOOM_KEY,
    PDF_ZOOM_STEP,
    ZOOM_RENDER_DEBOUNCE_MS,
    captureZoomAnchor,
    computeAnchoredScroll,
    fitPdfZoom,
    nextGestureZoom,
    nextWheelZoom,
    parsePdfZoom,
    roundPdfZoom,
    settlePdfZoom,
    stepPreviewTransform,
    untransformedClientPoint,
    type PageRect,
    type PdfZoomMode,
    type PreviewTransform,
    type WebKitGestureEvent,
    type ZoomAnchor,
  } from "../pdfZoom";
  import type { IssueView, PdfBox, PdfLang, PdfMenu, PdfPick, ProjectTranslateView } from "../types";

  interface Props {
    store: LatexStore;
    /** Boxes to show, from the cursor (forward sync); `tick` repeats the same ones. */
    marks: { lang: PdfLang; boxes: PdfBox[]; tick: number };
    menu: PdfMenu | null;
    /** The document can be compiled (a saved .tex file). */
    compilable: boolean;
    oncompile: (lang: PdfLang) => void;
    /** Download the pictures the document names with their web addresses. */
    ondownloadimages?: () => void;
    /** A download of them is under way. */
    downloading?: boolean;
    onpick: (pick: PdfPick) => void;
    onlocate: () => void;
    onissue: (issue: IssueView) => void;
    onaction: (action: "polish" | "edit" | "ask") => void;
    onopenfile: (file: string, line: number) => void;
    onclosemenu: () => void;
    /** Show the PDF of another language (built if it never was). */
    onlang: (lang: PdfLang) => void;
    /** The language of the file on disk; the other PDF is built from the translation. */
    fileLang: PdfLang;
    /** Save the translation (the other language) as a .tex file. */
    onexporttex: () => void;
    /** The same, into a new folder with the files the paper builds with. */
    onexportproject: () => void;
    /** Diagnose and safely repair translated-PDF errors without editing source. */
    ondiagnosemirror?: () => void;
    /** Whole-paper translation progress for this project, if any. */
    projectTranslate?: ProjectTranslateView | null;
  }

  let {
    store,
    marks,
    menu,
    compilable,
    oncompile,
    ondownloadimages = () => {},
    downloading = false,
    onpick,
    onlocate,
    onissue,
    onaction,
    onopenfile,
    onclosemenu,
    onlang,
    fileLang,
    onexporttex,
    onexportproject,
    ondiagnosemirror,
    projectTranslate = null,
  }: Props = $props();

  let exportOpen = $state(false);
  let exportMenu = $state<HTMLElement>();

  function chooseExport(action: () => void): void {
    exportOpen = false;
    action();
  }

  // The export menu closes on a click elsewhere or Escape.
  $effect(() => {
    if (!exportOpen) return;
    const click = (e: MouseEvent) => {
      if (exportMenu && !exportMenu.contains(e.target as Node)) exportOpen = false;
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") exportOpen = false;
    };
    window.addEventListener("mousedown", click, true);
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("mousedown", click, true);
      window.removeEventListener("keydown", key, true);
    };
  });

  const exportLabel = $derived(fileLang === "en" ? t("pdf.exportTex") : t("pdf.exportTexEn"));

  const mod = navigator.platform.toLowerCase().includes("mac") ? "⌘" : "Ctrl+";
  const alt = navigator.platform.toLowerCase().includes("mac") ? "⌥" : "Alt+";

  type Size = { width: number; height: number };
  /** A rendered page, its canvas and text layer at a zoom. */
  type Drawn = { zoom: number; canvas: HTMLCanvasElement | null; text: HTMLElement };
  /**
   * The PDF of one language, kept open while the other is on show, with
   * the pages last in view and the scroll position. Switching back shows
   * them at once.
   */
  interface Opened {
    id: number;
    doc: PDFDocumentProxy;
    sizes: Size[];
    pages: Map<number, Drawn>;
    scrollLeft: number;
    scrollTop: number;
  }
  const opened: Partial<Record<PdfLang, Opened>> = {};

  let scroller = $state<HTMLElement>();
  let pagesEl = $state<HTMLElement>();
  let doc = $state<PDFDocumentProxy | null>(null);
  /** Page sizes at scale 1 (PDF points). */
  let sizes = $state<Size[]>([]);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  /** "fit" follows the pane's width. */
  let zoomMode = $state<PdfZoomMode>(loadZoom());
  /** Live zoom shown in the toolbar while a GPU pinch preview is active. */
  let previewZoom = $state<number | null>(null);
  let paneWidth = $state(0);
  /** The author opened (true) or folded (false) the problems; unset, they
   * show when the build did not succeed. */
  let showProblems = $state<boolean | null>(null);
  let showOutput = $state(false);
  let copiedLog = $state(false);

  /** The build's problems and its log, as one text to paste elsewhere. */
  async function copyLog(): Promise<void> {
    if (!build) return;
    const head = [build.root, build.tool, build.outcome].filter(Boolean).join(" · ");
    const issues = build.issues.map((i) => `[${i.severity}] ${issueLabel(i)}`);
    const text = [head, ...issues, build.output ? `\n${build.output}` : ""].filter(Boolean).join("\n");
    try {
      await navigator.clipboard.writeText(text);
      copiedLog = true;
      setTimeout(() => (copiedLog = false), 1500);
    } catch {
      // Clipboard not available; nothing to do.
    }
  }
  /** Build id of the document on show, per language. */
  let shownBuild = 0;
  let shownLang: PdfLang | null = null;
  let docSerial = 0;
  let visibleMarks = $state<PdfBox[]>([]);
  let markTimer: ReturnType<typeof setTimeout> | undefined;

  const langs: PdfLang[] = ["en", "zh"];
  const pageEls = new Map<number, HTMLElement>();
  const rendered = new Map<number, { serial: number; zoom: number; done: boolean; task: RenderTask | null; text: TextLayer | null }>();
  // A fallback canvas can remain mounted after its replacement is cancelled.
  const mountedCanvases = new Map<number, HTMLCanvasElement>();
  let observer: IntersectionObserver | null = null;
  const visible = new Set<number>();

  // Interactive trackpad/wheel zoom scales `.pages` via a compositor-only GPU
  // transform (zero DOM layout or `.textLayer` reflow during the gesture),
  // committing layout and crisp pdf.js rendering once the gesture finishes.
  let gesturing = false;
  let previewActive = false;
  let previewBaseZoom = 1;
  let previewTargetZoom = 1;
  let preview: PreviewTransform = IDENTITY_PREVIEW;
  let previewPivot = { vx: 0, vy: 0 };
  let previewBox = { left: 0, top: 0, width: 0, height: 0, scrollLeft: 0, scrollTop: 0 };
  let previewFrame = 0;
  let zoomRenderTimer: ReturnType<typeof setTimeout> | undefined;
  let renderFrame = 0;

  const lang = $derived(store.lang);
  const build = $derived(store.builds[lang]);

  const RC_KEY = "biwrite.rcSeen";
  /** The build that first showed a project's own latexmkrc (the note
   * shows with it only, once per project). */
  let rcShown: { key: string; id: number } | null = null;
  function rcFirst(b: { id: number; projectRc: string | null }): boolean {
    const key = `${store.project?.folder ?? ""}/${b.projectRc ?? ""}`;
    if (rcShown?.key === key) return rcShown.id === b.id;
    let seen: string[] = [];
    try {
      seen = JSON.parse(localStorage.getItem(RC_KEY) ?? "[]");
    } catch {
      seen = [];
    }
    if (seen.includes(key)) return false;
    rcShown = { key, id: b.id };
    try {
      localStorage.setItem(RC_KEY, JSON.stringify([...seen, key].slice(-200)));
    } catch {
      // Shown again next time; harmless.
    }
    return true;
  }
  const problemsOpen = $derived(showProblems ?? build?.outcome !== "ok");
  const building = $derived(store.building[lang]);
  const failure = $derived(store.failure[lang]);
  const maxWidth = $derived(sizes.reduce((m, s) => Math.max(m, s.width), 0) || 612);
  const zoom = $derived(zoomMode === "fit" ? fitPdfZoom(paneWidth, maxWidth) : zoomMode);
  const shownZoom = $derived(previewZoom ?? zoom);
  const errors = $derived(build?.issues.filter((i) => i.severity === "error") ?? []);
  const warnings = $derived(build?.issues.filter((i) => i.severity === "warning") ?? []);
  const boxes = $derived(build?.issues.filter((i) => i.severity === "box") ?? []);

  function loadZoom(): PdfZoomMode {
    try {
      return parsePdfZoom(localStorage.getItem(PDF_ZOOM_KEY));
    } catch {
      return "fit";
    }
  }

  function persistZoom(mode: PdfZoomMode): void {
    try {
      localStorage.setItem(PDF_ZOOM_KEY, String(mode));
    } catch {
      // Not persisted; harmless.
    }
  }

  function isZooming(): boolean {
    return gesturing || previewActive;
  }

  function cancelPendingRenders(): void {
    for (const [n, r] of [...rendered.entries()]) {
      if (r.done) continue;
      r.task?.cancel();
      r.text?.cancel();
      rendered.delete(n);
    }
  }

  function releaseCanvas(canvas: HTMLCanvasElement): void {
    canvas.remove();
    canvas.width = canvas.height = 0;
  }

  function trimRenderWindow(): void {
    const own = Object.values(opened).find((o) => o.doc === doc);
    for (const n of pagesOutsideRenderWindow(rendered, visible)) {
      const entry = rendered.get(n);
      rendered.delete(n);
      if (entry && !entry.done) {
        entry.task?.cancel();
        entry.text?.cancel();
      }
    }
    for (const [n, canvas] of mountedCanvases) {
      if (visible.has(n) || rendered.has(n)) continue;
      mountedCanvases.delete(n);
      releaseCanvas(canvas);
      const drawn = own?.pages.get(n);
      if (drawn && drawn.canvas === canvas) drawn.canvas = null;
    }
  }

  function clearPreviewStyle(): void {
    if (pagesEl) {
      pagesEl.style.transform = "";
      pagesEl.style.willChange = "";
      pagesEl.style.pointerEvents = "";
    }
  }

  function resetZoomInteraction(): void {
    clearTimeout(zoomRenderTimer);
    zoomRenderTimer = undefined;
    if (previewFrame) {
      cancelAnimationFrame(previewFrame);
      previewFrame = 0;
    }
    gesturing = false;
    previewActive = false;
    preview = IDENTITY_PREVIEW;
    previewZoom = null;
    clearPreviewStyle();
  }

  function renderVisiblePages(): void {
    if (renderFrame) return;
    renderFrame = requestAnimationFrame(() => {
      renderFrame = 0;
      if (isZooming()) return;
      trimRenderWindow();
      visible.forEach((n) => void renderPage(n));
    });
  }

  function anchorAt(clientX: number, clientY: number, targetVx?: number, targetVy?: number): ZoomAnchor | null {
    if (!scroller || pageEls.size === 0) return null;
    const sRect = scroller.getBoundingClientRect();
    if (sRect.width <= 0 || sRect.height <= 0) return null;
    const hasPoint = Number.isFinite(clientX) && Number.isFinite(clientY) && (clientX !== 0 || clientY !== 0);
    const x = hasPoint ? clientX : sRect.left + scroller.clientWidth / 2;
    const y = hasPoint ? clientY : sRect.top + scroller.clientHeight / 2;
    const pages: PageRect[] = [];
    for (const [page, el] of pageEls) {
      pages.push({ page, rect: el.getBoundingClientRect() });
    }
    const anchor = captureZoomAnchor(sRect, pages, x, y);
    if (anchor && targetVx !== undefined && targetVy !== undefined) {
      anchor.vx = targetVx;
      anchor.vy = targetVy;
    }
    return anchor;
  }

  function applyAnchor(anchor: ZoomAnchor | null): void {
    if (!anchor || !scroller) return;
    const pageEl = pageEls.get(anchor.page);
    if (!pageEl) return;
    const sRect = scroller.getBoundingClientRect();
    const next = computeAnchoredScroll(
      anchor,
      {
        left: sRect.left,
        top: sRect.top,
        width: scroller.clientWidth,
        height: scroller.clientHeight,
        scrollLeft: scroller.scrollLeft,
        scrollTop: scroller.scrollTop,
        scrollWidth: scroller.scrollWidth,
        scrollHeight: scroller.scrollHeight,
      },
      pageEl.getBoundingClientRect(),
    );
    scroller.scrollLeft = next.scrollLeft;
    scroller.scrollTop = next.scrollTop;
  }

  function startPreview(): void {
    if (previewActive || !scroller) return;
    const r = scroller.getBoundingClientRect();
    previewBox = {
      left: r.left,
      top: r.top,
      width: scroller.clientWidth,
      height: scroller.clientHeight,
      scrollLeft: scroller.scrollLeft,
      scrollTop: scroller.scrollTop,
    };
    previewActive = true;
    previewBaseZoom = zoom;
    previewTargetZoom = zoom;
    preview = IDENTITY_PREVIEW;
    cancelPendingRenders();
    if (pagesEl) {
      pagesEl.style.willChange = "transform";
      pagesEl.style.pointerEvents = "none";
    }
  }

  function schedulePreviewPaint(): void {
    if (previewFrame) return;
    previewFrame = requestAnimationFrame(() => {
      previewFrame = 0;
      if (!previewActive || !pagesEl) return;
      pagesEl.style.transform = `translate3d(${preview.tx}px, ${preview.ty}px, 0) scale(${preview.scale})`;
      previewZoom = previewTargetZoom;
    });
  }

  function previewPoint(clientX: number, clientY: number): { vx: number; vy: number } {
    const hasPoint = Number.isFinite(clientX) && Number.isFinite(clientY) && (clientX !== 0 || clientY !== 0);
    return {
      vx: hasPoint ? clientX - previewBox.left : previewBox.width / 2,
      vy: hasPoint ? clientY - previewBox.top : previewBox.height / 2,
    };
  }

  function updatePreview(nextZoom: number, clientX: number, clientY: number): void {
    if (!scroller) return;
    startPreview();
    if (nextZoom === previewTargetZoom) return;
    previewPivot = previewPoint(clientX, clientY);
    previewTargetZoom = nextZoom;
    preview = stepPreviewTransform(
      preview,
      nextZoom / previewBaseZoom,
      previewBox.scrollLeft,
      previewBox.scrollTop,
      previewPivot.vx,
      previewPivot.vy,
    );
    schedulePreviewPaint();
  }

  function commitZoom(): void {
    clearTimeout(zoomRenderTimer);
    zoomRenderTimer = undefined;
    if (previewFrame) {
      cancelAnimationFrame(previewFrame);
      previewFrame = 0;
    }
    const wasPreview = previewActive;
    const finalPreview = preview;
    const targetZoom = settlePdfZoom(previewTargetZoom);
    const pivot = previewPivot;
    gesturing = false;
    previewActive = false;
    preview = IDENTITY_PREVIEW;
    previewZoom = null;

    if (!wasPreview) {
      clearPreviewStyle();
      renderVisiblePages();
      return;
    }

    const changed = targetZoom !== settlePdfZoom(previewBaseZoom) || (zoomMode === "fit" && finalPreview.scale !== 1);
    if (!changed || !scroller) {
      clearPreviewStyle();
      renderVisiblePages();
      return;
    }

    const sRect = scroller.getBoundingClientRect();
    const origin = untransformedClientPoint(
      finalPreview,
      { left: sRect.left, top: sRect.top, scrollLeft: scroller.scrollLeft, scrollTop: scroller.scrollTop },
      pivot.vx,
      pivot.vy,
    );
    clearPreviewStyle();
    const anchor = anchorAt(origin.clientX, origin.clientY, pivot.vx, pivot.vy);
    zoomMode = targetZoom;
    persistZoom(targetZoom);
    flushSync();
    applyAnchor(anchor);
    renderVisiblePages();
  }

  function setZoom(next: PdfZoomMode): void {
    resetZoomInteraction();
    const anchor = scroller
      ? (() => {
          const r = scroller.getBoundingClientRect();
          return anchorAt(r.left + scroller.clientWidth / 2, r.top + scroller.clientHeight / 2);
        })()
      : null;
    const resolved: PdfZoomMode = next === "fit" ? "fit" : roundPdfZoom(next);
    zoomMode = resolved;
    persistZoom(resolved);
    if (anchor) {
      flushSync();
      applyAnchor(anchor);
    }
    renderVisiblePages();
  }

  // Load the PDF of the latest build (or switch languages). A build
  // without a PDF keeps the last one on show. A language switched back to
  // shows its PDF as it was left, unless a newer build replaced it.
  $effect(() => {
    const b = build;
    const l = lang;
    untrack(() => {
      const switching = shownLang !== l;
      if (switching) leave();
      if (!b?.hasPdf) {
        if (switching || !b) {
          void replaceDoc(null, [], null, true);
          shownLang = l;
          shownBuild = 0;
        }
        return;
      }
      if (b.id === shownBuild && !switching) return;
      shownBuild = b.id;
      shownLang = l;
      const kept = opened[l];
      if (kept && kept.id === b.id) {
        void replaceDoc(kept.doc, kept.sizes, { left: kept.scrollLeft, top: kept.scrollTop }, switching);
        return;
      }
      void load(l, b.id, switching);
    });
  });

  /** Keep the pages in view and the scroll position of the PDF on show. */
  function leave(): void {
    const o = shownLang ? opened[shownLang] : undefined;
    if (!o || o.doc !== doc) return;
    o.scrollLeft = scroller?.scrollLeft ?? 0;
    o.scrollTop = scroller?.scrollTop ?? 0;
    for (const n of [...o.pages.keys()]) if (!visible.has(n)) o.pages.delete(n);
  }

  async function load(l: PdfLang, id: number, switching: boolean): Promise<void> {
    loading = true;
    loadError = null;
    try {
      const bytes = await latexIpc.pdf(l);
      const next = await openPdf(bytes);
      const sizesOf = await Promise.all(
        Array.from({ length: next.numPages }, (_, i) =>
          next.getPage(i + 1).then((page) => {
            const v = page.getViewport({ scale: 1 });
            return { width: v.width, height: v.height };
          }),
        ),
      );
      // Kept for a switch back while it is the latest build of its language.
      if (store.builds[l]?.id !== id) {
        void next.loadingTask.destroy();
        return;
      }
      const old = opened[l];
      opened[l] = {
        id,
        doc: next,
        sizes: sizesOf,
        pages: new Map(),
        scrollLeft: old?.scrollLeft ?? 0,
        scrollTop: old?.scrollTop ?? 0,
      };
      if (id === shownBuild && l === shownLang) {
        // A new build of the PDF on show keeps its place. A switch goes to
        // where that language was left.
        await replaceDoc(
          next,
          sizesOf,
          switching ? { left: old?.scrollLeft ?? 0, top: old?.scrollTop ?? 0 } : null,
          switching,
        );
      }
      if (old && old.doc !== next) void old.doc.loadingTask.destroy();
    } catch (err) {
      loadError = errorMessage(err);
    } finally {
      loading = false;
    }
  }

  /**
   * Show `next`. Switching languages takes the other language's pages off
   * at once (`clear`). A new build of the same PDF leaves them until its
   * own are drawn. `scroll` restores a position.
   */
  async function replaceDoc(
    next: PDFDocumentProxy | null,
    pages: Size[] = [],
    scroll: { left: number; top: number } | null = null,
    clear = false,
  ): Promise<void> {
    resetZoomInteraction();
    for (const r of rendered.values()) {
      r.task?.cancel();
      r.text?.cancel();
    }
    rendered.clear();
    if (clear) {
      mountedCanvases.clear();
      for (const el of pageEls.values()) {
        el.querySelector("canvas")?.remove();
        el.querySelector(".textLayer")?.remove();
      }
    } else {
      for (const [n, canvas] of mountedCanvases) {
        if (visible.has(n)) continue;
        mountedCanvases.delete(n);
        releaseCanvas(canvas);
      }
    }
    docSerial++;
    doc = next;
    sizes = pages;
    await tick();
    if (scroll !== null && scroller) {
      scroller.scrollLeft = scroll.left;
      scroller.scrollTop = scroll.top;
    }
    // Pages already in view render now; the rest as they scroll in.
    renderVisiblePages();
  }

  async function renderPage(n: number): Promise<void> {
    const d = doc;
    const el = pageEls.get(n);
    if (!d || !el || n > d.numPages) return;
    const z = zoom;
    const serial = docSerial;
    const prev = rendered.get(n);
    if (prev && prev.serial === serial && prev.zoom === z) return;
    prev?.task?.cancel();
    prev?.text?.cancel();
    const entry = { serial, zoom: z, done: false, task: null as RenderTask | null, text: null as TextLayer | null };
    rendered.set(n, entry);
    const own = Object.values(opened).find((o) => o.doc === d);
    const drawn = own?.pages.get(n);
    if (drawn?.canvas && drawn.zoom === z) {
      // Drawn before the other language was shown, so put back as it was.
      el.querySelector("canvas")?.remove();
      el.querySelector(".textLayer")?.remove();
      el.prepend(drawn.canvas);
      mountedCanvases.set(n, drawn.canvas);
      drawn.canvas.after(drawn.text);
      entry.done = true;
      return;
    }
    let canvas: HTMLCanvasElement | undefined;
    try {
      const lib = await pdfjs();
      const page = await d.getPage(n);
      if (rendered.get(n) !== entry) return;
      const viewport = page.getViewport({ scale: z });
      const ratio = window.devicePixelRatio || 1;
      canvas = document.createElement("canvas");
      canvas.width = Math.floor(viewport.width * ratio);
      canvas.height = Math.floor(viewport.height * ratio);
      entry.task = page.render({
        canvas,
        viewport,
        transform: ratio === 1 ? undefined : [ratio, 0, 0, ratio, 0, 0],
      });
      await entry.task.promise;
      if (rendered.get(n) !== entry) return;
      const text = drawn?.zoom === z ? drawn.text : document.createElement("div");
      if (text !== drawn?.text) {
        text.className = "textLayer";
        entry.text = new lib.TextLayer({ textContentSource: page.streamTextContent(), container: text, viewport });
        await entry.text.render();
        if (rendered.get(n) !== entry) return;
      }
      const priorCanvas = el.querySelector("canvas");
      if (priorCanvas) releaseCanvas(priorCanvas);
      const priorText = el.querySelector(".textLayer");
      if (priorText !== text) priorText?.remove();
      el.prepend(canvas);
      mountedCanvases.set(n, canvas);
      if (text.parentNode !== el) canvas.after(text);
      entry.done = true;
      entry.task = entry.text = null;
      own?.pages.set(n, { zoom: z, canvas, text });
    } catch {
      if (rendered.get(n) === entry) rendered.delete(n);
    } finally {
      if (canvas && canvas.parentNode !== el) releaseCanvas(canvas);
    }
  }

  // Zoom changes re-render the pages in view once interactive gestures settle.
  $effect(() => {
    void zoom;
    void sizes;
    if (!isZooming()) renderVisiblePages();
  });

  function registerPage(node: HTMLElement, n: number) {
    pageEls.set(n, node);
    observer?.observe(node);
    return {
      destroy() {
        observer?.unobserve(node);
        if (pageEls.get(n) === node) pageEls.delete(n);
        visible.delete(n);
      },
    };
  }

  // Boxes from the cursor: show them and bring the first into view.
  $effect(() => {
    const m = marks;
    if (m.lang !== lang || m.boxes.length === 0) {
      untrack(() => (visibleMarks = []));
      return;
    }
    untrack(() => {
      visibleMarks = m.boxes;
      clearTimeout(markTimer);
      markTimer = setTimeout(() => (visibleMarks = []), 4000);
      const first = m.boxes[0];
      const el = pageEls.get(first.page);
      if (el && scroller) {
        const top = el.offsetTop + first.top * zoom - scroller.clientHeight / 3;
        scroller.scrollTo({ top: Math.max(0, top), behavior: "smooth" });
      }
    });
  });

  function onPageClick(e: MouseEvent, n: number): void {
    const selection = window.getSelection();
    if (selection && !selection.isCollapsed) return; // selecting text to copy
    const el = e.currentTarget as HTMLElement;
    if ((e.target as HTMLElement).closest(".pdf-menu")) return;
    const rect = el.getBoundingClientRect();
    const target = e.target as HTMLElement;
    const span = target.tagName === "SPAN" && target.closest(".textLayer") ? target : null;
    onpick({
      page: n,
      x: (e.clientX - rect.left) / zoom,
      y: (e.clientY - rect.top) / zoom,
      span: span?.textContent ?? "",
      click: span ? caretOffset(span, e.clientX, e.clientY) : 0,
    });
  }

  function issueLabel(i: IssueView): string {
    const where = i.file
      ? i.line === null
        ? i.file
        : `${i.file}:${i.line}`
      : i.line === null
        ? ""
        : t("pdf.line", { n: i.line });
    return where ? `${where} · ${i.message}` : i.message;
  }

  onMount(() => {
    const host = scroller;
    observer = new IntersectionObserver(
      (entries) => {
        for (const e of entries) {
          const n = Number((e.target as HTMLElement).dataset.page);
          if (pageEls.get(n) !== e.target) continue;
          if (e.isIntersecting) {
            visible.add(n);
            if (!isZooming()) void renderPage(n);
          } else {
            visible.delete(n);
          }
        }
        if (!isZooming()) trimRenderWindow();
      },
      { root: host, rootMargin: "600px 0px" },
    );
    for (const el of pageEls.values()) observer.observe(el);
    const resize = new ResizeObserver(() => {
      if (host) paneWidth = host.clientWidth;
    });
    if (host) resize.observe(host);

    // Trackpad pinch (Windows WebView2 / Chromium / Firefox) and Ctrl + wheel.
    const onWheel = (e: WheelEvent) => {
      if (!e.ctrlKey) {
        // Normal scroll while a wheel-zoom preview is settling: commit first so
        // scrolling immediately operates on the real laid-out scrollbars.
        if (previewActive && !gesturing) commitZoom();
        return;
      }
      e.preventDefault();
      if (!doc || gesturing || !host || e.deltaY === 0) return;
      const base = previewActive ? previewTargetZoom : zoom;
      const next = nextWheelZoom(base, e.deltaY, e.deltaMode);
      if (!previewActive && zoomMode === next) return;
      updatePreview(next, e.clientX, e.clientY);
      clearTimeout(zoomRenderTimer);
      zoomRenderTimer = setTimeout(commitZoom, ZOOM_RENDER_DEBOUNCE_MS);
    };

    // Trackpad pinch on macOS WKWebView / Safari (`GestureEvent`).
    const onGestureStart = (raw: Event) => {
      const e = raw as WebKitGestureEvent;
      e.preventDefault();
      if (!doc) return;
      if (previewActive) commitZoom();
      gesturing = true;
      startPreview();
      previewPivot = previewPoint(e.clientX, e.clientY);
    };

    const onGestureChange = (raw: Event) => {
      if (!gesturing) return;
      const e = raw as WebKitGestureEvent;
      e.preventDefault();
      if (!doc) return;
      const next = nextGestureZoom(previewBaseZoom, e.scale);
      updatePreview(next, e.clientX, e.clientY);
    };

    const onGestureEnd = (raw: Event) => {
      if (!gesturing) return;
      raw.preventDefault();
      commitZoom();
    };

    const onBlur = () => {
      if (gesturing || previewActive) commitZoom();
    };

    const nonPassive = { passive: false } as const;
    host?.addEventListener("wheel", onWheel, nonPassive);
    host?.addEventListener("gesturestart", onGestureStart, nonPassive);
    window.addEventListener("gesturechange", onGestureChange, nonPassive);
    window.addEventListener("gestureend", onGestureEnd, nonPassive);
    window.addEventListener("blur", onBlur);

    return () => {
      host?.removeEventListener("wheel", onWheel);
      host?.removeEventListener("gesturestart", onGestureStart);
      window.removeEventListener("gesturechange", onGestureChange);
      window.removeEventListener("gestureend", onGestureEnd);
      window.removeEventListener("blur", onBlur);
      resetZoomInteraction();
      if (renderFrame) {
        cancelAnimationFrame(renderFrame);
        renderFrame = 0;
      }
      observer?.disconnect();
      resize.disconnect();
      clearTimeout(markTimer);
      for (const r of rendered.values()) {
        r.task?.cancel();
        r.text?.cancel();
      }
      rendered.clear();
      const open = Object.values(opened).map((o) => o.doc);
      for (const d of open) void d.loadingTask.destroy();
      if (doc && !open.includes(doc)) void doc.loadingTask.destroy();
    };
  });
</script>

<section class="pdf" aria-label="PDF">
  <header class="bar">
    <div class="langs" role="radiogroup" aria-label="PDF">
      {#each langs as l (l)}
        <button
          class="lang smallcaps"
          class:on={lang === l}
          role="radio"
          aria-checked={lang === l}
          onclick={() => onlang(l)}>{t(l === "en" ? "pdf.lang.en" : "pdf.lang.zh")}</button
        >
      {/each}
    </div>
    {#if building}
      <span class="state busy"><span class="spinner" aria-hidden="true"></span>{t("pdf.compiling")}</span>
      <button class="btn small" onclick={() => store.cancel(lang)}>{t("pdf.stop")}</button>
    {:else}
      <button
        class="btn small primary"
        onclick={() => oncompile(lang)}
        disabled={!compilable || !store.ready}
        title={t("pdf.compileTitle", { key: `${mod}B` })}>{t("pdf.compile")}</button
      >
      {#if build}
        <button class="state" class:bad={build.outcome !== "ok"} onclick={() => (showProblems = !problemsOpen)}>
          {#if build.outcome === "ok"}
            {t("pdf.ok", { time: formatDuration(build.durationMs) })}
          {:else if build.outcome === "timed_out"}
            {t("pdf.timedOut")}
          {:else if build.outcome === "failed"}
            {t("pdf.failed")}
          {/if}
          {#if errors.length}<span class="count err">{count(errors.length, "pdf.error", "pdf.errors")}</span>{/if}
          {#if warnings.length}<span class="count warn">{count(warnings.length, "pdf.warning", "pdf.warnings")}</span
            >{/if}
        </button>
      {/if}
    {/if}
    {#if lang !== fileLang && projectTranslate && (projectTranslate.status === "running" || projectTranslate.status === "paused")}
      <span
        class="pt-pdf-pill"
        class:paused={projectTranslate.status === "paused"}
        title={projectTranslate.status === "paused"
          ? t("pdf.projectPausedTitle", {
              files: projectTranslate.completedFiles,
              totalFiles: projectTranslate.totalFiles,
              done: projectTranslate.completedSegments,
              total: projectTranslate.totalSegments,
            })
          : t("pdf.projectTranslatingTitle", {
              files: projectTranslate.completedFiles,
              totalFiles: projectTranslate.totalFiles,
              done: projectTranslate.completedSegments,
              total: projectTranslate.totalSegments,
            })}
      >
        {#if projectTranslate.status === "running"}
          <span class="spinner" aria-hidden="true"></span>
          {t("pdf.projectTranslating", { done: projectTranslate.completedSegments, total: projectTranslate.totalSegments })}
        {:else}
          <span class="pt-pause-dot" aria-hidden="true"></span>
          {t("pdf.projectPaused", { done: projectTranslate.completedSegments, total: projectTranslate.totalSegments })}
        {/if}
      </span>
    {/if}
    <span class="spacer"></span>
    <button class="icon" onclick={onlocate} disabled={!doc} title={t("pdf.locate", { key: `${mod}${alt}J` })} aria-label={t("pdf.locate", { key: `${mod}${alt}J` })}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="4.5" /><path d="M8 1.5v3M8 11.5v3M1.5 8h3M11.5 8h3" /></svg>
    </button>
    <button class="icon" onclick={() => setZoom(zoom / PDF_ZOOM_STEP)} disabled={!doc} title={t("pdf.zoomOut")} aria-label={t("pdf.zoomOut")}>−</button>
    <button class="zoom" class:on={zoomMode === "fit" && previewZoom === null} onclick={() => setZoom("fit")} disabled={!doc} title={t("pdf.fit")}
      >{Math.round(shownZoom * 100)}%</button
    >
    <button class="icon" onclick={() => setZoom(zoom * PDF_ZOOM_STEP)} disabled={!doc} title={t("pdf.zoomIn")} aria-label={t("pdf.zoomIn")}>+</button>
    <button class="icon" onclick={() => latexIpc.savePdf(lang).catch(() => {})} disabled={!doc} title={t("pdf.save")} aria-label={t("pdf.save")}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 2.5V10M5.5 7.5 8 10l2.5-2.5M3 11v2.5h10V11" /></svg>
    </button>
    {#if lang !== fileLang}
      <div class="menu-host" bind:this={exportMenu}>
        <button
          class="icon export"
          class:on={exportOpen}
          onclick={() => (exportOpen = !exportOpen)}
          disabled={!compilable}
          title={exportLabel}
          aria-label={exportLabel}
          aria-haspopup="menu"
          aria-expanded={exportOpen}
        >
          <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4 2.5h5.5L12 5v8.5H4zM9.5 2.5V5H12M6 9.5h4M8 7.5v4" /></svg>
        </button>
        {#if exportOpen}
          <div class="menu" role="menu">
            <button role="menuitem" onclick={() => chooseExport(onexporttex)}>
              <span class="item">{exportLabel}</span>
              <span class="hint">{t("pdf.exportTexOnly")}</span>
            </button>
            <button role="menuitem" class="exportproject" onclick={() => chooseExport(onexportproject)}>
              <span class="item">{t("pdf.exportProject")}</span>
              <span class="hint">{t("pdf.exportProjectHint")}</span>
            </button>
          </div>
        {/if}
      </div>
    {/if}
    <button class="icon" onclick={() => latexIpc.revealPdf(lang).catch(() => {})} disabled={!doc} title={t("pdf.reveal")} aria-label={t("pdf.reveal")}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M2 4.5h4l1.5 1.5H14v6.5H2z" /></svg>
    </button>
  </header>

  {#if build?.projectRc && rcFirst(build)}
    <div class="problems"><p class="note">{t("pdf.projectRc", { file: build.projectRc })}</p></div>
  {/if}
  {#if store.missingImages.length}
    <div class="problems">
      <p class="note" title={store.missingImages.map((m) => `${m.file} ← ${m.url}`).join("\n")}>
        {t("pdf.missingImages", { n: store.missingImages.length, files: store.missingImages.map((m) => m.file).join("、") })}
        <button class="link" disabled={downloading} onclick={ondownloadimages}>{t("pdf.downloadImages")}</button>
      </p>
    </div>
  {/if}
  {#if build && store.stale[lang]}
    <div class="problems"><p class="note">{t("pdf.staleNote")}</p></div>
  {/if}
  {#if build && problemsOpen && (build.issues.length || build.outcome !== "ok")}
    <div class="problems">
      <div class="problems-bar">
        {#if lang !== fileLang && ondiagnosemirror && (build.outcome !== "ok" || errors.length > 0)}
          <button
            class="btn small primary diagnose-btn"
            onclick={ondiagnosemirror}
            title={t("pdf.diagnoseMirrorTitle")}
          >
            {t("pdf.diagnoseMirror")}
          </button>
          <span class="spacer"></span>
        {/if}
        <button class="link" onclick={() => void copyLog()}>{copiedLog ? t("pdf.logCopied") : t("pdf.copyLog")}</button>
        <button class="link" onclick={() => (showProblems = false)}>{t("pdf.fold")}</button>
      </div>
      {#if build.stale && build.outcome !== "ok" && build.hasPdf}<p class="note">{t("pdf.stale")}</p>{/if}
      {#if lang !== fileLang && build.untranslated > 0}<p class="note">{t("pdf.untranslated", { n: build.untranslated })}</p>{/if}
      <ul>
        {#each build.issues.slice(0, 80) as issue, i (i)}
          <li>
            <button class="issue" data-severity={issue.severity} onclick={() => onissue(issue)} title={issue.message}>
              <span class="dot" aria-hidden="true"></span>
              <span class="text">{issueLabel(issue)}</span>
            </button>
          </li>
        {/each}
      </ul>
      {#if boxes.length}<p class="note">{t("pdf.boxes", { n: boxes.length })}</p>{/if}
      {#if build.output && (build.outcome !== "ok" || showOutput)}
        <button class="link" onclick={() => (showOutput = !showOutput)}>{t("pdf.output")}</button>
        {#if showOutput}<pre class="output">{build.output.slice(-6000)}</pre>{/if}
      {/if}
    </div>
  {:else if lang !== fileLang && build && build.untranslated > 0}
    <div class="problems"><p class="note">{t("pdf.untranslated", { n: build.untranslated })}</p></div>
  {/if}

  <div class="scroller" bind:this={scroller} style:--zoom={zoom}>
    {#if store.status && !store.status.found}
      <div class="empty">
        <p class="title">{t("pdf.noTex")}</p>
        <p>{t("pdf.noTexHint")}</p>
        <button class="btn small" onclick={() => store.loadStatus(true)}>{t("pdf.checkAgain")}</button>
      </div>
    {:else if !compilable}
      <div class="empty"><p>{t("pdf.unsaved")}</p></div>
    {:else if failure}
      <div class="empty"><p class="error">{failure}</p></div>
    {:else if loadError}
      <div class="empty"><p class="error">{t("pdf.loadFailed", { error: loadError })}</p></div>
    {:else if !doc}
      <div class="empty">
        <p>{loading || building ? t("pdf.loading") : t("pdf.empty")}</p>
      </div>
    {/if}

    {#if doc}
      <div class="pages" bind:this={pagesEl}>
        {#each sizes as size, i (i)}
          {@const n = i + 1}
          <div
            class="page"
            data-page={n}
            use:registerPage={n}
            style:width="{Math.floor(size.width * zoom)}px"
            style:height="{Math.floor(size.height * zoom)}px"
            style:--scale-factor={zoom}
            onclick={(e) => onPageClick(e, n)}
            role="presentation"
          >
            {#each visibleMarks.filter((b) => b.page === n) as b, j (j)}
              <div
                class="mark"
                style:left="{b.left * zoom - 2}px"
                style:top="{b.top * zoom - 1}px"
                style:width="{b.width * zoom + 4}px"
                style:height="{b.height * zoom + 2}px"
              ></div>
            {/each}
            {#if menu && menu.page === n}
              <div
                class="pdf-menu"
                style:left="{Math.max(0, Math.min(menu.x * zoom, size.width * zoom - 260))}px"
                style:top="{menu.y * zoom + 14}px"
                role="dialog"
              >
                {#if menu.here}
                  <span class="label">{menu.paragraph ? t("pdf.paragraph") : t("pdf.sentence")}</span>
                  <button class="btn small primary" onclick={() => onaction("polish")}>{t("pdf.polish")}</button>
                  <button class="btn small" onclick={() => onaction("edit")}>{t("pdf.edit")}</button>
                  <button class="btn small" onclick={() => onaction("ask")}>{t("pdf.ask")}</button>
                {:else if menu.file}
                  <span class="label">{t("pdf.elsewhere", { file: menu.file, line: menu.line })}</span>
                  <button class="btn small primary" onclick={() => onopenfile(menu.file, menu.line)}>{t("pdf.openFile")}</button>
                {:else}
                  <span class="label">{t("pdf.noSource")}</span>
                {/if}
                <button class="x" onclick={onclosemenu} aria-label={t("common.close")}>✕</button>
              </div>
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  </div>
</section>

<style>
  .pdf {
    height: 100%;
    display: grid;
    grid-template-rows: auto auto 1fr;
    grid-template-columns: minmax(0, 1fr);
    background: var(--paper-2);
    min-width: 0;
  }
  .bar {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 10px;
    border-bottom: 1px solid var(--rule);
    background: var(--chrome);
    min-width: 0;
    flex-wrap: wrap;
  }
  .langs {
    display: inline-flex;
    padding: 2px;
    border: 1px solid var(--rule);
    border-radius: 5px;
    background: var(--paper);
  }
  .lang {
    border: 0;
    background: transparent;
    padding: 1px 8px 3px;
    border-radius: 3px;
    font-size: 13px;
    color: var(--muted);
    cursor: pointer;
  }
  .lang.on {
    background: var(--ink);
    color: var(--paper);
  }
  .state {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    border: 0;
    background: transparent;
    font: inherit;
    font-size: 12.5px;
    color: var(--muted);
    cursor: pointer;
    padding: 2px 4px;
    white-space: nowrap;
  }
  .state.busy {
    color: var(--accent);
    cursor: default;
  }
  .state.bad {
    color: var(--error);
  }
  .count {
    padding: 0 6px;
    border-radius: 8px;
    font-size: 11.5px;
  }
  .count.err {
    background: var(--seal-wash);
    color: var(--error);
  }
  .count.warn {
    background: var(--paper-2);
    color: var(--ink-2);
    border: 1px solid var(--rule);
  }
  .spinner {
    width: 10px;
    height: 10px;
    border: 1.5px solid var(--accent-soft);
    border-top-color: var(--accent);
    border-radius: 50%;
    animation: spin 800ms linear infinite;
  }
  .pt-pdf-pill {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 1px 8px 2px;
    border-radius: 10px;
    border: 1px solid var(--accent-soft);
    background: var(--accent-wash);
    color: var(--accent);
    font-size: 12px;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .pt-pdf-pill.paused {
    border-color: var(--seal);
    background: var(--seal-wash);
    color: var(--seal);
  }
  .pt-pause-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: currentColor;
  }
  .spacer {
    flex: 1;
  }
  .icon,
  .zoom {
    height: 24px;
    min-width: 24px;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--ink-2);
    font: inherit;
    font-size: 14px;
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }
  .zoom {
    font-family: var(--font-mono);
    font-size: 11.5px;
    min-width: 44px;
    color: var(--muted);
  }
  .zoom.on {
    color: var(--accent);
  }
  .icon:hover:not(:disabled),
  .zoom:hover:not(:disabled) {
    background: var(--accent-wash);
    color: var(--accent);
  }
  .icon:disabled,
  .zoom:disabled {
    opacity: 0.35;
    cursor: default;
  }
  svg {
    width: 15px;
    height: 15px;
    fill: none;
    stroke: currentColor;
    stroke-width: 1.3;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .problems {
    max-height: 30vh;
    overflow-y: auto;
    padding: 6px 12px 8px;
    border-bottom: 1px solid var(--rule);
    background: var(--paper);
    font-size: 12.5px;
  }
  .problems-bar {
    position: sticky;
    top: -6px;
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 14px;
    margin: -6px -12px 2px;
    padding: 4px 12px;
    background: var(--paper);
  }
  .diagnose-btn {
    height: 22px;
    padding: 0 9px 1px;
    font-size: 12px;
  }
  .problems ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .issue {
    display: flex;
    align-items: baseline;
    gap: 7px;
    width: 100%;
    border: 0;
    background: transparent;
    padding: 2px 0;
    text-align: left;
    font: inherit;
    font-size: 12.5px;
    color: var(--ink-2);
    cursor: pointer;
  }
  .issue:hover .text {
    color: var(--accent);
  }
  .issue .text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: 11.5px;
  }
  .dot {
    flex: none;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--faint);
    transform: translateY(-1px);
  }
  .issue[data-severity="error"] .dot {
    background: var(--error);
  }
  .issue[data-severity="warning"] .dot {
    background: var(--seal);
  }
  .note {
    margin: 2px 0 4px;
    color: var(--muted);
    font-style: italic;
  }
  .link {
    border: 0;
    background: transparent;
    padding: 0;
    color: var(--accent);
    font: inherit;
    font-size: 12px;
    cursor: pointer;
  }
  .output {
    max-height: 200px;
    overflow: auto;
    margin: 4px 0 0;
    padding: 6px 8px;
    background: var(--paper-2);
    border-radius: 4px;
    font-family: var(--font-mono);
    font-size: 11px;
    white-space: pre-wrap;
    user-select: text;
    -webkit-user-select: text;
  }
  .scroller {
    overflow: auto;
    min-height: 0;
    position: relative;
  }
  .pages {
    display: grid;
    justify-items: center;
    gap: 14px;
    padding: 16px 18px 40vh;
    width: fit-content;
    min-width: 100%;
    transform-origin: 0 0;
  }
  .page {
    position: relative;
    background: white;
    box-shadow:
      0 1px 2px rgba(0, 0, 0, 0.12),
      0 8px 24px -12px rgba(0, 0, 0, 0.35);
    --user-unit: 1;
    --total-scale-factor: calc(var(--scale-factor) * var(--user-unit));
    --scale-round-x: 1px;
    --scale-round-y: 1px;
    cursor: text;
  }
  .page :global(canvas) {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    display: block;
  }
  .mark {
    position: absolute;
    z-index: 3;
    border-radius: 3px;
    background: rgba(255, 196, 0, 0.28);
    box-shadow: 0 0 0 1.5px rgba(214, 150, 0, 0.55);
    pointer-events: none;
    animation: pulse 4s var(--ease) both;
  }
  .pdf-menu {
    position: absolute;
    z-index: 4;
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 6px 6px 10px;
    border: 1px solid var(--rule-strong);
    border-radius: 6px;
    background: var(--paper);
    box-shadow: 0 10px 28px -12px rgba(0, 0, 0, 0.45);
    cursor: default;
    white-space: nowrap;
    animation: rise 140ms var(--ease);
  }
  .pdf-menu .label {
    font-size: 12.5px;
    color: var(--muted);
    margin-right: 2px;
  }
  .pdf-menu .x {
    border: 0;
    background: transparent;
    color: var(--faint);
    cursor: pointer;
    font-size: 11px;
  }
  .empty {
    padding: 14vh 36px 0;
    color: var(--muted);
    font-size: 14px;
    max-width: 520px;
  }
  .empty .title {
    font-size: 16px;
    color: var(--ink-2);
    font-weight: 600;
  }
  .error {
    color: var(--error);
    white-space: pre-wrap;
  }
  /* pdf.js text layer: transparent text over the canvas, for clicks and selection. */
  .page :global(.textLayer) {
    position: absolute;
    text-align: initial;
    inset: 0;
    overflow: clip;
    opacity: 1;
    line-height: 1;
    letter-spacing: normal;
    word-spacing: normal;
    text-size-adjust: none;
    -webkit-text-size-adjust: none;
    forced-color-adjust: none;
    transform-origin: 0 0;
    caret-color: transparent;
    z-index: 2;
    --min-font-size: 1;
    --text-scale-factor: calc(var(--total-scale-factor) * var(--min-font-size));
    --min-font-size-inv: calc(1 / var(--min-font-size));
  }
  .page :global(.textLayer :is(span, br)) {
    color: transparent;
    position: absolute;
    white-space: pre;
    cursor: pointer;
    transform-origin: 0% 0%;
    user-select: text;
    -webkit-user-select: text;
  }
  .page :global(.textLayer > :not(.markedContent)),
  .page :global(.textLayer .markedContent span:not(.markedContent)) {
    z-index: 1;
    --font-height: 0;
    font-size: calc(var(--text-scale-factor) * var(--font-height));
    --scale-x: 1;
    --rotate: 0deg;
    transform: rotate(var(--rotate)) scaleX(var(--scale-x)) scale(var(--min-font-size-inv));
  }
  .page :global(.textLayer .markedContent) {
    display: contents;
  }
  .page :global(.textLayer span:hover) {
    background: rgba(40, 90, 200, 0.08);
  }
  .page :global(.textLayer ::selection) {
    background: rgba(40, 90, 200, 0.25);
    color: transparent;
  }
  .page :global(.textLayer .endOfContent) {
    display: block;
    position: absolute;
    inset: 100% 0 0;
    z-index: 0;
    cursor: default;
    user-select: none;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  @keyframes pulse {
    0% {
      opacity: 0;
    }
    8% {
      opacity: 1;
    }
    80% {
      opacity: 1;
    }
    100% {
      opacity: 0;
    }
  }
  @keyframes rise {
    from {
      opacity: 0;
      transform: translateY(3px);
    }
  }
  .menu-host {
    position: relative;
    display: flex;
  }
  .menu {
    position: absolute;
    top: calc(100% + 4px);
    right: 0;
    z-index: 30;
    display: flex;
    flex-direction: column;
    width: 280px;
    padding: 4px;
    background: var(--paper);
    border: 1px solid var(--rule-strong);
    border-radius: 6px;
    box-shadow: 0 8px 24px rgb(0 0 0 / 0.14);
  }
  .menu button {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 2px;
    padding: 7px 10px;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--ink);
    text-align: left;
    cursor: pointer;
  }
  .menu button:hover {
    background: var(--accent-wash);
  }
  .menu .item {
    font-size: 13.5px;
  }
  .menu .hint {
    font-size: 12px;
    line-height: 1.4;
    color: var(--muted);
  }
</style>
