<script lang="ts">
  import { untrack } from "svelte";
  import type { PDFDocumentProxy, RenderTask } from "pdfjs-dist/legacy/build/pdf.mjs";
  import { cut, fitScale, MAX_ZOOM, MIN_ZOOM, pixelRatio, type Exhibit } from "../exhibit";
  import { t } from "../i18n.svelte";
  import { errorMessage, exhibitIpc } from "../ipc";
  import { openPdf } from "../pdf";

  interface Props {
    exhibit: Exhibit;
    /** 1: fitted to the room there is. */
    zoom: number;
  }
  let { exhibit, zoom = $bindable() }: Props = $props();

  interface Item {
    key: string;
    name: string;
    /** Size at scale 1 (CSS pixels), and the largest scale it is fitted at. */
    width: number;
    height: number;
    most: number;
    url?: string;
    pdf?: { doc: PDFDocumentProxy; page: number; left: number; top: number };
  }

  /** CSS pixels per PDF point. */
  const POINT = 96 / 72;
  const PAD = 12;

  let items = $state.raw<Item[]>([]);
  let failed = $state("");
  let loading = $state(true);
  /** A PDF shown whole: its pages, one at a time. */
  let whole = $state.raw<{ doc: PDFDocumentProxy; pages: number } | null>(null);
  let page = $state(1);
  let roomWidth = $state(0);
  let roomHeight = $state(0);
  let host = $state<HTMLElement>();
  let docs: PDFDocumentProxy[] = [];

  const scale = $derived(fitScale(items, { width: roomWidth - 2 * PAD, height: roomHeight - 2 * PAD }) * zoom);

  async function dataUrl(bytes: ArrayBuffer, mime: string): Promise<string> {
    return new Promise((done, failed) => {
      const reader = new FileReader();
      reader.onload = () => done(String(reader.result));
      reader.onerror = () => failed(reader.error);
      reader.readAsDataURL(new Blob([bytes], { type: mime }));
    });
  }

  async function pageItem(doc: PDFDocumentProxy, number: number, key: string, name: string): Promise<Item> {
    const view = (await doc.getPage(number)).getViewport({ scale: 1 });
    return { key, name, width: view.width * POINT, height: view.height * POINT, most: 3, pdf: { doc, page: number, left: 0, top: 0 } };
  }

  async function load(shown: Exhibit, current: () => boolean): Promise<void> {
    const opened: PDFDocumentProxy[] = [];
    const next: Item[] = [];
    let pages: typeof whole = null;
    try {
      for (const [i, part] of shown.parts.entries()) {
        const bytes = await exhibitIpc.data(shown.id, i);
        if (part.mime !== "application/pdf") {
          const url = await dataUrl(bytes, part.mime);
          const image = new Image();
          image.src = url;
          await image.decode();
          // A drawing without a size of its own gets the usual one.
          const width = image.naturalWidth || 300;
          const height = image.naturalHeight || 150;
          next.push({ key: `${shown.id}/${i}`, name: part.name, width, height, most: part.mime === "image/svg+xml" ? 3 : 1.5, url });
          continue;
        }
        const doc = await openPdf(bytes);
        opened.push(doc);
        for (const [n, box] of part.boxes.entries()) {
          if (box.page > doc.numPages) continue;
          const view = (await doc.getPage(box.page)).getViewport({ scale: 1 });
          const area = cut(box, view.width, view.height);
          next.push({
            key: `${shown.id}/${i}/${n}`,
            name: part.name,
            width: area.width * POINT,
            height: area.height * POINT,
            most: 2.5,
            pdf: { doc, page: box.page, left: area.left, top: area.top },
          });
        }
        if (part.boxes.length === 0) {
          next.push(await pageItem(doc, 1, `${shown.id}/${i}`, part.name));
          if (shown.parts.length === 1 && doc.numPages > 1) pages = { doc, pages: doc.numPages };
        }
      }
      if (!current()) throw new Error("superseded");
    } catch (err) {
      for (const doc of opened) void doc.loadingTask.destroy();
      if (current()) {
        failed = errorMessage(err);
        items = [];
        whole = null;
        loading = false;
      }
      return;
    }
    const before = docs;
    docs = opened;
    failed = "";
    page = 1;
    whole = pages;
    items = next;
    loading = false;
    host?.scrollTo(0, 0);
    for (const doc of before) void doc.loadingTask.destroy();
  }

  $effect(() => {
    const shown = exhibit;
    let current = true;
    untrack(() => {
      loading = true;
      void load(shown, () => current);
    });
    return () => (current = false);
  });
  $effect(() => () => {
    for (const doc of docs) void doc.loadingTask.destroy();
    docs = [];
  });

  async function turn(by: number): Promise<void> {
    const from = whole;
    if (!from) return;
    const to = Math.min(from.pages, Math.max(1, page + by));
    if (to === page) return;
    page = to;
    const item = await pageItem(from.doc, to, `${exhibit.id}/p${to}`, exhibit.title).catch(() => null);
    if (!item || whole !== from || page !== to) return;
    items = [item];
    host?.scrollTo(0, 0);
  }

  /** Draw one place of a PDF, again when its size changes. */
  function draw(canvas: HTMLCanvasElement, given: { item: Item; scale: number }) {
    let task: RenderTask | null = null;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let drawn = 0;
    let gone = false;
    async function render({ item, scale }: { item: Item; scale: number }): Promise<void> {
      const pdf = item.pdf;
      if (!pdf || scale <= 0) return;
      const [width, height] = [item.width * scale, item.height * scale];
      const pixels = scale * pixelRatio(width, height, window.devicePixelRatio || 1);
      if (Math.abs(pixels - drawn) < 0.001) return;
      drawn = pixels;
      task?.cancel();
      try {
        const page = await pdf.doc.getPage(pdf.page);
        if (gone || drawn !== pixels) return;
        const by = pixels * POINT;
        // Drawn aside, so that the picture on show stays until it is done.
        const next = document.createElement("canvas");
        next.width = Math.max(1, Math.round(item.width * pixels));
        next.height = Math.max(1, Math.round(item.height * pixels));
        const paper = next.getContext("2d");
        if (!paper) return;
        paper.fillStyle = "#fff";
        paper.fillRect(0, 0, next.width, next.height);
        const viewport = page.getViewport({ scale: by, offsetX: -pdf.left * by, offsetY: -pdf.top * by });
        const mine = (task = page.render({ canvasContext: paper, viewport, canvas: next }));
        await mine.promise;
        if (gone || drawn !== pixels) return;
        canvas.width = next.width;
        canvas.height = next.height;
        canvas.getContext("2d")?.drawImage(next, 0, 0);
      } catch (err) {
        if (!gone && (err as Error)?.name !== "RenderingCancelledException") failed = errorMessage(err);
      }
    }
    void render(given);
    return {
      update(next: { item: Item; scale: number }) {
        clearTimeout(timer);
        timer = setTimeout(() => void render(next), 60);
      },
      destroy() {
        gone = true;
        clearTimeout(timer);
        task?.cancel();
      },
    };
  }

  /** Zoom around the pointer (⌘ or Ctrl with the wheel, or a pinch). */
  function wheel(event: WheelEvent): void {
    if (!event.ctrlKey && !event.metaKey) return;
    event.preventDefault();
    if (!host) return;
    const before = zoom;
    const next = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, before * Math.exp(-event.deltaY / 200)));
    if (next === before) return;
    const box = host.getBoundingClientRect();
    const [x, y] = [event.clientX - box.left, event.clientY - box.top];
    const [left, top] = [host.scrollLeft + x, host.scrollTop + y];
    zoom = next;
    requestAnimationFrame(() => host?.scrollTo((left * next) / before - x, (top * next) / before - y));
  }

  function zoomable(node: HTMLElement) {
    node.addEventListener("wheel", wheel, { passive: false });
    return { destroy: () => node.removeEventListener("wheel", wheel) };
  }
