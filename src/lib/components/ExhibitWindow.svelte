<script lang="ts">
  // The page of a window that shows one figure or table.
  import { onMount } from "svelte";
  import { setOpensWindow, type Exhibit } from "../exhibit";
  import { applyFontDelta, FONT_SIZE_KEY, loadFontDelta } from "../fontSize";
  import { LANG_KEY, language } from "../i18n.svelte";
  import { errorMessage, exhibitIpc } from "../ipc";
  import { applyTheme, loadTheme, THEME_KEY } from "../theme";
  import ExhibitFrame from "./ExhibitFrame.svelte";

  let exhibit = $state.raw<Exhibit | null>(null);
  let error = $state("");
  let frame = $state<{ key(event: KeyboardEvent): void }>();

  const fail = (err: unknown) => (error = errorMessage(err));

  async function load(): Promise<void> {
    try {
      const next = await exhibitIpc.get();
      if (next) exhibit = next;
      error = "";
    } catch (err) {
      fail(err);
    }
  }

  onMount(() => {
    // Heard first, so that nothing shown while the page starts is missed.
    const heard = exhibitIpc.onChanged(() => void load());
    void heard.then(load, load);
    return () => void heard.then((stop) => stop());
  });

  async function pin(on: boolean): Promise<void> {
    if (!exhibit) return;
    try {
      await exhibitIpc.pin(on);
      exhibit = { ...exhibit, pinned: on };
    } catch (err) {
      fail(err);
    }
  }

  function dock(): void {
    setOpensWindow(false);
    exhibitIpc.dock().catch(fail);
  }

  function onKeydown(event: KeyboardEvent): void {
    if (event.key === "Escape") exhibitIpc.closeWindow().catch(fail);
    else frame?.key(event);
  }

  function onStorage(event: StorageEvent): void {
    if (event.key === LANG_KEY) language.reload();
    if (event.key === THEME_KEY) applyTheme(loadTheme());
    if (event.key === FONT_SIZE_KEY) applyFontDelta(loadFontDelta(), false);
  }
</script>

<svelte:window onkeydown={onKeydown} onstorage={onStorage} />

<main>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if exhibit}
    <ExhibitFrame bind:this={frame} {exhibit} own onmove={dock} onpin={(on) => void pin(on)} onerror={fail} />
  {/if}
</main>

<style>
  main {
    display: flex;
    flex-direction: column;
    height: 100vh;
    background: var(--paper-2);
    color: var(--ink);
    font-family: var(--font-ui);
  }
  .error {
    margin: 0;
    padding: 6px 12px;
    color: var(--error);
    font-size: 13px;
  }
</style>
