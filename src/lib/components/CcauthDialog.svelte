<script lang="ts">
  import { onMount } from "svelte";
  import { t } from "../i18n.svelte";
  import { ccauth, settingsIpc, type CcOutcome, type CcScan } from "../ipc";
  import type { SettingsView } from "../types";

  let { onchange, onclose }: { onchange: (view: SettingsView) => void; onclose: () => void } = $props();
  let dialog: HTMLDialogElement;
  let data = $state<CcScan>();
  let selected = $state<number[]>([]);
  let busy = $state(false);
  let closed = false;
  let error = $state<"failed" | "stale" | "limit" | "rollback">();
  /** Rows ccauth found available come first, the others are folded below them. */
  const ready = $derived(data?.rows.filter((r) => r.status === "available" || r.imported) ?? []);
  const others = $derived(data?.rows.filter((r) => !ready.includes(r)) ?? []);
  let unfolded = $state(false);

  async function scan(file = false) {
    busy = true;
    error = undefined;
    try {
      const result = await ccauth.scan(file);
      if (result) {
        if (closed) return void ccauth.cancel(result.token);
        data = result;
        selected = result.rows.filter((r) => r.status === "available" && !r.imported).map((r) => r.id);
      }
    } catch { error = "failed"; }
    finally { busy = false; }
  }

  function update({ id, status }: CcOutcome) {
    const row = data?.rows[id];
    if (row && !row.imported) {
      row.status = status;
      row.imported = status === "imported";
    }
  }

  async function submit(ids: number[]) {
    if (!data || busy) return;
    busy = true;
    error = undefined;
    try {
      const results = await ccauth.import(data.token, ids);
      results.forEach(update);
      selected = selected.filter((id) => !ids.includes(id));
      if (results.some((r) => r.status === "imported")) onchange(await settingsIpc.get());
    } catch (e) {
      error = e === "stale" || e === "limit" || e === "rollback" ? e : "failed";
    } finally { busy = false; }
  }

  onMount(() => {
    const opener = document.activeElement;
    dialog.showModal();
    void scan();
    return () => {
      closed = true;
      if (data) void ccauth.cancel(data.token);
      dialog.close();
      if (opener instanceof HTMLElement) opener.focus();
    };
  });
</script>

{#snippet line(row: CcScan["rows"][number])}
  <label>
    <input type="checkbox" value={row.id} bind:group={selected} disabled={busy || row.imported || !["available", "unknown", "unavailable"].includes(row.status)} />
    <span>{row.site} {row.keyTail ? `…${row.keyTail}` : ""}<small>{row.host}</small></span>
    <span>{row.model}<small>{row.kind}</small></span>
    <span>{row.imported ? t("cc.imported") : t(`cc.${row.status}`)}</span>
  </label>
{/snippet}

<dialog bind:this={dialog} aria-labelledby="cc-title" oncancel={(e) => { e.preventDefault(); onclose(); }}>
  <header>
    <strong id="cc-title">{t("cc.open")}</strong>
    {#if data?.found}<button class="link" onclick={() => ccauth.link("repo")}>{t("cc.short")}</button>{/if}
  </header>
  {#if data?.rows.length}
    <div class="list" aria-live="polite">
      {#each ready as r (r.id)}{@render line(r)}{/each}
      {#if !ready.length}
        {#each others as r (r.id)}{@render line(r)}{/each}
      {:else if others.length}
        <details bind:open={unfolded}>
          <summary>{t("cc.others", { n: others.length })}</summary>
          {#if unfolded}{#each others as r (r.id)}{@render line(r)}{/each}{/if}
        </details>
      {/if}
    </div>
  {:else if data}
    <p>{t(!data.found ? "cc.none" : data.skipped ? "cc.nothing" : "cc.empty")}</p>
    {#if !data.found}<button class="link" onclick={() => ccauth.link("repo")}>{t("cc.repo")}</button>{/if}
  {:else if busy}<p>{t("common.loading")}</p>{/if}
  {#if data?.skipped}<small>{t("cc.skipped", { n: data.skipped })}</small>{/if}
  {#if error}<p role="alert">{t(`cc.${error}`)}</p>{/if}
  <footer>
    {#if data && !data.found}<button class="btn primary" onclick={() => ccauth.link("download")}>{t("cc.download")}</button>{/if}
    <button class="btn" disabled={busy} onclick={() => scan(true)}>{t("cc.export")}</button>
    <button class="btn" disabled={busy} onclick={() => scan()}>{t("cc.scan")}</button>
    {#if data?.rows.length}<button class="btn primary" disabled={busy || !selected.length || error === "stale"} onclick={() => submit(selected)}>{t("cc.import", { n: selected.length })}</button>{/if}
    <button class="btn" onclick={onclose}>{t(busy && data ? "common.cancel" : "common.close")}</button>
  </footer>
</dialog>

<style>
  dialog { width: min(660px, 92vw); max-height: 86vh; box-sizing: border-box; border: 1px solid var(--rule); border-radius: 8px; padding: 18px; color: var(--ink); background: var(--paper); font: 13px var(--font-ui); }
  dialog[open] { display: flex; flex-direction: column; gap: 14px; }
  dialog::backdrop { background: color-mix(in srgb, var(--ink) 26%, transparent); }
  header, footer { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }
  footer { justify-content: flex-end; }
  .list { overflow: auto; }
  label { display: grid; grid-template-columns: auto 1fr 1fr 1fr; gap: 8px; align-items: center; padding: 9px 0; border-bottom: 1px solid var(--rule); overflow-wrap: anywhere; }
  summary { padding: 9px 0; color: var(--muted); cursor: pointer; }
  input { accent-color: var(--accent); }
  small { display: block; color: var(--muted); }
  .link { align-self: flex-start; border: 0; background: none; color: var(--accent); font: inherit; text-decoration: underline; padding: 0; cursor: pointer; }
  p { margin: 0; line-height: 1.6; }
  [role="alert"] { color: var(--error); }
  @media (max-width: 500px) { label { grid-template-columns: auto 1fr 1fr; } label span:last-child { grid-column: 2 / -1; } }
</style>
