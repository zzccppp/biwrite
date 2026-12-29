import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { mount } from "svelte";
import { applyFontDelta, loadFontDelta } from "./lib/fontSize";
import { applyTheme, loadTheme } from "./lib/theme";
import "./styles.css";

applyTheme(loadTheme());
applyFontDelta(loadFontDelta(), false);

const target = document.getElementById("app");
if (!target) throw new Error("#app element missing");

// The window of a figure or table shows only that.
const page = getCurrentWebviewWindow().label.startsWith("view-")
  ? import("./lib/components/ExhibitWindow.svelte")
  : import("./App.svelte");
void page.then(({ default: Page }) => mount(Page, { target }));
