<script lang="ts">
  import { t } from "../i18n.svelte";

  interface Props {
    panel: HTMLElement | undefined;
    vertical?: boolean;
    value: number;
    min: number;
    max: number;
    reset: number;
    onchange: (value: number) => void;
  }

  let { panel, vertical = false, value, min, max, reset, onchange }: Props = $props();
  let dragging = $state(false);
  const label = $derived(t(vertical ? "sidebar.resize" : "sidebar.divide"));

  function set(n: number): void {
    onchange(Math.max(min, Math.min(n, max)));
  }

  function down(event: PointerEvent): void {
    if (!panel || event.button !== 0) return;
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    dragging = true;
    event.preventDefault();
  }

  function move(event: PointerEvent): void {
    if (!dragging || !panel) return;
    const rect = panel.getBoundingClientRect();
    set(vertical ? Math.round(event.clientX - rect.left) : ((event.clientY - rect.top) / rect.height) * 100);
  }

  function key(event: KeyboardEvent): void {
    const step = (vertical ? 8 : 2) * (event.shiftKey ? 5 : 1);
    if (event.key === (vertical ? "ArrowLeft" : "ArrowUp")) set(value - step);
    else if (event.key === (vertical ? "ArrowRight" : "ArrowDown")) set(value + step);
    else return;
    event.preventDefault();
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div
  role="separator" tabindex="0" class:vertical class:dragging
  aria-orientation={vertical ? "vertical" : "horizontal"}
  aria-label={label} title={label}
  aria-valuenow={Math.round(value)} aria-valuemin={min} aria-valuemax={max}
  onpointerdown={down} onpointermove={move} onlostpointercapture={() => (dragging = false)}
  onkeydown={key} ondblclick={() => set(reset)}
></div>

<style>
  div {
    position: relative;
    flex: none;
    height: 9px;
    margin: -4px 0;
    z-index: 5;
    cursor: row-resize;
    touch-action: none;
    outline: none;
  }
  .vertical {
    height: auto;
    width: 9px;
    margin: 0 -4px;
    cursor: col-resize;
  }
  div::before {
    content: "";
    position: absolute;
    inset: 4px 0;
    background: var(--rule-strong);
  }
  .vertical::before { inset: 0 4px; }
  div:hover::before, div:focus-visible::before, .dragging::before {
    background: var(--seal);
    box-shadow: 0 0 0 1px var(--seal-wash);
  }
</style>
