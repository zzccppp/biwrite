import { MapMode, type ChangeDesc } from "@codemirror/state";
import { markdownLanguage } from "@codemirror/lang-markdown";
import { resolveInclude } from "./fileTree.ts";
import type { Mode, ProjectSources, ProjectView } from "./types";

interface Item {
  kind: "heading" | "include" | "figure" | "table";
  title: string;
  /** UTF-16 offsets in one file. The end is exclusive. */
  from: number;
  to: number;
  level: number;
  /** Distinguishes captions that share an environment. */
  caption?: number;
  label?: string;
  description?: string;
}

export interface OutlineEntry extends Item {
  id: string;
  file: string;
  line: number;
  children: OutlineEntry[];
}

export interface Outline {
  /** The sections with their figures and tables. */
  all: OutlineEntry[];
  sections: OutlineEntry[];
  floats: OutlineEntry[];
}

/** Which of them is shown. */
export type OutlineScope = keyof Outline;

const headings = ["part", "chapter", "section", "subsection", "subsubsection", "paragraph", "subparagraph"];
const literal = /^(?:[vV]erbatim|VerbatimOut|BVerbatim|LVerbatim|lstlisting|minted|comment|filecontents|alltt)\*?$/;
const floatEnv = /^(?:figure|table|wrapfigure|wraptable|SCfigure|sidewaysfigure|sidewaystable|longtable)\*?$/;
const definition = /^(?:(?:new|renew|provide)command|DeclareRobustCommand|(?:New|Renew|Provide|Declare)DocumentCommand|(?:new|renew)environment|[egx]?def)$/;

function commentEnd(text: string, from: number): number {
  while (from < text.length && !/[\r\n\u2028\u2029]/.test(text[from])) from++;
  return from;
}

function space(text: string, from: number): number {
  while (from < text.length) {
    if (text[from] === "%") from = commentEnd(text, from);
    else if (/\s/.test(text[from])) from++;
    else break;
  }
  return from;
}

/** A balanced argument, including braces that protect a ] in a short title. */
function endOf(text: string, at: number, recover = false): number {
  const optional = text[at] === "[";
  if (!optional && text[at] !== "{") return -1;
  let braces = 0;
  let brackets = 0;
  for (let i = at; i < text.length; i++) {
    const ch = text[i];
    if (ch === "\\") {
      // A new section after an unfinished argument starts a fresh entry.
      if (recover && /^\\(?:part|chapter|(?:sub){0,2}section|(?:sub)?paragraph|begin\{document\}|end\{document\})(?![a-zA-Z@])/.test(text.slice(i, i + 24))) return -1;
      i++;
    } else if (ch === "%") i = commentEnd(text, i) - 1;
    else if (ch === "{") braces++;
    else if (ch === "}") {
      if (--braces === 0 && !optional) return i + 1;
      if (braces < 0) return -1;
    } else if (optional && !braces) {
      if (ch === "[") brackets++;
      if (ch === "]" && --brackets === 0) return i + 1;
    }
  }
  return -1;
}

function argument(text: string, from: number, recover = false) {
  let start = space(text, from);
  if (text[start] === "*") start = space(text, start + 1);
  let short = "";
  while (text[start] === "[") {
    const end = endOf(text, start, recover);
    if (end < 0) return null;
    short = text.slice(start + 1, end - 1);
    start = space(text, end);
  }
  const to = endOf(text, start, recover);
  return to < 0 ? null : { value: text.slice(start + 1, to - 1), short, to };
}

function definitionEnd(text: string, from: number, name: string): number {
  let i = space(text, from);
  if (text[i] === "*") i = space(text, i + 1);
  if (name.endsWith("def")) {
    i = text.indexOf("{", i);
    return i < 0 ? from : Math.max(from, endOf(text, i));
  }
  if (text[i] === "\\") {
    i += /^\\(?:[a-zA-Z@]+|.)/.exec(text.slice(i))?.[0].length ?? 1;
  } else i = endOf(text, i);
  if (i < 0) return from;
  const arg = argument(text, i);
  if (!arg) return i;
  return /(?:environment|DocumentCommand)$/.test(name) ? argument(text, arg.to)?.to ?? arg.to : arg.to;
}

const compact = (text: string) => text.replace(/\s+/g, " ").trim();

