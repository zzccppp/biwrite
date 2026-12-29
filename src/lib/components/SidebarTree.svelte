<script lang="ts">
  import { tick, untrack } from "svelte";
  import { isPicture } from "../exhibit";
  import { ancestors, type FileNode } from "../fileTree";
  import { t } from "../i18n.svelte";
  import type { OutlineEntry } from "../outline";

  type Node = FileNode | OutlineEntry;
  interface Row {
    node: Node;
    level: number;
    parent: number;
    expanded?: boolean;
  }

  interface Props {
    nodes: Node[];
    label: string;
    selected: string | null;
    main?: string;
    hidden?: string[];
    closed: boolean;
    onhide?: (path: string) => void;
    /** `plain`: without the ⌘ or Ctrl key, which shows a picture in its folder. */
    onactivate: (node: Node, plain: boolean) => void;
  }

  let { nodes, label, selected, main, hidden = [], closed, onhide, onactivate }: Props = $props();
  let tree = $state<HTMLDivElement>();
  let focused = $state<string | null>(null);
  // Files start closed. Outline headings start open.
  let toggled = $state.raw(new Set<string>());
  const files = $derived(main !== undefined);

  $effect(() => {
    if (files && selected) {
      const parents = ancestors(selected);
      untrack(() => {
        if (parents.some(path => !toggled.has(path))) toggled = new Set([...toggled, ...parents]);
      });
    }
  });

  const rows = $derived.by(() => {
    const out: Row[] = [];
    function visit(items: Node[], level: number, parent: number): void {
      for (const node of items) {
        const expanded = node.children.length ? toggled.has(node.id) === files : undefined;
        out.push({ node, level, parent, expanded });
        if (expanded) visit(node.children, level + 1, out.length - 1);
      }
    }
    visit(nodes, 1, -1);
    return out;
  });

  function contains(node: Node, id: string): boolean {
    return node.id === id || node.children.some(child => contains(child, id));
  }

  const current = $derived(selected === null ? -1 : rows.findIndex(({ node, expanded }) =>
    node.id === selected || (!files && expanded === false && contains(node, selected!))));
  const tab = $derived.by(() => {
    const index = focused === null ? -1 : rows.findIndex(row => row.node.id === focused);
    return index >= 0 ? index : Math.max(0, current);
  });

  function reveal(index: number, focus = false): void {
    const el = tree?.children[index] as HTMLElement | undefined;
    if (!tree || !el) return;
    if (focus) el.focus({ preventScroll: true });
    const top = el.getBoundingClientRect().top - tree.getBoundingClientRect().top;
    const bottom = top + el.offsetHeight - tree.clientHeight;
    if (top < 0) tree.scrollTop += top;
    else if (bottom > 0) tree.scrollTop += bottom;
  }

  // Only a changed selection moves the viewport. A refresh keeps its scroll.
  const activeId = $derived(rows[current]?.node.id);
  $effect(() => {
    if (activeId && tree && !closed) {
      void tick().then(() => reveal(current));
    }
  });

  function toggle(id: string): void {
    const next = new Set(toggled);
    if (!next.delete(id)) next.add(id);
    toggled = next;
  }

  function activate(node: Node, event: MouseEvent | KeyboardEvent): void {
    if (node.kind === "folder") toggle(node.id);
    else onactivate(node, !(event.metaKey || event.ctrlKey));
  }

  function key(event: KeyboardEvent, index: number): void {
    const { node, expanded, parent } = rows[index];
    let target = index;
    switch (event.key) {
      case "ArrowDown": target++; break;
      case "ArrowUp": target--; break;
      case "Home": target = 0; break;
      case "End": target = rows.length - 1; break;
      case "ArrowRight":
        if (expanded) target++;
        else if (expanded === false) toggle(node.id);
        break;
      case "ArrowLeft":
        if (expanded) toggle(node.id);
        else target = parent;
        break;
      case "Enter":
      case " ":
        if (!event.repeat) activate(node, event);
        break;
      case "Delete":
      case "Backspace":
        if (!event.repeat && node.kind === "folder") onhide?.(node.id);
        break;
      default: return;
    }
    event.preventDefault();
    event.stopPropagation();
    if (target !== index && rows[target]) reveal(target, true);
  }

  function tooltip(node: Node): string {
    if ("file" in node) {
      const title = node.description && node.description !== node.title ? node.title + "\n" + node.description : node.title;
      return node.file && node.kind !== "include" ? title + "\n" + node.file : title;
    }
    return node.kind === "file" ? t(isPicture(node.id) ? "sidebar.show" : "sidebar.reveal", { file: node.id }) : node.id;
  }

  const icons = {
    folder: "M1.5 4h5L8 5.5h6.5v7H1.5z",
    file: "M3 1.5h6L13 5v9.5H3zM9 2v3h3.5",
    tex: "M3 1.5h6L13 5v9.5H3zM5.5 7.5h5M8 8v4",
    heading: "M3 4h10M3 8h10M3 12h6",
    include: "M3 3h5M3 3v10h10V8M7 9l6-6M9 3h4v4",
    figure: "M1.5 2.5h13v11h-13zM2 12l4-5 3 3 2-2 3 4M10.5 5.5h.1",
    table: "M1.5 2.5h13v11h-13zM2 6h12M2 10h12M6 6v7",
  };
