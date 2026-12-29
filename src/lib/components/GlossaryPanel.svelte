<script lang="ts">
  import { modal } from "../modal";
  import { onMount, tick } from "svelte";
  import {
    finishGlossaryClose,
    receiveGlossaryClose,
    type GlossaryChoice,
    type GlossaryQuestion,
  } from "../glossaryClose";
  import { count, parts, t } from "../i18n.svelte";
  import { errorMessage, glossaryIpc } from "../ipc";
  import type { GlossaryEntry } from "../types";

  interface Props {
    onclose: () => void;
  }

  let { onclose }: Props = $props();

  interface Row {
    key: number;
    term: string;
    translation: string;
    keep: boolean;
  }

  let rows = $state<Row[]>([]);
  let saved = $state("[]");
  let filter = $state("");
  let status = $state<string | null>(null);
  let error = $state<string | null>(null);
  let busy = $state(false);
  let loaded = $state(false);
  let confirmClose = $state<"panel" | GlossaryQuestion | null>(null);
  let queued: GlossaryQuestion | null = null;
  const locked = $derived(busy || (confirmClose !== null && confirmClose !== "panel"));
  let list = $state<HTMLElement>();
  let nextKey = 0;

  function toRows(entries: GlossaryEntry[]): Row[] {
    return entries.map((e) => ({
      key: nextKey++,
      term: e.term,
      translation: e.translation ?? "",
      keep: e.translation === null,
    }));
  }

  function toEntries(rs: Row[]): GlossaryEntry[] {
    return rs
      .filter((r) => r.term.trim())
      .map((r) => ({
        term: r.term.trim(),
        translation: r.keep || !r.translation.trim() ? null : r.translation.trim(),
      }));
  }

  /** Rows rendered at once; a filter finds the rest (glossaries can hold 10,000 terms). */
  const MAX_SHOWN = 300;

  const current = $derived(JSON.stringify(toEntries(rows)));
  const dirty = $derived(current !== saved);
  // Report transitions, and the first edit after a provisional discard.
  let reported: boolean | undefined = false;
  $effect(() => {
    const changed = current !== saved;
    if (reported === changed) return;
    reported = changed;
    glossaryIpc.setDirty(changed).catch((err) => {
      reported = undefined;
      error = errorMessage(err);
    });
  });
  const termCount = $derived(toEntries(rows).length);
  const matching = $derived.by(() => {
    const q = filter.trim().toLowerCase();
    if (!q) return rows;
    return rows.filter((r) => r.term.toLowerCase().includes(q) || r.translation.toLowerCase().includes(q));
  });
  const shown = $derived(matching.slice(0, MAX_SHOWN));

  function reset(entries: GlossaryEntry[]): void {
    rows = toRows(entries);
    saved = JSON.stringify(entries);
  }

  async function run(f: () => Promise<void>): Promise<void> {
    if (busy) return;
    busy = true;
    error = null;
    status = null;
    try {
      await f();
    } catch (err) {
      error = errorMessage(err);
    } finally {
      busy = false;
      if (queued) {
        const question = queued;
        queued = null;
        ask(question);
      }
    }
  }

  async function addRow(): Promise<void> {
    filter = "";
    // New rows go first so they are visible however long the list is.
    rows.unshift({ key: nextKey++, term: "", translation: "", keep: false });
    await tick();
    list?.scrollTo({ top: 0 });
    list?.querySelector<HTMLInputElement>("input.term")?.focus();
  }

  function removeRow(key: number): void {
    rows = rows.filter((r) => r.key !== key);
  }

  async function saveRows(): Promise<void> {
    const entries = await glossaryIpc.save(toEntries(rows));
    reported = false;
    reset(entries);
    status = count(entries.length, "glossary.saved.one", "glossary.saved.many");
  }

  function save(): Promise<void> {
    return run(saveRows);
  }

  /** Imported terms replace rows with the same term and are added otherwise; nothing is saved yet. */
  function importCsv(): Promise<void> {
    return run(async () => {
      const imported = await glossaryIpc.importCsv();
      if (!imported) return;
      let added = 0;
      for (const entry of imported) {
        const [row] = toRows([entry]);
        const i = rows.findIndex((r) => r.term.trim().toLowerCase() === entry.term.toLowerCase());
        if (i >= 0) rows[i] = row;
        else {
          rows.push(row);
          added++;
        }
      }
      filter = "";
      status = count(imported.length, "glossary.imported.one", "glossary.imported.many", { added });
    });
  }

  function exportCsv(): Promise<void> {
    return run(async () => {
      const name = await glossaryIpc.exportCsv();
      if (name) status = t("glossary.exported", { name });
    });
  }

  /** Unsaved edits are only ever dropped with the explicit Discard button. */
  function close(): void {
    if (busy || confirmClose) return;
    if (dirty) confirmClose = "panel";
    else onclose();
  }

  function ask(question: GlossaryQuestion): void {
    // A save or CSV import in progress can still change the answer.
    if (busy) queued = question;
    else if (dirty) confirmClose = question;
    else void run(() => glossaryIpc.answerClose(question.id, true));
  }

  function choose(choice: GlossaryChoice): void {
    const request = confirmClose;
    if (!request) return;
    void run(async () => {
      await finishGlossaryClose(request, choice, {
        save: saveRows,
        close: onclose,
        answer: glossaryIpc.answerClose,
      });
      if (choice === "discard" && request !== "panel") reported = undefined;
      if (confirmClose === request) confirmClose = null;
    });
  }

  function onKeydown(e: KeyboardEvent): void {
    if (e.key === "Escape") {
      e.preventDefault();
      if (confirmClose) choose("cancel");
      else close();
    } else if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      if (confirmClose) choose("save");
      else if (dirty) void save();
    }
  }

  onMount(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    // Install the window-specific listener before enabling edits.
    (async () => {
      try {
        const off = await glossaryIpc.onClose((question) => {
          void receiveGlossaryClose(question, glossaryIpc.acknowledgeClose, (received) => {
            if (!disposed) ask(received);
          }).catch((err) => {
            if (!disposed) error = errorMessage(err);
          });
        });
        if (disposed) return off();
        unlisten = off;
        const entries = await glossaryIpc.get();
        if (disposed) return;
        reset(entries);
        loaded = true;
      } catch (err) {
        error = errorMessage(err);
      }
    })();
    return () => {
      disposed = true;
      unlisten?.();
      void glossaryIpc.close();
    };
  });