/** Keep math in source form and use the PDF text of a two-form title. */
function texTitle(raw: string): string {
  const text = raw.replace(/\\[\s\S]|%[^\r\n\u2028\u2029]*/g, s => s.startsWith("%") ? "" : s);
  const math = /\$\$[\s\S]*?\$\$|\$(?:\\[\s\S]|[^\\$])*\$|\\\([\s\S]*?\\\)|\\\[[\s\S]*?\\\]/y;
  const word = /\\([A-Za-z@]+)\*?/y;
  let out = "";
  for (let i = 0; i < text.length; ) {
    const c = text[i];
    if (c === "$" || c === "\\") {
      math.lastIndex = i;
      const formula = math.exec(text);
      if (formula) {
        out += formula[0];
        i = math.lastIndex;
        continue;
      }
    }
    if (c !== "\\") {
      if (c !== "{" && c !== "}") out += c === "~" ? " " : c;
      i++;
      continue;
    }
    word.lastIndex = i;
    const cmd = word.exec(text);
    if (!cmd) {
      const escaped = text[i + 1] ?? "";
      out += "\\,;: ".includes(escaped) ? " " : escaped;
      i += 2;
      continue;
    }
    i = word.lastIndex;
    const name = cmd[1];
    if (/^(?:label|footnote|thanks|texorpdfstring|href|textcolor)$/.test(name)) {
      // For commands with two arguments, the second stays in the input.
      i = argument(text, i)?.to ?? i;
    } else if (name === "textbackslash") out += "\\";
    else if (name === "textasciitilde") out += "~";
    else if (name === "textasciicircum") out += "^";
    else if (/^(?:LaTeX|TeX|BibTeX)$/.test(name)) out += name;
    else if (/^(?:quad|qquad|enspace|space|newline)$/.test(name)) out += " ";
    else if (text[space(text, i)] === "{") i = space(text, i);
    else if (!/^(?:protect|bfseries|itshape|normalfont|small|large|centering)$/.test(name)) out += cmd[0];
  }
  return compact(out);
}

interface FloatBlock {
  name: string;
  from: number;
  captions: { at: number; title: string; description?: string }[];
  image: string;
  label: string;
}

function latexItems(text: string): Item[] {
  const items: Item[] = [];
  let block: FloatBlock | null = null;
  let sub = 0;
  let document = false;
  const commands = /%[^\r\n\u2028\u2029]*|\\([a-zA-Z@]+|[\s\S])/g;
  for (let m; (m = commands.exec(text)); ) {
    const name = m[1];
    if (!name) continue;
    const from = m.index;
    const after = commands.lastIndex;
    if (definition.test(name)) {
      commands.lastIndex = definitionEnd(text, after, name);
      continue;
    }
    if (name === "subfloat") {
      // Omit its optional caption but still see a graphic in the body.
      let at = space(text, after);
      while (text[at] === "[") {
        const end = endOf(text, at, true);
        if (end < 0) break;
        at = space(text, end);
      }
      commands.lastIndex = at;
      continue;
    }
    if (name === "verb") {
      const i = text[after] === "*" ? after + 1 : after;
      if (!text[i] || /\s/.test(text[i])) continue;
      const end = text.indexOf(text[i], i + 1);
      if (end >= 0 && !/[\r\n]/.test(text.slice(i, end))) commands.lastIndex = end + 1;
      continue;
    }
    const rank = headings.indexOf(name);
    if (rank < 0 && !/^(?:begin|end|input|include|subfile|captionof|caption|includegraphics|label|subcaption)$/.test(name)) continue;
    const arg = argument(text, after, true);
    if (!arg) continue;
    commands.lastIndex = arg.to;
    const value = arg.value.trim();
    if (name === "begin" || name === "end") {
      const begin = name === "begin";
      if (value === "document") {
        if (document && !begin) break;
        if (begin) {
          items.length = 0;
          block = null;
          sub = 0;
          document = true;
        }
      } else if (begin && literal.test(value)) {
        const close = "\\end{" + value + "}";
        const end = text.indexOf(close, arg.to);
        commands.lastIndex = end < 0 ? text.length : end + close.length;
      } else if (/^sub(?:figure|table)\*?$/.test(value)) {
        sub = Math.max(0, sub + (begin ? 1 : -1));
      } else if (begin && floatEnv.test(value)) {
        block = { name: value, from, captions: [], image: "", label: "" };
      } else if (!begin && block?.name === value) {
        const kind = value.includes("table") ? "table" : "figure";
        const fallback = block.image || block.label;
        if (!block.captions.length && fallback && !value.startsWith("longtable")) {
          block.captions.push({ at: block.from, title: fallback });
        }
        for (const { at, title, description } of block.captions) {
          items.push({ kind, from: block.from, to: arg.to, title, description, caption: at, label: block.label, level: 0 });
        }
        block = null;
      }
    } else if (rank >= 0) {
      const title = texTitle(value);
      const label = /^\s*\\label\{([^}]*)\}/.exec(text.slice(arg.to, arg.to + 200))?.[1].trim();
      if (title) items.push({ kind: "heading", title, from, to: arg.to, level: rank + 1, label });
    } else if (name === "input" || name === "include" || name === "subfile") {
      if (value) items.push({ kind: "include", title: value, from, to: arg.to, level: 0 });
    } else if (name === "captionof" && !block && !sub && (value === "figure" || value === "table")) {
      const caption = argument(text, arg.to, true);
      if (!caption) continue;
      commands.lastIndex = caption.to;
      const description = texTitle(caption.value);
      const title = texTitle(caption.short) || description;
      if (title) items.push({ kind: value, title, description, from, to: caption.to, level: 0 });
    } else if (block) {
      if (name === "caption" && !sub) {
        const description = texTitle(value);
        const title = texTitle(arg.short) || description;
        if (title) block.captions.push({ at: from, title, description });
      } else if (name === "includegraphics") block.image ||= value.split("/").pop() ?? "";
      else if (name === "label") block.label ||= value;
    }
  }
  return items.sort((a, b) => a.from - b.from);
}

