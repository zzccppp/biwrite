<script lang="ts">
  import { onMount } from "svelte";
  import { t } from "../i18n.svelte";
  import { errorMessage, settingsIpc } from "../ipc";
  import type { Direction, PromptView } from "../types";

  let direction = $state<Direction>("en-zh");
  const blank = () => ({ prompt: null as PromptView | null, text: "", status: null as string | null, busy: false });
  const drafts = $state({ "en-zh": blank(), "zh-en": blank() });

  async function load(d: Direction): Promise<void> {
    direction = d;
    const draft = drafts[d];
    if (draft.busy) return;
    draft.status = null;
    // What was typed for it stays.
    if (draft.prompt) return;
    draft.busy = true;
    try {
      draft.prompt = await settingsIpc.getPrompt(d);
      draft.text = draft.prompt.text;
    } catch (err) {
      draft.status = errorMessage(err);
    } finally {
      draft.busy = false;
    }
  }

  async function save(reset = false): Promise<void> {
    const draft = drafts[direction];
    if (!draft.prompt || draft.busy) return;
    const submitted = draft.text;
    draft.busy = true;
    draft.status = null;
    try {
      draft.prompt = await settingsIpc.savePrompt(direction, reset ? "" : submitted);
      if (draft.text === submitted) {
        draft.text = draft.prompt.text;
        draft.status = reset ? t("prompt.restored") : t("prompt.saved");
      }
    } catch (err) {
      draft.status = errorMessage(err);
    } finally {
      draft.busy = false;
    }
  }

  onMount(() => void load("en-zh"));
</script>

<div class="tabs" role="tablist">
  {#each [["en-zh", "EN → 中"], ["zh-en", "中 → EN"]] as [d, label] (d)}
    <button
      class="tab"
      class:on={direction === d}
      role="tab"
      aria-selected={direction === d}
      onclick={() => load(d as Direction)}>{label}</button
    >
  {/each}
</div>

<textarea class="textarea" rows="7" disabled={!drafts[direction].prompt} bind:value={drafts[direction].text} spellcheck="false"></textarea>
<div class="row actions">
  <button class="btn primary" onclick={() => save()} disabled={drafts[direction].busy || !drafts[direction].prompt || drafts[direction].text === drafts[direction].prompt?.text}>
    {t("common.save")}
  </button>
  <button class="btn" onclick={() => save(true)} disabled={drafts[direction].busy || !drafts[direction].prompt || drafts[direction].prompt?.isDefault}>{t("common.default")}</button>
  <span class="spacer"></span>
  <button class="btn" onclick={() => settingsIpc.revealPrompts().catch((e) => (drafts[direction].status = errorMessage(e)))}>
    {t("prompt.reveal")}
  </button>
</div>
<p class="hint">
  {drafts[direction].status ?? t("prompt.hint")}
</p>

<style>
  .tabs {
    display: flex;
    gap: 4px;
    margin-bottom: 8px;
  }
  .tab {
    border: 0;
    background: transparent;
    padding: 2px 10px 4px;
    border-bottom: 2px solid transparent;
    font: inherit;
    font-size: 13.5px;
    color: var(--muted);
    cursor: pointer;
  }
  .tab.on {
    color: var(--ink);
    border-bottom-color: var(--seal);
  }
  .actions {
    margin: 8px 0 4px;
  }
  .spacer {
    flex: 1;
  }
  .hint {
    margin: 4px 0 0;
    font-size: 12px;
    font-style: italic;
    color: var(--faint);
  }
</style>
