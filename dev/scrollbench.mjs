import { once } from "node:events";
import assert from "node:assert/strict";
import { parseArgs } from "node:util";
import { pathToFileURL } from "node:url";
import { createServer } from "vite";

const { values: opts } = parseArgs({ options: { pw: { type: "string" }, cases: { type: "string" }, variant: { type: "string" }, diagnose: { type: "boolean" }, verify: { type: "boolean" } } });
const pw = opts.pw ?? process.env.PW ?? "playwright-core";
const { chromium } = await import(pw.startsWith("/") ? pathToFileURL(pw).href : pw);

const paragraphs = Array.from({ length: 300 }, (_, i) => {
  const source = `Iteration ${i + 1} records a synthetic reading. ` + String.raw`For $x_i^2+\frac{a}{b}$ we compare $\sum_{j=1}^{n} p_j$ with $\sqrt{1+y}$, using the protocol in \cite{bench} and Figure~\ref{fig:bench}. ` +
    "A second measurement uses a different starting value. The table lists the two results. ".repeat(2 + i % 3);
  const translation = `第 ${i + 1} 组使用合成数据。` + String.raw`比较 $x_i^2+\frac{a}{b}$、$\sum_{j=1}^{n} p_j$ 和 $\sqrt{1+y}$。` +
    "第二次测量使用不同的初始值。图和表分别列出测量结果。".repeat(3 + i % 4);
  return { source: source.trim(), translation };
});
const text = [String.raw`\documentclass{article}
\usepackage{amsmath}`, String.raw`\begin{document}`, ...paragraphs.flatMap(({ source }, i) => [
  ...(i % 5 === 0 ? [`\\section{Synthetic series ${i / 5 + 1}}`] : []), source,
  ...(i === 9 ? [String.raw`\input{sections/appendix}`] : []),
  ...(i % 30 === 0 ? [String.raw`\begin{figure}
\rule{3cm}{1cm}
\caption{Synthetic measurements}\label{fig:bench}
\end{figure}`, String.raw`\begin{table}
\begin{tabular}{cc} A & B \\ 1 & 2 \end{tabular}
\caption{Synthetic readings}
\end{table}`, String.raw`\begin{equation}
x_i = \frac{a_i}{1+b_i^2}
\end{equation}`] : []),
]), String.raw`\end{document}`].join("\n\n");

