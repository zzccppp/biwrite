// Mode-aware bilingual word count for Plain, Markdown, and LaTeX documents.
// Pure (no Svelte/DOM), so it runs directly under `node --test`.
//
// Counting convention (matches Word, Overleaf/TeXcount, Typora):
// - Every CJK ideograph / Kana / Hangul character counts as 1 word (excluding CJK punctuation).
// - Every non-CJK word/number token (keeping internal hyphens `in-context`, apostrophes `don't`,
//   underscores `build_prompt`, and numeric decimals/separators `71.2`, `1,000`) counts as 1 word.
// - Plain counts all text; Markdown strips front matter, fenced code, math, HTML comments/tags,
//   and formatting syntax while keeping visible prose; LaTeX skips preamble/post-document,
//   comments, math, tables, code/graphics environments, and non-prose command arguments while
//   keeping headings, captions, footnotes, and prose command bodies.

import type { Mode } from "./types";

export interface WordCount {
  /** Total words (`cjk + latin`). */
  words: number;
  /** CJK characters (Han, Hiragana, Katakana, Hangul; excludes punctuation). */
  cjk: number;
  /** Non-CJK words (English / Latin / numeric tokens). */
  latin: number;
  /** Non-whitespace visible prose characters (after mode-specific markup stripping). */
  chars: number;
  /** Raw source character count (UTF-16 length of the input). */
  rawChars: number;
}

export const EMPTY_WORD_COUNT: WordCount = { words: 0, cjk: 0, latin: 0, chars: 0, rawChars: 0 };

const RE_CJK = /^[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]$/u;
const RE_WORD = /^[\p{L}\p{N}]$/u;
const RE_SPACE = /^\s$/u;

function isAsciiLetter(code: number): boolean {
  return (code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a);
}

function isAsciiDigit(code: number): boolean {
  return code >= 0x30 && code <= 0x39;
}

function isAsciiAlnum(code: number): boolean {
  return isAsciiLetter(code) || isAsciiDigit(code);
}

function isCjkChar(ch: string, code: number): boolean {
  if (code < 0x3040) return false;
  return RE_CJK.test(ch);
}

function isLatinWordChar(ch: string, code: number): boolean {
  if (code < 0x80) return isAsciiAlnum(code);
  return !isCjkChar(ch, code) && RE_WORD.test(ch);
}

/** Count words and visible characters in already-extracted prose text. */
export function countProse(prose: string, rawChars = prose.length): WordCount {
  if (!prose) return { words: 0, cjk: 0, latin: 0, chars: 0, rawChars };

  // Collect Unicode code points so astral Han characters count as 1 char, not 2.
  const pts: string[] = [];
  const codes: number[] = [];
  for (const ch of prose) {
    pts.push(ch);
    codes.push(ch.codePointAt(0)!);
  }

  let cjk = 0;
  let latin = 0;
  let chars = 0;
  let inLatin = false;
  let prevWasWord = false;
  let prevWasDigit = false;

  for (let i = 0; i < pts.length; i++) {
    const ch = pts[i];
    const code = codes[i];

    if (code <= 0x20 || RE_SPACE.test(ch)) {
      if (inLatin) {
        latin++;
        inLatin = false;
      }
      prevWasWord = false;
      prevWasDigit = false;
      continue;
    }

    chars++;

    if (isCjkChar(ch, code)) {
      if (inLatin) {
        latin++;
        inLatin = false;
      }
      cjk++;
      prevWasWord = false;
      prevWasDigit = false;
      continue;
    }

    if (isLatinWordChar(ch, code)) {
      inLatin = true;
      prevWasWord = true;
      prevWasDigit = isAsciiDigit(code);
      continue;
    }

    // Internal connectors inside a Latin/numeric token (don't, in-context, build_prompt, 71.2, 1,000).
    if (inLatin && prevWasWord && i + 1 < pts.length) {
      const nextCh = pts[i + 1];
      const nextCode = codes[i + 1];
      const nextIsWord = isLatinWordChar(nextCh, nextCode);
      if (
        (ch === "'" || ch === "\u2019" || ch === "-" || ch === "_") &&
        nextIsWord
      ) {
        prevWasWord = false;
        prevWasDigit = false;
        continue;
      }
      if ((ch === "." || ch === ",") && prevWasDigit && isAsciiDigit(nextCode)) {
        prevWasWord = false;
        prevWasDigit = false;
        continue;
      }
    }

    if (inLatin) {
      latin++;
      inLatin = false;
    }
    prevWasWord = false;
    prevWasDigit = false;
  }

  if (inLatin) latin++;
  return { words: cjk + latin, cjk, latin, chars, rawChars };
}