function markdownItems(text: string): Item[] {
  // Keep every source offset while letting the parser see LF at line breaks.
  const normalized = text.replace(/\r(?=\n)/g, " ").replace(/[\r\u2028\u2029]/g, "\n");
  const front = /^\uFEFF?---[ \t]*\n(?:[^\n]*\n)*?(?:---|\.\.\.)[ \t]*(?:\n|$)/.exec(normalized);
  const base = front?.[0].length ?? (text.startsWith("\uFEFF") ? 1 : 0);
  const body = normalized.slice(base);
  const items: Item[] = [];
  markdownLanguage.parser.parse(body).iterate({
    enter(n) {
      const heading = /^(?:ATX|Setext)Heading([1-6])$/.exec(n.name);
      if (!heading) return;
      let pos = n.from;
      let plain = "";
      n.node.cursor().iterate(part => {
        if (part.name === "URL" && part.node.parent?.name === "Autolink") return;
        if (!/^(?:.*Mark|URL|LinkTitle|LinkLabel|HTMLTag|Comment|Escape)$/.test(part.name)) return;
        plain += body.slice(pos, part.from);
        if (part.name === "Escape") plain += body.slice(part.from + 1, part.to);
        pos = part.to;
        return false;
      });
      const title = compact(plain + body.slice(pos, n.to));
      const to = base + n.to;
      if (title) items.push({
        kind: "heading", title, level: Number(heading[1]), from: base + n.from,
        to: text[to - 1] === "\r" ? to - 1 : to,
      });
      return false;
    },
  });
  return items;
}

/** Parse one document. Offsets refer to the input string, even with CRLF. */
export function parseOutline(text: string, mode: Mode): Item[] {
  if (mode === "plain") return [];
  return mode === "latex" ? latexItems(text) : markdownItems(text);
}

function includeKey(items: Item[]): string {
  return JSON.stringify([...new Set(items.filter(item => item.kind === "include").map(item => item.title))].sort());
}

type Project = Pick<ProjectView, "root" | "current" | "files">;