</script>

<svelte:window onkeydown={onKeydown} />

<div class="scrim" role="presentation" onclick={close}></div>
<div use:modal class="sheet" role="dialog" aria-modal="true" aria-labelledby="glossary-title">
  <header>
    <h2 id="glossary-title" class="smallcaps">{t("glossary.title")}</h2>
    <span class="count"
      >{count(termCount, "glossary.terms.one", "glossary.terms.many")}{dirty ? ` · ${t("glossary.unsaved")}` : ""}</span
    >
    <button class="close" onclick={close} aria-label={t("glossary.close")}>✕</button>
  </header>

  <div class="tools row">
    <input
      class="input filter"
      type="search"
      placeholder={t("glossary.filter")}
      bind:value={filter}
      aria-label={t("glossary.filterLabel")}
    />
    <button class="btn" onclick={addRow} disabled={!loaded || locked}>{t("glossary.add")}</button>
    <span class="spacer"></span>
    <button class="btn" onclick={importCsv} disabled={locked || !loaded}>{t("glossary.import")}</button>
    <button
      class="btn"
      onclick={exportCsv}
      disabled={locked || dirty || !loaded}
      title={dirty ? t("glossary.exportSaveFirst") : t("glossary.exportTitle")}>{t("glossary.export")}</button
    >
  </div>

  <div class="table" bind:this={list}>
    <div class="head smallcaps" aria-hidden="true">
      <span>{t("glossary.colTerm")}</span>
      <span lang="zh-CN" class="zh-head">中文</span>
      <span class="center" title={t("glossary.colKeepTitle")}>{t("glossary.colKeep")}</span>
      <span></span>
    </div>
    {#each shown as row (row.key)}
      <div class="entry">
        <input
          class="input term"
          bind:value={row.term}
          disabled={locked}
          placeholder={t("glossary.termPlaceholder")}
          aria-label={t("glossary.colTerm")}
          spellcheck="false"
        />
        <input
          class="input zh"
          lang="zh-CN"
          bind:value={row.translation}
          disabled={row.keep || locked}
          placeholder={row.keep ? t("glossary.keepPlaceholder") : "译名"}
          aria-label={t("glossary.zhLabel")}
        />
        <input
          class="keep"
          type="checkbox"
          bind:checked={row.keep}
          disabled={locked}
          aria-label={t("glossary.keepLabel", { term: row.term || t("glossary.termPlaceholder") })}
        />
        <button
          class="remove"
          onclick={() => removeRow(row.key)}
          disabled={locked}
          aria-label={t("glossary.removeLabel", { term: row.term || t("glossary.termPlaceholder") })}>✕</button
        >
      </div>
    {:else}
      <p class="empty">
        {#if !loaded && error}
          {t("glossary.loadFailed")}
        {:else if !loaded}
          {t("common.loading")}
        {:else if filter}
          {t("glossary.noMatch", { filter })}
        {:else}
          {#each parts("glossary.empty") as part, i (i)}{#if i % 2}<code>term,translation</code>{:else}{part}{/if}{/each}
        {/if}
      </p>
    {/each}
    {#if matching.length > shown.length}
      <p class="more">{t("glossary.more", { shown: shown.length, total: matching.length })}</p>
    {/if}
  </div>

  <footer>
    {#if confirmClose}
      <p class="warn">
        {error ?? (confirmClose === "panel"
          ? t("glossary.unsavedChanges")
          : t(confirmClose.quit ? "glossary.saveBeforeQuit" : "glossary.saveBeforeClose"))}
      </p>
      <div class="row">
        <button class="btn" disabled={busy} onclick={() => choose("cancel")}
          >{t(confirmClose === "panel" ? "glossary.keepEditing" : "common.cancel")}</button>
        <button class="btn danger" disabled={busy} onclick={() => choose("discard")}>{t("glossary.discard")}</button>
        <button class="btn primary" disabled={busy} onclick={() => choose("save")}
          >{t(confirmClose === "panel" ? "glossary.saveClose" : "common.save")}</button>
      </div>
    {:else}
      <p class="hint" class:error={!!error}>
        {error ?? status ?? t("glossary.hint")}
      </p>
      <div class="row">
        <button class="btn" onclick={close}>{t("common.close")}</button>
        <button class="btn primary" onclick={save} disabled={busy || !dirty}>{t("common.save")}</button>
      </div>
    {/if}
  </footer>
</div>

<style>
  .scrim {
    position: fixed;
    inset: 0;
    background: rgba(20, 18, 14, 0.22);
    z-index: 40;
    animation: fade 160ms var(--ease);
  }
  .sheet {
    position: fixed;
    z-index: 50;
    top: 50%;
    left: 50%;
    transform: translate(-50%, -50%);
    width: min(720px, 94vw);
    height: min(640px, 88vh);
    display: grid;
    grid-template-rows: auto auto 1fr auto;
    background: var(--paper);
    border: 1px solid var(--rule-strong);
    border-radius: 6px;
    box-shadow: 0 24px 60px -28px rgba(0, 0, 0, 0.45);
    animation: rise 200ms var(--ease);
  }
  header {
    display: flex;
    align-items: baseline;
    gap: 12px;
    padding: 10px 16px 8px;
    border-bottom: 1px solid var(--rule);
    background: var(--chrome);
    border-radius: 6px 6px 0 0;
  }
  h2 {
    margin: 0;
    font-size: 17px;
    font-weight: 600;
  }
  .count {
    flex: 1;
    font-size: 13px;
    font-style: italic;
    color: var(--muted);
  }
  .close {
    border: 0;
    background: transparent;
    font-size: 15px;
    color: var(--muted);
    cursor: pointer;
  }
  .tools {
    padding: 10px 16px;
    border-bottom: 1px solid var(--rule);
  }
  .filter {
    width: 200px;
  }
  .spacer {
    flex: 1;
  }
  .table {
    overflow-y: auto;
    padding: 0 16px 8px;
    min-height: 0;
  }
  .head,
  .entry {
    display: grid;
    grid-template-columns: 1fr 1fr 64px 24px;
    gap: 8px;
    align-items: center;
  }
  .head {
    position: sticky;
    top: 0;
    padding: 8px 0 4px;
    background: var(--paper);
    font-size: 13px;
    color: var(--muted);
    z-index: 1;
  }
  .center {
    text-align: center;
    white-space: nowrap;
  }
  .zh-head {
    font-family: var(--font-zh);
    font-variant-caps: normal;
    letter-spacing: 0.1em;
  }
  .entry {
    padding: 3px 0;
  }
  .entry .input {
    padding: 3px 7px;
  }
  .term {
    font-family: var(--font-prose);
  }
  .zh {
    font-family: var(--font-zh);
  }
  .zh:disabled {
    background: var(--paper-2);
    color: var(--faint);
    font-style: italic;
  }
  .keep {
    justify-self: center;
    accent-color: var(--seal);
  }
  .remove {
    border: 0;
    background: transparent;
    color: var(--faint);
    font-size: 12px;
    cursor: pointer;
    border-radius: 3px;
    height: 24px;
  }
  .remove:hover {
    color: var(--error);
    background: var(--seal-wash);
  }
  .more {
    margin: 10px 0 4px;
    font-size: 12.5px;
    font-style: italic;
    color: var(--muted);
    text-align: center;
  }
  .empty {
    margin: 28px 0;
    text-align: center;
    font-style: italic;
    color: var(--muted);
  }
  code {
    font-family: var(--font-mono);
    font-size: 12.5px;
    font-style: normal;
  }
  footer {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 16px;
    border-top: 1px solid var(--rule);
  }
  footer p {
    flex: 1;
    margin: 0;
    font-size: 12.5px;
  }
  .hint {
    font-style: italic;
    color: var(--faint);
  }
  .hint.error,
  .warn {
    font-style: normal;
    color: var(--error);
  }
  @keyframes rise {
    from {
      opacity: 0;
      transform: translate(-50%, calc(-50% + 10px));
    }
  }
  @keyframes fade {
    from {
      opacity: 0;
    }
  }
</style>