/** Extract countable visible prose from `text` according to `mode`. */
export function extractProse(text: string, mode: Mode): string {
  switch (mode) {
    case "markdown":
      return extractMarkdownProse(text);
    case "latex":
      return extractLatexProse(text);
    default:
      return text;
  }
}

/** Mode-aware word count for a document or selection. */
export function countWords(text: string, mode: Mode): WordCount {
  if (!text) return EMPTY_WORD_COUNT;
  return countProse(extractProse(text, mode), text.length);
}

// ── Markdown prose extraction ────────────────────────────────────────

const isMdPunct = (c: string | undefined) => c !== undefined && /^[!-/:-@[-`{-~]$/.test(c);
const isMdSpace = (c: string | undefined) => c === undefined || /\s/.test(c);
const isMdWord = (c: string | undefined) => c !== undefined && RE_WORD.test(c);

function blockIndent(line: string): string | null {
  let spaces = 0;
  while (spaces < line.length && line[spaces] === " ") spaces++;
  return spaces <= 3 ? line.slice(spaces) : null;
}

function openFence(line: string): { marker: string; len: number } | null {
  const rest = blockIndent(line);
  if (!rest) return null;
  const marker = rest[0];
  if (marker !== "`" && marker !== "~") return null;
  let len = 0;
  while (rest[len] === marker) len++;
  if (len < 3) return null;
  if (marker === "`" && rest.slice(len).includes("`")) return null;
  return { marker, len };
}

function closesFence(line: string, fence: { marker: string; len: number }): boolean {
  const rest = blockIndent(line);
  if (!rest) return false;
  let run = 0;
  while (rest[run] === fence.marker) run++;
  return run >= fence.len && rest.slice(run).trim() === "";
}

function isThematicBreak(line: string): boolean {
  const rest = blockIndent(line);
  if (!rest) return false;
  const marks = rest.replace(/\s+/g, "");
  return marks.length >= 3 && (marks[0] === "-" || marks[0] === "*" || marks[0] === "_") && [...marks].every((c) => c === marks[0]);
}

function isSetextUnderline(line: string): boolean {
  const rest = blockIndent(line)?.trimEnd();
  if (!rest) return false;
  return /^=+$/.test(rest) || /^-+$/.test(rest);
}

function isTableSeparator(line: string): boolean {
  const t = line.trim();
  return t.includes("-") && /^\|?(?:\s*:?-{3,}:?\s*\|)+\s*(?::?-{3,}:?\s*\|?)?$/.test(t);
}

function isLinkRefDef(line: string): boolean {
  const rest = blockIndent(line);
  return rest !== null && /^\[[^\]\n]+\]:\s*\S/.test(rest);
}

/** Closing `$` of Markdown inline math (Pandoc rules), or -1. */
function findMarkdownDollar(s: string, from: number): number {
  if (from >= s.length || isMdSpace(s[from])) return -1;
  for (let j = from; j < s.length; j++) {
    const c = s[j];
    if (c === "\\") {
      j++;
    } else if (c === "$" && j > from && !isMdSpace(s[j - 1]) && !(s[j + 1] !== undefined && isAsciiDigit(s.charCodeAt(j + 1)))) {
      return j;
    }
  }
  return -1;
}

