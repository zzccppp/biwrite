import assert from "node:assert/strict";
import test from "node:test";
import { ChangeSet } from "@codemirror/state";
import { twinEntry, updatedEntry, activeEntry, buildOutline, findEntry, parseOutline, type OutlineEntry } from "./outline.ts";

const tex = String.raw;
const titles = (entries: { title: string }[]) => entries.map(e => e.title);
const latex = (text: string) => parseOutline(text, "latex");
const all = (entries: OutlineEntry[]): OutlineEntry[] => entries.flatMap(e => [e, ...all(e.children)]);

test("seven heading ranks, stars, protected brackets, comments and multiline UTF-16 ranges", () => {
  const names = ["part", "chapter", "section", "subsection", "subsubsection", "paragraph", "subparagraph"];
  for (const newline of ["\n", "\r\n", "\r", "\u2028", "\u2029"]) {
    const raw = names.map(name => "\\" + name + "*[a{]}b] %ignored" + newline + "{中文{标题}" + newline + "😀}");
    const text = "😀" + newline + raw.join(newline);
    const items = all(buildOutline(text, "latex").sections);
    assert.equal(items.length, names.length);
    items.forEach((e, i) => {
      assert.equal(e.level, i + 1);
      assert.equal(e.title, "中文标题 😀");
      assert.equal(e.line, 2 + i * 3);
      assert.equal(text.slice(e.from, e.to), raw[i]);
    });
  }
});

test("ignore comments, escaped slashes, literals, macros, preamble and trailing content", () => {
  const body = tex`% \begin{document}
\section{before}
\begin{document}
% \section{A}
\\% \section{B}
\% \section{C}
\\section{D} \sectionmark{E}
\newcommand{\sample}[1][x]{\section{#1}\input{bad}}
\renewcommand*\sample{\section{hidden}}
\def\foo#1{\section{#1}}
\verb|\section{F}|
\section{after % ignored }
comment}
\end{document}\chapter{outside}`;
  assert.deepEqual(titles(latex(body)), ["C", "after comment"]);
  for (const env of ["verbatim", "verbatim*", "Verbatim", "minted", "comment", "lstlisting", "filecontents*"]) {
    const code = "\\begin{" + env + "}" + tex`\section{x}\begin{figure}\caption{x}\end{figure}\end{document}` + "\\end{" + env + "}";
    assert.deepEqual(titles(latex(code + tex`\section{yes}`)), ["yes"]);
  }
});

test("readable TeX titles, escaped characters, nested notes, math and empty labels", () => {
  const input = tex`\section{A~\emph{B {C}}\label{sec:a}\footnote[1]{omit {nested}}\thanks{omit} \texorpdfstring{A}{\textbf{中文}}}
\section{\% \& \_ \# \$ \{x\} $x_{i}+\frac{a}{b}$ \(\alpha_{n}\)}
\section{\label{x}} \paragraph{}`;
  assert.deepEqual(titles(latex(input)), ["A B C 中文", tex`% & _ # $ {x} $x_{i}+\frac{a}{b}$ \(\alpha_{n}\)`]);
});

test("recover from unfinished headings without losing a later heading", () => {
  for (const broken of [tex`\section{one {two}`, tex`\chapter[short`, tex`\section{no close`]) {
    assert.deepEqual(titles(latex(broken + "\n\\section{next}\n")), ["next"]);
  }
  assert.deepEqual(latex(tex`\section{unfinished`), []);
});

test("Markdown handles front matter, both fences, Setext, ATX, inline marks and line ends", () => {
  for (const newline of ["\r\n", "\n", "\r", "\u2028"]) {
    const text = ["\uFEFF---", "# skip", "title: t", "---", "# **标题** _here_ [link](u) ##",
      "~~~js", "## ignore", "~~~", "````", "# hidden", "```", "### hidden", "````", "",
      "测试 😀", "second line", "====", "", "name `x_y` ~~ok~~ ![alt](u)", "---", "",
      "###### end", "#nospace", "####### no", "#"].join(newline);
    const entries = parseOutline(text, "markdown");
    assert.deepEqual(titles(entries), ["标题 here link", "测试 😀 second line", "name x_y ok alt", "end"]);
    assert.deepEqual(entries.map(e => e.level), [1, 1, 2, 6]);
    assert.equal(entries[0].from, text.indexOf("# **"));
    assert.equal(text.slice(entries[1].from, entries[1].to), ["测试 😀", "second line", "===="].join(newline));
  }
  assert.deepEqual(parseOutline("# title\n\\section{x}", "plain"), []);
});

const project = { root: "main.tex", current: "main.tex", files: ["main.tex", "a.tex", "empty.tex"] };
function sources(files: Record<string, string>) {
  return { root: "main.tex", folder: "/project", files: Object.entries(files).map(([file, text]) => ({ file, text })) };
}

