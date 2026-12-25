<script lang="ts">
  import { count, t } from "../i18n.svelte";
  import type { Session } from "../session.svelte";
  import type { ProjectTranslateView } from "../types";
  import type { WordCount } from "../wordCount";

  interface Props {
    session: Session;
    /** Mode-aware word count of the active editor document. */
    wordCount: WordCount;
    /** Word count of the current editor selection, or null when collapsed. */
    selectionCount: WordCount | null;
    /** Squeezes running in the background ("Squeezing 1/6"), and the
     * providers they squeeze. */
    squeezing: { text: string; title: string } | null;
    /** Active whole-paper translation state for the current project. */
    projectTranslate?: ProjectTranslateView | null;
    onopenprojectfile?: (file: string) => void;
    /** Active provider, e.g. "DeepSeek · deepseek-chat". */
    provider: string;
    /** A newer release, found at startup. */
    update: string | null;
    onupdate: () => void;
    ondismisserror: () => void;
  }

  let {
    session,
    wordCount,
    selectionCount,
    squeezing,
    projectTranslate = null,
    onopenprojectfile,
    provider,
    update,
    onupdate,
    ondismisserror,
  }: Props = $props();

  let wcOpen = $state(false);
  let wcHost = $state<HTMLElement>();

  $effect(() => {
    if (!wcOpen) return;
    const click = (e: MouseEvent) => {
      if (wcHost && !wcHost.contains(e.target as Node)) wcOpen = false;
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") wcOpen = false;
    };
    window.addEventListener("mousedown", click, true);
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("mousedown", click, true);
      window.removeEventListener("keydown", key, true);
    };
  });

  function compact(n: number): string {
    if (n < 1000) return String(n);
    if (n < 1_000_000) return `${(n / 1000).toFixed(n < 10_000 ? 1 : 0)}k`;
    return `${(n / 1_000_000).toFixed(1)}M`;
  }

  function fmt(n: number): string {
    return n.toLocaleString("en-US");
  }

  const eol = $derived(session.lineEnding.toUpperCase());
  const c = $derived(session.counts);
  const wcScope = $derived(
    session.mode === "latex"
      ? t("status.wc.scope.latex")
      : session.mode === "markdown"
        ? t("status.wc.scope.markdown")
        : t("status.wc.scope.plain"),
  );
  const wcNote = $derived(
    session.mode === "latex"
      ? t("status.wc.note.latex")
      : session.mode === "markdown"
        ? t("status.wc.note.markdown")
        : t("status.wc.note.plain"),
  );
  const wcRawLabel = $derived(session.mode === "plain" ? t("status.wc.rawCharsPlain") : t("status.wc.rawChars"));

  const ptActive = $derived(
    projectTranslate && (projectTranslate.status === "running" || projectTranslate.status === "paused")
      ? projectTranslate
      : null,
  );
  const ptFailed = $derived(
    projectTranslate &&
      (projectTranslate.status === "running" ||
        projectTranslate.status === "paused" ||
        projectTranslate.status === "done") &&
      projectTranslate.failedFiles.length > 0
      ? projectTranslate
      : null,
  );
  const ptActiveTitle = $derived.by(() => {
    if (!ptActive) return "";
    if (ptActive.status === "paused") {
      return t("paper.pausedTitle", {
        files: ptActive.completedFiles,
        totalFiles: ptActive.totalFiles,
        done: ptActive.completedSegments,
        total: ptActive.totalSegments,
      });
    }
    return ptActive.currentFile
      ? t("paper.translatingTitle", {
          files: ptActive.completedFiles,
          totalFiles: ptActive.totalFiles,
          done: ptActive.completedSegments,
          total: ptActive.totalSegments,
          file: ptActive.currentFile,
        })
      : t("paper.translatingTitleNoFile", {
          files: ptActive.completedFiles,
          totalFiles: ptActive.totalFiles,
          done: ptActive.completedSegments,
          total: ptActive.totalSegments,
        });
  });
  const ptFailedCount = $derived(
    ptFailed
      ? ptFailed.failedSegments > 0
        ? ptFailed.failedSegments
        : ptFailed.failedFiles.reduce((sum, f) => sum + f.failed, 0)
      : 0,
  );
  const ptFailedTitle = $derived.by(() => {
    if (!ptFailed || ptFailed.failedFiles.length === 0) return "";
    const details = ptFailed.failedFiles.map((f) => `${f.file} (${f.failed}): ${f.error}`).join("\n");
    return t("status.projectFailedTitle", { file: ptFailed.failedFiles[0].file, details });
  });
</script>