function syntheticPdf() {
  const objects = ["<< /Type /Catalog /Pages 2 0 R >>", "", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"];
  const kids = [];
  for (let p = 1; p <= 36; p++) {
    const page = objects.length + 1;
    kids.push(`${page} 0 R`);
    objects.push(`<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents ${page + 1} 0 R >>`);
    const stream = `BT /F1 10 Tf 42 752 Td 13 TL\n${Array.from({ length: 51 }, (_, i) =>
      `(Page ${p}, row ${i + 1}: synthetic observations for the scrolling experiment.) Tj T*`).join("\n")}\nET\n` +
      Array.from({ length: 160 }, (_, i) => `${42 + i * 3} 55 2 ${10 + i * p % 25} re f`).join("\n");
    objects.push(`<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`);
  }
  objects[1] = `<< /Type /Pages /Kids [${kids.join(" ")}] /Count ${kids.length} >>`;
  let pdf = "%PDF-1.4\n";
  const offsets = ["0000000000 65535 f \n"];
  for (const [i, object] of objects.entries()) {
    offsets.push(`${String(pdf.length).padStart(10, "0")} 00000 n \n`);
    pdf += `${i + 1} 0 obj\n${object}\nendobj\n`;
  }
  return Buffer.from(`${pdf}xref\n0 ${offsets.length}\n${offsets.join("")}trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${pdf.length}\n%%EOF\n`);
}

const cases = {
  left: [".cm-scroller", false], right: [".gloss", false], whole: [".gloss", false],
  syncLeft: [".cm-scroller", true], syncRight: [".gloss", true],
  pdf: [".scroller:has(.pages)", false], pdfZoom: [".scroller:has(.pages)", false],
  files: ["aside .tree >> nth=0", false], outline: ["aside .tree >> nth=1", false],
};
const selected = opts.cases?.split(",") ?? Object.keys(cases);
for (const name of selected) if (!Object.hasOwn(cases, name)) throw new Error(`Unknown case: ${name}`);

// Benchmark controls are confined to this Vite server. Mock and app files on disk are unchanged.
const probe = (name) => `globalThis.__bwBench?.count(${JSON.stringify(name)});`;
const server = await createServer({ server: { host: "127.0.0.1", port: 0, hmr: false }, plugins: [{
  name: "biwrite-scrollbench", enforce: "pre",
  transform(code, id) {
    if (opts.diagnose && id.endsWith("/src/lib/editor/editor.ts")) return code
      .replace("StreamLanguage.define(stex)", `StreamLanguage.define({ ...stex, token(stream, state) {
        if (stream.sol()) globalThis.__bwBench.count('tokenLines');
        return stex.token(stream, state);
      } })`)
      .replace("if (update.docChanged)", `globalThis.__bwBench.view = update.view;
        if (update.viewportChanged) ${probe("viewportChanged")} if (update.geometryChanged) ${probe("geometryChanged")} if (update.docChanged)`);
    if (opts.diagnose && id.endsWith("/src/lib/math.ts")) return code.replace(/function renderToHtml\([^)]*\)[^{]*\{/, `$& ${probe("math")}`);
    if (id.endsWith("/src/dev/mockBackend.ts")) return code.replace("const result = handler((payload ?? {}) as Args);",
      `const result = globalThis.__bwBench.mock(cmd, handler((payload ?? {}) as Args));`);
    if (id.endsWith("/src/dev/mockMain.ts")) return code.replace("installMockBackend();",
      "installMockBackend(); globalThis.__bwBench.seed(mockState);");
    if (id.endsWith("/src/lib/scrollSync.ts")) return code.replace(/onScroll\(side: Side\): void \{/,
      `$& ${probe("syncScroll")} if (!globalThis.__bwBench.sync) return;`).replace(/schedule\(\): void \{/,
      "$& if (!globalThis.__bwBench.sync) return;")
      .replace(/private (leftToRight|rightToLeft|blockBox|write)\([^\n]+\{/g, (match, name) => `${match} ${probe(name)}`);
    if (id.endsWith("/src/App.svelte")) return code.replace(/function (onCursor|onChange|refreshWordCount)\([^\n]+\{/g,
      (match, name) => `${match} ${probe(name)}`);
    if (id.endsWith("/src/lib/outline.ts")) return code.replace("  const current = project?.current ??", `  ${probe("buildOutline")} const current = project?.current ??`);
    if (id.endsWith("/src/lib/components/PdfPane.svelte")) return code
      .replace("await entry.text.render();", opts.diagnose || opts.verify ? `await entry.text.render();
        if (globalThis.__bwBench.pdfHold) { ${probe("pdfHeld")} await globalThis.__bwBench.pdfHold; }
        if (${!!opts.diagnose}) await new Promise(resolve => setTimeout(resolve, 240));
        if (rendered.get(n) !== entry) ${probe("obsoleteDiscarded")}` : "$&")
      .replace("canvas.after(text);", opts.diagnose ? `$& if (!visible.has(n)) ${probe("obsoleteMounted")}` : "$&")
      .replace(/function (renderPage|schedulePreviewPaint|commitZoom)\([^\n]+\{/g,
      (match, name) => `${match} ${probe(name)}`).replace("for (const e of entries) {", `${probe("pdfObserver")} for (const e of entries) {`)
      .replace("visible.delete(n);\n          }", `visible.delete(n); if (rendered.has(n) && !rendered.get(n).done) ${probe("pdfPendingExit")}` + "\n          }");
  },
}] });

async function setup(page) {
  await page.addInitScript(({ text, paragraphs }) => {
    const bench = window.__bwBench = {
      sync: false, counts: null,
      count(name) { if (this.counts) this.counts[name] = (this.counts[name] ?? 0) + 1; },
      seed(state) { state.text = text; state.offers.push(...paragraphs); },
      mock(cmd, value) {
        if (cmd === "latex_files" && value) value.files.push(...Array.from({ length: 75 }, (_, i) => `aux-${i}.tex`));
        if (cmd === "latex_paper") return { before: [], after: [], inside: [{ name: "sections/appendix", parts: [{
          file: "sections/appendix.tex", blocks: paragraphs.slice(0, 80).map((p, i) => ({ ...p, from: i * 200, to: i * 200 + p.source.length, heading: false })),
        }] }] };
        if (cmd === "update_document" || cmd === "latex_sources") this.count(cmd);
        return value;
      },
    };
    localStorage.setItem("biwrite.sidebar.open", "1");
    localStorage.setItem("biwrite.pdf.zoom", "fit");
  }, { text, paragraphs });
  const pdf = syntheticPdf();
  await page.route(/\/dev\/sample(?:-zh)?\.pdf$/, (route) => route.fulfill({ contentType: "application/pdf", body: pdf }));
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}/dev/mock.html?latex&neutral&quiet`);
  await page.waitForFunction(() => document.querySelectorAll(".gloss .katex").length >= 850);
  await page.locator("aside .tree").nth(1).locator(".row").first().waitFor();
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  const css = {
    noGrain: "body::after { background-image: none !important; }",
    grainLayer: "body::after { will-change: transform; }",
    noTransitions: ".gloss *, aside .tree * { transition: none !important; }",
    noContainment: ".gloss .block { contain: none !important; }",
    hoverDelay: ".gloss .block:hover, .gloss .block:hover .edit-tr { transition-delay: 100ms !important; }",
    listLayer: ".gloss .list { transform: translateZ(0); }",
  }[opts.variant];
  if (opts.variant && !css) throw new Error(`Unknown variant: ${opts.variant}`);
  if (css) await page.addStyleTag({ content: css });
}

const round = (n) => Math.round(n * 100) / 100;
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function verify(page) {
  const geometry = () => page.locator(".gloss").evaluate((el) => ({
    height: el.scrollHeight,
    blocks: [...el.querySelectorAll(".block")].map((b) => {
      const r = b.getBoundingClientRect();
      return [r.top, r.height];
    }),
  }));
  await page.locator(".scope-group [role=radio]").nth(1).click();
  await page.waitForFunction(() => document.querySelectorAll(".gloss .part .block").length === 80);
  const before = await geometry();
  const css = await page.addStyleTag({ content: ".gloss .block { contain: none !important; }" });
  assert.deepEqual(await geometry(), before);
  await css.evaluate((el) => el.remove());
  assert.equal(await page.evaluate(() => window.find("第 300 组使用合成数据")), true);
  console.log("PASS translation: layout containment preserves all block positions and offscreen browser text search");

  await page.getByRole("tab").nth(1).click();
  const host = page.locator(".scroller:has(.pages)");
  const first = host.locator('.page[data-page="1"]');
  const jump = (fraction) => host.evaluate((el, f) => { el.scrollTop = el.scrollHeight * f; }, fraction);
  await first.locator("canvas").waitFor();
  const text = await first.locator(".textLayer").elementHandle();
  await jump(0.3);
  await host.locator('.page[data-page="12"] canvas').waitFor();
  await jump(0.6);
  await first.locator("canvas").waitFor({ state: "detached" });
  assert.equal(await text.evaluate((el) => el.isConnected), true);
  await jump(0);
  await first.locator("canvas").waitFor();
  assert.equal(await text.evaluate((el) => el === el.parentElement?.querySelector(".textLayer")), true);
  assert.equal(await text.evaluate((el) => {
    const span = el.querySelector("span");
    const selection = window.getSelection();
    selection.selectAllChildren(span);
    const selected = selection.toString();
    selection.removeAllRanges();
    return selected.startsWith("Page 1, row 1");
  }), true);
  console.log("PASS PDF: returning to a reclaimed page reuses selectable text");

  await page.evaluate(() => {
    const b = window.__bwBench;
    b.pdfHold = new Promise((resolve) => { b.releasePdf = resolve; });
    b.counts = {};
  });
  await page.locator(".pdf .bar button.primary").first().click();
  await page.waitForFunction(() => window.__bwBench.counts.pdfHeld);
  assert.equal(await text.evaluate((el) => el.isConnected), true);
  await host.hover();
  await page.keyboard.down("Control");
  await page.mouse.wheel(0, -16);
  await page.keyboard.up("Control");
  await jump(0.6);
  await page.waitForFunction(() => document.querySelector(".scroller:has(.pages)").scrollTop > 0);
  await first.locator("canvas").waitFor({ state: "detached", timeout: 3000 });
  console.log("PASS PDF: replacing the build does not keep the previous canvas after it leaves the prefetch window");
  await page.evaluate(() => {
    const b = window.__bwBench;
    b.pdfHold = null;
    b.releasePdf();
  });
  const top = await host.evaluate((el) => el.scrollTop);
  const languages = page.locator(".pdf .langs [role=radio]");
  await languages.nth(1).click();
  await first.locator("canvas").waitFor();
  assert.equal(await host.evaluate((el) => el.scrollTop), 0);
  await languages.nth(0).click();
  await page.waitForFunction((y) => Math.abs(document.querySelector(".scroller:has(.pages)")?.scrollTop - y) < 2, top);
  console.log("PASS PDF: switching languages restores the prior scroll position");
}

async function run(page, cdp, name, run) {
  const [selector, sync] = cases[name];
  const el = page.locator(selector);
  await page.evaluate(() => { window.__bwBench.sync = false; for (const node of document.querySelectorAll(".gloss,.cm-scroller,.tree,.scroller:has(.pages)")) node.scrollTop = 0; });
  const box = await el.boundingBox();
  await page.mouse.move(box.x + box.width * 0.75, box.y + box.height * 0.55);
  await delay(110);
  const trace = [];
  const capture = ({ value }) => trace.push(...value);
  cdp.on("Tracing.dataCollected", capture);
  const completed = once(cdp, "Tracing.tracingComplete");
  await cdp.send("Tracing.start", { categories: "devtools.timeline,blink.user_timing,disabled-by-default-devtools.timeline.stack" });
  await el.evaluate((node, { sync, diagnose }) => {
    const b = window.__bwBench;
    b.sync = sync;
    b.counts = {};
    if (diagnose) {
      b.changes = new MutationObserver((records) => { b.counts.glossMutations = (b.counts.glossMutations ?? 0) + records.length; });
      b.changes.observe(document.querySelector(".gloss"), { subtree: true, attributes: true, characterData: true, childList: true });
      b.totalLines = b.view?.state.doc.lines;
    }
    b.frames = [];
    b.tasks = [];
    b.y = node.scrollTop;
    b.zoom = document.querySelector(".page")?.style.width;
    b.observer = new PerformanceObserver((list) => b.tasks.push(...list.getEntries().map((entry) => entry.duration)));
    b.observer.observe({ type: "longtask" });
    const frame = (t) => {
      if (diagnose) {
        const count = document.querySelectorAll(".cm-line").length;
        b.counts.maxDomLines = Math.max(b.counts.maxDomLines ?? 0, count);
        b.counts.totalLines = b.totalLines;
        b.counts.maxTokenLines = Math.max(b.counts.maxTokenLines ?? 0, (b.counts.tokenLines ?? 0) - (b.previousLines ?? 0));
        b.previousLines = b.counts.tokenLines ?? 0;
      }
      b.frames.push(t); b.raf = requestAnimationFrame(frame);
    };
    b.previousLines = 0;
    b.raf = requestAnimationFrame(frame);
    performance.mark("bw-scroll-start");
  }, { sync, diagnose: opts.diagnose });
  const delta = name === "files" || name === "outline" ? 36 : name === "pdf" ? 590 : name === "pdfZoom" ? 16 : 260;
  if (name === "pdfZoom") await page.keyboard.down("Control");
  for (let i = 0; i < 22; i++) {
    await page.mouse.wheel(0, delta * (i < 15 ? 1 : -1));
    await delay(24);
  }
  if (name === "pdfZoom") await page.keyboard.up("Control");
  await delay(opts.diagnose ? 400 : name === "pdfZoom" ? 250 : 115);
  const info = await el.evaluate((node) => {
    const b = window.__bwBench;
    performance.mark("bw-scroll-end");
    cancelAnimationFrame(b.raf);
    b.observer.disconnect();
    b.changes?.disconnect();
    if (b.changes) {
      const part = document.querySelector(".gloss .part");
      if (part) b.counts.partInView = Number(part.getBoundingClientRect().top < node.getBoundingClientRect().bottom && part.getBoundingClientRect().bottom > node.getBoundingClientRect().top);
    }
    const canvases = [...document.querySelectorAll(".pages canvas")];
    const result = { frames: b.frames, tasks: b.tasks, counts: b.counts, traveled: node.scrollTop - b.y,
      zoomChanged: document.querySelector(".page")?.style.width !== b.zoom,
      canvases: canvases.length, canvasMiB: canvases.reduce((sum, c) => sum + c.width * c.height * 4, 0) / 2 ** 20,
      pdfSpans: document.querySelectorAll(".textLayer span").length };
    b.counts = null;
    return result;
  });
  await cdp.send("Tracing.end");
  await completed;
  cdp.off("Tracing.dataCollected", capture);
  if (!(info.traveled || (name === "pdfZoom" && info.zoomChanged)) || info.frames.length < 2) throw new Error(`${name}: no usable scroll samples`);
  const start = trace.find((e) => e.name === "bw-scroll-start");
  const end = trace.find((e) => e.name === "bw-scroll-end");
  if (!start || !end) throw new Error("Missing trace window markers");
  const entries = trace.filter((e) => e.pid === start.pid && e.tid === start.tid && e.ts >= start.ts && e.ts < end.ts);
  const layouts = entries.filter((e) => e.name === "Layout" && e.ph === "X");
  const paints = entries.filter((e) => e.name === "Paint" && e.ph === "X");
  const forcedBy = {};
  for (const e of layouts) {
    const stack = e.args?.beginData?.stackTrace ?? e.args?.data?.stackTrace;
    if (!stack?.length) continue;
    const f = stack.find((f) => f.url?.includes("/src/")) ?? stack[0];
    const key = `${f.url?.split("/").pop()?.split("?")[0] ?? ""}:${f.functionName ?? ""}`;
    forcedBy[key] = (forcedBy[key] ?? 0) + 1;
  }
  const frames = info.frames.slice(1).map((t, i) => t - info.frames[i]).sort((a, b) => a - b);
  const tasks = info.tasks.filter((ms) => ms > 50);
  const { frames: _frames, tasks: _tasks, ...details } = info;
  const q = (p) => round(frames[Math.ceil(frames.length * p) - 1]);
  const millis = (events) => round(events.reduce((sum, e) => sum + e.dur, 0) / 1000);
  console.log(JSON.stringify({ name, run, frames: frames.length, median: q(0.5), p95: q(0.95), max: q(1),
    longTasks: tasks.length, longMs: round(tasks.reduce((a, b) => a + b, 0)),
    forced: Object.values(forcedBy).reduce((a, b) => a + b, 0), forcedBy, layout: layouts.length, layoutMs: millis(layouts),
    paint: paints.length, paintMs: millis(paints), ...details, canvasMiB: round(info.canvasMiB) }));
}

let browser;
try {
  await server.listen();
  browser = await chromium.launch({ headless: true, args: ["--disable-gpu"] });
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
  page.on("pageerror", (error) => console.error(error.message));
  const cdp = await page.context().newCDPSession(page);
  await setup(page);
  console.log(JSON.stringify({ chromium: browser.version(), variant: opts.variant ?? "default", paragraphs: paragraphs.length,
    katex: await page.locator(".gloss .katex").count() }));
  if (opts.verify) await verify(page);
  for (const name of opts.verify ? [] : selected) {
    for (let trial = 1; trial <= 3; trial++) {
      const pdf = name === "pdf" || name === "pdfZoom";
      if (name === "whole" || pdf) {
        if (pdf) {
          await page.evaluate(() => localStorage.setItem("biwrite.pdf.zoom", "fit"));
          await page.getByRole("tab").nth(1).click();
          await page.locator(".pages canvas").first().waitFor();
        } else {
          await page.locator(".scope-group [role=radio]").nth(1).click();
          await page.waitForFunction(() => document.querySelectorAll(".gloss .part .block").length === 80);
        }
      }
      await run(page, cdp, name, trial);
      if (pdf) await page.getByRole("tab").nth(0).click();
      if (name === "whole") await page.locator(".scope-group [role=radio]").nth(0).click();
    }
  }
} finally {
  await browser?.close();
  await server.close();
}