function closeMdEmphasis(s: string, from: number, delim: string): number {
  for (let j = s.indexOf(delim, from); j >= 0; j = s.indexOf(delim, j + 1)) {
    if (j === from || isMdSpace(s[j - 1]) || s[j - 1] === "\\") continue;
    if (delim.length === 1 && (s[j + 1] === delim || s[j - 1] === delim)) {
      while (s[j + 1] === delim) j++;
      continue;
    }
    if (delim[0] === "_" && isMdWord(s[j + delim.length])) continue;
    while (s[j + delim.length] === delim[0]) j++;
    return j;
  }
  return -1;
}

/** Strip inline Markdown syntax while keeping visible prose text. */
function stripMarkdownInline(s: string): string {
  let out = "";
  let i = 0;
  while (i < s.length) {
    const c = s[i];
    if (c === "\\" && isMdPunct(s[i + 1])) {
      out += s[i + 1];
      i += 2;
      continue;
    }
    // Inline code span: strip backticks, keep code words as part of the sentence.
    if (c === "`") {
      let n = 1;
      while (s[i + n] === "`") n++;
      const fence = "`".repeat(n);
      let close = s.indexOf(fence, i + n);
      while (close >= 0 && s[close + n] === "`") close = s.indexOf(fence, close + n + 1);
      if (close > i + n - 1) {
        out += s.slice(i + n, close);
        i = close + n;
        continue;
      }
      out += fence;
      i += n;
      continue;
    }
    // Inline / display math inside a line (`$$...$$` or Pandoc `$...$`).
    if (c === "$") {
      if (s[i + 1] === "$") {
        const close = s.indexOf("$$", i + 2);
        if (close >= 0) {
          out += " ";
          i = close + 2;
          continue;
        }
      } else {
        const close = findMarkdownDollar(s, i + 1);
        if (close > i + 1) {
          out += " ";
          i = close + 1;
          continue;
        }
      }
    }
    // Inline HTML comments and tags.
    if (c === "<") {
      if (s.startsWith("<!--", i)) {
        const close = s.indexOf("-->", i + 4);
        if (close >= 0) {
          out += " ";
          i = close + 3;
          continue;
        }
      }
      const auto = /^<[a-zA-Z][a-zA-Z0-9+.-]{1,31}:[^\s<>]+>/.exec(s.slice(i));
      if (auto) {
        out += " ";
        i += auto[0].length;
        continue;
      }
      const tag = /^<\/?[a-zA-Z][a-zA-Z0-9-]*(?:\s+[^<>]*)?\/?>/.exec(s.slice(i));
      if (tag) {
        out += " ";
        i += tag[0].length;
        continue;
      }
    }
    // Images `![alt](url)` and links `[label](url)` / `[label][ref]`.
    if (c === "[" || (c === "!" && s[i + 1] === "[")) {
      const rest = s.slice(i);
      const inlineLink = /^!?\[([^\]\n]*)\]\((?:[^()\s]|\([^()\s]*\))*(?:\s+"[^"\n]*")?\)/.exec(rest);
      if (inlineLink) {
        out += stripMarkdownInline(inlineLink[1]);
        i += inlineLink[0].length;
        continue;
      }
      const refLink = /^!?\[([^\]\n]+)\]\[[^\]\n]*\]/.exec(rest);
      if (refLink) {
        out += stripMarkdownInline(refLink[1]);
        i += refLink[0].length;
        continue;
      }
    }
    // Emphasis and strikethrough (`**`, `__`, `*`, `_`, `~~`).
    if (c === "*" || c === "_" || (c === "~" && s[i + 1] === "~")) {
      const delim = c === "~" ? "~~" : s[i + 1] === c ? c + c : c;
      const opens = !isMdSpace(s[i + delim.length]) && !(c === "_" && isMdWord(s[i - 1]));
      const close = opens ? closeMdEmphasis(s, i + delim.length, delim) : -1;
      if (close > i + delim.length) {
        out += stripMarkdownInline(s.slice(i + delim.length, close));
        i = close + delim.length;
        continue;
      }
      out += delim;
      i += delim.length;
      continue;
    }
    out += c;
    i++;
  }
  return out;
}