<footer class="status">
  <div class="left">
    <span class="smallcaps">{session.direction === "zh-en" ? "zh → en" : "en → zh"}</span>
    <span class="dot">·</span>
    <span class="smallcaps">{session.mode}</span>
    <span class="dot">·</span>
    <span class="smallcaps">{eol}</span>
    <span class="dot">·</span>
    <div class="wc-host" bind:this={wcHost}>
      <button
        class="wc-trigger"
        class:on={wcOpen}
        onclick={() => (wcOpen = !wcOpen)}
        aria-haspopup="dialog"
        aria-expanded={wcOpen}
        title="{t('status.wordCount')} · {wcScope}"
      >
        {#if selectionCount}
          {t("status.wordsSelected", { selected: fmt(selectionCount.words), total: fmt(wordCount.words) })}
        {:else}
          {count(wordCount.words, "status.word.one", "status.word.many", { n: fmt(wordCount.words) })}
        {/if}
      </button>
      {#if wcOpen}
        <div class="wc-pop" role="dialog" aria-label={t("status.wordCount")}>
          <div class="wc-head">
            <span class="wc-title">{t("status.wordCount")}</span>
            <span class="wc-scope smallcaps">{wcScope}</span>
          </div>
          <table class="wc-table">
            {#if selectionCount}
              <thead>
                <tr>
                  <th></th>
                  <th>{t("status.wc.selection")}</th>
                  <th>{t("status.wc.document")}</th>
                </tr>
              </thead>
            {/if}
            <tbody>
              <tr class="total">
                <td>{t("status.wc.words")}</td>
                {#if selectionCount}<td class="num">{fmt(selectionCount.words)}</td>{/if}
                <td class="num">{fmt(wordCount.words)}</td>
              </tr>
              <tr>
                <td>{t("status.wc.cjk")}</td>
                {#if selectionCount}<td class="num">{fmt(selectionCount.cjk)}</td>{/if}
                <td class="num">{fmt(wordCount.cjk)}</td>
              </tr>
              <tr>
                <td>{t("status.wc.latin")}</td>
                {#if selectionCount}<td class="num">{fmt(selectionCount.latin)}</td>{/if}
                <td class="num">{fmt(wordCount.latin)}</td>
              </tr>
              <tr>
                <td>{t("status.wc.chars")}</td>
                {#if selectionCount}<td class="num">{fmt(selectionCount.chars)}</td>{/if}
                <td class="num">{fmt(wordCount.chars)}</td>
              </tr>
              <tr class="raw">
                <td>{wcRawLabel}</td>
                {#if selectionCount}<td class="num">{fmt(selectionCount.rawChars)}</td>{/if}
                <td class="num">{fmt(wordCount.rawChars)}</td>
              </tr>
            </tbody>
          </table>
          <p class="wc-note">{wcNote}</p>
        </div>
      {/if}
    </div>
    {#if !session.autoTranslate}
      <span class="badge smallcaps">{t("status.paused")}</span>
    {/if}
  </div>

  <div class="mid">
    {#if session.error}
      <button class="msg error" onclick={ondismisserror} title={t("status.dismiss")}>{session.error} ✕</button>
    {:else if session.notice}
      <span class="msg notice">{session.notice}</span>
    {:else}
      <span>{t("status.translated", { n: c.translated })}</span>
      {#if c.translating}<span class="dot">·</span><span class="busy">{t("status.inFlight", { n: c.translating })}</span>{/if}
      {#if c.pending}<span class="dot">·</span><span>{t("status.pending", { n: c.pending })}</span>{/if}
      {#if c.error}<span class="dot">·</span><span class="err">{t("status.failed", { n: c.error })}</span>{/if}
      {#if c.skipped}<span class="dot">·</span><span class="muted">{t("status.skipped", { n: c.skipped })}</span>{/if}
    {/if}
  </div>

  <div class="right" title={t("status.usage")}>
    {#if update}
      <button class="update" onclick={onupdate}>{t("updates.available", { version: update })}</button>
      <span class="dot">·</span>
    {/if}
    {#if ptActive}
      <span class="pt-status" class:paused={ptActive.status === "paused"} title={ptActiveTitle}>
        {#if ptActive.status === "paused"}
          {t("status.projectPaused", { files: ptActive.completedFiles, totalFiles: ptActive.totalFiles })}
        {:else}
          {t("status.projectRunning", {
            files: ptActive.completedFiles,
            totalFiles: ptActive.totalFiles,
            done: ptActive.completedSegments,
            total: ptActive.totalSegments,
          })}
        {/if}
      </span>
      <span class="dot">·</span>
    {/if}
    {#if ptFailed}
      <button
        class="pt-err"
        onclick={() => onopenprojectfile?.(ptFailed.failedFiles[0].file)}
        title={ptFailedTitle}
      >
        {t("status.projectFailed", { n: ptFailedCount })}
      </button>
      <span class="dot">·</span>
    {/if}
    {#if squeezing}<span class="squeezing" title={squeezing.title}>{squeezing.text}</span><span class="dot">·</span>{/if}
    {#if provider}<span class="provider">{provider}</span><span class="dot">·</span>{/if}
    <span>{compact(session.usage.requests)} <span class="smallcaps">{t("status.requests")}</span></span>
    <span class="dot">·</span>
    <span
      >{compact(session.usage.inputTokens)} <span class="smallcaps">{t("status.in")}</span> / {compact(session.usage.outputTokens)}
      <span class="smallcaps">{t("status.out")}</span></span
    >
    <span class="dot">·</span>
    <span>{compact(session.usage.cacheHits)} <span class="smallcaps">{t("status.cached")}</span></span>
  </div>
</footer>

<style>
  .update {
    border: 0;
    background: transparent;
    padding: 0;
    font: inherit;
    color: var(--accent);
    cursor: pointer;
    white-space: nowrap;
  }
  .update:hover {
    text-decoration: underline;
  }
  .status {
    display: grid;
    grid-template-columns: 1fr auto 1fr;
    align-items: center;
    gap: 16px;
    height: 26px;
    padding: 0 14px;
    background: var(--chrome);
    border-top: 1px solid var(--rule);
    color: var(--muted);
    font-size: 12.5px;
    font-variant-numeric: oldstyle-nums tabular-nums;
    white-space: nowrap;
  }
  .left,
  .right,
  .mid {
    display: flex;
    align-items: baseline;
    gap: 6px;
    min-width: 0;
  }
  .right {
    justify-content: flex-end;
  }
  .mid {
    overflow: hidden;
  }
  .dot {
    color: var(--faint);
  }
  .squeezing {
    color: var(--accent);
    white-space: nowrap;
  }
  .pt-status {
    color: var(--accent);
    white-space: nowrap;
  }
  .pt-status.paused {
    color: var(--seal);
  }
  .pt-err {
    border: 0;
    border-radius: 3px;
    background: var(--seal-wash);
    padding: 0 5px;
    font: inherit;
    font-size: 11.5px;
    color: var(--error);
    cursor: pointer;
    white-space: nowrap;
  }
  .pt-err:hover {
    text-decoration: underline;
  }
  .provider {
    color: var(--ink-2);
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .badge {
    margin-left: 6px;
    color: var(--seal);
  }
  .busy {
    color: var(--accent);
  }
  .err {
    color: var(--error);
  }
  .muted {
    color: var(--faint);
  }
  .msg {
    overflow: hidden;
    text-overflow: ellipsis;
    font-style: italic;
  }
  .notice {
    color: var(--ink-2);
  }
  .error {
    border: 0;
    background: transparent;
    padding: 0;
    color: var(--error);
    cursor: pointer;
    font-size: inherit;
  }
  .wc-host {
    position: relative;
    display: inline-flex;
    align-items: baseline;
    flex: none;
  }
  .wc-trigger {
    border: 0;
    border-radius: 3px;
    background: transparent;
    padding: 0 4px;
    margin: 0 -4px;
    font: inherit;
    color: var(--muted);
    cursor: pointer;
    white-space: nowrap;
  }
  .wc-trigger:hover,
  .wc-trigger.on {
    background: var(--accent-wash);
    color: var(--accent);
  }
  .wc-pop {
    position: absolute;
    left: 0;
    bottom: calc(100% + 7px);
    z-index: 40;
    min-width: 248px;
    padding: 10px 12px 9px;
    border: 1px solid var(--rule-strong);
    border-radius: 6px;
    background: var(--paper);
    color: var(--ink);
    box-shadow: 0 10px 28px -12px rgba(0, 0, 0, 0.35);
    white-space: normal;
  }
  .wc-head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 12px;
    margin-bottom: 7px;
    padding-bottom: 6px;
    border-bottom: 1px solid var(--rule);
  }
  .wc-title {
    font-size: 13px;
    font-weight: 600;
    color: var(--ink);
  }
  .wc-scope {
    font-size: 11.5px;
    color: var(--accent);
  }
  .wc-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 12.5px;
    font-variant-numeric: tabular-nums;
  }
  .wc-table th {
    font-weight: 500;
    font-size: 11.5px;
    color: var(--faint);
    text-align: right;
    padding: 0 0 4px 12px;
  }
  .wc-table td {
    padding: 2.5px 0;
    color: var(--ink-2);
  }
  .wc-table td.num {
    text-align: right;
    padding-left: 14px;
    font-family: var(--font-mono);
    font-size: 12px;
    color: var(--ink);
  }
  .wc-table tr.total td {
    font-weight: 600;
    color: var(--ink);
  }
  .wc-table tr.raw td {
    padding-top: 5px;
    border-top: 1px dashed var(--rule);
    color: var(--muted);
  }
  .wc-table tr.raw td.num {
    color: var(--muted);
  }
  .wc-note {
    margin: 7px 0 0;
    padding-top: 6px;
    border-top: 1px solid var(--rule);
    font-size: 11.5px;
    line-height: 1.45;
    color: var(--muted);
    font-style: italic;
  }
</style>
