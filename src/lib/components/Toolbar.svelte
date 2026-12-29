<script lang="ts">
  import type { Session } from "../session.svelte";
  import type { ThemePref } from "../theme";
  import { type MessageKey, t } from "../i18n.svelte";
  import { choosable } from "../fileTree";
  import { roomiest } from "../toolbarFit";
  import { MODE_LABELS, type Mode, type ProjectTranslateView, type ProjectView } from "../types";

  interface Props {
    session: Session;
    theme: ThemePref;
    /** The open document's LaTeX project (for switching files). */
    project: ProjectView | null;
    paperOnly: boolean;
    /** Folders of the project the author hid. */
    hidden: string[];
    /** Whole-paper background translation status for this project. */
    projectTranslate: ProjectTranslateView | null;
    onprojecttranslate: () => void;
    onstopprojecttranslate: () => void;
    onnew: () => void;
    onfile: (file: string) => void;
    /** Open the user guide. */
    onhelp: () => void;
    /** Pair the document with its translation in another file. */
    onimportmirror: () => void;
    onsavetranslation: () => void;
    onclosemirror: () => void;
    /** The swap waits for the remaining translations. */
    swapWaiting: boolean;
    onopen: () => void;
    onnewwindow: () => void;
    onsave: () => void;
    onsaveas: () => void;
    /** Save As into a new folder with the files the paper builds with. */
    onsaveproject: () => void;
    /** Save the whole paper of a project of several files as one .tex. */
    onsaveflat: () => void;
    /** Save As offers both (a saved .tex file). */
    saveAsChoice: boolean;
    onexport: () => void;
    onmode: (mode: Mode) => void;
    onretranslate: () => void;
    onretranslateall: () => void;
    /** Translate what is left (and, swapped, what is still in the other language). */
    oncontinue: () => void;
    /** Read the document as written in the other language. */
    onretarget: () => void;
    ontoggleauto: () => void;
    ontheme: () => void;
    onswap: () => void;
    onglossary: () => void;
    onsettings: () => void;
    onlog: () => void;
    /** Model requests in flight (badge on the Log button). */
    inflight: number;
    onassistant: () => void;
    sidebarOpen: boolean;
    onsidebar: () => void;
    assistOpen: boolean;
    /** Assistant jobs running and waiting for a decision. */
    assistBusy: number;
    assistReady: number;
  }

  let {
    session,
    theme,
    project,
    paperOnly,
    hidden,
    projectTranslate,
    onprojecttranslate,
    onstopprojecttranslate,
    onnew,
    onfile,
    onhelp,
    onimportmirror,
    onsavetranslation,
    onclosemirror,
    swapWaiting,
    onopen,
    onnewwindow,
    onsave,
    onsaveas,
    onsaveproject,
    onsaveflat,
    saveAsChoice,
    onexport,
    onmode,
    onretranslate,
    onretranslateall,
    oncontinue,
    onretarget,
    ontoggleauto,
    ontheme,
    onswap,
    onglossary,
    onsettings,
    onlog,
    inflight,
    onassistant,
    sidebarOpen,
    onsidebar,
    assistOpen,
    assistBusy,
    assistReady,
  }: Props = $props();

  const zh = $derived(session.direction === "zh-en");
  /** The file's own language and the other one, as words of the interface. */
  const own = $derived(session.home === "zh-en" ? t("lang.chinese") : t("lang.english"));
  const other = $derived(session.home === "zh-en" ? t("lang.english") : t("lang.chinese"));
  /** The files to choose from in the title bar. */
  const files = $derived(project ? choosable(project, paperOnly, hidden) : []);
  const severalFiles = $derived(!!project && project.files.length > 1);

  function projectTranslateProgress(pt: ProjectTranslateView): string {
    if (pt.currentFile) {
      return t("toolbar.projectTranslateProgressFile", {
        files: pt.completedFiles,
        totalFiles: pt.totalFiles,
        done: pt.completedSegments,
        total: pt.totalSegments,
        file: pt.currentFile,
      });
    }
    return t("toolbar.projectTranslateProgress", {
      files: pt.completedFiles,
      totalFiles: pt.totalFiles,
      done: pt.completedSegments,
      total: pt.totalSegments,
    });
  }

  let allOpen = $state(false);
  let allMenu = $state<HTMLElement>();
  let saveOpen = $state(false);
  let saveMenu = $state<HTMLElement>();

  function chooseSave(action: () => void): void {
    saveOpen = false;
    action();
  }

  // The Save As menu closes on a click elsewhere or Escape.
  $effect(() => {
    if (!saveOpen) return;
    const click = (e: MouseEvent) => {
      if (saveMenu && !saveMenu.contains(e.target as Node)) saveOpen = false;
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") saveOpen = false;
    };
    window.addEventListener("mousedown", click, true);
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("mousedown", click, true);
      window.removeEventListener("keydown", key, true);
    };
  });

  function choose(action: () => void): void {
    allOpen = false;
    action();
  }

  // An open menu closes on a click elsewhere or Escape.
  $effect(() => {
    if (!allOpen) return;
    const click = (e: MouseEvent) => {
      if (allMenu && !allMenu.contains(e.target as Node)) allOpen = false;
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") allOpen = false;
    };
    window.addEventListener("mousedown", click, true);
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("mousedown", click, true);
      window.removeEventListener("keydown", key, true);
    };
  });

  const modes: Mode[] = ["plain", "markdown", "latex"];
  /** For narrow windows. */
  const SHORT_MODES: Record<Mode, string> = { plain: "Txt", markdown: "MD", latex: "TeX" };
  const themeLabel: Record<ThemePref, MessageKey> = {
    system: "toolbar.theme.system",
    light: "toolbar.theme.light",
    dark: "toolbar.theme.dark",
  };
  const mod = navigator.platform.toLowerCase().includes("mac") ? "⌘" : "Ctrl+";
  /** Set the toolbar as roomy as the file name (and its unsaved mark) allows. */
  function fitted(bar: HTMLElement) {
    function measure(): void {
      const title = bar.querySelector<HTMLElement>(".title");
      const name = bar.querySelector<HTMLElement>(".title .name");
      // Each way is tried on the bar itself; none is painted before the last.
      const level = roomiest((level) => {
        bar.dataset.fit = String(level);
        if (bar.scrollWidth > bar.clientWidth || (title && title.scrollWidth > title.clientWidth)) return false;
        if (!name) return true;
        const least = name.closest(".dirty") ? 74 : 54;
        return name.getBoundingClientRect().width >= least || name.scrollWidth <= name.clientWidth;
      });
      bar.dataset.fit = String(level);
    }
    const resized = new ResizeObserver(measure);
    resized.observe(bar);
    // Other labels, badges and names; `data-fit` itself is not watched.
    const changed = new MutationObserver(measure);
    changed.observe(bar, { subtree: true, childList: true, characterData: true, attributeFilter: ["class"] });
    document.fonts.addEventListener("loadingdone", measure);
    measure();
    return {
      destroy() {
        resized.disconnect();
        changed.disconnect();
        document.fonts.removeEventListener("loadingdone", measure);
      },
    };
  }
