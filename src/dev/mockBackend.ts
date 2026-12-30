// A stand-in backend for working on the UI in a plain browser (dev/mock.html,
// `npm run dev:mock`). It answers the IPC commands with in-memory data and
// emits events like the Rust side does. It is never part of the app bundle:
// only dev/mock.html loads it.

import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import PAPER_FILE from "../../samples/paper.tex?raw";
import PAPER_ZH from "../../dev/sample-zh.json";
import type { Exhibit } from "../lib/exhibit";
import { sentenceBounds } from "../lib/sentences";
import type {
  BuildView,
  KeyEntry,
  LogSettings,
  ProviderView,
  RequestRecord,
  SegmentLayout,
  SegmentState,
  SessionView,
  SettingsView,
  Snapshot,
  TemplateView,
} from "../lib/types";

type Args = Record<string, unknown>;

/** Six relay accounts with made-up key tails (never real key material). */
const POOL: (Omit<KeyEntry, "name">)[] = [
  { number: 1, fingerprint: "a1b2c3d4e5f6", tail: "Xa7Q", state: "ready", inFlight: 2, detail: null },
  { number: 2, fingerprint: "b2c3d4e5f6a1", tail: "M3kd", state: "ready", inFlight: 1, detail: null },
  { number: 3, fingerprint: "c3d4e5f6a1b2", tail: "p0Rz", state: "cooling", inFlight: 0, detail: null },
  { number: 4, fingerprint: "d4e5f6a1b2c3", tail: "Ve2t", state: "ready", inFlight: 2, detail: null },
  { number: 5, fingerprint: "e5f6a1b2c3d4", tail: "q8Lw", state: "ready", inFlight: 1, detail: null },
  { number: 6, fingerprint: "f6a1b2c3d4e5", tail: "Hn5s", state: "ready", inFlight: 0, detail: null },
];

function clone<T>(value: T): T {
  if (value === undefined || value instanceof ArrayBuffer) return value;
  return JSON.parse(JSON.stringify(value)) as T;
}

/** `dev/mock.html?latex` opens the sample LaTeX paper (its PDF: dev/sample.pdf). */
const chatDefaults = { kind: "openai_compatible", wireApi: "chat", model: "", effort: "low", serviceTier: null, keyConcurrency: null, maxRetries: null } as const;
const PARAMS = new URLSearchParams(window.location.search);
const LATEX = PARAMS.has("latex");
const VIEW = PARAMS.get("view");
let exhibitId = 0;
/** `includes`: the sample paper also reads its appendix (and names a file
 * the project lacks, and one in a comment). */
const PAPER = PARAMS.has("includes")
  ? PAPER_FILE.replace(
      "\\bibliographystyle",
      "\\input{sections/appendix}\n% \\include{sections/appendix}\n\\input{sections/missing}\n\n\\bibliographystyle",
    )
  : PAPER_FILE;
/** `pending=N`: the last N paragraphs are still being translated. */
const PENDING = Number(PARAMS.get("pending") ?? 0);
/** With `failed=N` the last N paragraphs failed to translate (the provider answered with errors). */
const FAILED = Number(PARAMS.get("failed") ?? 0);
/** `assistbusy=N`: the assistant's first N tries meet a busy server and are retried. */
const ASSIST_BUSY = Number(PARAMS.get("assistbusy") ?? 0);
/** `zhfile`: the sample paper's Chinese version is the open file. */
const ZH_FILE = PARAMS.has("zhfile") && LATEX;
/** `wrong`: that Chinese file was taken for English. */
const WRONG = PARAMS.has("wrong");
/** `hold`: an edited paragraph waits out the translation delay before it is translated. */
const HOLD = PARAMS.has("hold");
/** `slow=MS`: the cache answers after MS milliseconds, with many groups (settings fill in late). */
const SLOW = Number(PARAMS.get("slow") ?? 0);
/** `active=mock`: the offline mock translates (the relay is not in use). */
const ACTIVE = PARAMS.get("active");
/** Figures come as TikZ with a color the template defined before xcolor (?figcolor). */
const FIGCOLOR = PARAMS.has("figcolor");
/** The check of an answer cannot repair it (?checkfail). */
const CHECKFAIL = PARAMS.has("checkfail");
/** Accept cannot check (the model unreachable). */
const CHECKERROR = PARAMS.has("checkerror");
/** Smart revert cannot check the preamble lines (model and build down). */
const TIDYFAIL = PARAMS.has("tidyfail");
/** The document compiles without errors, so a fix has nothing to do (?fixclean). */
const FIXCLEAN = PARAMS.has("fixclean");
/** Builds cannot take unsaved edits (a part included through a macro) (?leftout). */
const LEFTOUT = PARAMS.has("leftout");
/** No LibreOffice: a PowerPoint figure comes as its drawing (?nolo). */
const NOLO = PARAMS.has("nolo");
/** `clean`: the sample paper with its figure and references, so that it
 * compiles without an error (dev/sample-clean.pdf, dev/prompt-graph.pdf). */
const CLEAN = PARAMS.has("clean");
const language = () => (localStorage.getItem("biwrite.lang") === "zh" ? "zh" : "en");
const pdfOf = (zh: boolean) => `/dev/sample${CLEAN ? "-clean" : ""}${zh ? "-zh" : ""}.pdf`;
/** A provider of no particular service, for the user guide's pictures. */
const NEUTRAL = PARAMS.has("neutral");
const RELAY = NEUTRAL
  ? { name: "OpenAI (GPT-5)", url: "https://api.openai.com/v1", host: "api.openai.com", model: "gpt-5", file: "BiWrite" }
  : { name: "AnyRouter (GPT-6 Astra)", url: "https://anyrouter.top/v1", host: "anyrouter.top", model: "gpt-6-astra", file: "AnyRouter" };
/** An empty materials folder. */
const NOMATERIALS = PARAMS.has("nomaterials");

const FIGURE_SVG =
  '<svg xmlns="http://www.w3.org/2000/svg" width="300" height="80" viewBox="0 0 300 80"><rect width="100%" height="100%" fill="#fff"/><rect x="10" y="20" width="100" height="36" fill="#DCE6F2" stroke="#1F4E79"/><text x="60" y="43" font-size="12" text-anchor="middle">Paired run</text><rect x="190" y="20" width="100" height="36" fill="#fff" stroke="#404040"/><text x="240" y="43" font-size="12" text-anchor="middle">Faulty run</text><path d="M110 38H190" stroke="#404040"/></svg>';

/** The figure environment a figure file of `format` is inserted as. */
function figureEnvironment(format: string): string {
  const file = format === "pptx" && NOLO
    ? "\\IfFileExists{figures/fig_paired-runs.pdf}{\\includegraphics[width=\\linewidth]{figures/fig_paired-runs.pdf}}{\\fbox{\\parbox{0.9\\linewidth}{\\centering\\texttt{figures/fig\\_paired-runs.pptx}}}}"
    : "\\includegraphics[width=\\linewidth]{figures/fig_paired-runs.pdf}";
  return `\\begin{figure}[t]\n\\centering\n${file}\n\\caption{A faulty run and its paired run.}\n\\label{fig:paired-runs}\n\\end{figure}`;
}

const SAMPLE = `Graph neural networks can learn new tasks from a few examples in context.

This note collects open questions about whether the same idea transfers to graph neural networks. A graph lets the model use its message-passing machinery, which seems important.

How many examples per class are needed before accuracy saturates? Early results suggest that three to five are enough on citation graphs.`;

/** The sample paper's blocks, and the same blocks in Chinese (for the swapped view). */
const EN_BLOCKS = PAPER.match(/[^\n]+(?:\n[^\n]+)*/g) ?? [];

function chineseText(): string {
  const body = PAPER.indexOf("\\begin{document}");
  let at = 0;
  return EN_BLOCKS.map((b) => {
    const from = PAPER.indexOf(b, at);
    at = from + b.length;
    const kind = latexKind(b, body >= 0 && from < body);
    return kind.type === "paragraph" ? inPlace(b) : b;
  }).join("\n\n");
}

/** The block with each known English text replaced by its Chinese, its
 * LaTeX structure (\\section{…}, environments, labels) kept. */
function inPlace(block: string): string {
  const pairs = Object.entries(PAPER_ZH as Record<string, string>).sort((a, b) => b[0].length - a[0].length);
  let out = block;
  for (const [en, zh] of pairs) if (out.includes(en)) out = out.split(en).join(zh);
  return out;
}

/** The other way round. */
function inEnglish(block: string): string {
  const pairs = Object.entries(PAPER_ZH as Record<string, string>).sort((a, b) => b[1].length - a[1].length);
  let out = block;
  for (const [en, zh] of pairs) if (out.includes(zh)) out = out.split(zh).join(en);
  return out;
}

/** Indices (in `EN_BLOCKS`) of the sample paper's paragraphs. */
function paragraphIndices(): number[] {
  const body = PAPER.indexOf("\\begin{document}");
  let at = 0;
  const out: number[] = [];
  EN_BLOCKS.forEach((b, i) => {
    const from = PAPER.indexOf(b, at);
    at = from + b.length;
    if (latexKind(b, body >= 0 && from < body).type === "paragraph") out.push(i);
  });
  return out;
}

/** A part of the sample project, opened from the file menu. */
const APPENDIX_FILE = "sections/appendix.tex";
const PROJECT_FOLDER = "/Users/me/papers/gnn-icl";
const MAIN_FILE = ZH_FILE ? "paper_zh.tex" : "paper.tex";
const APPENDIX = `\\section{Appendix}
The appendix lists the datasets used in the experiments. Each dataset comes with its split and its number of classes.

We also report the running time of every method on each dataset, measured on one machine.

\\begin{table}
\\caption{Sample sizes}
\\end{table}

\\begin{figure}
\\caption{Example layout}
\\end{figure}
`;