/** Splice sources in reading order before inferring parents from heading ranks. */
export function buildOutline(
  text: string,
  mode: Mode,
  project: Project | null = null,
  sources: ProjectSources | null = null,
): Outline & { includes: string } {
  const current = project?.current ?? "";
  const root = project?.root ?? current;
  const texts = new Map(sources?.files.map(({ file, text }) => [file, text]));
  texts.set(current, text);
  const paths = new Set([...(project?.files ?? []), ...texts.keys()]);
  const live = parseOutline(text, mode);
  const seen = new Set<string>();
  const order: OutlineEntry[] = [];

  function visit(file: string, leaf?: Item, isolated = false): void {
    if (seen.has(file)) return;
    seen.add(file);
    const source = texts.get(file) ?? "";
    const items = file === current ? live : latexItems(source);
    const counts = new Map<string, number>();
    let line = 1;
    let last = 0;
    if (leaf && !items.some(i => i.kind === "heading")) {
      order.push({ ...leaf, title: file, file, id: "include:" + file, line: 1, from: 0, to: 0, children: [] });
    }
    for (const item of items) {
      if (item.kind === "include") {
        if (isolated) continue;
        const target = resolveInclude(item.title, paths, file);
        if (target) visit(target, item);
        continue;
      }
      line += source.slice(last, item.from).match(/\r\n|[\r\n\u2028\u2029]/g)?.length ?? 0;
      last = item.from;
      const key = JSON.stringify([file, item.kind, item.title]);
      const count = counts.get(key) ?? 0;
      counts.set(key, count + 1);
      order.push({ ...item, file, line, id: key + count, children: [] });
    }
  }

  visit(root);
  if (!seen.has(current)) {
    // An unrelated letter in the same folder has its own outline.
    order.length = 0;
    visit(current, undefined, true);
  }

  const all: OutlineEntry[] = [];
  const sections: OutlineEntry[] = [];
  const floats: OutlineEntry[] = [];
  // `both`: the same heading in `all`.
  const stack: { rank: number; entry: OutlineEntry; both: OutlineEntry }[] = [];
  let group: OutlineEntry | undefined;
  for (const entry of order) {
    if (entry.kind === "heading" || entry.kind === "include") {
      const rank = entry.level;
      if (entry.kind === "heading") {
        while (stack.length && stack[stack.length - 1].rank >= rank) stack.pop();
      }
      entry.level = stack.length + 1;
      const both = { ...entry, children: [] };
      (stack.at(-1)?.both.children ?? all).push(both);
      (stack.at(-1)?.entry.children ?? sections).push(entry);
      if (entry.kind === "heading") stack.push({ rank, entry, both });
    } else {
      const top = stack[0]?.entry;
      if (top && top.id !== group?.id) {
        group = { ...top, children: [] };
        floats.push(group);
      }
      (stack.at(-1)?.both.children ?? all).push({ ...entry, level: stack.length + 1 });
      entry.level = group ? 2 : 1;
      (group?.children ?? floats).push(entry);
    }
  }
  return { all, sections, floats, includes: includeKey(live) };
}

/** Locate the same command across edits, even if duplicate titles changed order. */
export function updatedEntry(entries: OutlineEntry[], old: OutlineEntry, edits: ChangeDesc): OutlineEntry | undefined {
  const at = edits.mapPos(old.caption ?? old.from, 1, MapMode.TrackAfter);
  if (at === null) return undefined;
  return findEntry(entries, entry => entry.file === old.file && entry.kind === old.kind && (entry.caption ?? entry.from) === at);
}

export function findEntry(entries: OutlineEntry[], match: string | ((item: OutlineEntry) => boolean)): OutlineEntry | undefined {
  for (const entry of entries) {
    if (typeof match === "string" ? entry.id === match : match(entry)) return entry;
    const child = findEntry(entry.children, match);
    if (child) return child;
  }
  return undefined;
}

/** The entries of one kind in reading order. */
function ofKind(entries: OutlineEntry[], kind: OutlineEntry["kind"]): OutlineEntry[] {
  return entries.flatMap(entry => [...(entry.kind === kind ? [entry] : []), ...ofKind(entry.children, kind)]);
}

/** What stands for `entry` of the outline `from` in `to`, the outline of the
 * same paper in the other language: the one with its label, else the one at
 * its place, when both have as many. */
export function twinEntry(from: OutlineEntry[], to: OutlineEntry[], entry: OutlineEntry): OutlineEntry | undefined {
  const mine = ofKind(from, entry.kind);
  const theirs = ofKind(to, entry.kind);
  const labelled = entry.label ? theirs.filter(other => other.label === entry.label) : [];
  if (labelled.length === 1) return labelled[0];
  const at = mine.findIndex(other => other.id === entry.id);
  return mine.length === theirs.length ? theirs[at] : undefined;
}

/** A cursor selects only entries in its own file. Shared float ranges use caption order. */
export function activeEntry(entries: OutlineEntry[], file: string, cursor: number, scope: OutlineScope): OutlineEntry | null {
  let active: OutlineEntry | undefined;
  function scan(nodes: OutlineEntry[]): void {
    for (const item of nodes) {
      if (item.file === file && item.from <= cursor) {
        if (scope !== "floats" && item.kind === "heading") active = item;
        if (scope !== "sections" && (item.kind === "figure" || item.kind === "table") && cursor < item.to &&
          (active?.from !== item.from || (item.caption ?? item.from) <= cursor)) active = item;
      }
      if (item.children.length) scan(item.children);
    }
  }
  scan(entries);
  return active ?? null;
}