</script>

<header class="toolbar" use:fitted>
  <div class="group">
    <button
      class="tool"
      class:on={sidebarOpen}
      aria-pressed={sidebarOpen}
      aria-label={t("sidebar.toggle")}
      title={t("sidebar.shortcut", { key: mod === "⌘" ? "⌘⇧E" : "Ctrl+Shift+E" })}
      onclick={onsidebar}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true"><rect x="1.5" y="2.5" width="13" height="11" rx="1.5" /><path d="M6 3v10M2 8h4" /></svg>
    </button>
    <button class="tool common" onclick={onnew} title={t("toolbar.newTitle")}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4 2.5h5.5L12 5v8.5H4zM9.5 2.5V5H12M8 7.5v4M6 9.5h4" /></svg>
      <span class="smallcaps">{t("toolbar.new")}</span>
    </button>
    <button class="tool common" onclick={onopen} title={t("toolbar.openTitle", { key: `${mod}O` })}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M2 4.5h4l1.5 1.5H14v6.5H2z" /></svg>
      <span class="smallcaps">{t("toolbar.open")}</span>
    </button>
    <button class="tool secondary" onclick={onnewwindow} title={t("toolbar.newWindowTitle", { key: `${mod}⇧N` })}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M2.5 5.5h8v8h-8zM5.5 5.5v-3h8v8h-3" /></svg>
      <span class="smallcaps">{t("toolbar.newWindow")}</span>
    </button>
    <button class="tool common" onclick={onsave} title={t("toolbar.saveTitle", { save: `${mod}S`, saveAs: `${mod}⇧S` })}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 2.5h8l2 2v9H3zM5.5 2.5v3h5v-3M5 13.5v-4h6v4" /></svg>
      <span class="smallcaps">{t("common.save")}</span>
    </button>
    {#if saveAsChoice}
      <div class="menu-host" bind:this={saveMenu}>
        <button
          class="tool secondary saveas"
          class:on={saveOpen}
          onclick={() => (saveOpen = !saveOpen)}
          aria-haspopup="menu"
          aria-expanded={saveOpen}
          title={t("toolbar.saveAsTitle", { mod })}
        >
          <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 2.5h8l2 2v9H3zM5.5 2.5v3h5v-3M8 8.5v4M6 10.5h4" /></svg>
          <span class="smallcaps">{t("toolbar.saveAs")}</span>
          <svg class="chev" viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 6.5 8 10l3.5-3.5" /></svg>
        </button>
        {#if saveOpen}
          <div class="menu from-left" role="menu">
            <button role="menuitem" onclick={() => chooseSave(onsaveas)}>
              <span class="item">{t("toolbar.saveAsTex")}</span>
              <span class="hint">{t("toolbar.saveAsTexHint")}</span>
            </button>
            {#if session.path && !session.pair}
              <button role="menuitem" class="savetranslation" onclick={() => chooseSave(onsavetranslation)}>
                <span class="item">{t("toolbar.saveTranslation")}</span>
                <span class="hint">{t("toolbar.saveTranslationHint")}</span>
              </button>
            {/if}
            <button role="menuitem" class="saveproject" onclick={() => chooseSave(onsaveproject)}>
              <span class="item">{t("toolbar.saveAsProject")}</span>
              <span class="hint">{t("toolbar.saveAsProjectHint")}</span>
            </button>
            {#if project && project.files.length > 1}
              <button role="menuitem" class="saveflat" onclick={() => chooseSave(onsaveflat)}>
                <span class="item">{t("toolbar.saveAsFlat")}</span>
                <span class="hint">{t("toolbar.saveAsFlatHint")}</span>
              </button>
            {/if}
          </div>
        {/if}
      </div>
    {:else}
      <button class="tool secondary saveas" onclick={onsaveas} title={t("toolbar.saveAsTitle", { mod })}>
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 2.5h8l2 2v9H3zM5.5 2.5v3h5v-3M8 8.5v4M6 10.5h4" /></svg>
        <span class="smallcaps">{t("toolbar.saveAs")}</span>
      </button>
    {/if}
    <button class="tool secondary" onclick={onexport} title={t("toolbar.exportTitle")}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 10V2.5M5.5 5 8 2.5 10.5 5M3 9v4.5h10V9" /></svg>
      <span class="smallcaps">{t("toolbar.export")}</span>
    </button>

    <span class="sep" aria-hidden="true"></span>

    <div class="modes" role="radiogroup" aria-label={t("toolbar.mode")}>
      {#each modes as m (m)}
        <button
          class="mode smallcaps"
          class:on={session.mode === m}
          role="radio"
          aria-checked={session.mode === m}
          title={MODE_LABELS[m]}
          onclick={() => onmode(m)}
          ><span class="long">{MODE_LABELS[m]}</span><span class="short">{SHORT_MODES[m]}</span></button
        >
      {/each}
    </div>
  </div>

  <div class="title">
    <button
      class="swap"
      class:swapped={session.swapped}
      class:waiting={swapWaiting}
      onclick={onswap}
      title={swapWaiting
        ? t("toolbar.swapWaiting")
        : session.swapped
          ? t("toolbar.swapBack", { edit: other, own })
          : t("toolbar.swap", { edit: other, own })}
    >
      <span class="lang" lang={zh ? "zh-CN" : "en"}>{zh ? "中" : "EN"}</span>
      {#if swapWaiting}
        <span class="spin" aria-hidden="true"></span>
      {:else}
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M2.5 5.5h10l-2.5-2.5M13.5 10.5h-10l2.5 2.5" /></svg>
      {/if}
      <span class="lang" lang={zh ? "en" : "zh-CN"}>{zh ? "EN" : "中"}</span>
    </button>
    {#if project && files.length > 1}
      <label class="files" class:dirty={session.dirty} title={t("toolbar.files")}>
        <span class="name">{project.current}</span>
        <svg class="chev" viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 6.5 8 10l3.5-3.5" /></svg>
        <select
          value={project.current}
          aria-label={t("toolbar.files")}
          onchange={(e) => {
            const next = e.currentTarget.value;
            e.currentTarget.value = project.current;
            if (next !== project.current) onfile(next);
          }}
        >
          {#each files as f (f)}<option value={f}>{f === project.root ? t("toolbar.main", { file: f }) : f}</option>{/each}
        </select>
      </label>
      {#if project.current !== project.root && project.files.includes(project.root)}
        <button class="tool secondary tomain" onclick={() => onfile(project.root)} title={t("toolbar.toMainTitle", { file: project.root })}>
          <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 13V3.5M4 7.5l4-4 4 4" /></svg>
          <span class="smallcaps">{t("toolbar.toMain")}</span>
        </button>
      {/if}
    {:else}
      <span class="name" class:dirty={session.dirty}>{session.path ? session.name : t("doc.untitled")}</span>
    {/if}
    {#if session.pair}
      <span class="pair" title={t("pair.title", { name: session.pair.name, paired: session.pair.paired, units: session.pair.units })}>
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M6.5 9.5a2.5 2.5 0 0 0 3.5 0l2.5-2.5a2.5 2.5 0 0 0-3.5-3.5l-.8.8M9.5 6.5a2.5 2.5 0 0 0-3.5 0L3.5 9a2.5 2.5 0 0 0 3.5 3.5l.8-.8" /></svg>
        <span class="pair-name">{session.pair.name}</span>
        <button class="unpair" onclick={onclosemirror} aria-label={t("pair.close")} title={t("pair.close")}>✕</button>
      </span>
    {:else if session.path}
      <button class="tool secondary import" onclick={onimportmirror} title={t("pair.importTitle")}>
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M6.5 9.5a2.5 2.5 0 0 0 3.5 0l2.5-2.5a2.5 2.5 0 0 0-3.5-3.5l-.8.8M9.5 6.5a2.5 2.5 0 0 0-3.5 0L3.5 9a2.5 2.5 0 0 0 3.5 3.5l.8-.8" /></svg>
        <span class="smallcaps">{t("pair.import")}</span>
      </button>
    {/if}
  </div>

  <div class="group">
    <button
      class="tool secondary"
      onclick={onretranslate}
      disabled={session.activeId === null || session.swapped || !!session.pair}
      title={session.pair
        ? t("toolbar.retranslatePairOff")
        : session.swapped
          ? t("toolbar.retranslateOff", { own })
          : t("toolbar.segmentTitle")}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M13 8a5 5 0 1 1-1.5-3.6M13 2.5v2.5h-2.5" /></svg>
      <span class="smallcaps">{t("toolbar.segment")}</span>
    </button>
    <div class="menu-host" bind:this={allMenu}>
      <button
        class="tool"
        class:on={allOpen}
        class:pt-running={projectTranslate?.status === "running"}
        onclick={() => (allOpen = !allOpen)}
        aria-haspopup="menu"
        aria-expanded={allOpen}
        title={t("toolbar.allTitle")}
      >
        <svg viewBox="0 0 16 16" aria-hidden="true"
          ><path d="M13 8a5 5 0 1 1-1.5-3.6M13 2.5v2.5h-2.5M6 8h4M8 6v4" /></svg
        >
        <span class="smallcaps">{t("toolbar.all")}</span>
        <svg class="chev" viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 6.5 8 10l3.5-3.5" /></svg>
      </button>
      {#if allOpen}
        <div class="menu" role="menu">
          {#if project && project.files.length > 1}
            {#if projectTranslate?.status === "running"}
              <button role="menuitem" class="stop-item" onclick={() => choose(onstopprojecttranslate)}>
                <span class="item">{t("toolbar.projectTranslateStop")}</span>
                <span class="hint">{projectTranslateProgress(projectTranslate)}</span>
              </button>
            {:else if projectTranslate?.status === "paused"}
              <button role="menuitem" onclick={() => choose(onprojecttranslate)}>
                <span class="item">{t("toolbar.projectTranslateResume")}</span>
                <span class="hint"
                  >{t("toolbar.projectTranslatePausedHint", {
                    files: projectTranslate.completedFiles,
                    totalFiles: projectTranslate.totalFiles,
                    done: projectTranslate.completedSegments,
                    total: projectTranslate.totalSegments,
                  })}</span
                >
              </button>
              <button role="menuitem" class="stop-item" onclick={() => choose(onstopprojecttranslate)}>
                <span class="item">{t("toolbar.projectTranslateStop")}</span>
                <span class="hint">{projectTranslateProgress(projectTranslate)}</span>
              </button>
            {:else}
              <button role="menuitem" onclick={() => choose(onprojecttranslate)}>
                <span class="item">{t("toolbar.projectTranslate")}</span>
                <span class="hint">{t("toolbar.projectTranslateHint", { n: project.files.length })}</span>
              </button>
            {/if}
            <div class="menu-sep" role="separator"></div>
          {/if}
          <button role="menuitem" disabled={session.swapped || !!session.pair} onclick={() => choose(onretranslateall)}>
            <span class="item">{t("toolbar.retranslateAll")}</span>
            <span class="hint"
              >{session.pair
                ? t("toolbar.retranslatePairOff")
                : session.swapped
                  ? t("toolbar.retranslateOff", { own })
                  : t(severalFiles ? "toolbar.retranslateAllThisFileHint" : "toolbar.retranslateAllHint")}</span
            >
          </button>
          <button role="menuitem" onclick={() => choose(oncontinue)}>
            <span class="item">{t("toolbar.continue")}</span>
            <span class="hint"
              >{session.swapped && !session.pair
                ? t(severalFiles ? "toolbar.continueSwappedThisFileHint" : "toolbar.continueSwappedHint", { own, edit: other })
                : t(severalFiles ? "toolbar.continueThisFileHint" : "toolbar.continueHint")}</span
            >
          </button>
          {#if !session.pair}
            <button role="menuitem" onclick={() => choose(onretarget)}>
              <span class="item">{t("toolbar.retarget", { lang: other, other: own })}</span>
              <span class="hint">{t("toolbar.retargetHint")}</span>
            </button>
          {/if}
        </div>
      {/if}
    </div>
    <button
      class="tool"
      class:paused={!session.autoTranslate}
      onclick={ontoggleauto}
      aria-pressed={!session.autoTranslate}
      title={session.autoTranslate ? t("toolbar.pauseTitle") : t("toolbar.resumeTitle")}
    >
      {#if session.autoTranslate}
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M5.5 3.5v9M10.5 3.5v9" /></svg>
        <span class="smallcaps">{t("toolbar.pause")}</span>
      {:else}
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M5 3l8 5-8 5z" /></svg>
        <span class="smallcaps">{t("toolbar.resume")}</span>
      {/if}
    </button>

    <span class="sep" aria-hidden="true"></span>

    <button
      class="tool assistant"
      class:on={assistOpen}
      onclick={onassistant}
      aria-pressed={assistOpen}
      title={t("toolbar.assistantTitle")}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true"
        ><path d="M3 12.5 9.8 5.7M8.6 4.5l1.2-1.2 2.9 2.9-1.2 1.2zM3 12.5l-.5 1 1-.5M11.5 10.5l.6 1.4 1.4.6-1.4.6-.6 1.4-.6-1.4-1.4-.6 1.4-.6z" /></svg
      >
      <span class="smallcaps">{t("toolbar.assistant")}</span>
      {#if assistReady > 0}<span class="badge ready">{assistReady}</span>{:else if assistBusy > 0}<span class="badge"
          >{assistBusy}</span
        >{/if}
    </button>

    <span class="sep" aria-hidden="true"></span>

    <button class="tool secondary" onclick={onglossary} title={t("toolbar.glossaryTitle")}>
      <svg viewBox="0 0 16 16" aria-hidden="true"
        ><path d="M3 2.8h7.5a1.5 1.5 0 0 1 1.5 1.5v9H4.5A1.5 1.5 0 0 1 3 11.8zM3 11.8a1.5 1.5 0 0 1 1.5-1.5H12M6 5.5h3.5" /></svg
      >
      <span class="smallcaps">{t("glossary.title")}</span>
    </button>
    <button class="tool" onclick={onsettings} title={t("toolbar.settingsTitle", { key: `${mod},` })}>
      <svg viewBox="0 0 16 16" aria-hidden="true"
        ><circle cx="8" cy="8" r="2.2" /><path
          d="M8 1.8v1.6M8 12.6v1.6M14.2 8h-1.6M3.4 8H1.8M12.4 3.6l-1.1 1.1M4.7 11.3l-1.1 1.1M12.4 12.4l-1.1-1.1M4.7 4.7 3.6 3.6"
        /></svg
      >
      <span class="smallcaps">{t("settings.title")}</span>
    </button>
    <button class="tool secondary" onclick={ontheme} title={t("toolbar.themeTitle", { theme: t(themeLabel[theme]) })}>
      <svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="5" /><path d="M8 3a5 5 0 0 0 0 10z" class="fill" /></svg>
      <span class="smallcaps">{t(themeLabel[theme])}</span>
    </button>
    <button class="tool secondary" onclick={onhelp} title={t("toolbar.helpTitle")}>
      <svg viewBox="0 0 16 16" aria-hidden="true"
        ><circle cx="8" cy="8" r="5.5" /><path d="M6.4 6.3a1.7 1.7 0 0 1 3.2.6c0 1.1-1.6 1.4-1.6 2.4M8 11.3v.2" /></svg
      >
      <span class="smallcaps">{t("toolbar.help")}</span>
    </button>
    <button
      class="tool secondary log"
      onclick={onlog}
      title={t("toolbar.logTitle", { key: `${mod}⇧L` })}
    >
      <svg viewBox="0 0 16 16" aria-hidden="true"
        ><path d="M3 3.5h10M3 6.5h10M3 9.5h6M3 12.5h4M11.5 9.5v4M9.5 11.5h4" /></svg
      >
      <span class="smallcaps">{t("toolbar.log")}</span>
      {#if inflight > 0}<span class="badge" aria-label={t("toolbar.inFlight", { n: inflight })}>{inflight}</span>{/if}
    </button>
  </div>
</header>

<style>
  .toolbar {
    display: grid;
    /* The button groups never shrink; the file name gives way (ellipsis). */
    grid-template-columns: minmax(max-content, 1fr) minmax(96px, auto) minmax(max-content, 1fr);
    align-items: center;
    gap: 12px;
    height: 44px;
    padding: 0 12px;
    background: var(--chrome);
    border-bottom: 1px solid var(--rule);
  }
  .group {
    display: flex;
    align-items: center;
    gap: 2px;
    min-width: 0;
  }
  .group:last-child {
    justify-content: flex-end;
  }
  .title {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 12px;
    min-width: 0;
  }
  .swap {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 26px;
    padding: 0 10px 1px;
    border: 1px solid var(--rule-strong);
    border-radius: 13px;
    background: var(--paper);
    color: var(--ink-2);
    cursor: pointer;
    transition:
      background-color 150ms var(--ease),
      border-color 150ms var(--ease),
      color 150ms var(--ease);
  }
  .swap:hover {
    border-color: var(--seal);
    color: var(--seal);
  }
  .swap.swapped {
    background: var(--seal-wash);
    border-color: var(--seal);
    color: var(--seal);
  }
  .swap .lang {
    font-size: 12.5px;
    letter-spacing: 0.04em;
    min-width: 1.2em;
    text-align: center;
  }
  .swap .lang:first-child {
    font-weight: 700;
  }
  .swap .lang:lang(zh-CN) {
    font-family: var(--font-zh);
  }
  .swap svg {
    width: 14px;
    height: 14px;
  }
  .name {
    font-style: italic;
    font-size: 15px;
    color: var(--ink-2);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .files {
    position: relative;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
    cursor: pointer;
  }
  .files .name {
    pointer-events: none;
  }
  .files.dirty .name::before {
    content: "●";
    margin-right: 7px;
    font-style: normal;
    font-size: 9px;
    vertical-align: 2px;
    color: var(--seal);
  }
  .files .chev {
    flex: none;
    width: 12px;
    height: 12px;
    color: var(--muted);
  }
  .files select {
    position: absolute;
    inset: 0;
    opacity: 0;
    cursor: pointer;
    font: inherit;
  }
  .swap.waiting {
    border-style: dashed;
  }
  .spin {
    width: 10px;
    height: 10px;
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
  .pair {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
    max-width: 220px;
    padding: 1px 4px 1px 7px;
    border: 1px solid var(--rule-strong);
    border-radius: 11px;
    font-size: 12.5px;
    color: var(--ink-2);
    background: var(--paper);
  }
  .pair svg {
    flex: none;
    width: 12px;
    height: 12px;
  }
  .pair-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .unpair {
    border: 0;
    background: transparent;
    color: var(--faint);
    font-size: 10px;
    cursor: pointer;
    padding: 0 2px;
  }
  .unpair:hover {
    color: var(--error);
  }
  .name.dirty::before {
    content: "●";
    margin-right: 7px;
    font-style: normal;
    font-size: 9px;
    vertical-align: 2px;
    color: var(--seal);
  }

  .tool {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 28px;
    padding: 0 9px 1px;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--ink-2);
    font-size: 14px;
    cursor: pointer;
    transition:
      background-color 120ms var(--ease),
      color 120ms var(--ease);
  }
  .tool:hover:not(:disabled) {
    background: var(--accent-wash);
    color: var(--accent);
  }
  .tool:active:not(:disabled) {
    transform: translateY(0.5px);
  }
  .tool:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .tool.paused {
    color: var(--seal);
    background: var(--seal-wash);
  }
  .tool.log {
    position: relative;
  }
  .tool.assistant.on,
  .tool.on {
    color: var(--accent);
    background: var(--accent-wash);
  }
  .tool.pt-running {
    color: var(--accent);
  }
  .tool .chev {
    width: 11px;
    height: 11px;
    margin-left: -2px;
  }
  .menu-host {
    position: relative;
  }
  .menu.from-left {
    right: auto;
    left: 0;
  }
  .menu {
    position: absolute;
    top: calc(100% + 4px);
    right: 0;
    z-index: 30;
    display: flex;
    flex-direction: column;
    width: 300px;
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
  .menu button:hover:not(:disabled) {
    background: var(--accent-wash);
  }
  .menu button:disabled {
    cursor: default;
  }
  .menu button:disabled .item {
    color: var(--faint);
  }
  .menu .item {
    font-size: 13.5px;
  }
  .menu .hint {
    font-size: 12px;
    line-height: 1.4;
    color: var(--muted);
  }
  .menu-sep {
    height: 1px;
    margin: 4px 6px;
    background: var(--rule);
  }
  .menu button.stop-item .item {
    color: var(--seal);
  }
  .menu button.stop-item:hover:not(:disabled) {
    background: var(--seal-wash);
  }
  .badge.ready {
    background: var(--seal);
  }
  .badge {
    min-width: 15px;
    height: 15px;
    padding: 0 4px;
    border-radius: 8px;
    background: var(--accent);
    color: var(--paper);
    font-family: var(--font-mono);
    font-size: 10px;
    line-height: 15px;
    text-align: center;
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
  svg .fill {
    fill: currentColor;
    stroke: none;
  }

  .modes {
    display: inline-flex;
    padding: 2px;
    border: 1px solid var(--rule);
    border-radius: 5px;
    background: var(--paper);
  }
  .mode {
    border: 0;
    background: transparent;
    padding: 1px 9px 3px;
    border-radius: 3px;
    font-size: 13.5px;
    color: var(--muted);
    cursor: pointer;
  }
  .mode:hover {
    color: var(--ink);
  }
  .mode.on {
    background: var(--ink);
    color: var(--paper);
  }

  .sep {
    width: 1px;
    height: 18px;
    margin: 0 6px;
    background: var(--rule);
  }

  .title .tool {
    flex: none;
    white-space: nowrap;
  }
  .tool, .mode, .swap {
    white-space: nowrap;
    flex: none;
  }
  .mode .short,
  .toolbar:global([data-fit]):not([data-fit="0"]) .title .import span.smallcaps,
  .toolbar:global(:is([data-fit="2"], [data-fit="3"], [data-fit="4"], [data-fit="5"], [data-fit="6"])) .tool.secondary span.smallcaps,
  .toolbar:global([data-fit="3"]) .tool.common span.smallcaps,
  .toolbar:global(:is([data-fit="4"], [data-fit="5"], [data-fit="6"])) .tool span.smallcaps,
  .toolbar:global(:is([data-fit="5"], [data-fit="6"])) .mode .long,
  .toolbar:global([data-fit="6"]) .sep {
    display: none;
  }
  .toolbar:global(:is([data-fit="5"], [data-fit="6"])) .mode .short {
    display: inline;
  }
  .toolbar:global(:is([data-fit="5"], [data-fit="6"])) .tool {
    padding: 0 7px 1px;
  }
  .toolbar:global([data-fit="5"]) .sep {
    margin: 0 3px;
  }
  .toolbar:global([data-fit="6"]) {
    grid-template-columns: max-content minmax(0, 1fr) max-content;
    gap: 4px;
    padding: 0 6px;
  }
  .toolbar:global([data-fit="6"]) .title {
    gap: 4px;
  }
  .toolbar:global([data-fit="6"]) .tool {
    padding-inline: 4px;
  }
</style>