test("recursive includes at their source positions, duplicate and cyclic paths, missing targets, heading gaps", () => {
  const text = tex`\section{First}\input{a}\include{a.tex}\subfile{./empty}\input{missing}\input{main}\section{End}`;
  const disk = sources({
    "main.tex": "stale", "a.tex": tex`\paragraph{Nested}\subfile{parts/b}\input{main}`,
    "parts/b.tex": "\n\\subparagraph{Deep}\\input{a}", "empty.tex": "body",
  });
  const { sections } = buildOutline(text, "latex", project, disk);
  assert.deepEqual(titles(sections), ["First", "End"]);
  const list = all(sections);
  assert.deepEqual(titles(list), ["First", "Nested", "Deep", "empty.tex", "End"]);
  assert.deepEqual(list.map(e => e.level), [1, 2, 3, 4, 1]);
  assert.equal(list[2].file, "parts/b.tex");
  assert.equal(list[2].line, 2);
  assert.equal(list[3].kind, "include");
  assert.equal(list[3].file, "empty.tex");
  assert.equal(activeEntry(sections, "main.tex", text.indexOf("missing"), "sections")?.id, sections[0].id);
  assert.equal(activeEntry(sections, "parts/b.tex", 0, "sections"), null);
});

test("input-only root, unsaved changes in a part, unrelated documents and stable identities", () => {
  const root = tex`\input{a}\input{empty}`;
  const a = tex`\section{更新}\section{更新}`;
  const disk = sources({ "main.tex": root, "a.tex": tex`\section{old}`, "empty.tex": "" });
  const p = { ...project, current: "a.tex" };
  const { sections } = buildOutline(a, "latex", p, disk);
  assert.deepEqual(titles(sections), ["更新", "更新"]);
  assert.notEqual(sections[0].id, sections[1].id);
  const next = buildOutline("😀\n" + a, "latex", p, disk);
  assert.equal(findEntry(next.sections, sections[1].id)?.from, sections[1].from + 3);
  assert.deepEqual(titles(buildOutline(root, "latex", project, disk).sections), ["old"]);
  assert.deepEqual(titles(buildOutline(root, "latex", project).sections), ["a.tex", "empty.tex"]);
  const letter = buildOutline(tex`\section{Reply}`, "latex", { ...p, current: "letter.tex" }, disk);
  assert.deepEqual(titles(letter.sections), ["Reply"]);
});

test("figure and table variants, begin positions, caption preference and range highlighting", () => {
  for (const env of ["figure", "wrapfigure", "SCfigure", "sidewaysfigure", "table", "wraptable", "sidewaystable", "longtable"]) {
    for (const suffix of ["", "*"]) {
      const code = "\\begin{" + env + suffix + "}[ht]\n\\caption[短{标}题]{Full}\n\\end{" + env + suffix + "}";
      const { floats } = buildOutline("😀 " + code + " after", "latex");
      assert.equal(floats.length, 1);
      const entry = floats[0];
      assert.equal(entry.kind, env.includes("table") ? "table" : "figure");
      assert.equal(entry.title, "短标题");
      assert.equal(entry.description, "Full");
      assert.equal(entry.from, 3);
      assert.equal(entry.to, 3 + code.length);
      assert.equal(activeEntry(floats, "", 2, "floats"), null);
      assert.equal(activeEntry(floats, "", 3, "floats")?.id, entry.id);
      assert.equal(activeEntry(floats, "", entry.to - 1, "floats")?.id, entry.id);
      assert.equal(activeEntry(floats, "", entry.to, "floats"), null);
    }
  }
});

test("subcaptions stay inside their float and each minipage caption gets its own entry", () => {
  const text = tex`\begin{figure}
\begin{subfigure}\caption{nested}\end{subfigure}
\begin{subtable}\caption{nested}\end{subtable}
\subcaption{skip}\subfloat[skip]{image}
% \caption{skip}
\begin{minipage}\caption{中文
\emph{说明} \texorpdfstring{a}{b}\label{x}}\end{minipage}
\begin{minipage}\caption{Second}\end{minipage}
\end{figure}`;
  const { floats } = buildOutline(text, "latex");
  assert.deepEqual(titles(floats), ["中文 说明 b", "Second"]);
  assert.equal(floats[0].from, floats[1].from);
  assert.equal(activeEntry(floats, "", text.indexOf("Second"), "floats")?.id, floats[1].id);
});

test("standalone captions, captionless fallbacks and omitted empty environments", () => {
  const items = latex(tex`\captionof{table}[Short]{Long} \captionof{figure}{图~一}
\begin{figure}\label{alt}\includegraphics[width=3cm]{img/first.pdf}\includegraphics{b}\end{figure}
\begin{table}\label{tab:a}\end{table}
\begin{figure}\end{figure}
\begin{longtable}\label{skip}\end{longtable}
% \captionof{table}{hidden}
\begin{verbatim}\captionof{figure}{hidden}\end{verbatim}`);
  assert.deepEqual(titles(items), ["Short", "图 一", "first.pdf", "tab:a"]);
  assert.equal(items[0].description, "Long");
  assert.deepEqual(items.map(i => i.kind), ["table", "figure", "figure", "table"]);
});