</script>

<div class="exhibit" bind:clientWidth={roomWidth} bind:clientHeight={roomHeight}>
  <div class="scroll" bind:this={host} use:zoomable>
    <div class="items">
      {#if failed}
        <p class="failed">{failed}</p>
      {:else if scale > 0}
        {#each items as item (item.key)}
          <figure style:width={`${item.width * scale}px`}>
            {#if item.url}
              <img src={item.url} alt={item.name} style:height={`${item.height * scale}px`} />
            {:else}
              <canvas aria-label={item.name} style:height={`${item.height * scale}px`} use:draw={{ item, scale }}></canvas>
            {/if}
          </figure>
        {/each}
      {/if}
    </div>
  </div>
  {#if whole}
    <div class="pager">
      <button onclick={() => turn(-1)} disabled={page <= 1} aria-label={t("exhibit.previous")} title={t("exhibit.previous")}>‹</button>
      <span>{page} / {whole.pages}</span>
      <button onclick={() => turn(1)} disabled={page >= whole.pages} aria-label={t("exhibit.next")} title={t("exhibit.next")}>›</button>
    </div>
  {/if}
  {#if loading && items.length === 0}<span class="busy" aria-hidden="true"></span>{/if}
</div>

<style>
  .exhibit {
    position: relative;
    flex: 1;
    min-height: 0;
    min-width: 0;
  }
  .scroll {
    position: absolute;
    inset: 0;
    overflow: auto;
  }
  /* Centred while it fits, from its start when it does not. */
  .items {
    box-sizing: border-box;
    display: grid;
    gap: 12px;
    width: max-content;
    min-width: 100%;
    min-height: 100%;
    padding: 12px;
    place-content: center;
    justify-items: center;
  }
  figure {
    margin: 0;
    background: #fff;
    box-shadow: 0 0 0 1px var(--rule);
  }
  canvas,
  img {
    display: block;
    width: 100%;
  }
  .failed {
    max-width: 60ch;
    color: var(--error);
  }
  .pager {
    position: absolute;
    bottom: 10px;
    left: 50%;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 3px 8px;
    border: 1px solid var(--rule);
    border-radius: 14px;
    background: var(--paper-2);
    font-size: 12.5px;
    transform: translateX(-50%);
  }
  .pager button {
    border: 0;
    background: none;
    color: inherit;
    cursor: pointer;
    font: inherit;
    font-size: 16px;
    line-height: 1;
  }
  .pager button:disabled {
    cursor: default;
    opacity: 0.35;
  }
  .busy {
    position: absolute;
    top: 50%;
    left: 50%;
    width: 18px;
    height: 18px;
    margin: -9px;
    border: 2px solid var(--rule);
    border-top-color: var(--accent);
    border-radius: 50%;
    animation: turn 0.8s linear infinite;
  }
  @keyframes turn {
    to {
      transform: rotate(1turn);
    }
  }
</style>