function stripMarkdownLinePrefix(line: string): string {
  let s = line;
  // Strip nested blockquote markers.
  while (/^\s{0,3}>/.test(s)) {
    s = s.replace(/^\s{0,3}>\s?/, "");
  }
  // ATX heading: `# Title ##`.
  const atx = /^\s{0,3}#{1,6}(?:[ \t]+(.*?))?[ \t]*$/.exec(s);
  if (atx) {
    let body = atx[1] ?? "";
    const stripped = body.replace(/(?:^|[ \t])#+$/, "");
    body = stripped.trimEnd();
    return body;
  }
  // Unordered / ordered list markers and GFM task checkboxes.
  s = s.replace(/^\s*(?:[-*+]|\d{1,9}[.)])\s+(?:\[[ xX]\]\s+)?/, "");
  // Table cell separators become spaces so adjacent cells don't merge.
  if (s.includes("|")) {
    s = s.replace(/\\\|/g, "\u0000").replace(/\|/g, " ").replace(/\u0000/g, "|");
  }
  return s;
}

function extractMarkdownProse(text: string): string {
  const lines = text.split(/\r\n|\r|\n/);
  const out: string[] = [];
  let i = 0;

  // YAML front matter at document start.
  if (lines.length >= 2 && lines[0].trimEnd() === "---") {
    const close = lines.slice(1).findIndex((l) => {
      const t = l.trimEnd();
      return t === "---" || t === "...";
    });
    if (close >= 0) i = close + 2;
  }

  let prevWasProse = false;
  while (i < lines.length) {
    const line = lines[i];

    const fence = openFence(line);
    if (fence) {
      i++;
      while (i < lines.length && !closesFence(lines[i], fence)) i++;
      i++;
      prevWasProse = false;
      continue;
    }

    const indented = blockIndent(line);
    if (indented !== null && indented.startsWith("$$")) {
      if (!indented.slice(2).includes("$$")) {
        i++;
        while (i < lines.length && !lines[i].includes("$$")) i++;
      }
      i++;
      prevWasProse = false;
      continue;
    }

    if (indented !== null && indented.startsWith("<!--")) {
      if (!indented.slice(4).includes("-->")) {
        i++;
        while (i < lines.length && !lines[i].includes("-->")) i++;
      }
      i++;
      prevWasProse = false;
      continue;
    }

    if (line.trim() === "") {
      prevWasProse = false;
      i++;
      continue;
    }

    if ((prevWasProse && isSetextUnderline(line)) || isThematicBreak(line) || isTableSeparator(line) || isLinkRefDef(line)) {
      prevWasProse = false;
      i++;
      continue;
    }

    out.push(stripMarkdownInline(stripMarkdownLinePrefix(line)));
    prevWasProse = true;
    i++;
  }

  return out.join("\n");
}

// ── LaTeX prose extraction ───────────────────────────────────────────

/** Environments whose contents are non-prose (math, tables, code, graphics, bib). */
const LATEX_SKIP_ENVS = new Set([
  "equation",
  "align",
  "alignat",
  "gather",
  "multline",
  "flalign",
  "eqnarray",
  "displaymath",
  "math",
  "subequations",
  "tabular",
  "tabularx",
  "tabulary",
  "longtable",
  "array",
  "algorithm",
  "algorithmic",
  "algorithm2e",
  "verbatim",
  "Verbatim",
  "lstlisting",
  "minted",
  "comment",
  "tikzpicture",
  "pgfpicture",
  "thebibliography",
  "filecontents",
]);

