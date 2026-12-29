<script lang="ts">
  import { MAX_ZOOM, MIN_ZOOM, type Exhibit } from "../exhibit";
  import { t } from "../i18n.svelte";
  import { exhibitIpc } from "../ipc";
  import ExhibitView from "./ExhibitView.svelte";

  interface Props {
    exhibit: Exhibit;
    /** In a window of its own, else over the right pane. */
    own: boolean;
    /** Out of the document's window into one of its own, or back. */
    onmove: () => void;
    onclose?: () => void;
    onpin?: (on: boolean) => void;
    onerror: (error: unknown) => void;
  }
  let { exhibit, own, onmove, onclose, onpin, onerror }: Props = $props();

  let zoom = $state(1);
  const STEP = 1.25;
  // Another picture starts fitted.
  $effect(() => {
    void exhibit.id;
    zoom = 1;
  });

  function setZoom(next: number): void {
    zoom = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, next));
  }

  const file = $derived(exhibit.parts.length > 0 && exhibit.parts.every((p) => p.boxes.length === 0));

  export function key(event: KeyboardEvent): void {
    if (!(event.metaKey || event.ctrlKey) || event.altKey) return;
    if (event.key === "=" || event.key === "+") setZoom(zoom * STEP);
    else if (event.key === "-") setZoom(zoom / STEP);
    else if (event.key === "0") setZoom(1);
    else return;
    event.preventDefault();
    event.stopPropagation();
  }
</script>

<div class="bar">
  <span class="title" title={exhibit.title}>{exhibit.title}</span>
  <button onclick={() => setZoom(zoom / STEP)} title={t("pdf.zoomOut")} aria-label={t("pdf.zoomOut")}>−</button>
  <button class="percent" onclick={() => setZoom(1)} title={t("exhibit.fit")}>{Math.round(zoom * 100)}%</button>
  <button onclick={() => setZoom(zoom * STEP)} title={t("pdf.zoomIn")} aria-label={t("pdf.zoomIn")}>+</button>
  {#if file}
    <button
      class="reveal"
      onclick={() => exhibitIpc.reveal(exhibit.id, 0).catch(onerror)}
      title={t("sidebar.reveal", { file: exhibit.parts[0].name })}
      aria-label={t("sidebar.reveal", { file: exhibit.parts[0].name })}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M1.5 4h5L8 5.5h6.5v7H1.5z" /></svg>
    </button>
  {/if}
  {#if onpin}
    <button class="pin" class:on={exhibit.pinned} aria-pressed={exhibit.pinned} onclick={() => onpin(!exhibit.pinned)} title={t("exhibit.pin")} aria-label={t("exhibit.pin")}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M5.5 2h5M6.5 2v4.5L4.5 9h7l-2-2.5V2M8 9v5" /></svg>
    </button>
  {/if}
  <button class="move" onclick={onmove} title={t(own ? "exhibit.dock" : "exhibit.pop")} aria-label={t(own ? "exhibit.dock" : "exhibit.pop")}>
    {#if own}
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M1.5 2.5h13v11h-13zM8.5 2.5v11" /></svg>
    {:else}
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M12.5 9v4.5h-10v-10H7M9.5 2.5h4v4M13.5 2.5 7.5 8.5" /></svg>
    {/if}
  </button>
  {#if onclose}
    <button class="close" onclick={onclose} title={t("common.close")} aria-label={t("common.close")}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="m4 4 8 8M12 4l-8 8" /></svg>
    </button>
  {/if}
</div>
<ExhibitView {exhibit} bind:zoom />

<style>
  .bar {
    display: flex;
    align-items: center;
    gap: 2px;
    min-width: 0;
    padding: 5px 8px 5px 12px;
    border-bottom: 1px solid var(--rule);
    background: var(--chrome);
  }
  .title {
    flex: 1;
    min-width: 0;
    margin-right: 6px;
    overflow: hidden;
    font-size: 13px;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  button {
    display: inline-flex;
    flex: none;
    align-items: center;
    justify-content: center;
    min-width: 26px;
    height: 26px;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--ink-2);
    cursor: pointer;
    font: inherit;
    font-size: 14px;
  }
  button:hover,
  button.on {
    background: var(--accent-wash);
    color: var(--accent);
  }
  .percent {
    min-width: 46px;
    color: var(--muted);
    font-family: var(--font-mono);
    font-size: 11.5px;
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
</style>
