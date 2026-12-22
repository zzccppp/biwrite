import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { EMPTY_WORD_COUNT, countWords, extractProse } from "./wordCount.ts";

test("wordCount: plain text handles English, Chinese, mixed text, hyphens, contractions, and numbers", () => {
  assert.deepEqual(countWords("", "plain"), EMPTY_WORD_COUNT);
  assert.deepEqual(countWords("   \n\t  ", "plain"), { words: 0, cjk: 0, latin: 0, chars: 0, rawChars: 7 });

  const en = countWords("Large language models (LLMs) don't fail on in-context tasks: 71.2% of 1,000 cases!", "plain");
  assert.equal(en.latin, 13);
  assert.equal(en.cjk, 0);
  assert.equal(en.words, 13);

  // Double hyphens and em-dashes split words, punctuation does not count as words.
  const dashes = countWords("fine-tuning vs. pre--training—done。！？", "plain");
  assert.equal(dashes.latin, 5); // fine-tuning, vs, pre, training, done
  assert.equal(dashes.cjk, 0);

  // Mixed Chinese and English: each Han char is 1 word, CJK punctuation is excluded from words.
  const mixed = countWords("我们使用 TabPFN 和 CARVEPrep 方法，准确率提升 3.5%。", "plain");
  assert.equal(mixed.cjk, 12); // 我,们,使,用,和,方,法,准,确,率,提,升
  assert.equal(mixed.latin, 3); // TabPFN, CARVEPrep, 3.5
  assert.equal(mixed.words, 15);
  assert.equal(mixed.rawChars, "我们使用 TabPFN 和 CARVEPrep 方法，准确率提升 3.5%。".length);
});

test("wordCount: markdown strips front matter, code fences, math, HTML, URLs, and syntax while keeping prose", () => {
  const md = [
    "---",
    "title: Reading notes",
    "tags: [graphs, icl]",
    "---",
    "",
    "# Heading One ##",
    "",
    "> Quoted **bold** and *italic* `inline_code` with [a link](https://example.com/long/path) and ![fig alt](img/a.png).",
    "",
    "- [x] First item with $x + y = z$ and $5 plus $10.",
    "1. Second item <!-- hidden comment --> here.",
    "",
    "```python",
    "def ignored_code(x, y):",
    "    return x + y",
    "```",
    "",
    "$$",
    "\\sum_{i=1}^n x_i",
    "$$",
    "",
    "---",
    "",
    "| ColA | ColB |",
    "| --- | :---: |",
    "| val1 | val2 |",
    "",
    "[ref]: https://example.org/ignored",
  ].join("\n");

  const c = countWords(md, "markdown");
  const prose = extractProse(md, "markdown");

  // Excluded constructs never leak into prose.
  assert.ok(!prose.includes("Reading notes"));
  assert.ok(!prose.includes("ignored_code"));
  assert.ok(!prose.includes("example.com"));
  assert.ok(!prose.includes("hidden comment"));
  assert.ok(!prose.includes("sum_"));
  assert.ok(!prose.includes("example.org"));

  // Visible text stays intact: Heading One (2), Quoted bold and italic inline_code with a link and fig alt (11),
  // First item with and 5 plus 10 (7), Second item here (3), ColA ColB val1 val2 (4) -> 27 words.
  assert.equal(c.words, 27);
  assert.equal(c.latin, 27);
  assert.equal(c.cjk, 0);
});