/** Commands whose entire arguments (1 or 2 braced groups) are metadata/keys, not prose. */
const LATEX_DISCARD_ARGS: Record<string, number> = {
  // Citations
  cite: 1,
  citep: 1,
  citet: 1,
  citealp: 1,
  citealt: 1,
  citeauthor: 1,
  citeyear: 1,
  citeyearpar: 1,
  citenum: 1,
  Cite: 1,
  Citep: 1,
  Citet: 1,
  parencite: 1,
  Parencite: 1,
  textcite: 1,
  Textcite: 1,
  autocite: 1,
  Autocite: 1,
  footcite: 1,
  smartcite: 1,
  supercite: 1,
  nocite: 1,
  // References & labels
  label: 1,
  ref: 1,
  eqref: 1,
  autoref: 1,
  Autoref: 1,
  cref: 1,
  Cref: 1,
  pageref: 1,
  cpageref: 1,
  Cpageref: 1,
  nameref: 1,
  vref: 1,
  Vref: 1,
  subref: 1,
  // Structure, files, graphics, links, layout
  documentclass: 1,
  usepackage: 1,
  RequirePackage: 1,
  includegraphics: 1,
  graphicspath: 1,
  input: 1,
  include: 1,
  includeonly: 1,
  subfile: 1,
  bibliography: 1,
  bibliographystyle: 1,
  addbibresource: 1,
  url: 1,
  nolinkurl: 1,
  path: 1,
  email: 1,
  vspace: 1,
  hspace: 1,
  vskip: 1,
  hskip: 1,
  phantom: 1,
  hphantom: 1,
  vphantom: 1,
  color: 1,
  pagecolor: 1,
  pagestyle: 1,
  thispagestyle: 1,
  pagenumbering: 1,
  stepcounter: 1,
  refstepcounter: 1,
  cline: 1,
  cmidrule: 1,
  hypersetup: 1,
  captionsetup: 1,
  lstset: 1,
  sisetup: 1,
  tikzset: 1,
  // Two-argument non-prose commands
  setlength: 2,
  addtolength: 2,
  setcounter: 2,
  addtocounter: 2,
  fontsize: 2,
  newtheorem: 2,
  DeclareMathOperator: 2,
};

/** Commands that take `skip` non-prose braced args before one prose braced arg. */
const LATEX_SKIP_THEN_KEEP: Record<string, number> = {
  href: 1,
  textcolor: 1,
  colorbox: 1,
  captionof: 1,
  scalebox: 1,
  parbox: 1,
  resizebox: 2,
  multicolumn: 2,
  multirow: 2,
};

/** Block-level prose commands (add spacing around their body so headings don't merge). */
const LATEX_BLOCK_PROSE = new Set([
  "part",
  "chapter",
  "section",
  "subsection",
  "subsubsection",
  "paragraph",
  "subparagraph",
  "caption",
  "subcaption",
  "footnote",
  "footnotetext",
  "marginpar",
  "thanks",
  "title",
  "subtitle",
]);

/** Inline prose wrappers (no extra space so `\textbf{re}write` stays one word). */
const LATEX_INLINE_PROSE = new Set([
  "textbf",
  "textit",
  "emph",
  "textsl",
  "textrm",
  "textsf",
  "texttt",
  "textsc",
  "textmd",
  "textup",
  "textnormal",
  "underline",
  "uline",
  "sout",
  "text",
  "mbox",
  "fbox",
  "makebox",
  "hl",
  "enquote",
  "textquote",
]);

const LATEX_WORD_SYMBOLS: Record<string, string> = {
  LaTeX: "LaTeX",
  TeX: "TeX",
  BibTeX: "BibTeX",
  ae: "ae",
  AE: "AE",
  oe: "oe",
  OE: "OE",
  ss: "ss",
  aa: "a",
  AA: "A",
  o: "o",
  O: "O",
  l: "l",
  L: "L",
  i: "i",
  j: "j",
};

const LATEX_ACCENT_LETTERS = new Set(["c", "v", "H", "u", "k", "r", "d", "b", "t"]);
const LATEX_ACCENT_SYMBOLS = "'`^\"~=.";