const state = {
  /** Keys of the pool the author set aside, by fingerprint. */
  ignoredKeys: new Set<string>(),
  /** The key the pool last copied. */
  copied: null as string | null,
  /** The pictures of `missingimages` were downloaded. */
  imagesDownloaded: false,
  /** The project file open (relative), and the text each other one had. */
  file: "",
  files: {} as Record<string, string>,
  revealedFiles: [] as string[],
  /** The commands of the templates window, as called. */
  templateCalls: [] as [string, unknown][],
  exhibits: [] as { kind: string; file: string; title?: string; other?: string; popout: boolean }[],
  exhibit: null as Exhibit | null,
  exhibitMoves: [] as string[],
  /** The titles really shown, each when it was. */
  shownExhibits: [] as string[],
  compiledLangs: [] as string[],
  exhibitRoom: null as number[] | null,
  otherRequests: 0,
  fileRequests: [] as { paperOnly: boolean; hidden: string[] }[],
  sourceRequests: 0,
  direction: (ZH_FILE && !WRONG ? "zh-en" : "en-zh") as "en-zh" | "zh-en",
  /** The direction in which the editor holds the file's own language. */
  home: (ZH_FILE && !WRONG ? "zh-en" : "en-zh") as "en-zh" | "zh-en",
  /** Blocks still being translated (indices into the layout). */
  pending: new Set<number>(LATEX ? paragraphIndices().slice(-PENDING || paragraphIndices().length) : []),
  /** Blocks whose translation failed, which never finish by themselves. */
  failed: new Set<number>(LATEX && FAILED > 0 ? paragraphIndices().slice(-FAILED) : []),
  /** Blocks left in English by an early swap, filled in later. */
  kept: new Set<number>(),
  /** `keep` of each swap asked for, in order. */
  swaps: [] as boolean[],
  /** Edited blocks waiting out the translation delay, with the time they are released. */
  held: new Map<number, number>(),
  /** Calls of `translate_held`, and the delays set, in order (for UI tests). */
  heldCalls: 0,
  delays: [] as number[],
  /** PDFs read, per language, and clicks in a PDF looked up. */
  pdfReads: { en: 0, zh: 0 },
  inverse: 0,
  text: ZH_FILE ? "" : LATEX ? PAPER : SAMPLE,
  /** Paired with paper_zh.tex through the import button. */
  paired: false,
  /** Saves asked for (Save, Save As), the only writes of the document. */
  saves: 0,
  /** Changes made on disk elsewhere (for UI tests): the document's text
   * there, and whether the paired file changed; with the versions ignored. */
  disk: { document: null as string | null, mirror: false },
  ignored: { document: null as string | null, mirror: false },
  /** `overwrite` of each write of the paired file asked for. */
  mirrorWrites: [] as boolean[],
  /** Writes of the paired file still to be put off till the next save. */
  deferMirror: 0,
  /** `overwrite` and `overwriteMirror` of each Save. */
  saveArgs: [] as { overwrite: boolean; overwriteMirror: boolean }[],
  /** Answers checked by Accept, as asked for. */
  checks: [] as Record<string, unknown>[],
  /** The editor's text of each build asked for. */
  compiled: [] as string[],
  /** Keys given a new key in their place, by number. */
  swapped: [] as number[],
  /** Copies of figures saved, by kind, with the PNG's size. */
  figureSaves: [] as { kind: string; png: number }[],
  /** Copies into a new folder asked for, with the dialog's title. */
  projectCopies: [] as { kind: "save" | "export"; title: string }[],
  revision: 1,
  version: 1,
  nextRecord: 1,
  settings: {
    providers: [
      {
        id: "mock",
        name: "Mock (offline, reverses text)",
        kind: "mock",
        baseUrl: "",
        model: "reverse",
        temperature: 0,
        effort: "default",
        hasKey: false,
        keyCount: 0,
        keyNames: {},
        builtin: true,
        needsKey: false,
      },
      {
        id: "p-relay",
        name: RELAY.name,
        kind: "openai_compatible",
        wireApi: "responses",
        serviceTier: "priority",
        baseUrl: RELAY.url,
        model: RELAY.model,
        temperature: 0,
        effort: "high",
        keyConcurrency: 2,
        maxRetries: 10,
        hasKey: true,
        keyCount: 6,
        keyNames: {},
        builtin: false,
        needsKey: true,
      },
    ] as ProviderView[],
    activeProvider: ACTIVE === "mock" ? "mock" : "p-relay",
    activeLabel: ACTIVE === "mock" ? "Mock" : `${RELAY.name} · ${RELAY.model}`,
    concurrency: 4,
    docNote: "",
    presets: [
      {
        group: "platform",
        name: RELAY.name,
        kind: "openai_compatible",
        wireApi: "responses",
        baseUrl: RELAY.url,
        model: RELAY.model,
        effort: "high",
        serviceTier: "priority",
        keyConcurrency: 2,
        maxRetries: 10,
      },
      {
        group: "platform",
        name: "AnyRouter (Claude Fable 5.1)",
        kind: "anthropic",
        wireApi: "chat",
        baseUrl: "https://anyrouter.top",
        model: "claude-fable-5-1-reversed",
        effort: "high",
        serviceTier: null,
        keyConcurrency: 2,
        maxRetries: 10,
      },
      {
        group: "domestic",
        name: "DeepSeek",
        kind: "openai_compatible",
        wireApi: "chat",
        baseUrl: "https://api.deepseek.com/v1",
        model: "deepseek-chat",
        effort: "low",
        serviceTier: null,
        keyConcurrency: null,
        maxRetries: null,
      },
      { group: "official", name: "Google Gemini", baseUrl: "https://generativelanguage.googleapis.com/v1beta/openai", ...chatDefaults },
      { group: "official", name: "xAI", baseUrl: "https://api.x.ai/v1", ...chatDefaults },
      { group: "official", name: "Mistral", baseUrl: "https://api.mistral.ai/v1", ...chatDefaults },
      { group: "domestic", name: "智谱 GLM", baseUrl: "https://open.bigmodel.cn/api/paas/v4", ...chatDefaults },
      { group: "domestic", name: "Z.ai", baseUrl: "https://api.z.ai/api/paas/v4", ...chatDefaults },
      { group: "domestic", name: "豆包（火山方舟）", baseUrl: "https://ark.cn-beijing.volces.com/api/v3", ...chatDefaults },
      { group: "domestic", name: "MiniMax", baseUrl: "https://api.minimaxi.com/v1", ...chatDefaults },
      { group: "domestic", name: "MiniMax（国际）", baseUrl: "https://api.minimax.io/v1", ...chatDefaults },
      { group: "domestic", name: "腾讯混元", baseUrl: "https://api.hunyuan.cloud.tencent.com/v1", ...chatDefaults },
      { group: "domestic", name: "百度千帆", baseUrl: "https://qianfan.baidubce.com/v2", ...chatDefaults },
      { group: "domestic", name: "阶跃星辰", baseUrl: "https://api.stepfun.com/v1", ...chatDefaults },
      { group: "domestic", name: "通义千问（国际）", baseUrl: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1", ...chatDefaults },
      { group: "domestic", name: "Kimi（国际）", baseUrl: "https://api.moonshot.ai/v1", ...chatDefaults },
      { group: "platform", name: "硅基流动", baseUrl: "https://api.siliconflow.cn/v1", ...chatDefaults },
      { group: "platform", name: "ModelScope", baseUrl: "https://api-inference.modelscope.cn/v1", ...chatDefaults },
      { group: "platform", name: "Groq", baseUrl: "https://api.groq.com/openai/v1", ...chatDefaults },
      { group: "platform", name: "Together", baseUrl: "https://api.together.xyz/v1", ...chatDefaults },
      { group: "platform", name: "Fireworks", baseUrl: "https://api.fireworks.ai/inference/v1", ...chatDefaults },
      { group: "platform", name: "Cerebras", baseUrl: "https://api.cerebras.ai/v1", ...chatDefaults },
      { group: "local", name: "LM Studio", baseUrl: "http://localhost:1234/v1", ...chatDefaults },
      { group: "local", name: "vLLM", baseUrl: "http://localhost:8000/v1", ...chatDefaults },
    ],
    promptDir: "/Users/me/Library/Application Support/app.biwrite.desktop/prompts",
    assistantProvider: "",
    assistantLabel: `${RELAY.name} · ${RELAY.model}`,
    assistantReady: true,
    logDir: "/Users/me/Library/Logs/app.biwrite.desktop",
    requestLog: { enabled: true, persist: true } as LogSettings,
    batchSize: 3,
    translateDelay: 5,
    matchPool: true,
    effectiveConcurrency: 12,
    usableKeyCount: 6,
    poolConcurrency: 12,
    latex: { compileOnSave: true },
    // No notice of a newer version in the README's pictures.
    checkUpdates: !PARAMS.has("quiet"),
    closeToTray: true,
    keysInFile: true,
    assistedApply: true,
    version: "0.2.41",
  } as SettingsView,
  records: [] as RequestRecord[],
  /** Translations the assistant handed over (for UI tests). */
  offers: [] as { source: string; translation: string }[],
  /** The last assistant request (for UI tests). */
  lastAssist: null as Record<string, unknown> | null,
  testedKeys: [] as string[],
  testedProviders: [] as string[],
  /** What the repairs of the translated PDF applied and took back. */
  mirrorFixes: [] as unknown[],
  /** The preamble lines each smart revert was asked to check. */
  tidies: [] as string[],
  /** Reference images and papers taken from the materials folder. */
  materialsTaken: [] as string[],
};

/** Paragraphs separated by blank lines (LaTeX blocks get a rough kind). */
function layout(text: string): SegmentLayout[] {
  const out: SegmentLayout[] = [];
  const re = /[^\n]+(?:\n[^\n]+)*/g;
  const body = text.indexOf("\\begin{document}");
  let m: RegExpExecArray | null;
  let id = 1;
  while ((m = re.exec(text))) {
    const kind = LATEX ? latexKind(m[0], body >= 0 && m.index < body) : ({ type: "paragraph" } as const);
    out.push({ id: id++, kind, from: m.index, to: m.index + m[0].length });
  }
  return out;
}

function fakeChinese(source: string): string {
  // No prose, nothing to translate.
  if (/^\\begin\{document\}\s*\\maketitle\s*$/.test(source) || /^(%.*\n|\\(input|include)\{.*\}\n?)+$/.test(`${source}\n`)) return source;
  return `（译文）${source.slice(0, 40)}……`;
}

/** Real translations of the sample paper (dev/sample-zh.json), in the order they occur. */
function sampleChinese(source: string): string | null {
  const found = Object.entries(PAPER_ZH as Record<string, string>)
    .map(([en, zh]) => ({ at: source.indexOf(en), zh }))
    .filter((x) => x.at >= 0)
    .sort((a, b) => a.at - b.at);
  return found.length ? found.map((x) => x.zh).join("\n") : null;
}

/** What a LaTeX block is, roughly like the real segmenter. */
function latexKind(block: string, inPreamble: boolean): SegmentLayout["kind"] {
  if (inPreamble || /^\\(documentclass|usepackage|newcommand|title|author)/.test(block)) return { type: "skipped", reason: "preamble" };
  if (/^\\begin\{(equation|align)/.test(block)) return { type: "skipped", reason: "math" };
  if (/^\\begin\{table/.test(block)) return { type: "skipped", reason: "table" };
  if (/^\\(maketitle|bibliography|end\{document)/.test(block)) return { type: "skipped", reason: "markup" };
  return { type: "paragraph" };
}

function snapshot(full = true): Snapshot {
  const segs = layout(state.text);
  const states: SegmentState[] = segs.map((s) => {
    const source = state.text.slice(s.from, s.to);
    const skipped = s.kind.type === "skipped";
    const index = segs.indexOf(s);
    // The Chinese file's own language is Chinese: its translation is English.
    const chineseSource = state.direction === "zh-en";
    // A translation the assistant handed over wins.
    const offered = state.offers.find((o) => o.source.trim() === source.trim())?.translation;
    const shown =
      offered ??
      (chineseSource ? (EN_BLOCKS[index] ?? source) : ((LATEX ? sampleChinese(source) : null) ?? fakeChinese(source)));
    const waiting = !chineseSource && state.pending.has(index);
    const failed = !skipped && !chineseSource && state.failed.has(index);
    const filling = chineseSource && state.kept.has(index);
    const holding = !skipped && !chineseSource && state.held.has(index);
    return {
      id: s.id,
      version: state.version++,
      status: skipped
        ? "skipped"
        : failed
          ? "error"
          : waiting || filling
            ? "translating"
            : holding
              ? "queued"
              : "translated",
      text: skipped || waiting || failed ? null : shown,
      partial: false,
      error: failed ? "provider server error (HTTP 500)" : null,
    };
  });
  return {
    document: 1,
    revision: state.revision++,
    mode: LATEX ? "latex" : "plain",
    direction: state.direction,
    full,
    layout: segs,
    states,
    usage: { requests: state.records.length, inputTokens: 1200, outputTokens: 300, cacheHits: 2 },
  };
}

function session(): SessionView {
  // A pair's swap opens the other file.
  const swappedPair = state.paired && state.direction !== (ZH_FILE && !WRONG ? "zh-en" : "en-zh");
  const own = ZH_FILE ? "paper_zh.tex" : LATEX ? "paper.tex" : "notes.txt";
  const other = ZH_FILE ? "paper.tex" : "paper_zh.tex";
  const name = state.file ? state.file.split("/").pop()! : swappedPair ? other : own;
  return {
    path: LATEX ? `/Users/me/papers/gnn-icl/${state.file || name}` : "/Users/me/paper/notes.txt",
    name,
    text: state.text,
    dirty: false,
    autoTranslate: true,
    lineEnding: "lf",
    bom: false,
    pair: state.paired ? { ...PAIR, ...(swappedPair ? { path: `/Users/me/papers/gnn-icl/${own}`, name: own } : {}) } : null,
    home: state.home,
    otherLanguage: otherLanguage(),
    snapshot: snapshot(),
  };
}

/** Paragraphs kept in the other language that a save writes as they are (the file's own language edited). */
function otherLanguage(): number {
  return state.direction === state.home ? state.kept.size : 0;
}

const PAIR = { path: "/Users/me/papers/gnn-icl/paper_zh.tex", name: "paper_zh.tex", paired: 21, units: 21, unpaired: [], dirty: false };

/** What each PDF was built from, as the backend records it. */
type Built = { source: "files" | "translation"; direction: "en-zh" | "zh-en" };
const built: Record<"en" | "zh", Built | null> = { en: null, zh: null };

function sourceNow(lang: "en" | "zh"): Built["source"] {
  const fileLang = state.home === "zh-en" ? "zh" : "en";
  return state.paired || lang === fileLang ? "files" : "translation";
}

/** As `build_is_current`: built from something else now, or (without a pair) for the other editing language. */
function stalePdf(lang: unknown): boolean {
  const b = built[lang === "zh" ? "zh" : "en"];
  if (!b) return false;
  return b.source !== sourceNow(lang === "zh" ? "zh" : "en") || (!state.paired && b.direction !== state.direction);
}

/** The sample paper with Chinese paragraphs, except the blocks in `keep`. */
function chineseKeeping(keep: Set<number>): string {
  const zh = chineseText().split("\n\n");
  return EN_BLOCKS.map((b, i) => (keep.has(i) ? b : (zh[i] ?? b))).join("\n\n");
}

/** Put the kept blocks in Chinese one after another, as their translations arrive. */
function fillKept(): number {
  const zh = chineseText().split("\n\n");
  const kept = [...state.kept];
  kept.forEach((index, k) => {
    setTimeout(() => {
      if (!state.kept.has(index)) return;
      const segs = layout(state.text);
      const seg = segs[index];
      if (!seg) return;
      if (zh[index] === EN_BLOCKS[index]) {
        // Nothing to put in (the engine sends no fill then): just done.
        state.kept.delete(index);
        void emit("segment-states", snapshot().states);
        return;
      }
      void emit("segment-fills", [{ id: seg.id, old: EN_BLOCKS[index], new: zh[index] }]);
    }, 1400 + 700 * k);
  });
  return kept.length;
}

/** Hold the blocks edited from `before` to `state.text` for the translation delay (`hold`). */
function holdEdited(before: string): void {
  const delay = state.settings.translateDelay * 1000;
  if (!HOLD || delay === 0 || state.direction !== state.home) return;
  const old = layout(before).map((s) => before.slice(s.from, s.to));
  const until = Date.now() + delay;
  layout(state.text).forEach((s, i) => {
    if (s.kind.type === "paragraph" && state.text.slice(s.from, s.to) !== old[i]) state.held.set(i, until);
  });
  setTimeout(() => releaseHeld(false), delay + 20);
}

/** Translate the held blocks whose time is up (or all of them). Their translations arrive at once. */
function releaseHeld(all: boolean): number {
  const now = Date.now();
  const due = [...state.held].filter(([, until]) => all || until <= now).map(([i]) => i);
  for (const i of due) state.held.delete(i);
  if (due.length > 0) void emit("segment-states", snapshot().states);
  return due.length;
}

/** Translations of the pending blocks arrive. */
function finishPending(delay: number): number {
  const n = state.pending.size;
  setTimeout(() => {
    state.pending.clear();
    if (state.direction === state.home) void emit("segment-states", snapshot().states);
  }, delay);
  return n;
}

/** Share of Han characters against English words, as the Rust side judges. */
function chineseShare(text: string): number {
  const han = (text.match(/[\u3400-\u9fff]/g) ?? []).length;
  const letters = (text.match(/[A-Za-z]/g) ?? []).length;
  return han + letters / 5 > 0 ? han / (han + letters / 5) : 0;
}

/** A finished request as the Rust side would report it. */
export function fakeRecord(over: Partial<RequestRecord> = {}): RequestRecord {
  const id = state.nextRecord++;
  return {
    id,
    startedAt: Date.now() - 1000 * (10 - id),
    purpose: "translate",
    provider: RELAY.name,
    wire: "responses",
    endpoint: `${RELAY.host}/v1/responses`,
    key: { number: ((id - 1) % 6) + 1, count: 6, tail: POOL[(id - 1) % 6].tail, fingerprint: POOL[(id - 1) % 6].fingerprint },
    request: { model: RELAY.model, effort: "high", serviceTier: "priority" },
    response: { model: RELAY.model, effort: "high", serviceTier: "default" },
    httpStatus: 200,
    state: "ok",
    error: null,
    durationMs: 6000 + id * 731,
    firstTokenMs: 4200,
    usage: { inputTokens: 91, cachedTokens: 0, outputTokens: 136, reasoningTokens: 118 },
    promptChars: 420,
    outputChars: 18,
    notes: [],
    system: "You translate academic English into Chinese for the author.",
    user: "<source>\nGraph neural networks can learn new tasks from a few examples in context.\n</source>",
    output: "图神经网络可以从上下文中的少量示例学习新任务。",
    ...over,
  };
}

function seedRecords(): void {
  state.records = [
    fakeRecord(),
    fakeRecord({
      state: "error",
      error: "rate limited by the provider",
      response: { model: RELAY.model, effort: "high", serviceTier: "auto" },
      usage: { inputTokens: null, cachedTokens: null, outputTokens: null, reasoningTokens: null },
      notes: [`stream error rate_limit_exceeded: Your requests to ${RELAY.model} have exceeded token rate limit.`, "key 2 of 3 set aside: retrying with another key"],
      durationMs: 1900,
      firstTokenMs: null,
    }),
    fakeRecord(),
    fakeRecord({ purpose: "polish", response: { model: `${RELAY.model}-2026-09`, effort: "medium", serviceTier: null } }),
    fakeRecord({
      provider: "DeepSeek",
      wire: "chat",
      endpoint: "api.deepseek.com/v1/chat/completions",
      key: { number: 1, count: 1, tail: "9f3c", fingerprint: "d41d8cd98f00" },
      request: { model: "deepseek-chat", effort: null, serviceTier: null },
      response: { model: "deepseek-chat", effort: null, serviceTier: null },
      usage: { inputTokens: 210, cachedTokens: 128, outputTokens: 64, reasoningTokens: null },
    }),
    fakeRecord({ state: "in_flight", durationMs: null, firstTokenMs: null, httpStatus: null, response: { model: null, effort: null, serviceTier: null }, usage: { inputTokens: null, cachedTokens: null, outputTokens: null, reasoningTokens: null } }),
  ];
  // `logrows=N`: at least N records. `logpurposes`: tests too.
  for (let n = Number(PARAMS.get("logrows") ?? 0) - state.records.length; n > 0; n--) state.records.push(fakeRecord());
  if (PARAMS.has("logpurposes")) {
    state.records.push(fakeRecord({ purpose: "test" }), fakeRecord({ purpose: "test" }), fakeRecord({ purpose: "test" }));
  }
}

let nextJob = 1;
/** The translation of the whole paper under way. */
let projectRun: { projectDir: string; direction: string; status: string; totalFiles: number; completedFiles: number; totalSegments: number; completedSegments: number; cachedSegments: number; failedSegments: number; currentFile: string | null; failedFiles: unknown[] } | null = null;
let projectTimer = 0;

/** Paragraph (blank-line separated) around `pos`, as [from, to). */
function paragraphAround(text: string, pos: number): [number, number] {
  const start = text.lastIndexOf("\n\n", Math.max(0, pos - 1));
  const from = start < 0 ? 0 : start + 2;
  const end = text.indexOf("\n\n", pos);
  return [from, end < 0 ? text.length : end];
}

/** Word diff by common prefix and suffix (enough for the mock). */
function roughDiff(a: string, b: string): { kind: string; text: string }[] {
  const wa = a.split(/(\s+)/);
  const wb = b.split(/(\s+)/);
  let p = 0;
  while (p < wa.length && p < wb.length && wa[p] === wb[p]) p++;
  let q = 0;
  while (q < wa.length - p && q < wb.length - p && wa[wa.length - 1 - q] === wb[wb.length - 1 - q]) q++;
  const parts = [
    { kind: "equal", text: wa.slice(0, p).join("") },
    { kind: "delete", text: wa.slice(p, wa.length - q).join("") },
    { kind: "insert", text: wb.slice(p, wb.length - q).join("") },
    { kind: "equal", text: wa.slice(wa.length - q).join("") },
  ];
  return parts.filter((x) => x.text);
}

const POLISHED: Record<string, { revision: string; translation: string; zh: string[]; en: string[] }> = {
  default: {
    revision: "This note asks whether the same idea transfers to graph neural networks. A graph lets the model use message passing, which the results below show to matter.",
    translation: "本文探讨同样的思路能否迁移到图神经网络。图结构使模型能够利用消息传递，下文结果表明这一点很重要。",
    zh: ["首句直接陈述研究问题，删去“收集开放问题”的铺垫。", "将“seems important”改为可核验的说法，指向后文结果。"],
    en: ["The first sentence states the question instead of announcing a collection of questions.", "Replaced “seems important” with a checkable statement that points to the results."],
  },
};

/** `clean`: answers that fit the sample paper, for pictures of the app. */
function sensible(action: string, original: string, instruction: string): (typeof POLISHED)[string] | null {
  const asked = "We answer this question affirmatively.";
  if (!original.includes(asked)) return null;
  if (action === "mirror")
    return {
      revision: original.replace("threefold", "fourfold"),
      translation: instruction,
      zh: ["贡献的个数由三改为四，其余文字不变。"],
      en: ["The number of contributions is four instead of three; nothing else changes."],
    };
  const all = original !== asked;
  return {
    revision: original.replace(asked, "We show that the answer is yes."),
    translation: all ? "我们证明答案是肯定的。我们的贡献有三个方面……" : "我们证明答案是肯定的。",
    zh: ["直接给出上一段问题的答案，删去 affirmatively。", "论断不变，没有新增内容。"],
    en: ["States the answer to the question above directly, without “affirmatively”.", "The claim is unchanged and nothing is added."],
  };
}

/** What the stand-in writes for "Write": two paragraphs and their Chinese. */
const WRITTEN = {
  revision:
    "Graph learning tasks change faster than labelled data can be collected. A citation graph gains new topics every month, and a molecule graph gains new properties with every assay, yet a trained graph neural network answers only the label set it was trained on.\n\n" +
    "We close this gap with prompt graphs. Instead of retraining, the model reads a handful of labelled example nodes attached to the query and predicts the new labels from them. Section~\\ref{sec:method} builds the prompt graph, and Section~\\ref{sec:experiments} shows that four benchmarks need no gradient update.",
  translation:
    "图学习任务的变化快于标注数据的积累。引文图每个月都有新主题，分子图每做一次实验就多出新的性质，而训练好的图神经网络只能回答训练时的标签集合。\n\n" +
    "我们用提示图弥补这一差距。模型不再重新训练，而是读取附在查询节点上的少量带标签示例节点，并据此预测新的标签。第~\\ref{sec:method}~节给出提示图的构建方法，第~\\ref{sec:experiments}~节表明四个基准都无需梯度更新。",
  zh: ["仿照参照论文引言的写法，先用两个具体场景说明问题，再给出方法。", "结果与引用都指向论文已有的小节，没有新增数字。"],
  en: ["Follows the reference introduction: two concrete settings state the problem, then the method answers it.", "Results and references point to the paper's own sections; no new numbers."],
};

/** A reference paper as `load_reference` returns it. */
const UNICLEAN = `\\section{Introduction}
Data cleaning is a crucial step in the data analysis pipeline. Real-world tables contain missing values, typos and violated constraints, and every downstream model inherits them.

We present UniClean, a cleaning system that composes operators into a pipeline and decides which operator to apply to each record.`;

const TABLE =
  "\\begin{table}[t]\n  \\centering\n  \\caption{Accuracy on four benchmarks (\\%).}\n  \\label{tab:accuracy}\n  \\begin{tabular}{lrrrr}\n    \\toprule\n    Method & Cora & CiteSeer & PubMed & arXiv \\\\\n    \\midrule\n    Fine-tuning & 71.2 & 63.5 & 70.1 & 55.4 \\\\\n    Ours (in-context) & 70.8 & 64.1 & 69.7 & 56.0 \\\\\n    \\bottomrule\n  \\end{tabular}\n\\end{table}";

/** What a diagram of the paired runs shows. */
const FIGURE_NOTES = {
  zh: ["两个框分别是故障运行和配对运行，箭头标出两者之差。"],
  en: ["Two boxes for the faulty run and its paired run, with an arrow for their difference."],
};
const TABLE_NOTES = {
  zh: ["三线表，两行方法对比四个基准，数值取自第 4 节。"],
  en: ["A booktabs table: two methods on four benchmarks, numbers from Section 4."],
};

const TIKZ =
  "\\begin{figure}[t]\n  \\centering\n  \\begin{tikzpicture}\n    \\node[draw, fill=subsectioncolor!20] (a) {Paired run};\n    \\node[draw, right=of a] (b) {Faulty run};\n    \\draw[-{Stealth}] (a) -- (b);\n  \\end{tikzpicture}\n  \\caption{A faulty run and its paired run.}\n  \\label{fig:paired}\n\\end{figure}";

/** A fix's change of line `index` (0-based) of `text` to `line`, as the backend gives it. */
function mockHunk(text: string, index: number, line: string) {
  const lines = text.split(/(?<=\n)/);
  const old = lines[index];
  const now = `${line}${old.endsWith("\n") ? "\n" : ""}`;
  return {
    line: index + 1,
    old,
    new: now,
    before: lines.slice(Math.max(0, index - 2), index).join(""),
    after: lines.slice(index + 1, index + 3).join(""),
    diff: roughDiff(old, now),
  };
}

function emitLater(delay: number, payload: unknown): void {
  setTimeout(() => void emit("assist", clone(payload)), delay);
}

let nextBuild = 1;

function wait(ms: number): Promise<void> {
  return new Promise((done) => setTimeout(done, ms));
}

/** UTF-16 range of the sentence of the sample text that holds `words`. */
function sentenceOf(words: string): { from: number; to: number } {
  const text = state.text;
  const probe = words.trim().split(/\s+/).slice(0, 4).join(" ");
  const at = probe ? text.indexOf(probe) : -1;
  const pos = at >= 0 ? at : text.indexOf("We answer");
  const from = Math.max(text.lastIndexOf(". ", pos) + 2, text.lastIndexOf("\n", pos) + 1);
  const end = text.indexOf(". ", pos);
  const nl = text.indexOf("\n", pos);
  const to = Math.min(end < 0 ? text.length : end + 1, nl < 0 ? text.length : nl);
  return { from, to };
}

/** ?import=noMain makes picking an archive fail, ?import=notUtf8 importing it. */
const IMPORT_ERROR = PARAMS.get("import");

let TEMPLATES: TemplateView[] = [
  { id: "iclr2027", builtin: true, name: "ICLR 2027", description: "Official ICLR 2027 conference template with natbib and the ICLR math commands.", main: "iclr2027_conference.tex", engine: "pdflatex", source: "https://github.com/ICLR/Master-Template", files: 7, bytes: 134_000 },
  { id: "icml2027", builtin: true, name: "ICML 2027", description: "Official ICML 2027 style files (version 2 of 2026-12-02) with the example paper.", main: "example_paper.tex", engine: "pdflatex", source: "https://icml.cc/Conferences/2027/AuthorInstructions", files: 8, bytes: 131_000 },
  { id: "ieee-tii", builtin: true, name: "IEEE TII (Transactions on Industrial Informatics)", description: "IEEE TII article class (ieeecolor with the TII header) and IEEEtran references, with a short skeleton paper.", main: "main.tex", engine: "pdflatex", source: "https://www.ieee-ies.org/pubs/transactions-on-industrial-informatics", files: 6, bytes: 921_000 },
  { id: "ieee-tkde", builtin: true, name: "IEEE TKDE (Transactions on Knowledge and Data Engineering)", description: "The LaTeX template IEEE lists for TKDE (Computer Society journals), with IEEEtran v1.8b and its reference style.", main: "bare_jrnl_new_sample4.tex", engine: "pdflatex", source: "https://template-selector.ieee.org", files: 4, bytes: 403_000 },
  { id: "pvldb", builtin: true, name: "VLDB (PVLDB Vol. 20, 2027)", description: "Official PVLDB template: acmart v2.19 (sigconf) with pvldb.sty, ACM reference format.", main: "main.tex", engine: "pdflatex", source: "https://github.com/vldbproceedings/VLDB-Template", files: 6, bytes: 469_000 },
  { id: "vldbj", builtin: true, name: "VLDBJ (The VLDB Journal)", description: "Official VLDB Journal template: svjour3 v3.2 in two columns, with the Springer reference styles.", main: "template.tex", engine: "pdflatex", source: "https://link.springer.com/journal/778/submission-guidelines", files: 7, bytes: 149_000 },
  { id: "my-lab-thesis", builtin: false, name: "My lab thesis", description: "", main: "thesis.tex", engine: "xelatex", files: 23, bytes: 2_400_000 },
];

const RELEASES = [
  { tag: "v0.2.42", name: "BiWrite 0.2.42", version: "0.2.42", prerelease: false, date: "2026-12-30", notes: "The request log gives its height to the table.", relation: "newer", asset: { name: "BiWrite_0.2.42_universal.dmg", size: 24_800_000, sha256: "a4f1…" } },
  { tag: "v0.2.42-beta.1", name: "BiWrite 0.2.42 beta 1", version: "0.2.42-beta.1", prerelease: true, date: "2026-12-30", notes: "Branch build.", relation: "newer", asset: { name: "BiWrite_0.2.42-beta.1_universal.dmg", size: 24_800_000, sha256: "9e01…" } },
  { tag: "v0.2.41", name: "BiWrite 0.2.41", version: "0.2.41", prerelease: false, date: "2026-12-30", notes: "Templates of any venue, imported from the official package.", relation: "current", asset: { name: "BiWrite_0.2.41_universal.dmg", size: 24_800_000, sha256: null } },
  { tag: "v0.2.40", name: "BiWrite 0.2.40", version: "0.2.40", prerelease: false, date: "2026-12-30", notes: "Figures and tables side by side, and the outline in either language.", relation: "older", asset: { name: "BiWrite_0.2.40_universal.dmg", size: 24_700_000, sha256: null } },
];

let mockScan = 0;
const mockImported = new Set<string>();
let mockRows: { site: string; model: string }[] = [];
let updateProgress: import("../lib/types").UpdateProgress | null = null;
const handlers: Record<string, (args: Args) => unknown> = {
  update_progress: () => updateProgress,
  list_releases: async () => {
    await wait(500);
    return { current: "0.2.41", releases: RELEASES };
  },
  install_release: async (a) => {
    const release = RELEASES.find((r) => r.tag === a.tag)!;
    const total = release.asset.size;
    if (updateProgress) throw new Error("An update is already in progress.");
    try {
      for (let i = 0; i <= 10; i++) {
        if (i) await wait(120);
        updateProgress = { tag: release.tag, received: (total * i) / 10, total };
        void emit("update-progress", updateProgress);
      }
    } finally {
      updateProgress = null;
      void emit("update-progress", null);
    }
    return { version: release.version, relaunch: true, quitting: false, file: null };
  },
  relaunch: () => null,
  set_check_updates: (a) => {
    state.settings.checkUpdates = Boolean(a.on);
    return state.settings;
  },
  latex_status: () => ({
    found: true,
    distribution: "TeX Live 2023",
    bin: "/Library/TeX/texbin",
    latexmk: true,
    synctex: true,
    engines: ["pdflatex", "xelatex", "lualatex"],
    customBin: null,
    compileOnSave: state.settings.latex.compileOnSave,
  }),
  latex_set_compile_on_save: (a) => {
    state.settings.latex.compileOnSave = Boolean(a.on);
    return null;
  },
  latex_choose_bin: () => handlers.latex_status({}),
  latex_reset_bin: () => handlers.latex_status({}),
  latex_project: () => {
    if (!LATEX) return null;
    return { folder: PROJECT_FOLDER, root: MAIN_FILE, current: state.file || MAIN_FILE, engine: ZH_FILE ? "xelatex" : "pdflatex", files: [MAIN_FILE, APPENDIX_FILE, ...(PARAMS.has("backups") ? ["_backup_old/copy.tex"] : [])], aside: PARAMS.has("backups") ? ["_backup_old/copy.tex"] : [] };
  },
  latex_files: (a) => {
    if (!LATEX) return null;
    const paperOnly = Boolean(a.paperOnly);
    const hidden = (a.hidden ?? []) as string[];
    state.fileRequests.push({ paperOnly, hidden });
    const files = [MAIN_FILE, APPENDIX_FILE, "figures/figure10.pdf", "figures/figure2.pdf", "figures/layout.png", "refs.bib", "layout.sty"];
    if (!paperOnly) files.push("_backup_old/copy.tex", "_backup_old/copy.pdf", "notes.md", "plot.py");
    const visible = files.filter(file => !paperOnly || file === state.file ||
      (file === APPENDIX_FILE && PARAMS.has("includes")) || !hidden.some(dir => file.startsWith(`${dir}/`)));
    if (state.file && !visible.includes(state.file)) visible.push(state.file);
    return { folder: PROJECT_FOLDER, files: visible, truncated: false };
  },
  latex_sources: () => {
    if (!LATEX) return null;
    state.sourceRequests++;
    const textOf = (file: string, fallback: string) =>
      file === (state.file || MAIN_FILE) ? state.text : state.files[file] ?? fallback;
    return { folder: PROJECT_FOLDER, root: MAIN_FILE, files: [
      { file: MAIN_FILE, text: textOf(MAIN_FILE, PAPER) },
      { file: APPENDIX_FILE, text: textOf(APPENDIX_FILE, APPENDIX) },
    ] };
  },
  // Where the Chinese has a picture of its own, that is the author's.
  latex_other_sources: () => {
    state.otherRequests++;
    const toZh = state.direction === "en-zh";
    const turned = (text: string) => toZh ? inPlace(text).replace("figures/prompt_graph", "figures/prompt_graph_zh") : inEnglish(text);
    const own = handlers.latex_sources({}) as { folder: string; root: string; files: { file: string; text: string }[] } | null;
    return {
      current: LATEX ? state.file || MAIN_FILE : "",
      text: turned(state.text),
      project: own && { ...own, files: own.files.map(({ file, text }) => ({ file, text: turned(text) })) },
    };
  },
  // `?view=table|table-zh|image|pages`: the page of a window that shows one.
  exhibit_show: (a) => {
    const ask = a.ask as { kind: string; file: string; title?: string; other?: string };
    const popout = Boolean(a.popout);
    state.exhibitRoom = a.room as number[] | null;
    state.exhibits.push({ ...ask, popout });
    const edited = state.direction === "zh-en" ? "zh" : "en";
    const lang = ask.other === undefined ? edited : edited === "zh" ? "en" : "zh";
    if (ask.kind === "float" && PARAMS.has("unbuilt") && !built[lang]) return { here: null, needsPdf: true };
    state.shownExhibits.push(ask.title ?? ask.file);
    state.exhibit = exhibitOf(ask.kind === "file" ? (ask.file.endsWith(".pdf") ? "pages" : "image") : CLEAN && /prompt graph|提示图/.test(ask.title ?? "") ? "figure" : "table", ask.title ?? ask.file);
    return { here: popout ? null : state.exhibit, needsPdf: false };
  },
  exhibit_get: () => (state.exhibit ??= VIEW ? exhibitOf(VIEW, EXHIBITS[VIEW] ?? EXHIBITS.table) : null),
  exhibit_data: async () => {
    if (state.exhibit?.parts[0].mime === "application/pdf") {
      const zh = VIEW ? VIEW.endsWith("-zh") : /[\u4e00-\u9fff]/.test(state.exhibit.title);
      const figure = CLEAN && state.exhibit.parts[0].boxes.length === 0;
      return (await fetch(figure ? `/dev/prompt-graph${zh ? "-zh" : ""}.pdf` : pdfOf(zh))).arrayBuffer();
    }
    const svg = "<svg xmlns='http://www.w3.org/2000/svg' width='420' height='260'><rect width='420' height='260' fill='#eef'/><circle cx='210' cy='130' r='90' fill='#2b4a8b'/></svg>";
    return new TextEncoder().encode(svg).buffer;
  },
  exhibit_reveal: () => {
    state.revealedFiles.push(state.exhibit?.parts[0].name ?? "");
    return null;
  },
  exhibit_pop: () => {
    state.exhibitMoves.push("pop");
    return null;
  },
  exhibit_dock: () => {
    state.exhibitMoves.push("dock");
    return null;
  },
  exhibit_close: () => {
    state.exhibitMoves.push("close");
    return null;
  },
  latex_reveal_file: (a) => {
    state.revealedFiles.push(String(a.file));
    return null;
  },
  // Another file of the project: the open one keeps its text for later.
  latex_open: (a) => {
    const main = ZH_FILE ? "paper_zh.tex" : "paper.tex";
    const file = String(a.file);
    const now = state.file || main;
    if (file === now) return session();
    state.files[now] = state.text;
    state.file = file === main ? "" : file;
    state.text = state.files[file] ?? (file === APPENDIX_FILE ? APPENDIX : PAPER);
    state.pending.clear();
    state.failed.clear();
    return session();
  },
  latex_open_folder: () => ({ view: session(), opened: true }),
  latex_compile: async (a): Promise<BuildView> => {
    const lang = a.lang === "zh" ? "zh" : "en";
    state.compiled.push(String(a.text));
    state.compiledLangs.push(lang);
    const record: Built = { source: sourceNow(lang), direction: state.direction };
    await wait(1200);
    built[lang] = record;
    const zh = a.lang === "zh";
    return {
      id: nextBuild++,
      lang: zh ? "zh" : "en",
      outcome: CLEAN ? "ok" : "errors",
      hasPdf: true,
      stale: false,
      issues: CLEAN ? [] : [
        { severity: "error", file: "paper.tex", line: 45, message: "Package pdftex.def Error: File `figures/prompt_graph.pdf' not found: using draft setting.", here: true },
        { severity: "warning", file: null, line: 23, message: "Citation `kipf2017gcn' on page 1 undefined on input line 23.", here: true },
        { severity: "warning", file: null, line: 26, message: "Reference `sec:experiments' on page 1 undefined on input line 26.", here: true },
        { severity: "box", file: null, line: 61, message: "Overfull \\hbox (3.97pt too wide) in paragraph at lines 61--62", here: false },
      ],
      durationMs: zh ? 3400 : 1830,
      tool: zh ? "latexmk -xelatex" : "latexmk -pdf",
      engine: zh ? "xelatex" : "pdflatex",
      root: "paper.tex",
      untranslated: zh && !CLEAN ? 2 : 0,
      output: "",
      projectRc: PARAMS.has("rc") ? "latexmkrc" : null,
      unsavedLeftOut: LEFTOUT,
    };
  },
  latex_cancel: () => null,
  latex_export_tex: () => "/Users/me/papers/gnn-icl/paper_zh.tex",
  latex_save_flat: () => "/Users/me/papers/gnn-icl/paper-merged.tex",
  // `missingimages`: two pictures named with their web addresses, there
  // once downloaded.
  latex_missing_images: () =>
    PARAMS.has("missingimages") && !state.imagesDownloaded
      ? [
          { file: "editor.jpg", url: "https://example.org/images/editor.jpg" },
          { file: "assistant.jpg", url: "https://example.org/images/assistant.jpg" },
        ]
      : [],
  latex_download_images: () => {
    state.imagesDownloaded = true;
    return [
      { file: "editor.jpg", error: null },
      { file: "assistant.jpg", error: null },
    ];
  },
  // The whole paper: the appendix (half translated) where the main file
  // reads it, and the main file's paragraph before the appendix.
  latex_paper: () => {
    if (!LATEX) return null;
    const block = (text: string, source: string, translation: string | null, heading = false) => {
      const at = text.indexOf(source);
      return { from: at, to: at + source.length, heading, source, translation };
    };
    if (state.file === APPENDIX_FILE) {
      const asked = "We answer this question affirmatively.";
      return {
        before: [{ file: "paper.tex", blocks: [block(PAPER, asked, "我们对这个问题给出肯定的回答。")] }],
        after: [],
        inside: [],
      };
    }
    const appendix = {
      file: APPENDIX_FILE,
      blocks: [
        block(APPENDIX, "Appendix", "附录", true),
        block(
          APPENDIX,
          "The appendix lists the datasets used in the experiments. Each dataset comes with its split and its number of classes.",
          "附录列出实验所用的数据集，每个数据集附有划分方式和类别数。",
        ),
        block(APPENDIX, "We also report the running time of every method on each dataset, measured on one machine.", null),
      ],
    };
    return { before: [], after: [], inside: PARAMS.has("includes") ? [{ name: "sections/appendix", parts: [appendix] }] : [] };
  },
  latex_export_project: (a) => {
    state.projectCopies.push({ kind: "export", title: String(a.title) });
    return {
      folder: "/Users/me/papers/gnn-icl-copy",
      copied: 7,
      leftOut: [],
      saved: null,
      exported: "/Users/me/papers/gnn-icl-copy/paper_zh.tex",
    };
  },
  import_mirror: () => {
    state.paired = true;
    return session();
  },
  save_translation: () => {
    state.paired = true;
    return session();
  },
  close_mirror: () => {
    state.paired = false;
    return null;
  },
  // How a file changed on disk: a line the other program rewrote.
  disk_diff: (a) => {
    const changed = a.which === "mirror" ? state.paired && state.disk.mirror : state.disk.document !== null;
    if (!changed) return [];
    const before = a.which === "mirror" ? "我们给出肯定的回答。" : "We answer this question affirmatively.";
    const after = a.which === "mirror" ? "我们的回答是肯定的。" : "We answer this question in the affirmative.";
    return [
      {
        line: 31,
        old: `${before}\n`,
        new: `${after}\n`,
        before: "",
        after: "",
        diff: [
          { kind: "delete", text: before },
          { kind: "insert", text: after },
          { kind: "equal", text: "\n" },
        ],
      },
    ];
  },
  check_disk: () => {
    const document = state.disk.document !== null && state.disk.document !== state.ignored.document;
    const mirror = state.paired && state.disk.mirror && !state.ignored.mirror;
    return { document, mirror, documentStamp: document ? "d" : "", mirrorStamp: mirror ? "m" : "" };
  },
  ignore_disk: (a) => {
    const which = a.which as { document: boolean; mirror: boolean };
    if (which.document) state.ignored.document = state.disk.document;
    if (which.mirror) state.ignored.mirror = state.disk.mirror;
    return null;
  },
  reload_document: () => state.disk.document ?? state.text,
  adopt_disk: (a) => {
    if (state.disk.document !== null && state.disk.document !== String(a.text)) return null;
    state.text = String(a.text);
    state.disk.document = null;
    state.ignored.document = null;
    return "lf";
  },
  reopen_file: () => {
    if (state.disk.document !== null) state.text = state.disk.document;
    state.disk = { document: null, mirror: false };
    state.ignored = { document: null, mirror: false };
    state.direction = state.home;
    return session();
  },
  reload_mirror: (a) => {
    if (!state.paired) return null;
    state.disk.mirror = false;
    state.ignored.mirror = false;
    state.text = String(a.text);
    return session();
  },
  save_file: (a) => {
    state.saveArgs.push({ overwrite: Boolean(a.overwrite), overwriteMirror: Boolean(a.overwriteMirror) });
    if (!a.overwrite && state.disk.document !== null) throw new Error("changed on disk");
    state.disk.document = null;
    state.ignored.document = null;
    state.saves++;
    state.text = String(a.text);
    const view = session();
    // A paired file changed elsewhere is not written over, unless asked to.
    const refused = state.disk.mirror && !a.overwriteMirror;
    if (state.paired && !refused) state.disk.mirror = false;
    const mirror = !state.paired
      ? null
      : refused
        ? { name: "paper_zh.tex", written: false, pending: 0, changed: 0, leftOut: 0, problem: "changedOnDisk", deferred: false, behind: true }
        : { name: "paper_zh.tex", written: true, pending: 0, changed: 1, leftOut: 0, problem: null, deferred: false, behind: false };
    return { path: view.path, name: view.name, suggestedMode: view.snapshot.mode, mirror, otherLanguage: view.otherLanguage };
  },
  save_file_as: (a) => {
    state.disk.document = null;
    state.ignored.document = null;
    state.saves++;
    state.text = String(a.text);
    const view = session();
    return { path: view.path, name: view.name, suggestedMode: view.snapshot.mode, mirror: null, otherLanguage: view.otherLanguage };
  },
  save_project_as: (a) => {
    state.saves++;
    state.projectCopies.push({ kind: "save", title: String(a.title) });
    state.text = String(a.text);
    const view = session();
    return {
      folder: "/Users/me/papers/gnn-icl-copy",
      copied: 7,
      leftOut: [],
      saved: {
        path: "/Users/me/papers/gnn-icl-copy/paper.tex",
        name: "paper.tex",
        suggestedMode: view.snapshot.mode,
        mirror: null,
        otherLanguage: view.otherLanguage,
      },
      exported: null,
    };
  },
  write_mirror: (a) => {
    state.mirrorWrites.push(Boolean(a.overwrite));
    if (state.deferMirror > 0) {
      // The document was edited since it was saved: written with the next save.
      state.deferMirror--;
      return { name: "paper_zh.tex", written: false, pending: 0, changed: 0, leftOut: 0, problem: null, deferred: true, behind: true };
    }
    if (!a.overwrite && state.disk.mirror) {
      return { name: "paper_zh.tex", written: false, pending: 0, changed: 0, problem: "changedOnDisk", behind: true };
    }
    state.disk.mirror = false;
    state.ignored.mirror = false;
    return { name: "paper_zh.tex", written: true, pending: 0, changed: 1 };
  },
  export_api_keys: () => `/Users/me/Desktop/${RELAY.file}-keys.txt`,
  import_api_keys: () => state.settings,
  swap_languages: (a) => {
    state.swaps.push(Boolean(a.keep));
    state.direction = state.direction === "en-zh" ? "zh-en" : "en-zh";
    // A pair swaps files: the other one is edited, in its own language.
    if (state.paired) state.home = state.direction;
    if (state.direction === "zh-en" && LATEX) {
      // Swapping early keeps the untranslated paragraphs in English for now.
      state.kept = a.keep ? new Set([...state.pending, ...state.failed]) : new Set();
      state.pending.clear();
      state.failed.clear();
      state.text = chineseKeeping(state.kept);
      if (state.kept.size > 0) fillKept();
    } else {
      state.kept.clear();
      state.text = LATEX ? PAPER : SAMPLE;
    }
    return session();
  },
  retarget_language: (a) => {
    const text = String(a.text);
    if (a.onlyIfNeeded && (state.direction !== state.home || (state.home === "en-zh") === chineseShare(text) <= 0.5)) {
      return null;
    }
    state.home = state.home === "en-zh" ? "zh-en" : "en-zh";
    state.direction = state.home;
    state.pending.clear();
    state.kept.clear();
    state.text = text;
    return session();
  },
  continue_translation: (a) => {
    state.text = String(a.text);
    if (state.direction !== state.home) return fillKept();
    return finishPending(1500);
  },
  set_close_to_tray: (a) => {
    state.settings.closeToTray = Boolean(a.on);
    return state.settings;
  },
  set_keys_in_file: (a) => {
    state.settings.keysInFile = Boolean(a.on);
    return state.settings;
  },
  set_assisted_apply: (a) => {
    state.settings.assistedApply = Boolean(a.on);
    return clone(state.settings);
  },
  set_tray_language: () => null,
  latex_pdf: async (a) => {
    state.pdfReads[a.lang === "zh" ? "zh" : "en"]++;
    return (await fetch(pdfOf(a.lang === "zh"))).arrayBuffer();
  },
  latex_reveal_pdf: () => null,
  latex_save_pdf: () => "/Users/me/papers/gnn-icl/paper.pdf",
  latex_inverse: (a) => {
    state.inverse++;
    if (stalePdf(a.lang)) throw new Error("stale pdf");
    const range = sentenceOf(String(a.span ?? ""));
    return { file: "paper.tex", line: 26, here: true, range, paragraph: false };
  },
  latex_forward: (a) => {
    if (stalePdf(a.lang)) throw new Error("stale pdf");
    return [{ page: 1, left: 133, top: 470, width: 345, height: 12 }];
  },
  latex_locate: (a) => sentenceOf(String(a.span ?? "")),
  latex_goto: (a) => {
    if (stalePdf(a.lang)) throw new Error("stale pdf");
    const lines = state.text.split("\n");
    const n = Math.min(Number(a.line), lines.length) - 1;
    const from = lines.slice(0, n).reduce((sum, l) => sum + l.length + 1, 0);
    return { from, to: from + lines[n].length };
  },
  latex_templates: () => TEMPLATES,
  latex_new_paper: () => ({ view: session(), opened: true }),
  latex_pick_template: (a) => {
    if (IMPORT_ERROR && IMPORT_ERROR !== "notUtf8") throw new Error(`template:${IMPORT_ERROR}:AuthorKit27.zip`);
    return a.archive
      ? { name: "AuthorKit27", mains: ["AnonymousSubmission2027.tex", "CameraReady2027.tex", "ReproducibilityChecklist.tex"] }
      : { name: "My paper", mains: ["main.tex"] };
  },
  latex_import_template: (a) => {
    if (IMPORT_ERROR === "notUtf8") throw new Error("template:notUtf8:main.tex");
    const added: TemplateView = { id: "imported", builtin: false, name: String(a.name).trim(), description: "", main: String(a.main), engine: "pdflatex", files: 16, bytes: 2_700_000 };
    TEMPLATES = [...TEMPLATES.filter((x) => x.id !== added.id), added];
    return added;
  },
  latex_drop_template: () => null,
  latex_export_template: () => "/Users/me/papers/gnn-icl.zip",
  latex_delete_template: (a) => {
    TEMPLATES = TEMPLATES.filter((x) => x.id !== a.id);
    return null;
  },
  latex_reveal_templates: () => null,
  assist_start: (a) => {
    const req = a.request as { action: string; text: string; from: number; to: number; instruction: string; figure?: string };
    const asFile = req.action === "figure" && LATEX && (req.figure === "pdf" || req.figure === "pptx");
    state.lastAssist = clone(a.request) as Record<string, unknown>;
    const id = nextJob++;
    let [from, to] = req.from === req.to ? paragraphAround(req.text, req.from) : [req.from, req.to];
    const insert = req.action === "figure" || req.action === "write";
    if (insert) from = to;
    const original = insert ? req.text.slice(...paragraphAround(req.text, req.from)) : req.text.slice(from, to);
    const p = (CLEAN && sensible(req.action, original, req.instruction)) || POLISHED.default;
    const revision =
      asFile
        ? figureEnvironment(req.figure ?? "")
        : req.action === "figure"
        ? FIGCOLOR
          ? TIKZ
          : TABLE
        : req.action === "write"
          ? WRITTEN.revision
          : req.action === "ask"
            ? null
            : p.revision;
    const chunks = ["<revision>\nThis note asks", "<revision>\nThis note asks whether the same idea transfers", "<revision>\nThis note asks whether the same idea transfers to graph neural networks."];
    // A busy server first: each retry a second apart, the answer after them.
    const busy = ASSIST_BUSY * 1000;
    for (let n = 1; n <= ASSIST_BUSY; n++) {
      emitLater(n * 1000 - 700, { kind: "retrying", id, attempt: n, of: 20, message: "provider server error (HTTP 500)" });
    }
    chunks.forEach((c, i) => emitLater(busy + 300 + i * 350, { kind: "partial", id, text: c.replace("<revision>\n", "") }));
    emitLater(busy + 1600, {
      kind: "done",
      id,
      result: {
        revision,
        translation:
          req.action === "figure"
            ? asFile || FIGCOLOR
              ? "故障运行与配对运行。"
              : "四个基准上的准确率（%）。"
            : req.action === "write"
              ? WRITTEN.translation
              : req.action === "ask"
                ? null
                : p.translation,
        changesZh:
          req.action === "ask" ? [] : req.action === "write" ? WRITTEN.zh : req.action === "figure" ? (asFile || FIGCOLOR ? FIGURE_NOTES : TABLE_NOTES).zh : p.zh,
        changesEn:
          req.action === "ask" ? [] : req.action === "write" ? WRITTEN.en : req.action === "figure" ? (asFile || FIGCOLOR ? FIGURE_NOTES : TABLE_NOTES).en : p.en,
        answer:
          req.action === "ask"
            ? CLEAN
              ? language() === "zh"
                ? "有支撑。表 1 给出 Cora、CiteSeer、PubMed 和 ogbn-arxiv 上的准确率，与微调的差距都不超过 0.6 个百分点，和引言的说法一致。表中没有标准差，建议补充多次运行的结果。"
                : "Yes. Table 1 gives the accuracy on Cora, CiteSeer, PubMed and ogbn-arxiv, and each is within 0.6 points of fine-tuning, as the introduction says. The table has no standard deviations, so results over several runs would strengthen the claim."
              : "第二句的“seems important”没有给出依据。建议改为指向结果的陈述，例如写明消息传递带来的准确率提升，并引用对应的表。"
            : null,
        removed: [],
        repeated: [],
        translationMatches: true,
        diff: revision && !insert ? roughDiff(original, revision) : [],
        usage: { inputTokens: 5210, outputTokens: 412 },
        durationMs: 9400,
        // The sample paper loads amsmath, graphicx, hyperref, natbib: the table needs booktabs.
        missingPackages: asFile ? [] : req.action === "figure" && LATEX ? [FIGCOLOR ? "tikz" : "booktabs"] : [],
        libraries: [],
        preambleHere: req.action === "figure" && LATEX,
        hunks: [],
        fix: null,
        figure: asFile
          ? {
              format: req.figure,
              file: req.figure === "pptx" ? "figures/fig_paired-runs.pptx" : "figures/fig_paired-runs.pdf",
              pdf: !(req.figure === "pptx" && NOLO),
              pptx: req.figure === "pptx",
              svg: req.figure === "pptx" && NOLO ? FIGURE_SVG : null,
              export: req.figure === "pptx" && NOLO,
            }
          : null,
      },
    });
    return {
      id,
      target: { from, to, text: original, wholeParagraph: req.from === req.to, insert },
      model: `${RELAY.name} · ${RELAY.model}`,
      skill: "research-builder d227e92",
    };
  },
  assist_cancel: () => null,
  assist_fix: (a) => {
    const req = a.request as { text: string; instruction: string };
    state.lastAssist = clone({ action: "fix", ...req }) as Record<string, unknown>;
    const id = nextJob++;
    const lines = req.text.split("\n");
    // A color the template defined before xcolor, else a package the tables need.
    const colored = lines.findIndex((l) => l.includes("subsectioncolor"));
    const begin = lines.findIndex((l) => l.trim().startsWith("\\begin{document}"));
    const hunks = FIXCLEAN
      ? []
      : colored >= 0
        ? [mockHunk(req.text, colored, lines[colored].replaceAll("subsectioncolor", "black"))]
        : begin >= 0
          ? [mockHunk(req.text, begin, `\\usepackage{booktabs}\n${lines[begin]}`)]
          : [];
    emitLater(150, { kind: "stage", id, fixing: false, round: 0 });
    if (hunks.length) {
      emitLater(500, { kind: "stage", id, fixing: true, round: 1 });
      emitLater(800, { kind: "partial", id, text: "<edit>\n<find>" });
      emitLater(1100, { kind: "stage", id, fixing: false, round: 1 });
    }
    emitLater(1500, {
      kind: "done",
      id,
      result: {
        revision: null,
        translation: null,
        changesZh: hunks.length ? ["模板的颜色在加载 xcolor 之前定义，TikZ 用不了，改用 black。"] : [],
        changesEn: hunks.length ? ["The template defined the color before xcolor was loaded; black instead."] : [],
        answer: null,
        removed: [],
        repeated: [],
        translationMatches: false,
        diff: [],
        usage: { inputTokens: hunks.length ? 9120 : 0, outputTokens: hunks.length ? 210 : 0 },
        durationMs: 1500,
        missingPackages: [],
        libraries: [],
        preambleHere: false,
        hunks,
        fix: { before: FIXCLEAN ? 0 : 6, errors: [], rounds: hunks.length ? 1 : 0, missed: 0 },
      },
    });
    return {
      id,
      target: { from: 0, to: 0, text: "", wholeParagraph: false, insert: false },
      model: `${RELAY.name} · ${RELAY.model}`,
      skill: "",
    };
  },
  // The Chinese PDF does not compile: one translated paragraph has a bare &.
  assist_fix_mirror: (a) => {
    const req = a.request as { text: string; document: number; instruction: string };
    state.lastAssist = clone({ action: "fix_mirror", ...req }) as Record<string, unknown>;
    const id = nextJob++;
    const original = req.text.split(/\n{2,}/).find((x) => x.includes("shows that in-context prediction")) ?? "";
    const good = "表~\\ref{tab:main} 表明，上下文预测 \\& 微调的准确率相近，且无需任何梯度更新。";
    const bad = good.replace("\\&", "&");
    emitLater(150, { kind: "stage", id, fixing: false, round: 0 });
    if (!FIXCLEAN) emitLater(500, { kind: "stage", id, fixing: true, round: 1 });
    emitLater(1500, {
      kind: "done",
      id,
      result: {
        revision: null,
        translation: null,
        changesZh: [],
        changesEn: [],
        answer: null,
        removed: [],
        repeated: [],
        translationMatches: false,
        diff: [],
        usage: { inputTokens: FIXCLEAN ? 0 : 3180, outputTokens: FIXCLEAN ? 0 : 96 },
        durationMs: 1500,
        missingPackages: [],
        libraries: [],
        preambleHere: false,
        mirrorFix: {
          lang: "zh",
          direction: state.direction,
          engine: "xelatex",
          before: FIXCLEAN ? 0 : 1,
          remainingErrors: [],
          inheritedErrors: [],
          baselineClean: true,
          hasPdf: true,
          rounds: FIXCLEAN ? 0 : 1,
          diagnosisZh: FIXCLEAN ? [] : ["译文第 17 段的 & 没有转义，TeX 把它当作表格的列分隔符。"],
          diagnosisEn: FIXCLEAN ? [] : ["The & in paragraph 17 of the translation is not escaped, so TeX reads it as a column separator."],
          segmentPatches: FIXCLEAN
            ? []
            : [
                {
                  slotId: "paper.tex#17",
                  file: "paper.tex",
                  ordinal: 17,
                  sourceHash: "9c1f",
                  sourceLine: req.text.slice(0, req.text.indexOf(original)).split("\n").length,
                  original,
                  oldTranslation: bad,
                  newTranslation: good,
                  reasonZh: "把 & 写成 \\&。",
                  reasonEn: "Writes & as \\&.",
                  diff: roughDiff(bad, good),
                  warnings: [],
                  safe: true,
                },
              ],
          preamblePatch: null,
          translationNotes: [],
          untranslated: 0,
        },
      },
    });
    return {
      id,
      target: { from: 0, to: 0, text: "", wholeParagraph: false, insert: false },
      model: `${RELAY.name} · ${RELAY.model}`,
      skill: "",
    };
  },
  assist_apply_mirror_fix: (a) => {
    const req = a.request as { patches: { slotId: string; sourceHash: string; original: string }[] };
    state.mirrorFixes.push(clone(req));
    return {
      appliedSegments: req.patches.length,
      skippedStale: [],
      revertRecords: req.patches.map((x) => ({ slotId: x.slotId, sourceHash: x.sourceHash, original: x.original, previousTranslation: "" })),
      previousPreamble: null,
    };
  },
  assist_revert_mirror_fix: (a) => {
    const req = a.request as { records: unknown[] };
    state.mirrorFixes.push(clone(req));
    return req.records.length;
  },
  // The whole paper in the background: a paragraph every 250 ms.
  project_translate_status: () => projectRun,
  project_translate_start: () => {
    if (projectRun?.status === "running") return projectRun;
    const total = 24;
    const from = projectRun?.status === "stopped" ? projectRun.completedSegments : 9;
    const view = (status: string, done: number) => ({
      projectDir: PROJECT_FOLDER,
      direction: state.home,
      status,
      totalFiles: 2,
      completedFiles: done >= total ? 2 : done > 21 ? 1 : 0,
      totalSegments: total,
      completedSegments: done,
      cachedSegments: 9,
      failedSegments: 0,
      currentFile: done >= total ? null : done > 21 ? APPENDIX_FILE : MAIN_FILE,
      failedFiles: [],
    });
    projectRun = view("running", from);
    clearInterval(projectTimer);
    projectTimer = setInterval(() => {
      const done = projectRun!.completedSegments + 1;
      projectRun = view(done >= total ? "done" : "running", done);
      if (done >= total) clearInterval(projectTimer);
      void emit("project-translate", clone(projectRun));
    }, 250) as unknown as number;
    return projectRun;
  },
  project_translate_stop: () => {
    clearInterval(projectTimer);
    if (projectRun?.status === "running") projectRun = { ...projectRun, status: "stopped" };
    return projectRun;
  },
  assist_check: (a) => {
    const req = a.request as { id: number; revision: string; preamble: string; fit?: boolean };
    state.checks.push(clone(a.request) as Record<string, unknown>);
    const id = req.id;
    const bad = req.revision.includes("subsectioncolor");
    // The model fits it first (and leaves it as it is here), then the build.
    const fit = req.fit ? 400 : 0;
    if (req.fit) emitLater(100, { kind: "stage", id, fixing: true, round: 0 });
    if (CHECKERROR) {
      emitLater(fit + 300, { kind: "check_failed", id, message: "provider server error (HTTP 503)" });
      return null;
    }
    emitLater(fit + 150, { kind: "stage", id, fixing: false, round: 0 });
    if (bad) {
      emitLater(fit + 500, { kind: "stage", id, fixing: true, round: 1 });
      emitLater(fit + 900, { kind: "stage", id, fixing: false, round: 1 });
    }
    const repaired = bad && !CHECKFAIL;
    emitLater(fit + (bad ? 1300 : 600), {
      kind: "checked",
      id,
      result: {
        revision: repaired ? req.revision.replaceAll("subsectioncolor", "figBlue") : req.revision,
        preamble: repaired
          ? `${req.preamble}\\usetikzlibrary{arrows.meta,positioning}\n\\definecolor{figBlue}{RGB}{31,78,121}\n`
          : req.preamble,
        passed: !bad || repaired,
        errors: bad && !repaired
          ? [{ line: 52, file: "paper.tex", message: "Package xcolor Error: Undefined color model `'.", context: "" }]
          : [],
        before: 0,
        rounds: bad ? 1 : 0,
        fitted: false,
        changesZh: repaired ? ["模板颜色在 xcolor 之前定义，改用自定义颜色 figBlue，并在导言区加载箭头和定位库。"] : [],
        changesEn: repaired ? ["The template color predates xcolor: own color figBlue, and the arrow and positioning libraries."] : [],
        usage: { inputTokens: bad ? 8800 : 0, outputTokens: bad ? 320 : 0 },
      },
    });
    return null;
  },
  figure_pdf: async () => (await fetch("/dev/figure.pdf")).arrayBuffer(),
  figure_save: (a) => {
    const png = a.png as number[] | null;
    state.figureSaves.push({ kind: String(a.kind), png: png ? png.length : 0 });
    return `/Users/me/papers/gnn-icl/fig_paired-runs.${String(a.kind)}`;
  },
  // Smart revert, as the model would judge: a line goes unless what is left
  // after \begin{document} uses it (a table's rules for booktabs, a picture
  // for tikz and its libraries, a colour's name).
  assist_tidy: async (a) => {
    const req = a.request as { text: string; lines: string };
    state.tidies.push(req.lines);
    await wait(700);
    if (TIDYFAIL) throw "the model could not check the lines: provider server error (HTTP 503)";
    const body = req.text.slice(Math.max(0, req.text.indexOf("\\begin{document}")));
    const remove: string[] = [];
    const kept: string[] = [];
    for (const s of req.lines.split("\n").filter((l) => l.trim())) {
      const pkg = /\\usepackage\{([^}]*)\}/.exec(s)?.[1];
      const colour = /\\definecolor\{([^}]*)\}/.exec(s)?.[1];
      const used = pkg === "booktabs"
        ? /\\(toprule|midrule|bottomrule|cmidrule)/.test(body)
        : pkg === "tikz" || /\\usetikzlibrary/.test(s)
          ? /\\begin\{tikzpicture\}|\\tikz/.test(body)
          : colour
            ? new RegExp(`\\b${colour}\\b`).test(body)
            : true;
      (used ? kept : remove).push(s);
    }
    return { remove, kept };
  },
  assist_check_cancel: (a) => {
    emitLater(0, { kind: "check_failed", id: Number(a.id), message: "cancelled" });
    return null;
  },
  load_reference: () => ({ name: "uniclean.tex", text: UNICLEAN, chars: UNICLEAN.length, truncated: false }),
  assist_offer: (a) => {
    state.offers.push({ source: String(a.source), translation: String(a.translation) });
    return null;
  },
  attach_image: () => ({
    id: Date.now() % 100000,
    name: "reference-figure.png",
    dataUrl:
      "data:image/svg+xml;utf8," +
      encodeURIComponent("<svg xmlns='http://www.w3.org/2000/svg' width='40' height='40'><rect width='40' height='40' fill='%23b8432f'/><rect x='8' y='14' width='6' height='20' fill='white'/><rect x='17' y='8' width='6' height='26' fill='white'/><rect x='26' y='18' width='6' height='16' fill='white'/></svg>"),
  }),
  drop_attachment: () => null,
  materials_get: () => ({
    folder: "/Users/me/Library/Application Support/app.biwrite.desktop/materials",
    inSkill: false,
    counts: [
      { name: "domain", files: 1 },
      { name: "general", files: 0 },
      { name: "writing-samples", files: 1 },
      { name: "figures", files: 2 },
      { name: "icons", files: 12 },
    ],
    unnamedIcons: 42,
  }),
  materials_reveal: () => null,
  materials_list: () =>
    NOMATERIALS
      ? []
      : [
          { folder: "domain", path: "domain/old-paper.pdf", kind: "pdftext" },
          { folder: "domain", path: "domain/uniclean/main.tex", kind: "text" },
          { folder: "writing-samples", path: "writing-samples/voice.md", kind: "text" },
          { folder: "figures", path: "figures/system.pdf", kind: "pdf" },
          { folder: "figures", path: "figures/pipeline.png", kind: "image" },
          { folder: "figures", path: "figures/motivation.pptx", kind: "pptx" },
        ],
  materials_text: (a) => {
    state.materialsTaken.push(String(a.path));
    return { name: "main.tex", text: UNICLEAN, chars: UNICLEAN.length, truncated: false };
  },
  materials_image: (a) => {
    state.materialsTaken.push(String(a.path));
    return {
      id: Date.now() % 100000,
      name: String(a.path).split("/").pop(),
      dataUrl:
        "data:image/svg+xml;utf8," +
        encodeURIComponent("<svg xmlns='http://www.w3.org/2000/svg' width='40' height='40'><rect width='40' height='40' fill='%231F3864'/></svg>"),
    };
  },
  materials_pdf: async (a) => {
    state.materialsTaken.push(String(a.path));
    // A paper reads as the sample paper, a figure as the sample figure.
    const file = String(a.path).startsWith("figures/") ? "/dev/figure.pdf" : "/dev/sample.pdf";
    return (await fetch(file)).arrayBuffer();
  },
  materials_pptx: async (a) => {
    state.materialsTaken.push(String(a.path));
    if (NOLO) throw "reading a PowerPoint figure needs LibreOffice";
    return (await fetch("/dev/figure.pdf")).arrayBuffer();
  },
  attach_image_data: (a) => {
    const png = String(a.png);
    state.materialsTaken.push(`png:${String(a.name)}:${png.slice(0, 8)}:${png.length}`);
    return { id: Date.now() % 100000, name: String(a.name), dataUrl: `data:image/png;base64,${png}` };
  },
  get_skill: () => ({
    name: "research-builder",
    source: "https://github.com/qzkinhit/research-builder",
    version: "d227e92",
    date: "2026-10-09",
    origin: "builtin",
    folder: null,
    files: 16,
    missing: [],
  }),
  open_link: () => null,
  open_manual: () => null,
  get_session: () => session(),
  update_document: (a) => {
    const before = state.text;
    state.text = String(a.text);
    holdEdited(before);
    // A filled block (now Chinese) is no longer waiting.
    const segs = layout(state.text);
    for (const index of [...state.kept]) {
      const seg = segs[index];
      if (!seg || state.text.slice(seg.from, seg.to) !== EN_BLOCKS[index]) state.kept.delete(index);
    }
    return snapshot(false);
  },
  set_mode: (a) => {
    state.text = String(a.text);
    return snapshot(false);
  },
  set_dirty: () => null,
  set_auto_translate: () => null,
  retranslate_segment: () => null,
  retranslate_all: () => null,
  // The paragraph (block) at `pos` and its sentences, by the rules the backend uses.
  source_sentences: (a) => {
    const text = String(a.text);
    const pos = Number(a.pos);
    const block = layout(text).find((s) => s.from <= pos && pos <= s.to);
    if (!block || block.kind.type === "skipped") return null;
    const body = text.slice(block.from, block.to);
    return {
      paragraph: { from: block.from, to: block.to },
      sentences: sentenceBounds(body).map((b) => ({ from: block.from + b.start, to: block.from + b.end })),
    };
  },
  translate_held: () => {
    state.heldCalls++;
    const n = state.held.size;
    if (n === 0) return 0;
    // Sent now, so translating for a moment and then translated.
    for (const i of state.held.keys()) state.pending.add(i);
    state.held.clear();
    void emit("segment-states", snapshot().states);
    finishPending(800);
    return n;
  },
  get_settings: () => state.settings,
  ccauth_link: () => null,
  ccauth_cancel: () => { mockScan++; return null; },
  ccauth_scan: (a) => {
    // `ccauth=`: found (some available), unchecked (nothing available), unsupported, none or empty.
    const mode = a.export ? "found" : PARAMS.get("ccauth") ?? "found";
    const rows = [["main", "model-a", "available"], ["lab", "model-a", "available"], ["backup", "model-b", "available"],
      ["lab", "model-c", "unknown"], ["backup", "model-c", "unavailable"], ["backup", "model-d", "unsupported"]].filter(([, , status]) =>
      mode === "unsupported" || (mode === "unchecked" ? status !== "available" : status !== "unsupported")).map(([site, model, status], id) => ({
      id, site, host: "api.example.com", kind: "chat", model,
      keyTail: ["k3Qa", "9fTz", "Lm27"][["main", "lab", "backup"].indexOf(site)], imported: mockImported.has(`${site} ${model}`), reason: "", status: mode === "unsupported" ? "unsupported" : status,
    }));
    mockRows = ["none", "empty"].includes(mode) ? [] : rows;
    return { token: String(++mockScan), found: mode !== "none", skipped: 0, rows: mockRows };
  },
  ccauth_import: async (a) => {
    await new Promise((resolve) => setTimeout(resolve, 250));
    if (Number(a.token) !== mockScan) throw "stale";
    return (a.ids as number[]).map((id) => {
      const { site, model } = mockRows[id];
      if (!mockImported.has(`${site} ${model}`)) {
        mockImported.add(`${site} ${model}`);
        const existing = state.settings.providers.find((p) => p.id === `cc-${model}`);
        if (existing) existing.keyCount++;
        else state.settings.providers.push({ ...state.settings.providers[1], ...chatDefaults, id: `cc-${model}`, name: `${site} · ${model}`, model, keyCount: 1, keyNames: {}, baseUrl: "https://api.example.com/v1" });
      }
      return { id, status: "imported" };
    });
  },
  set_assistant_provider: (a) => {
    state.settings.assistantProvider = String(a.id);
    return state.settings;
  },
  key_status: () => POOL.map((k) => ({ ...k, detail: k.detail })),
  list_api_keys: () =>
    POOL.map((k) => ({
      ...k,
      name: state.settings.providers[1].keyNames[k.fingerprint] ?? "",
      ignored: state.ignoredKeys.has(k.fingerprint),
    })),
  set_key_ignored: (a) => {
    const fingerprint = String(a.fingerprint);
    if (a.ignored) {
      state.ignoredKeys.add(fingerprint);
    } else state.ignoredKeys.delete(fingerprint);
    return clone(state.settings);
  },
  copy_api_key: (a) => {
    state.copied = `sk-mock-${String(a.fingerprint)}`;
    return null;
  },
  rename_api_key: (a) => {
    state.settings.providers[1].keyNames[String(a.fingerprint)] = String(a.name);
    return state.settings;
  },
  replace_api_key: (a) => {
    const key = String(a.key).trim();
    const k = POOL[Number(a.number) - 1];
    if (!k || k.tail !== String(a.tail)) throw new Error("the keys have changed; reopen the settings and try again");
    if (!key || /\s/.test(key)) throw new Error("paste one key");
    const names = state.settings.providers[1].keyNames;
    const fresh = `ff${Date.now().toString(16).slice(-10)}`;
    if (names[k.fingerprint]) names[fresh] = names[k.fingerprint];
    delete names[k.fingerprint];
    Object.assign(k, { fingerprint: fresh, tail: key.slice(-4), state: "idle" });
    state.swapped.push(Number(a.number));
    return clone(state.settings);
  },
  test_api_key: (a) => {
    state.testedKeys.push(String(a.fingerprint));
    return { question: "考考你：用一句话形容熊猫。像天气预报员一样说。", answer: "今日熊猫指数满格，黑白配色稳定，局部地区有竹子降落。" };
  },
  test_provider: (a) => {
    state.testedProviders.push(String(a.id));
    return { question: "Name a city that starts with K. Answer like a pirate.", answer: "Arr, Kyoto it be, matey!" };
  },
  list_provider_models: (a) => {
    const draft = a.provider as ProviderView | undefined;
    const kind = draft?.kind ?? state.settings.providers.find((x) => x.id === String(a.id))?.kind;
    if (kind === "anthropic") {
      return ["claude-fable-5-1-reversed", "claude-haiku-4-5", "claude-opus-4-6", "claude-sonnet-4-6"];
    }
    return ["deepseek-chat", "deepseek-reasoner", "gpt-5", "gpt-5-mini", "gpt-6-astra", "gpt-6.1-sol"];
  },
  set_active_provider: (a) => {
    const p = state.settings.providers.find((x) => x.id === String(a.id));
    if (!p) throw new Error(`unknown provider ${String(a.id)}`);
    state.settings.activeProvider = p.id;
    state.settings.activeLabel = p.kind === "mock" ? "Mock" : `${p.name} · ${p.model}`;
    return clone(state.settings);
  },
  set_batch_size: (a) => {
    state.settings.batchSize = Number(a.size);
    return state.settings;
  },
  set_translate_delay: (a) => {
    state.settings.translateDelay = Math.min(60, Number(a.seconds));
    state.delays.push(state.settings.translateDelay);
    if (state.settings.translateDelay === 0) releaseHeld(true);
    return state.settings;
  },
  set_match_pool: (a) => {
    state.settings.matchPool = Boolean(a.on);
    state.settings.effectiveConcurrency = state.settings.matchPool ? 12 : state.settings.concurrency;
    return state.settings;
  },
  save_provider: (a) => {
    const p = a.provider as ProviderView;
    if (!p.id) {
      const added: ProviderView = {
        ...p,
        id: `p-${Date.now()}`,
        hasKey: false,
        keyCount: 0,
        keyNames: {},
        builtin: false,
        needsKey: p.kind !== "mock",
      };
      state.settings.providers.push(added);
      return [state.settings, added.id];
    }
    const i = state.settings.providers.findIndex((x) => x.id === p.id);
    if (i >= 0) state.settings.providers[i] = { ...state.settings.providers[i], ...p };
    if (state.settings.activeProvider === p.id && i >= 0) {
      const cur = state.settings.providers[i];
      state.settings.activeLabel = cur.kind === "mock" ? "Mock" : `${cur.name} · ${cur.model}`;
    }
    return [state.settings, p.id];
  },
  set_doc_note: (a) => {
    state.settings.docNote = String(a.note).trim();
    return null;
  },
  set_api_key: (a) => {
    const p = state.settings.providers.find((x) => x.id === String(a.id));
    if (p) {
      const count = String(a.key ?? "")
        .split(/[\s,]+/)
        .map((k) => k.trim())
        .filter(Boolean).length;
      p.hasKey = count > 0;
      p.keyCount = count;
    }
    return state.settings;
  },
  get_cache: async () => {
    const location = "/Users/me/Library/Application Support/app.biwrite.desktop/cache.sqlite3";
    if (SLOW === 0) return { entries: 1284, bytes: 2_310_000, location, groups: [] };
    await wait(SLOW);
    const providers = ["main", "lab", "backup", "DeepSeek", "OpenAI", "Anthropic"];
    const groups = providers.flatMap((provider, i) =>
      (["en-zh", "zh-en"] as const).map((direction, j) => ({ id: `g${i}${j}`, provider, model: `model-${i}`, direction, entries: 100 + 10 * i + j })),
    );
    return { entries: 1284, bytes: 2_310_000, location, groups };
  },
  get_prompt: (a) => ({
    text: a.direction === "en-zh" ? "You translate academic English into Chinese…" : "You translate the author's Chinese…",
    isDefault: true,
    path: "/prompts/en-zh.txt",
  }),
  get_request_log: () => ({ settings: state.settings.requestLog, records: [...state.records].reverse(), file: "/Users/me/Library/Application Support/app.biwrite.desktop/requests.jsonl" }),
  set_request_log: (a) => {
    state.settings.requestLog = a.settings as LogSettings;
    return handlers.get_request_log(a);
  },
  clear_request_log: (a) => {
    state.records = [];
    return handlers.get_request_log(a);
  },
  reveal_request_log: () => null,
  new_window: () => null,
  get_glossary: () => [
    { term: "in-context learning", translation: "上下文学习" },
    { term: "prompt graph", translation: "提示图" },
    { term: "message passing", translation: "消息传递" },
    { term: "GNN", translation: null },
  ],
  set_glossary_dirty: () => null,
  close_glossary: () => null,
  acknowledge_glossary_close: () => true,
  answer_glossary_close: () => null,
  save_glossary: (a) => a.entries,
};

/** `view=`: the titles of the figure and the table in either language. */
const EXHIBITS: Record<string, string> = {
  table: "Few-shot node classification accuracy (%) on held-out classes.",
  "table-zh": "留出类别上的少样本节点分类准确率（%）。",
  figure: "Construction of the prompt graph.",
  "figure-zh": "提示图的构建。",
};

/** A figure or table as the backend finds it. */
function exhibitOf(view: string, title: string): Exhibit {
  const table = view.startsWith("table");
  const name = table ? title : view.startsWith("figure") ? "figures/prompt_graph.pdf" : `figures/layout.${view === "image" ? "png" : "pdf"}`;
  const mime = view === "image" ? "image/svg+xml" : "application/pdf";
  const zh = /[\u4e00-\u9fff]/.test(title);
  const boxes = !table
    ? []
    : CLEAN
      ? [zh ? { page: 3, left: 165, top: 138, width: 280, height: 54 } : { page: 3, left: 131, top: 139, width: 348, height: 53 }]
      : view === "table"
        ? [{ page: 2, left: 135, top: 140, width: 340, height: 51 }]
        : [{ page: 2, left: 165, top: 188, width: 280, height: 54 }];
  return { id: ++exhibitId, title, parts: [{ name, mime, boxes }] };
}

/** Install the stand-in backend. Unknown commands fail like a missing Rust command. */
export function installMockBackend(): void {
  if (ZH_FILE) state.text = chineseText();
  if (PENDING > 0 && state.direction === state.home) finishPending(60_000);
  const names = ["main", "lab", "backup-1", "backup-2", "team", "spare"];
  POOL.forEach((k, i) => (state.settings.providers[1].keyNames[k.fingerprint] = names[i]));
  if (PARAMS.has("fresh")) state.settings.providers.splice(1);
  seedRecords();
  mockWindows(VIEW ? "view-1" : "main");
  mockIPC(
    (cmd, payload) => {
      const handler = handlers[cmd];
      if (!handler) throw new Error(`mock backend: no handler for ${cmd}`);
      if (/template|open_link/.test(cmd)) state.templateCalls.push([cmd, clone(payload ?? {})]);
      // Real IPC serializes: never hand out the mock's own objects.
      const result = handler((payload ?? {}) as Args);
      return result instanceof Promise ? result.then(clone) : clone(result);
    },
    { shouldMockEvents: true },
  );
  // A request finishing a moment after start-up, as an event.
  setTimeout(() => {
    const done = state.records.find((r) => r.state === "in_flight");
    if (!done) return;
    Object.assign(done, {
      state: "ok",
      httpStatus: 200,
      durationMs: 8123,
      firstTokenMs: 5000,
      response: { model: RELAY.model, effort: "high", serviceTier: "default" },
      usage: { inputTokens: 95, cachedTokens: 64, outputTokens: 120, reasoningTokens: 99 },
    });
    void emit("request-log", clone(done));
  }, 1500);
}

export const mockState = state;