test("group floats by the highest enclosing heading across files, skip empty groups", () => {
  const text = tex`\captionof{figure}{first}\section{Empty}\section{Group}\subsection{Sub}\input{a}\captionof{figure}{last}`;
  const disk = sources({ "a.tex": "\n\\begin{table}\\caption{inside}\\end{table}" });
  const { floats } = buildOutline(text, "latex", project, disk);
  assert.deepEqual(titles(floats), ["first", "Group"]);
  assert.deepEqual(titles(floats[1].children), ["inside", "last"]);
  assert.equal(floats[1].children[0].file, "a.tex");
  assert.equal(floats[1].children[0].line, 2);
  assert.equal(activeEntry(floats, "main.tex", text.indexOf("Sub"), "floats"), null);
});

test("resolve a click against live offsets after inserting a duplicate, renaming or removing a heading", () => {
  const heading = "\\section{Title}";
  const text = heading + "\n" + heading;
  const old = buildOutline(text, "latex").sections[1];
  const insert = heading + "\n";
  const shifted = buildOutline(insert + text, "latex").sections;
  const change = ChangeSet.of({ from: 0, insert }, text.length);
  assert.equal(updatedEntry(shifted, old, change)?.from, old.from + insert.length);
  const rename = ChangeSet.of({ from: old.from + 9, to: old.to - 1, insert: "新标题" }, text.length);
  const renamed = buildOutline(heading + "\n\\section{新标题}", "latex").sections;
  assert.equal(updatedEntry(renamed, old, rename)?.title, "新标题");
  const remove = ChangeSet.of({ from: old.from, to: old.to }, text.length);
  assert.equal(updatedEntry(renamed.slice(0, 1), old, remove), undefined);
});

test("an unrelated file does not import sections from the main chain", () => {
  const p = { ...project, current: "reply.tex" };
  const disk = sources({ "main.tex": tex`\section{Paper}`, "a.tex": tex`\section{Part}` });
  const result = buildOutline(tex`\section{Reply}\input{a}\input{empty}`, "latex", p, disk);
  assert.deepEqual(titles(all(result.sections)), ["Reply"]);
});

test("everything together: figures and tables stand in their sections, in reading order", () => {
  const text = String.raw`\begin{figure}\caption{Before}\end{figure}\section{A}\input{a}\begin{table}\caption{T}\end{table}
\subsection{A1}\begin{figure}\caption{F}\end{figure}
\section{B}`;
  const project = { root: "main.tex", current: "main.tex", files: ["main.tex", "a.tex"] };
  const disk = { folder: "/p", root: "main.tex", files: [{ file: "a.tex", text: String.raw`\begin{figure}\caption{In a}\end{figure}` }] };
  const { all: both, sections, floats } = buildOutline(text, "latex", project, disk);
  const tree = (entries: OutlineEntry[]): unknown[] => entries.map(e => e.children.length ? [e.title, ...tree(e.children)] : e.title);
  assert.deepEqual(tree(both), ["Before", ["A", "a.tex", "In a", "T", ["A1", "F"]], "B"]);
  // The separate views stay as they were.
  assert.deepEqual(tree(sections), [["A", "a.tex", "A1"], "B"]);
  assert.deepEqual(tree(floats), ["Before", ["A", "In a", "T", "F"]]);
  const f = findEntry(both, e => e.title === "F")!;
  assert.equal(f.level, 3);
  assert.equal(findEntry(floats, f.id)?.level, 2);
  // Inside a figure that is marked, beside it the heading.
  assert.equal(activeEntry(both, "main.tex", f.from + 3, "all")?.id, f.id);
  assert.equal(activeEntry(both, "main.tex", f.to, "all")?.title, "A1");
});

test("the other language: an entry is found by its label, else by its place", () => {
  const outline = (text: string) => buildOutline(text, "latex").all;
  const en = outline(String.raw`\section{One}\label{s:1}\begin{figure}\caption{P}\label{f:p}\end{figure}\section{Two}\begin{figure}\caption{Q}\end{figure}`);
  const zh = outline(String.raw`\section{一}\label{s:1}\begin{figure}\caption{甲}\label{f:p}\end{figure}\section{二}\begin{figure}\caption{乙}\end{figure}`);
  const pick = (entries: OutlineEntry[], title: string) => findEntry(entries, e => e.title === title)!;
  for (const [a, b] of [["One", "一"], ["P", "甲"], ["Two", "二"], ["Q", "乙"]]) {
    assert.equal(twinEntry(en, zh, pick(en, a))?.title, b);
    assert.equal(twinEntry(zh, en, pick(zh, b))?.title, a);
  }
  // One more figure in the Chinese: labels still tell, places no longer do.
  const more = outline(String.raw`\section{一}\begin{figure}\caption{新}\end{figure}\begin{figure}\caption{甲}\label{f:p}\end{figure}\section{二}\begin{figure}\caption{乙}\end{figure}`);
  assert.equal(twinEntry(more, en, pick(more, "甲"))?.title, "P");
  assert.equal(twinEntry(more, en, pick(more, "乙")), undefined);
  assert.equal(twinEntry(more, en, pick(more, "二"))?.title, "Two");
});