/** Strip `%` comments from each line while preserving escaped `\%` (and handling `\\` before `%`). */
function stripLatexComments(text: string): string {
  const lines = text.split(/\r\n|\r|\n/);
  const out: string[] = [];
  for (const line of lines) {
    let cut = line.length;
    for (let i = 0; i < line.length; i++) {
      if (line[i] === "\\") {
        i++; // skip escaped character (`\%` or `\\`)
      } else if (line[i] === "%") {
        cut = i;
        break;
      }
    }
    out.push(line.slice(0, cut));
  }
  return out.join("\n");
}

/** Read a balanced `{...}` group starting at `i` (skipping spaces), or null. */
function readBraced(s: string, i: number): [string, number] | null {
  while (i < s.length && (s[i] === " " || s[i] === "\t")) i++;
  if (s[i] !== "{") return null;
  let depth = 0;
  for (let j = i; j < s.length; j++) {
    if (s[j] === "\\") {
      j++;
    } else if (s[j] === "{") {
      depth++;
    } else if (s[j] === "}" && --depth === 0) {
      return [s.slice(i + 1, j), j + 1];
    }
  }
  return null;
}

/** Skip optional `*` and up to `maxOpt` `[...]` groups (respecting nesting & escapes). */
function skipLatexOptional(s: string, i: number, maxOpt = 2): number {
  if (s[i] === "*") i++;
  for (let n = 0; n < maxOpt; n++) {
    let j = i;
    while (j < s.length && (s[j] === " " || s[j] === "\t")) j++;
    if (s[j] !== "[") break;
    let depth = 0;
    let closed = -1;
    for (let k = j; k < s.length; k++) {
      if (s[k] === "\\") {
        k++;
      } else if (s[k] === "[") {
        depth++;
      } else if (s[k] === "]" && --depth === 0) {
        closed = k + 1;
        break;
      }
    }
    if (closed < 0) break;
    i = closed;
  }
  return i;
}

/** Find the closing index (after `\end{env}`) of a possibly nested LaTeX environment. */
function findEnvEnd(s: string, from: number, env: string): number {
  const openTag = `\\begin{${env}}`;
  const closeTag = `\\end{${env}}`;
  let depth = 1;
  let i = from;
  while (i < s.length) {
    const nextOpen = s.indexOf(openTag, i);
    const nextClose = s.indexOf(closeTag, i);
    if (nextClose < 0) return s.length;
    if (nextOpen >= 0 && nextOpen < nextClose) {
      depth++;
      i = nextOpen + openTag.length;
    } else {
      depth--;
      i = nextClose + closeTag.length;
      if (depth === 0) return i;
    }
  }
  return s.length;
}

/** Find closing math delimiter without crossing a blank line (for `$...$`). */
function findLatexMathClose(s: string, from: number, close: string, allowBlankLine: boolean): number {
  for (let j = from; j < s.length; j++) {
    if (s.startsWith(close, j)) return j;
    if (s[j] === "\\") {
      j++;
    } else if (!allowBlankLine && s[j] === "\n" && /^\n[ \t]*\n/.test(s.slice(j, j + 32))) {
      return -1;
    }
  }
  return -1;
}

/** Unwrap an accent target such as `{e}`, `{\i}`, or `e` into plain letter(s). */
function readAccentLetter(s: string, i: number): [string, number] | null {
  const group = readBraced(s, i);
  if (group) {
    const inner = group[0].trim();
    if (inner === "\\i") return ["i", group[1]];
    if (inner === "\\j") return ["j", group[1]];
    return [stripLatexInline(inner), group[1]];
  }
  if (i < s.length && isAsciiLetter(s.charCodeAt(i))) {
    return [s[i], i + 1];
  }
  return null;
}

