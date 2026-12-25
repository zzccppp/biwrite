#!/usr/bin/env node
/**
 * Frontend corpus stress check against locally fetched arXiv LaTeX papers.
 *
 * Exercises `countWords`, `parseMacros`, `preambleOf`, `renderToHtml`, and
 * `unwrapMathBlock` across every `.tex` file in `temp/arxiv-corpus/papers/`
 * (or `$BIWRITE_ARXIV_DIR`) without touching `npm test`.
 *
 * Usage:
 *   node tools/arxiv-bench/check_frontend.mjs
 */

import { mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { parseMacros, preambleOf, renderToHtml, unwrapMathBlock } from "../../src/lib/math.ts";
import { countWords } from "../../src/lib/wordCount.ts";

const corpusDir = resolve(process.env.BIWRITE_ARXIV_DIR || "temp/arxiv-corpus");
const papersDir = join(corpusDir, "papers");
const reportsDir = join(corpusDir, "reports");

const UNSAFE_HTML = /<\/?(script|img|a|iframe)\b|\son\w+=|href=|src=|javascript:/i;

function walkTex(dir, out = []) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.name.startsWith(".")) continue;
    const full = join(dir, entry.name);
    if (entry.isDirectory()) walkTex(full, out);
    else if (entry.name.endsWith(".tex")) out.push(full);
  }
  return out;
}

/** Extract a few wrapped/display math snippets to test KaTeX + unwrapMathBlock. */
function sampleMathBlocks(tex) {
  const blocks = [];
  const re = /(?:\\begingroup|\{)?(?:\\[a-zA-Z@]+(?:\[[^\]]*\])?)*\s*\\begin\{(equation\*?|align\*?|gather\*?)\}[\s\S]{1,1200}?\\end\{\1\}\}?%?/g;
  for (let m = re.exec(tex); m && blocks.length < 15; m = re.exec(tex)) {
    blocks.push(m[0]);
  }
  return blocks;
}

if (!statSync(papersDir, { throwIfNoEntry: false })?.isDirectory()) {
  console.error(`No corpus directory found at ${papersDir}. Run: python3 tools/arxiv-bench/fetch.py`);
  process.exit(1);
}

const paperIds = readdirSync(papersDir)
  .filter((name) => !name.startsWith(".") && statSync(join(papersDir, name)).isDirectory())
  .sort();

let totalFiles = 0;
let totalWords = 0;
let totalMacros = 0;
let totalMathSamples = 0;
let katexErrors = 0;
const crashes = [];
const unsafeHits = [];
const perPaper = [];

for (const paperId of paperIds) {
  const dir = join(papersDir, paperId);
  const files = walkTex(dir);
  let paperWords = 0;
  let paperMacros = 0;
  let paperKatexErr = 0;
  let paperMath = 0;

  // Collect macros from any main file in the paper.
  let macros = {};
  for (const f of files) {
    const text = readFileSync(f, "utf8");
    if (text.includes("\\documentclass") && text.includes("\\begin{document}")) {
      macros = { ...macros, ...parseMacros(preambleOf(text)) };
    }
  }
  paperMacros = Object.keys(macros).length;
  totalMacros += paperMacros;

  for (const f of files) {
    totalFiles++;
    const rel = relative(papersDir, f);
    let text;
    try {
      text = readFileSync(f, "utf8");
    } catch (err) {
      crashes.push({ file: rel, stage: "read", error: String(err) });
      continue;
    }

    try {
      const wc = countWords(text, "latex");
      paperWords += wc.words;
      totalWords += wc.words;
    } catch (err) {
      crashes.push({ file: rel, stage: "countWords", error: String(err) });
    }

    // Exercise prose + inline math formatting on body slices.
    const bodyStart = text.indexOf("\\begin{document}");
    const body = bodyStart >= 0 ? text.slice(bodyStart + 16) : text;
    const paragraphs = body
      .split(/\n\s*\n/)
      .map((p) => p.trim())
      .filter((p) => p.length > 0 && p.length < 4000)
      .slice(0, 40);

    for (const para of paragraphs) {
      try {
        const html = renderToHtml(para, "latex", macros);
        if (UNSAFE_HTML.test(html)) {
          unsafeHits.push({ file: rel, snippet: para.slice(0, 120) });
        }
      } catch (err) {
        crashes.push({ file: rel, stage: "renderToHtml", error: String(err) });
      }
    }

    // Exercise unwrapMathBlock + KaTeX rendering on real equations.
    for (const block of sampleMathBlocks(body)) {
      paperMath++;
      totalMathSamples++;
      try {
        const html = renderToHtml(unwrapMathBlock(block), "latex", macros);
        if (UNSAFE_HTML.test(html)) {
          unsafeHits.push({ file: rel, snippet: block.slice(0, 120) });
        }
        if (html.includes('class="math-error"')) {
          paperKatexErr++;
          katexErrors++;
        }
      } catch (err) {
        crashes.push({ file: rel, stage: "mathBlock", error: String(err) });
      }
    }
  }

  perPaper.push({
    paperId,
    files: files.length,
    words: paperWords,
    macros: paperMacros,
    mathSamples: paperMath,
    katexErrors: paperKatexErr,
  });
}

mkdirSync(reportsDir, { recursive: true });
const lines = [
  "# BiWrite Frontend arXiv Corpus Report",
  "",
  `- Papers scanned: **${paperIds.length}** (${totalFiles} \`.tex\` files)`,
  `- Total prose words counted: **${totalWords.toLocaleString()}**`,
  `- Preamble macros parsed: **${totalMacros}**`,
  `- Display math samples rendered: **${totalMathSamples}** (KaTeX fallback count: **${katexErrors}**, clean rate: **${totalMathSamples ? (((totalMathSamples - katexErrors) / totalMathSamples) * 100).toFixed(1) : "100.0"}%**)`,
  `- Crashes: **${crashes.length}**`,
  `- Unsafe HTML hits: **${unsafeHits.length}**`,
  "",
  "| Paper | .tex files | Words | Macros | Math samples | KaTeX fallbacks |",
  "|---|---:|---:|---:|---:|---:|",
  ...perPaper.map((p) => `| \`${p.paperId}\` | ${p.files} | ${p.words} | ${p.macros} | ${p.mathSamples} | ${p.katexErrors} |`),
];

if (crashes.length) {
  lines.push("", "## Crashes", ...crashes.slice(0, 30).map((c) => `- \`${c.file}\` (${c.stage}): ${c.error}`));
}
if (unsafeHits.length) {
  lines.push("", "## Unsafe HTML hits", ...unsafeHits.slice(0, 30).map((u) => `- \`${u.file}\`: \`${u.snippet}\``));
}

const reportPath = join(reportsDir, "frontend-report.md");
writeFileSync(reportPath, lines.join("\n") + "\n", "utf8");

console.log(lines.slice(0, 8).join("\n"));
console.log(`\nReport written to ${reportPath}`);

if (crashes.length > 0 || unsafeHits.length > 0) {
  process.exit(1);
}