</script>

<div class="tree" role="tree" aria-label={label} bind:this={tree}>
  {#each rows as { node, level, expanded }, i (node.id)}
    {@const muted = node.kind === "folder" && hidden.includes(node.id)}
    <div
      class="row" class:muted class:asset={node.kind === "file"}
      style:padding-left={"min(55%, " + (6 + (level - 1) * 13) + "px)"}
      role="treeitem" aria-level={level} aria-expanded={expanded} aria-selected={i === current}
      aria-label={node.title} title={tooltip(node)}
      tabindex={tab === i ? 0 : -1}
      onfocus={() => (focused = node.id)}
      onblur={() => (focused = null)}
      onkeydown={event => key(event, i)}
      onclick={event => {
        event.currentTarget.focus({ preventScroll: true });
        if (expanded !== undefined && (event.target as Element).closest(".arrow")) toggle(node.id);
        else activate(node, event);
      }}
    >
      <span class="arrow" class:expanded aria-hidden="true">
        {#if expanded !== undefined}
          <svg viewBox="0 0 16 16"><path d="M6 3l5 5-5 5" /></svg>
        {/if}
      </span>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d={icons[node.kind]} /></svg>
      <span class="text">{node.title}</span>
      {#if node.id === main}
        <span class="main">{t("toolbar.toMain")}</span>
      {:else if node.kind === "folder"}
        {@const action = t(muted ? "sidebar.restore" : "sidebar.hide")}
        <button
          tabindex="-1" title={action} aria-label={action}
          onmousedown={event => event.preventDefault()}
          onclick={event => {
            event.stopPropagation();
            onhide?.(node.id);
          }}
        >
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path d="M1 8q7-10 14 0Q8 18 1 8Z" /><circle cx="8" cy="8" r="2" />
            {#if !muted}<path d="M2 2l12 12" />{/if}
          </svg>
        </button>
      {/if}
    </div>
  {/each}
</div>

<style>
  .tree {
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
    overscroll-behavior: contain;
    padding: 3px 0;
    flex: 1;
  }
  .row {
    display: flex;
    align-items: center;
    height: 25px;
    padding-right: 8px;
    cursor: pointer;
    font-size: 13.5px;
    color: var(--ink-2);
    white-space: nowrap;
  }
  .row.asset { color: var(--muted); }
  .row.muted { color: var(--faint); }
  .row:hover { background: var(--accent-wash); }
  .row[aria-selected="true"] {
    background: var(--selection);
    color: var(--accent);
    box-shadow: inset 2px 0 var(--accent);
  }
  .row:focus-visible { outline-offset: -2px; }
  .arrow {
    width: 16px;
    flex: none;
    display: grid;
    place-items: center;
    align-self: stretch;
  }
  .arrow svg { width: 11px; height: 11px; }
  .arrow.expanded svg { transform: rotate(90deg); }
  svg {
    width: 14px;
    height: 14px;
    flex: none;
    fill: none;
    stroke: currentColor;
    stroke-linecap: round;
    stroke-linejoin: round;
    stroke-width: 1.35;
  }
  .text {
    margin-left: 6px;
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .main {
    color: var(--muted);
    margin-left: 4px;
    font-size: 11px;
  }
  button {
    visibility: hidden;
    border: 0;
    background: transparent;
    color: var(--muted);
    padding: 3px;
    cursor: pointer;
    display: grid;
  }
  .row:hover button, .row:focus-within button { visibility: visible; }
  button:hover { color: var(--accent); }
</style>