function stripLatexInline(s: string): string {
  let out = "";
  let i = 0;

  while (i < s.length) {
    const c = s[i];

    // Display/inline `$` math.
    if (c === "$") {
      if (s[i + 1] === "$") {
        const close = findLatexMathClose(s, i + 2, "$$", true);
        if (close >= 0) {
          out += " ";
          i = close + 2;
          continue;
        }
      } else {
        const close = findLatexMathClose(s, i + 1, "$", false);
        if (close >= 0) {
          out += " ";
          i = close + 1;
          continue;
        }
      }
      out += " ";
      i++;
      continue;
    }

    if (c === "\\") {
      const next = s[i + 1];
      if (next === undefined) {
        i++;
        continue;
      }
      // `\[ ... \]` and `\( ... \)` math.
      if (next === "[" || next === "(") {
        const close = findLatexMathClose(s, i + 2, next === "[" ? "\\]" : "\\)", next === "[");
        out += " ";
        i = close >= 0 ? close + 2 : i + 2;
        continue;
      }
      // Line break `\\` with optional `*` and `[length]`.
      if (next === "\\") {
        out += " ";
        i = skipLatexOptional(s, i + 2, 1);
        continue;
      }
      // Escaped literal symbols `\%`, `\&`, `\$`, `\#`, `\_`, `\{`, `\}`.
      if ("%&#_${}".includes(next)) {
        out += next;
        i += 2;
        continue;
      }
      // Spacing commands `\ `, `\,`, `\;`, `\:`, `\!`.
      if (" ,;:!".includes(next)) {
        out += " ";
        i += 2;
        continue;
      }
      // Symbol accents like `\'e`, `\"{i}`, `\~n`, `\^o`.
      if (LATEX_ACCENT_SYMBOLS.includes(next)) {
        const acc = readAccentLetter(s, i + 2);
        if (acc) {
          out += acc[0];
          i = acc[1];
          continue;
        }
        i += 2;
        continue;
      }

      // Named command `\name`.
      const nameMatch = /^[a-zA-Z]+/.exec(s.slice(i + 1));
      if (!nameMatch) {
        i += 2;
        continue;
      }
      const name = nameMatch[0];
      let j = i + 1 + name.length;

      // Environment begin/end.
      if (name === "begin") {
        const arg = readBraced(s, j);
        if (arg) {
          const env = arg[0].trim();
          const base = env.replace(/\*$/, "");
          if (LATEX_SKIP_ENVS.has(base)) {
            out += " ";
            i = findEnvEnd(s, arg[1], env);
            continue;
          }
          out += " ";
          i = skipLatexOptional(s, arg[1], 1);
          continue;
        }
      }
      if (name === "end") {
        const arg = readBraced(s, j);
        out += " ";
        i = arg ? arg[1] : j;
        continue;
      }

      // `\verb|...|` / `\verb*|...|`.
      if (name === "verb") {
        if (s[j] === "*") j++;
        const delim = s[j];
        if (delim && !isAsciiLetter(delim.charCodeAt(0)) && !/\s/.test(delim)) {
          const close = s.indexOf(delim, j + 1);
          const nl = s.indexOf("\n", j + 1);
          if (close >= 0 && (nl < 0 || close < nl)) {
            out += " ";
            i = close + 1;
            continue;
          }
        }
        i = j;
        continue;
      }

      // Macro definitions `\newcommand`, `\renewcommand`, `\providecommand`.
      if (name === "newcommand" || name === "renewcommand" || name === "providecommand") {
        j = skipLatexOptional(s, j, 0);
        const target = readBraced(s, j);
        if (target) {
          j = target[1];
        } else if (s[j] === "\\") {
          const m = /^\\[a-zA-Z]+/.exec(s.slice(j));
          j += m ? m[0].length : 2;
        }
        j = skipLatexOptional(s, j, 2);
        const body = readBraced(s, j);
        out += " ";
        i = body ? body[1] : j;
        continue;
      }

      // Letter accents (`\c{c}`, `\v{c}`, `\H{o}`, ...).
      if (LATEX_ACCENT_LETTERS.has(name)) {
        const acc = readAccentLetter(s, j);
        if (acc) {
          out += acc[0];
          i = acc[1];
          continue;
        }
      }

      // Known word symbols (`\LaTeX`, `\TeX`, `\ae`, ...).
      if (name in LATEX_WORD_SYMBOLS) {
        out += LATEX_WORD_SYMBOLS[name];
        i = s[j] === "{" && s[j + 1] === "}" ? j + 2 : j;
        continue;
      }

      // Commands whose arguments are discarded (`\cite`, `\ref`, `\label`, `\includegraphics`, ...).
      if (name in LATEX_DISCARD_ARGS) {
        let k = skipLatexOptional(s, j, 2);
        const count = LATEX_DISCARD_ARGS[name];
        for (let a = 0; a < count; a++) {
          const arg = readBraced(s, k);
          if (!arg) break;
          k = arg[1];
        }
        out += " ";
        i = k;
        continue;
      }

      // Commands that skip N non-prose args before one prose arg (`\href`, `\textcolor`, ...).
      if (name in LATEX_SKIP_THEN_KEEP) {
        let k = skipLatexOptional(s, j, 3);
        const skip = LATEX_SKIP_THEN_KEEP[name];
        let ok = true;
        for (let a = 0; a < skip; a++) {
          const arg = readBraced(s, k);
          if (!arg) {
            ok = false;
            break;
          }
          k = arg[1];
        }
        if (ok) {
          const kept = readBraced(s, k);
          if (kept) {
            out += stripLatexInline(kept[0]);
            i = kept[1];
            continue;
          }
        }
        i = k;
        continue;
      }

      // Block prose commands (`\section`, `\paragraph`, `\caption`, `\footnote`, ...).
      if (LATEX_BLOCK_PROSE.has(name)) {
        const k = skipLatexOptional(s, j, 1);
        const arg = readBraced(s, k);
        if (arg) {
          out += ` ${stripLatexInline(arg[0])} `;
          i = arg[1];
          continue;
        }
        out += " ";
        i = k;
        continue;
      }

      // Inline prose wrappers (`\textbf`, `\emph`, `\texttt`, ...).
      if (LATEX_INLINE_PROSE.has(name)) {
        const k = skipLatexOptional(s, j, 1);
        const arg = readBraced(s, k);
        if (arg) {
          out += stripLatexInline(arg[0]);
          i = arg[1];
          continue;
        }
        i = k;
        continue;
      }

      // Any other/custom command: strip the command name itself; any trailing `{...}`
      // has its braces stripped by the normal loop so custom text macros stay countable.
      if (s[j] === "*") j++;
      if (s[j] !== "{") out += " ";
      i = j;
      continue;
    }

    if (c === "{" || c === "}") {
      i++;
      continue;
    }

    if (c === "~") {
      out += " ";
      i++;
      continue;
    }

    // TeX quotes ` `` ` and ` '' ` (avoid fusing `'` into words as apostrophes).
    if ((c === "`" && s[i + 1] === "`") || (c === "'" && s[i + 1] === "'")) {
      out += '"';
      i += 2;
      continue;
    }

    // En-dash `--` and em-dash `---` separate adjacent words.
    if (c === "-" && s[i + 1] === "-") {
      out += " ";
      i += s[i + 2] === "-" ? 3 : 2;
      continue;
    }

    out += c;
    i++;
  }

  return out;
}

function extractLatexProse(text: string): string {
  let body = stripLatexComments(text);

  // If the file is a full document, count only between `\begin{document}` and `\end{document}`.
  // Subfiles and editor selections without `\begin{document}` are counted from the start.
  const beginMatch = /\\begin\{document\}/.exec(body);
  if (beginMatch) {
    body = body.slice(beginMatch.index + beginMatch[0].length);
  }
  const endMatch = /\\end\{document\}/.exec(body);
  if (endMatch) {
    body = body.slice(0, endMatch.index);
  }

  return stripLatexInline(body);
}