test("wordCount: latex excludes preamble, comments, math, tables, citations, labels, and preserves prose/accents", () => {
  const tex = [
    "\\documentclass[11pt]{article}",
    "\\usepackage{amsmath}",
    "\\newcommand{\\G}{\\mathcal{G}}",
    "\\title{Should Not Count In Preamble}",
    "\\begin{document}",
    "\\maketitle",
    "% Commented out words should never count",
    "\\section{Introduction}\\label{sec:intro}",
    "We study \\textbf{in-context} learning \\cite{kipf2017gcn, brown2020gpt3} on $\\G = (V, E)$.",
    "Accuracy is 95\\% in Section~\\ref{sec:exp} and Eq.~\\eqref{eq:1}.",
    "Authors like Erd\\H{o}s and na\\\"{i}ve \\href{https://example.com}{link text} work with \\textcolor{red}{colored words}.",
    "\\begin{equation}",
    "  h_v = W x_v",
    "\\end{equation}",
    "\\begin{figure}[t]",
    "  \\centering",
    "  \\includegraphics[width=0.8\\linewidth]{figures/prompt_graph.pdf}",
    "  \\caption[Short]{Caption text here.}",
    "  \\label{fig:p}",
    "\\end{figure}",
    "\\begin{table}[t]",
    "  \\caption{Table caption.}",
    "  \\begin{tabular}{lc}",
    "    Method & Score \\\\",
    "    Ours & 99.1 \\\\",
    "  \\end{tabular}",
    "\\end{table}",
    "\\bibliographystyle{plainnat}",
    "\\bibliography{refs}",
    "\\end{document}",
    "Trailing notes after end document are ignored.",
  ].join("\n");

  const prose = extractProse(tex, "latex");
  assert.ok(!prose.includes("Should Not Count"));
  assert.ok(!prose.includes("Commented out"));
  assert.ok(!prose.includes("kipf2017gcn"));
  assert.ok(!prose.includes("prompt_graph"));
  assert.ok(!prose.includes("h_v"));
  assert.ok(!prose.includes("Method"));
  assert.ok(!prose.includes("Trailing notes"));
  assert.ok(!prose.includes("example.com"));
  assert.ok(!prose.includes("Short"));

  // Accents keep words intact (not split at accent command).
  assert.ok(prose.includes("Erdos"));
  assert.ok(prose.includes("naive"));
  assert.ok(prose.includes("link text"));
  assert.ok(prose.includes("colored words"));
  assert.ok(prose.includes("Caption text here."));
  assert.ok(prose.includes("Table caption."));

  // Exact word check:
  // Introduction (1)
  // We study in-context learning on (5)
  // Accuracy is 95 in Section and Eq (7)
  // Authors like Erdos and naive link text work with colored words (11)
  // Caption text here (3)
  // Table caption (2)
  // Total = 29
  const c = countWords(tex, "latex");
  assert.equal(c.words, 29);
  assert.equal(c.latin, 29);
  assert.equal(c.cjk, 0);
});

test("wordCount: latex snippets and subfiles without \\begin{document} count from the start", () => {
  const snippet = "\\subsection{方法}\\label{sec:m}\n我们提出了 \\emph{轻量级} 模型 $\\alpha=0.1$，并在 \\cite{a2025} 上验证。";
  const c = countWords(snippet, "latex");
  // 方,法 (2) + 我,们,提,出,了 (5) + 轻,量,级 (3) + 模,型 (2) + 并,在 (2) + 上,验,证 (3) = 17 CJK chars
  assert.equal(c.cjk, 17);
  assert.equal(c.latin, 0);
  assert.equal(c.words, 17);

  // Inline styling preserves word continuity; \verb, \[...\], \(...\) are excluded; \LaTeX counts as 1 word.
  const inline = "\\textbf{re}write in \\LaTeX{} with \\verb|raw_code| and \\(x+y\\) \\[a=b\\].";
  const ic = countWords(inline, "latex");
  // rewrite, in, LaTeX, with, and -> 5 words
  assert.equal(ic.words, 5);
});

test("wordCount: bilingual markdown counts CJK and English accurately", () => {
  const md = "## 实验结果\n\n我们使用 **GPT-4** 在 [Cora 数据集](https://example.com) 上评估，提升 `3.2%`。";
  const c = countWords(md, "markdown");
  // 实,验,结,果 (4) + 我,们,使,用 (4) + 在 (1) + 数,据,集 (3) + 上,评,估 (3) + 提,升 (2) = 17 CJK
  // GPT-4 (1) + Cora (1) + 3.2 (1) = 3 Latin
  assert.equal(c.cjk, 17);
  assert.equal(c.latin, 3);
  assert.equal(c.words, 20);
});

test("wordCount: real sample files produce sensible prose counts", () => {
  const paper = readFileSync(new URL("../../samples/paper.tex", import.meta.url), "utf8");
  const notes = readFileSync(new URL("../../samples/notes.md", import.meta.url), "utf8");

  const paperCount = countWords(paper, "latex");
  const notesCount = countWords(notes, "markdown");
  // samples/paper.tex has ~420 prose words (excluding preamble, math, tabular, citations, comments).
  assert.ok(paperCount.words > 350 && paperCount.words < 500, `unexpected paper.tex word count: ${paperCount.words}`);
  // samples/notes.md has ~108 prose words (excluding front matter and fenced Python code).
  assert.ok(notesCount.words > 90 && notesCount.words < 130, `unexpected notes.md word count: ${notesCount.words}`);
});
