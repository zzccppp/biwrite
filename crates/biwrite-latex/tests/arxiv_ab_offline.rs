//! Offline apples-to-apples A/B benchmark suite comparing `LatexEngine::Legacy`
//! vs `LatexEngine::Cst` (with project-level `PreambleIndex` inference) across
//! the local arXiv corpus in `temp/arxiv-corpus/`.
//!
//! All tests are `#[ignore]` so `cargo test --workspace` stays fast, offline,
//! and hermetic.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use biwrite_core::compose::Insert;
use biwrite_core::mirror_repair::{self, ClassifiedError, ErrorOrigin, MirrorSlot};
use biwrite_core::protect::{SpanKind, placeholder_at, spans_with};
use biwrite_core::repair::TexError;
use biwrite_core::segment;
use biwrite_core::{
    DocumentModel, LatexEngine, Mode, PreambleIndex, Protector, SegmentKind, TextFile, compose,
};
use biwrite_latex::{
    self as latex, Engine, Job, Outcome, Severity, Toolchain, compile, detect, find_bin, find_main,
    project_engine, redirect_include, tex_files, with_chinese,
};
use serde::{Deserialize, Serialize};

/// Environments that LaTeX segmentation should skip (never leak bare
/// `\begin{...}` / `\end{...}` into translatable prose).
const SKIP_OR_FLOAT_ENVS: &[&str] = &[
    "equation",
    "align",
    "alignat",
    "xalignat",
    "xxalignat",
    "gather",
    "multline",
    "flalign",
    "eqnarray",
    "displaymath",
    "math",
    "subequations",
    "empheq",
    "IEEEeqnarray",
    "dmath",
    "dgroup",
    "dseries",
    "darray",
    "numcases",
    "subnumcases",
    "cases",
    "dcases",
    "rcases",
    "drcases",
    "aligned",
    "alignedat",
    "gathered",
    "split",
    "matrix",
    "pmatrix",
    "bmatrix",
    "Bmatrix",
    "vmatrix",
    "Vmatrix",
    "smallmatrix",
    "psmallmatrix",
    "bsmallmatrix",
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
    "thebibliography",
    "figure",
    "table",
    "wrapfigure",
    "wraptable",
    "sidewaysfigure",
    "sidewaystable",
    "subfigure",
    "subtable",
];

/// Inline formatting commands whose brace argument is prose and safe to
/// translate in synthetic Chinese mirrors.
const PROSE_ARG_COMMANDS: &[&str] = &[
    "textbf",
    "textit",
    "emph",
    "textrm",
    "textsf",
    "textmd",
    "textup",
    "textsl",
    "textsc",
    "underline",
    "uline",
    "footnote",
    "enquote",
    "section",
    "subsection",
    "subsubsection",
    "paragraph",
    "subparagraph",
    "caption",
    "title",
    "subtitle",
    "chapter",
    "part",
];

const ZH_VOCAB: &[&str] = &[
    "研究", "方法", "模型", "实验", "结果", "分析", "系统", "问题", "优化", "收敛", "理论",
    "数据", "特征", "表示", "算法", "矩阵", "结构", "参数", "估计", "假设", "证明", "分布",
    "空间", "函数", "约束", "梯度", "样本", "误差", "性能", "评估", "框架", "机制",
];

const LEAK_CATEGORIES: &[&str] = &[
    "bare_skip_env",
    "unbalanced_braces",
    "bare_ampersand",
    "dangling_wrapper",
];

const LEGACY_MIRROR_DIR: &str = ".biwrite/zh-legacy";
const CST_MIRROR_DIR: &str = ".biwrite/zh-cst";

// ── Paths & environment helpers ────────────────────────────────────────

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn corpus_dir() -> PathBuf {
    if let Ok(v) = env::var("BIWRITE_ARXIV_DIR") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    repo_root().join("temp").join("arxiv-corpus")
}

fn reports_dir(corpus: &Path) -> PathBuf {
    let dir = corpus.join("reports");
    fs::create_dir_all(&dir).expect("create reports dir");
    dir
}

fn env_usize(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default)
}

fn paper_dirs(corpus: &Path) -> Vec<(String, PathBuf)> {
    let papers_root = corpus.join("papers");
    assert!(
        papers_root.is_dir(),
        "No arXiv corpus found at {}",
        papers_root.display()
    );
    let mut dirs: Vec<(String, PathBuf)> = fs::read_dir(&papers_root)
        .expect("read papers dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter_map(|p| {
            let id = p.file_name()?.to_string_lossy().into_owned();
            (!id.starts_with('.')).then_some((id, p))
        })
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(
        !dirs.is_empty(),
        "arXiv corpus folder {} has 0 papers",
        papers_root.display()
    );
    dirs
}

fn collect_tex_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_tex_rec(dir, 0, &mut out);
    out.sort();
    out
}

fn collect_tex_rec(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_tex_rec(&path, depth + 1, out);
        } else if name.to_ascii_lowercase().ends_with(".tex") {
            out.push(path);
        }
    }
}

fn rel_posix(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

fn line_at_offset(starts: &[usize], byte_offset: usize) -> usize {
    starts.partition_point(|&s| s <= byte_offset).max(1)
}

fn preview(text: &str, max_chars: usize) -> String {
    let single = text.replace('\n', " ⏎ ");
    if single.chars().count() <= max_chars {
        single
    } else {
        let head: String = single.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

fn md_escape(text: &str) -> String {
    text.replace('|', "\\|").replace('`', "'")
}

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let from = entry.path();
        let to = dst.join(name);
        if from.is_dir() {
            copy_dir_all(&from, &to)?;
        } else if from.is_file() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn write_parent_file(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)
}

fn kind_label(kind: SegmentKind) -> &'static str {
    match kind {
        SegmentKind::Paragraph => "paragraph",
        SegmentKind::Heading { .. } => "heading",
        SegmentKind::Caption => "caption",
        SegmentKind::Skipped { .. } => "skipped",
    }
}

fn is_preamble_like_name(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    [
        "preamble", "macro", "macros", "def", "defs", "cmd", "cmds", "command", "header", "pkg",
        "package", "style", "config", "notation", "math", "util", "setup", "abbrev", "symbol",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

// ── Project-level PreambleIndex builder ────────────────────────────────

/// Build a merged project-level [`PreambleIndex`] from all UTF-8 `.tex` files
/// in `paper_dir`, starting with `find_main` followed by preamble/macro files
/// and all remaining included `.tex` files.
fn build_project_preamble(paper_dir: &Path) -> PreambleIndex {
    let mut merged = PreambleIndex::default();
    let main_rel = find_main(paper_dir).map(|p| rel_posix(&p, paper_dir));

    if let Some(ref rel) = main_rel {
        let main_path = paper_dir.join(rel);
        if let Ok(bytes) = fs::read(&main_path)
            && let Ok(tf) = TextFile::decode(bytes)
        {
            merged.merge(&PreambleIndex::from_latex(tf.text()));
        }
    }

    let mut macro_files = Vec::new();
    let mut other_files = Vec::new();
    for path in collect_tex_files(paper_dir) {
        let rel = rel_posix(&path, paper_dir);
        if main_rel.as_deref() == Some(rel.as_str()) {
            continue;
        }
        if is_preamble_like_name(&rel) {
            macro_files.push(path);
        } else {
            other_files.push(path);
        }
    }

    for path in macro_files.into_iter().chain(other_files) {
        if let Ok(bytes) = fs::read(&path)
            && let Ok(tf) = TextFile::decode(bytes)
        {
            merged.merge(&PreambleIndex::from_latex(tf.text()));
        }
    }

    merged
}

// ── LaTeX-safe synthetic Chinese translator ────────────────────────────

/// Translate plain English prose words inside a single LaTeX segment into
/// deterministic Chinese academic vocabulary while preserving all protected
/// spans (using the selected `engine` and `preamble`), LaTeX commands,
/// key=value options, and non-prose command arguments intact.
fn synth_zh_segment(
    original: &str,
    engine: LatexEngine,
    preamble: Option<&PreambleIndex>,
    adversarial_percent: bool,
) -> Result<(String, bool), String> {
    let mut protector = Protector::with_engine(Mode::Latex, engine);
    if let Some(pre) = preamble {
        protector = protector.with_preamble(pre.clone());
    }
    let masked = protector.mask(original);
    let (mut translated, changed) = translate_masked_latex(&masked);
    if adversarial_percent {
        translated.push_str(" 提升95%");
    }
    let restored = protector
        .restore(&translated)
        .map_err(|e| format!("Protector::restore failed: {e}"))?;
    Ok((restored, changed))
}

fn translate_masked_latex(masked: &str) -> (String, bool) {
    let bytes = masked.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 32);
    let mut i = 0usize;
    let mut word_idx = 0usize;
    let mut changed = false;

    while i < len {
        // 1. Preserve `⟦n⟧` placeholders verbatim.
        if masked[i..].starts_with(biwrite_core::protect::OPEN)
            && let Some((plen, _)) = placeholder_at(&masked[i..])
        {
            out.push_str(&masked[i..i + plen]);
            i += plen;
            continue;
        }

        // 2. LaTeX commands & escapes.
        if bytes[i] == b'\\' {
            if i + 1 < len && bytes[i + 1].is_ascii_alphabetic() {
                let name_start = i + 1;
                let mut end = name_start;
                while end < len && bytes[end].is_ascii_alphabetic() {
                    end += 1;
                }
                let cmd_name = &masked[name_start..end];
                if end < len && bytes[end] == b'*' {
                    end += 1;
                }
                out.push_str(&masked[i..end]);
                i = end;

                // Keep `\csname ... \endcsname` completely verbatim.
                if cmd_name == "csname" {
                    if let Some(rel_end) = masked[i..].find("\\endcsname") {
                        let stop = i + rel_end + "\\endcsname".len();
                        out.push_str(&masked[i..stop]);
                        i = stop;
                    }
                    continue;
                }

                // `\textcolor[model]{color}{text}`: keep optional + color arg verbatim,
                // then translate the second `{text}` argument normally.
                if cmd_name == "textcolor" {
                    i = copy_optional_bracket_args(masked, i, &mut out);
                    i = copy_one_brace_group(masked, i, &mut out);
                    continue;
                }

                // Prose-argument commands: keep optional `[...]` verbatim,
                // let following `{...}` prose be translated normally.
                if PROSE_ARG_COMMANDS.contains(&cmd_name) {
                    i = copy_optional_bracket_args(masked, i, &mut out);
                    continue;
                }

                // All other commands: copy immediately following `[...]` and
                // `{...}` arguments verbatim so dimensions, keys, filenames,
                // env names, colors, and macro args are never corrupted.
                loop {
                    let prev = i;
                    i = copy_optional_bracket_args(masked, i, &mut out);
                    i = copy_one_brace_group(masked, i, &mut out);
                    if i == prev {
                        break;
                    }
                }
                continue;
            }
            // Escaped punctuation/symbol (`\%`, `\_`, `\&`, `\\`, `\{`, etc.).
            let step = masked[i + 1..].chars().next().map_or(0, char::len_utf8);
            out.push_str(&masked[i..i + 1 + step]);
            i += 1 + step;
            continue;
        }

        // 3. Plain ASCII English prose words.
        if bytes[i].is_ascii_alphabetic() {
            let start = i;
            while i < len && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word = &masked[start..i];
            let prev = masked[..start].chars().next_back();
            let next = masked[i..].chars().next();
            let next_after_dot = if next == Some('.') {
                masked[i + 1..].chars().next()
            } else {
                None
            };

            let looks_like_code_or_key = prev.is_some_and(|c| {
                c.is_ascii_digit() || matches!(c, '=' | '/' | '_' | ':' | '@' | '#')
            }) || next.is_some_and(|c| matches!(c, '=' | '/' | '_' | ':' | '@' | '#'))
                || (next == Some('.')
                    && next_after_dot.is_some_and(|c| c.is_ascii_alphanumeric()));

            if word.len() >= 2 && !looks_like_code_or_key {
                let zh = ZH_VOCAB[word_idx % ZH_VOCAB.len()];
                word_idx += 1;
                out.push_str(zh);
                changed = true;
            } else {
                out.push_str(word);
            }
            continue;
        }

        // 4. Copy any other UTF-8 character verbatim.
        let ch = masked[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, changed)
}

fn copy_optional_bracket_args(s: &str, mut i: usize, out: &mut String) -> usize {
    let bytes = s.as_bytes();
    while i < bytes.len() && bytes[i] == b'[' {
        let start = i;
        let mut depth = 0usize;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => i = (i + 2).min(bytes.len()),
                b'[' => {
                    depth += 1;
                    i += 1;
                }
                b']' => {
                    depth = depth.saturating_sub(1);
                    i += 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => i += 1,
            }
        }
        out.push_str(&s[start..i]);
    }
    i
}

fn copy_one_brace_group(s: &str, mut i: usize, out: &mut String) -> usize {
    let bytes = s.as_bytes();
    if i >= bytes.len() || bytes[i] != b'{' {
        return i;
    }
    let start = i;
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
                if depth == 0 {
                    break;
                }
            }
            _ => i += 1,
        }
    }
    out.push_str(&s[start..i]);
    i
}

// ── Level 1: Segmentation, Leak Detection, Protection & Round-trip ─────

fn strip_protected(
    content: &str,
    engine: LatexEngine,
    preamble: Option<&PreambleIndex>,
) -> String {
    let mut out = String::with_capacity(content.len());
    let mut pos = 0usize;
    for sp in spans_with(content, Mode::Latex, engine, preamble) {
        if matches!(
            sp.kind,
            SpanKind::Math | SpanKind::Code | SpanKind::Command | SpanKind::Comment
        ) {
            out.push_str(&content[pos..sp.range.start]);
            out.push(' ');
            pos = sp.range.end;
        }
    }
    out.push_str(&content[pos..]);
    out
}

fn detect_leaks(
    raw: &str,
    engine: LatexEngine,
    preamble: Option<&PreambleIndex>,
) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    let stripped = strip_protected(raw, engine, preamble);

    // 1. Bare `\begin{...}` or `\end{...}` of skipped/float environments.
    for marker in ["\\begin{", "\\end{"] {
        let mut rest = stripped.as_str();
        while let Some(at) = rest.find(marker) {
            let after = &rest[at + marker.len()..];
            if let Some(close) = after.find('}') {
                let env_raw = after[..close].trim();
                let env_base = env_raw.trim_end_matches('*');
                if SKIP_OR_FLOAT_ENVS.contains(&env_base) {
                    found.push(("bare_skip_env", format!("{marker}{env_raw}}}")));
                    break;
                }
                rest = &after[close + 1..];
            } else {
                break;
            }
        }
    }

    // 2. Unbalanced `{` vs `}` outside escapes and protected spans.
    {
        let mut depth: isize = 0;
        let mut min_depth: isize = 0;
        let mut chars = stripped.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    let _ = chars.next();
                }
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    min_depth = min_depth.min(depth);
                }
                _ => {}
            }
        }
        if min_depth < 0 || depth != 0 {
            found.push((
                "unbalanced_braces",
                format!("final_depth={depth}, min_depth={min_depth}"),
            ));
        }
    }

    // 3. Bare unescaped `&` alignment tab outside math/comments/verbs.
    {
        let mut chars = stripped.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                let _ = chars.next();
            } else if c == '&' {
                found.push(("bare_ampersand", "unescaped '&' in prose".into()));
                break;
            }
        }
    }

    // 4. Dangling wrapper closer lines (`}`, `}%`, `\endgroup`, `\end{...}}`).
    for line in raw.lines() {
        let t = line.trim();
        if matches!(t, "}" | "}%" | "\\endgroup" | "\\endgroup%")
            || (t.contains("\\end{") && t.contains("}}"))
        {
            found.push(("dangling_wrapper", format!("line `{}`", preview(t, 40))));
            break;
        }
    }

    found
}

fn check_segmentation_invariants(
    paper: &str,
    file: &str,
    text: &str,
    engine: LatexEngine,
    preamble: Option<&PreambleIndex>,
) -> Result<(), String> {
    let segs = segment::segment_with(text, Mode::Latex, engine, preamble);
    let mut prev_end = 0usize;
    for (idx, seg) in segs.iter().enumerate() {
        if !text.is_char_boundary(seg.range.start)
            || !text.is_char_boundary(seg.range.end)
            || !text.is_char_boundary(seg.content.start)
            || !text.is_char_boundary(seg.content.end)
        {
            return Err(format!("{paper}/{file} seg#{idx}: non-char-boundary offset"));
        }
        if seg.range.start > seg.range.end {
            return Err(format!(
                "{paper}/{file} seg#{idx}: inverted range {:?}",
                seg.range
            ));
        }
        if seg.range.start < prev_end {
            return Err(format!(
                "{paper}/{file} seg#{idx}: overlapping range {:?} < prev {prev_end}",
                seg.range
            ));
        }
        if seg.content.start < seg.range.start
            || seg.content.end > seg.range.end
            || seg.content.start > seg.content.end
        {
            return Err(format!(
                "{paper}/{file} seg#{idx}: content {:?} outside range {:?}",
                seg.content, seg.range
            ));
        }
        prev_end = seg.range.end;
    }

    // Every non-blank line must overlap at least one segment (O(lines + segs)).
    let mut offset = 0usize;
    let mut seg_idx = 0usize;
    for (line_no, line) in text.split_inclusive('\n').enumerate() {
        let line_end = offset + line.len();
        if !line.trim().is_empty() {
            while seg_idx < segs.len() && segs[seg_idx].range.end <= offset {
                seg_idx += 1;
            }
            let covered = seg_idx < segs.len() && segs[seg_idx].range.start < line_end;
            if !covered {
                return Err(format!(
                    "{paper}/{file}:{}: non-blank line not covered by any segment: `{}`",
                    line_no + 1,
                    preview(line.trim(), 60)
                ));
            }
        }
        offset = line_end;
    }

    let mut model = DocumentModel::with_engine(1, engine);
    model.set_preamble(preamble.cloned());
    model.apply(text.to_owned(), Mode::Latex);
    if model.segments().len() != segs.len() {
        return Err(format!(
            "{paper}/{file}: DocumentModel count {} != segment_with() count {}",
            model.segments().len(),
            segs.len()
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
struct LeakExample {
    paper: String,
    file: String,
    line: usize,
    kind: String,
    category: String,
    detail: String,
    preview: String,
}

#[derive(Debug, Serialize)]
struct EngineLevel1Metrics {
    engine: String,
    total_segments: usize,
    translatable_segments: usize,
    skipped_segments: usize,
    invariant_failures: Vec<String>,
    protector_failures: Vec<String>,
    roundtrip_failures: Vec<String>,
    structure_rejected_segments: usize,
    total_leaks: usize,
    leak_counts: BTreeMap<String, usize>,
    papers_with_leaks: usize,
    files_with_leaks: usize,
    elapsed_ms: u64,
    preamble_build_ms: u64,
}

impl EngineLevel1Metrics {
    fn new(name: &str) -> Self {
        let mut leak_counts = BTreeMap::new();
        for &cat in LEAK_CATEGORIES {
            leak_counts.insert(cat.to_owned(), 0);
        }
        Self {
            engine: name.to_owned(),
            total_segments: 0,
            translatable_segments: 0,
            skipped_segments: 0,
            invariant_failures: Vec::new(),
            protector_failures: Vec::new(),
            roundtrip_failures: Vec::new(),
            structure_rejected_segments: 0,
            total_leaks: 0,
            leak_counts,
            papers_with_leaks: 0,
            files_with_leaks: 0,
            elapsed_ms: 0,
            preamble_build_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct PaperLeakDiff {
    paper: String,
    tex_files: usize,
    legacy_leaks: usize,
    cst_leaks: usize,
    reduction: isize,
    legacy_by_category: BTreeMap<String, usize>,
    cst_by_category: BTreeMap<String, usize>,
}

#[derive(Debug, Serialize)]
struct AbLevel1Report {
    papers_scanned: usize,
    tex_files_utf8: usize,
    tex_files_non_utf8: usize,
    total_inferred_macros: usize,
    total_inferred_envs: usize,
    legacy: EngineLevel1Metrics,
    cst: EngineLevel1Metrics,
    top_leak_reductions: Vec<PaperLeakDiff>,
    cst_regressions: Vec<PaperLeakDiff>,
    all_cst_leak_examples: Vec<LeakExample>,
    sample_legacy_leak_examples: Vec<LeakExample>,
    cst_structure_rejected_examples: Vec<LeakExample>,
    total_elapsed_ms: u64,
}

struct FileLevel1Outcome {
    leaks_by_cat: BTreeMap<String, usize>,
    total_leaks: usize,
}

#[allow(clippy::too_many_arguments)]
fn evaluate_level1_file(
    paper_id: &str,
    rel: &str,
    text: &str,
    starts: &[usize],
    engine: LatexEngine,
    preamble: Option<&PreambleIndex>,
    metrics: &mut EngineLevel1Metrics,
    leak_examples: &mut Vec<LeakExample>,
    leak_example_cap: Option<usize>,
    rejected_examples: &mut Vec<LeakExample>,
    rejected_example_cap: usize,
) -> FileLevel1Outcome {
    let mut file_leaks_by_cat: BTreeMap<String, usize> = BTreeMap::new();
    let mut file_total_leaks = 0usize;

    // 1. Hard segmentation invariants.
    if let Err(err) = check_segmentation_invariants(paper_id, rel, text, engine, preamble) {
        metrics.invariant_failures.push(err);
        return FileLevel1Outcome {
            leaks_by_cat: file_leaks_by_cat,
            total_leaks: 0,
        };
    }

    let mut doc = DocumentModel::with_engine(1, engine);
    doc.set_preamble(preamble.cloned());
    doc.apply(text.to_owned(), Mode::Latex);

    // 2. Leak detection + Protector fidelity on every translatable segment.
    let mut synth_by_seg_id: HashMap<u64, String> = HashMap::new();
    for seg in doc.segments() {
        metrics.total_segments += 1;
        let s = &seg.segment;
        if !s.kind.is_translatable() {
            metrics.skipped_segments += 1;
            continue;
        }
        metrics.translatable_segments += 1;
        let orig = s.content(text);
        if orig.trim().is_empty() {
            continue;
        }

        // 2a. Leak detection using the engine's own span scanner.
        for (category, detail) in detect_leaks(orig, engine, preamble) {
            *metrics.leak_counts.entry(category.to_owned()).or_insert(0) += 1;
            metrics.total_leaks += 1;
            *file_leaks_by_cat.entry(category.to_owned()).or_insert(0) += 1;
            file_total_leaks += 1;
            let under_cap = leak_example_cap.is_none_or(|cap| leak_examples.len() < cap);
            if under_cap {
                leak_examples.push(LeakExample {
                    paper: paper_id.to_owned(),
                    file: rel.to_owned(),
                    line: line_at_offset(starts, s.content.start),
                    kind: kind_label(s.kind).to_owned(),
                    category: category.to_owned(),
                    detail,
                    preview: preview(orig, 100),
                });
            }
        }

        // 2b. Protector exact identity + adversarial `%` round-trip.
        let mut p_id = Protector::with_engine(Mode::Latex, engine);
        if let Some(pre) = preamble {
            p_id = p_id.with_preamble(pre.clone());
        }
        let masked = p_id.mask(orig);
        match p_id.restore(&masked) {
            Ok(back) if back == orig => {}
            Ok(_) => {
                metrics.protector_failures.push(format!(
                    "{paper_id}/{rel}:{}: Protector identity restore altered text",
                    line_at_offset(starts, s.content.start)
                ));
            }
            Err(e) => {
                metrics.protector_failures.push(format!(
                    "{paper_id}/{rel}:{}: Protector identity restore error: {e}",
                    line_at_offset(starts, s.content.start)
                ));
            }
        }

        if let Err(e) = synth_zh_segment(orig, engine, preamble, true) {
            metrics.protector_failures.push(format!(
                "{paper_id}/{rel}:{}: adversarial restore failed: {e}",
                line_at_offset(starts, s.content.start)
            ));
        }

        if let Ok((zh, _)) = synth_zh_segment(orig, engine, preamble, false) {
            synth_by_seg_id.insert(seg.id.0, zh);
        }
    }

    // 3. EN -> simulated ZH -> EN byte-exact round-trip via `compose_mapped` + `compose`.
    let mapped = mirror_repair::compose_mapped(rel, &doc, true, |seg| {
        synth_by_seg_id
            .get(&seg.id.0)
            .map(|zh| Insert::machine(zh.clone()))
    });
    metrics.structure_rejected_segments += mapped.structure_rejected;
    for slot in mapped.slots.iter().filter(|s| s.structure_rejected) {
        if rejected_examples.len() < rejected_example_cap {
            rejected_examples.push(LeakExample {
                paper: paper_id.to_owned(),
                file: rel.to_owned(),
                line: *slot.source_lines.start(),
                kind: kind_label(slot.kind).to_owned(),
                category: "structure_rejected".to_owned(),
                detail: "compose::verify rejected synthetic translation".into(),
                preview: preview(&slot.original, 100),
            });
        }
    }

    let mut zh_doc = DocumentModel::with_engine(1, engine);
    zh_doc.set_preamble(preamble.cloned());
    zh_doc.apply(mapped.text.clone(), Mode::Latex);
    let mut slot_iter = mapped.slots.iter();
    let back = compose(&zh_doc, |seg| {
        let content = seg.segment.content(zh_doc.text());
        if !seg.kind().is_translatable() || content.trim().is_empty() {
            return None;
        }
        slot_iter
            .next()
            .map(|slot| Insert::exact(slot.original.clone()))
    });
    match back {
        Ok(composed) if composed.text == text => {}
        Ok(_) => {
            metrics.roundtrip_failures.push(format!(
                "{paper_id}/{rel}: ZH->EN round-trip differed from original bytes"
            ));
        }
        Err(e) => {
            metrics.roundtrip_failures.push(format!(
                "{paper_id}/{rel}: ZH->EN round-trip compose failed: {e}"
            ));
        }
    }

    FileLevel1Outcome {
        leaks_by_cat: file_leaks_by_cat,
        total_leaks: file_total_leaks,
    }
}

#[test]
#[ignore = "needs local arXiv corpus in temp/arxiv-corpus"]
fn ab_level1_all_papers_legacy_vs_cst() {
    let total_started = Instant::now();
    let corpus = corpus_dir();
    let papers = paper_dirs(&corpus);

    let mut tex_files_utf8 = 0usize;
    let mut tex_files_non_utf8 = 0usize;
    let mut total_inferred_macros = 0usize;
    let mut total_inferred_envs = 0usize;

    let mut legacy = EngineLevel1Metrics::new("legacy");
    let mut cst = EngineLevel1Metrics::new("cst");
    let mut legacy_dur = Duration::ZERO;
    let mut cst_dur = Duration::ZERO;
    let mut cst_preamble_dur = Duration::ZERO;

    let mut sample_legacy_leak_examples = Vec::new();
    let mut legacy_rejected_examples = Vec::new();
    let mut all_cst_leak_examples = Vec::new();
    let mut cst_structure_rejected_examples = Vec::new();
    let mut per_paper_diffs = Vec::new();

    for (paper_id, paper_dir) in &papers {
        // Decode all UTF-8 `.tex` files once so both engines process identical inputs.
        let mut decoded_files: Vec<(String, String, Vec<usize>)> = Vec::new();
        for tex_path in collect_tex_files(paper_dir) {
            let rel = rel_posix(&tex_path, paper_dir);
            let Ok(bytes) = fs::read(&tex_path) else {
                continue;
            };
            let Ok(tf) = TextFile::decode(bytes) else {
                tex_files_non_utf8 += 1;
                continue;
            };
            tex_files_utf8 += 1;
            let text = tf.text().to_owned();
            let starts = line_starts(&text);
            decoded_files.push((rel, text, starts));
        }

        // Build project-level PreambleIndex for CST (timed honestly into CST elapsed).
        let t_pre = Instant::now();
        let project_preamble = build_project_preamble(paper_dir);
        let pre_elapsed = t_pre.elapsed();
        cst_preamble_dur += pre_elapsed;
        cst_dur += pre_elapsed;
        total_inferred_macros += project_preamble.macro_count();
        total_inferred_envs += project_preamble.env_count();

        let mut paper_legacy_leaks = 0usize;
        let mut paper_cst_leaks = 0usize;
        let mut paper_legacy_cats: BTreeMap<String, usize> = BTreeMap::new();
        let mut paper_cst_cats: BTreeMap<String, usize> = BTreeMap::new();

        for (rel, text, starts) in &decoded_files {
            // Legacy pass
            let t0 = Instant::now();
            let leg_out = evaluate_level1_file(
                paper_id,
                rel,
                text,
                starts,
                LatexEngine::Legacy,
                None,
                &mut legacy,
                &mut sample_legacy_leak_examples,
                Some(120),
                &mut legacy_rejected_examples,
                40,
            );
            legacy_dur += t0.elapsed();
            if leg_out.total_leaks > 0 {
                legacy.files_with_leaks += 1;
                paper_legacy_leaks += leg_out.total_leaks;
                for (k, v) in leg_out.leaks_by_cat {
                    *paper_legacy_cats.entry(k).or_insert(0) += v;
                }
            }

            // CST pass (with project-merged PreambleIndex)
            let t1 = Instant::now();
            let cst_out = evaluate_level1_file(
                paper_id,
                rel,
                text,
                starts,
                LatexEngine::Cst,
                Some(&project_preamble),
                &mut cst,
                &mut all_cst_leak_examples,
                None,
                &mut cst_structure_rejected_examples,
                200,
            );
            cst_dur += t1.elapsed();
            if cst_out.total_leaks > 0 {
                cst.files_with_leaks += 1;
                paper_cst_leaks += cst_out.total_leaks;
                for (k, v) in cst_out.leaks_by_cat {
                    *paper_cst_cats.entry(k).or_insert(0) += v;
                }
            }
        }

        if paper_legacy_leaks > 0 {
            legacy.papers_with_leaks += 1;
        }
        if paper_cst_leaks > 0 {
            cst.papers_with_leaks += 1;
        }

        per_paper_diffs.push(PaperLeakDiff {
            paper: paper_id.clone(),
            tex_files: decoded_files.len(),
            legacy_leaks: paper_legacy_leaks,
            cst_leaks: paper_cst_leaks,
            reduction: paper_legacy_leaks as isize - paper_cst_leaks as isize,
            legacy_by_category: paper_legacy_cats,
            cst_by_category: paper_cst_cats,
        });
    }

    legacy.elapsed_ms = u64::try_from(legacy_dur.as_millis()).unwrap_or(u64::MAX);
    cst.elapsed_ms = u64::try_from(cst_dur.as_millis()).unwrap_or(u64::MAX);
    cst.preamble_build_ms = u64::try_from(cst_preamble_dur.as_millis()).unwrap_or(u64::MAX);

    let mut top_leak_reductions: Vec<PaperLeakDiff> = per_paper_diffs
        .iter()
        .filter(|d| d.reduction > 0)
        .cloned()
        .collect();
    top_leak_reductions.sort_by(|a, b| {
        b.reduction
            .cmp(&a.reduction)
            .then(b.legacy_leaks.cmp(&a.legacy_leaks))
            .then(a.paper.cmp(&b.paper))
    });
    top_leak_reductions.truncate(25);

    let mut cst_regressions: Vec<PaperLeakDiff> = per_paper_diffs
        .iter()
        .filter(|d| d.cst_leaks > d.legacy_leaks)
        .cloned()
        .collect();
    cst_regressions.sort_by(|a, b| a.reduction.cmp(&b.reduction).then(a.paper.cmp(&b.paper)));

    let report = AbLevel1Report {
        papers_scanned: papers.len(),
        tex_files_utf8,
        tex_files_non_utf8,
        total_inferred_macros,
        total_inferred_envs,
        legacy,
        cst,
        top_leak_reductions,
        cst_regressions,
        all_cst_leak_examples,
        sample_legacy_leak_examples,
        cst_structure_rejected_examples,
        total_elapsed_ms: u64::try_from(total_started.elapsed().as_millis()).unwrap_or(u64::MAX),
    };

    write_ab_level1_reports(&reports_dir(&corpus), &report);

    eprintln!(
        "\n=== A/B Level 1 Summary: Legacy vs CST ({} ms total) ===\n\
         Papers: {} | UTF-8 .tex: {} (non-UTF-8 skipped: {})\n\
         Project PreambleIndex inferred: {} macros, {} envs (in {} ms)\n\
         Legacy -> segs: {} ({} trans / {} skip) | hard fail (inv/prot/rt): {}/{}/{} | rej: {} | leaks: {} ({} papers, {} files) | {:?} | {} ms\n\
         CST    -> segs: {} ({} trans / {} skip) | hard fail (inv/prot/rt): {}/{}/{} | rej: {} | leaks: {} ({} papers, {} files) | {:?} | {} ms\n\
         Report: {}/ab-level1-report.md\n",
        report.total_elapsed_ms,
        report.papers_scanned,
        report.tex_files_utf8,
        report.tex_files_non_utf8,
        report.total_inferred_macros,
        report.total_inferred_envs,
        report.cst.preamble_build_ms,
        report.legacy.total_segments,
        report.legacy.translatable_segments,
        report.legacy.skipped_segments,
        report.legacy.invariant_failures.len(),
        report.legacy.protector_failures.len(),
        report.legacy.roundtrip_failures.len(),
        report.legacy.structure_rejected_segments,
        report.legacy.total_leaks,
        report.legacy.papers_with_leaks,
        report.legacy.files_with_leaks,
        report.legacy.leak_counts,
        report.legacy.elapsed_ms,
        report.cst.total_segments,
        report.cst.translatable_segments,
        report.cst.skipped_segments,
        report.cst.invariant_failures.len(),
        report.cst.protector_failures.len(),
        report.cst.roundtrip_failures.len(),
        report.cst.structure_rejected_segments,
        report.cst.total_leaks,
        report.cst.papers_with_leaks,
        report.cst.files_with_leaks,
        report.cst.leak_counts,
        report.cst.elapsed_ms,
        reports_dir(&corpus).display(),
    );

    assert!(
        report.cst.invariant_failures.is_empty(),
        "CST segmentation invariant failures ({}): {:?}",
        report.cst.invariant_failures.len(),
        &report.cst.invariant_failures[..report.cst.invariant_failures.len().min(10)]
    );
    assert!(
        report.cst.protector_failures.is_empty(),
        "CST protector failures ({}): {:?}",
        report.cst.protector_failures.len(),
        &report.cst.protector_failures[..report.cst.protector_failures.len().min(10)]
    );
    assert!(
        report.cst.roundtrip_failures.is_empty(),
        "CST round-trip failures ({}): {:?}",
        report.cst.roundtrip_failures.len(),
        &report.cst.roundtrip_failures[..report.cst.roundtrip_failures.len().min(10)]
    );
}

fn fmt_delta(legacy: usize, cst: usize) -> String {
    let diff = cst as isize - legacy as isize;
    if legacy == 0 {
        if cst == 0 {
            "0".into()
        } else {
            format!("+{cst}")
        }
    } else {
        let pct = (diff as f64 / legacy as f64) * 100.0;
        format!("{diff:+} ({pct:+.1}%)")
    }
}

fn fmt_cat_map(map: &BTreeMap<String, usize>) -> String {
    if map.is_empty() {
        return "-".into();
    }
    map.iter()
        .filter(|(_, v)| **v > 0)
        .map(|(k, v)| format!("{k}:{v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn write_ab_level1_reports(dir: &Path, r: &AbLevel1Report) {
    let json = serde_json::to_string_pretty(r).unwrap();
    fs::write(dir.join("ab-level1-report.json"), json).unwrap();

    let mut md = String::new();
    md.push_str("# BiWrite A/B Level 1 Report — Legacy vs CST (Full arXiv Corpus)\n\n");
    md.push_str(&format!(
        "- Papers scanned: **{}**\n\
         - UTF-8 `.tex` files: **{}** (non-UTF-8 skipped: **{}**)\n\
         - Project-level `PreambleIndex` inferred: **{}** macros, **{}** environments (preamble scan: **{} ms**)\n\
         - Total benchmark wall time: **{} ms**\n\n",
        r.papers_scanned,
        r.tex_files_utf8,
        r.tex_files_non_utf8,
        r.total_inferred_macros,
        r.total_inferred_envs,
        r.cst.preamble_build_ms,
        r.total_elapsed_ms,
    ));

    md.push_str("## Side-by-Side Metrics (Legacy vs CST)\n\n");
    md.push_str("| Metric | Legacy | CST | Delta (CST vs Legacy) |\n|---|---:|---:|---:|\n");
    let rows: Vec<(&str, usize, usize)> = vec![
        ("Total segments", r.legacy.total_segments, r.cst.total_segments),
        (
            "Translatable segments",
            r.legacy.translatable_segments,
            r.cst.translatable_segments,
        ),
        (
            "Skipped segments",
            r.legacy.skipped_segments,
            r.cst.skipped_segments,
        ),
        (
            "Invariant failures",
            r.legacy.invariant_failures.len(),
            r.cst.invariant_failures.len(),
        ),
        (
            "Protector failures",
            r.legacy.protector_failures.len(),
            r.cst.protector_failures.len(),
        ),
        (
            "Byte-exact round-trip failures",
            r.legacy.roundtrip_failures.len(),
            r.cst.roundtrip_failures.len(),
        ),
        (
            "Structure-rejected segments",
            r.legacy.structure_rejected_segments,
            r.cst.structure_rejected_segments,
        ),
        ("**Total leak signals**", r.legacy.total_leaks, r.cst.total_leaks),
        (
            "Leak: `bare_skip_env`",
            r.legacy.leak_counts.get("bare_skip_env").copied().unwrap_or(0),
            r.cst.leak_counts.get("bare_skip_env").copied().unwrap_or(0),
        ),
        (
            "Leak: `unbalanced_braces`",
            r.legacy
                .leak_counts
                .get("unbalanced_braces")
                .copied()
                .unwrap_or(0),
            r.cst
                .leak_counts
                .get("unbalanced_braces")
                .copied()
                .unwrap_or(0),
        ),
        (
            "Leak: `bare_ampersand`",
            r.legacy
                .leak_counts
                .get("bare_ampersand")
                .copied()
                .unwrap_or(0),
            r.cst
                .leak_counts
                .get("bare_ampersand")
                .copied()
                .unwrap_or(0),
        ),
        (
            "Leak: `dangling_wrapper`",
            r.legacy
                .leak_counts
                .get("dangling_wrapper")
                .copied()
                .unwrap_or(0),
            r.cst
                .leak_counts
                .get("dangling_wrapper")
                .copied()
                .unwrap_or(0),
        ),
        (
            "Distinct papers with >= 1 leak",
            r.legacy.papers_with_leaks,
            r.cst.papers_with_leaks,
        ),
        (
            "Distinct `.tex` files with >= 1 leak",
            r.legacy.files_with_leaks,
            r.cst.files_with_leaks,
        ),
    ];
    for (label, leg_v, cst_v) in rows {
        md.push_str(&format!(
            "| {label} | {leg_v} | {cst_v} | {} |\n",
            fmt_delta(leg_v, cst_v)
        ));
    }
    md.push_str(&format!(
        "| Engine elapsed time (ms, CST incl. preamble scan) | {} | {} | {} |\n\n",
        r.legacy.elapsed_ms,
        r.cst.elapsed_ms,
        fmt_delta(r.legacy.elapsed_ms as usize, r.cst.elapsed_ms as usize),
    ));

    if !r.top_leak_reductions.is_empty() {
        md.push_str("## Top 25 Papers with Largest Leak Reduction (`legacy_leaks - cst_leaks`)\n\n");
        md.push_str("| Paper | `.tex` Files | Legacy Leaks | CST Leaks | Reduction | Legacy Breakdown | CST Breakdown |\n|---|---:|---:|---:|---:|---|---|\n");
        for d in &r.top_leak_reductions {
            md.push_str(&format!(
                "| `{}` | {} | {} | {} | **-{}** | {} | {} |\n",
                d.paper,
                d.tex_files,
                d.legacy_leaks,
                d.cst_leaks,
                d.reduction,
                fmt_cat_map(&d.legacy_by_category),
                fmt_cat_map(&d.cst_by_category),
            ));
        }
        md.push('\n');
    }

    if !r.cst_regressions.is_empty() {
        md.push_str(&format!(
            "## Papers Where CST Had More Leaks Than Legacy ({})\n\n",
            r.cst_regressions.len()
        ));
        md.push_str("| Paper | `.tex` Files | Legacy Leaks | CST Leaks | Delta | Legacy Breakdown | CST Breakdown |\n|---|---:|---:|---:|---:|---|---|\n");
        for d in &r.cst_regressions {
            md.push_str(&format!(
                "| `{}` | {} | {} | {} | **+{}** | {} | {} |\n",
                d.paper,
                d.tex_files,
                d.legacy_leaks,
                d.cst_leaks,
                d.cst_leaks - d.legacy_leaks,
                fmt_cat_map(&d.legacy_by_category),
                fmt_cat_map(&d.cst_by_category),
            ));
        }
        md.push('\n');
    }

    md.push_str(&format!(
        "## All Remaining CST Leak Examples ({} total)\n\n",
        r.all_cst_leak_examples.len()
    ));
    if r.all_cst_leak_examples.is_empty() {
        md.push_str("_None — zero leaks remaining under CST!_\n\n");
    } else {
        md.push_str("| Paper | File:Line | Kind | Category | Detail | Preview |\n|---|---|---|---|---|---|\n");
        for ex in &r.all_cst_leak_examples {
            md.push_str(&format!(
                "| `{}` | `{}:{}` | `{}` | `{}` | `{}` | `{}` |\n",
                ex.paper,
                ex.file,
                ex.line,
                ex.kind,
                ex.category,
                md_escape(&ex.detail),
                md_escape(&ex.preview),
            ));
        }
        md.push('\n');
    }

    if !r.cst_structure_rejected_examples.is_empty() {
        md.push_str(&format!(
            "## CST Structure-Rejected Segment Examples ({} recorded of {})\n\n",
            r.cst_structure_rejected_examples.len(),
            r.cst.structure_rejected_segments
        ));
        md.push_str("| Paper | File:Line | Kind | Preview |\n|---|---|---|---|\n");
        for ex in &r.cst_structure_rejected_examples {
            md.push_str(&format!(
                "| `{}` | `{}:{}` | `{}` | `{}` |\n",
                ex.paper,
                ex.file,
                ex.line,
                ex.kind,
                md_escape(&ex.preview),
            ));
        }
        md.push('\n');
    }

    if !r.legacy.invariant_failures.is_empty()
        || !r.legacy.protector_failures.is_empty()
        || !r.legacy.roundtrip_failures.is_empty()
        || !r.cst.invariant_failures.is_empty()
        || !r.cst.protector_failures.is_empty()
        || !r.cst.roundtrip_failures.is_empty()
    {
        md.push_str("## Hard Failures Log\n\n");
        for (label, list) in [
            ("Legacy invariant failures", &r.legacy.invariant_failures),
            ("Legacy protector failures", &r.legacy.protector_failures),
            ("Legacy round-trip failures", &r.legacy.roundtrip_failures),
            ("CST invariant failures", &r.cst.invariant_failures),
            ("CST protector failures", &r.cst.protector_failures),
            ("CST round-trip failures", &r.cst.roundtrip_failures),
        ] {
            if !list.is_empty() {
                md.push_str(&format!("### {label} ({})\n\n", list.len()));
                for item in list.iter().take(40) {
                    md.push_str(&format!("- `{}`\n", md_escape(item)));
                }
                md.push('\n');
            }
        }
    }

    fs::write(dir.join("ab-level1-report.md"), md).unwrap();
}

// ── Level 2: Table-Heavy Real TeX Compilation A/B (Legacy vs CST) ──────

#[derive(Debug, Deserialize)]
struct Manifest {
    papers: Vec<ManifestPaper>,
}

#[derive(Debug, Clone, Deserialize)]
struct ManifestPaper {
    id: String,
    category: String,
    #[serde(default)]
    title: String,
    dir: String,
    status: String,
    #[serde(rename = "texFiles", default)]
    tex_files: usize,
    #[serde(rename = "tableCount", default)]
    table_count: usize,
    #[serde(rename = "complexTableCount", default)]
    complex_table_count: usize,
    #[serde(rename = "mathEnvCount", default)]
    math_env_count: usize,
}

impl ManifestPaper {
    fn complexity_score(&self) -> usize {
        self.complex_table_count * 2 + self.table_count + self.math_env_count
    }

    fn category_bucket(&self) -> &str {
        self.category.split('-').next().unwrap_or(&self.category)
    }
}

fn select_table_heavy_papers(corpus: &Path, limit: usize) -> Vec<ManifestPaper> {
    let manifest_path = corpus.join("manifest.json");
    let raw = fs::read_to_string(&manifest_path)
        .unwrap_or_else(|e| panic!("Failed to read {}: {e}", manifest_path.display()));
    let manifest: Manifest =
        serde_json::from_str(&raw).expect("parse temp/arxiv-corpus/manifest.json");

    let papers_root = corpus.join("papers");
    let mut usable: Vec<ManifestPaper> = manifest
        .papers
        .into_iter()
        .filter(|p| p.status == "ok" && papers_root.join(&p.dir).is_dir())
        .collect();

    usable.sort_by(|a, b| {
        b.complexity_score()
            .cmp(&a.complexity_score())
            .then(b.complex_table_count.cmp(&a.complex_table_count))
            .then(a.id.cmp(&b.id))
    });

    // Select diverse top papers across AI category buckets (cap at 6 per bucket
    // when limit == 30, falling back to remaining top-ranked papers if needed).
    let max_per_bucket = (limit / 5).clamp(2, 6);
    let mut bucket_counts: HashMap<String, usize> = HashMap::new();
    let mut selected = Vec::with_capacity(limit);
    let mut selected_ids = HashSet::new();

    for paper in &usable {
        if selected.len() >= limit {
            break;
        }
        let bucket = paper.category_bucket().to_owned();
        let count = bucket_counts.entry(bucket).or_insert(0);
        if *count < max_per_bucket {
            *count += 1;
            selected_ids.insert(paper.id.clone());
            selected.push(paper.clone());
        }
    }

    if selected.len() < limit {
        for paper in &usable {
            if selected.len() >= limit {
                break;
            }
            if selected_ids.insert(paper.id.clone()) {
                selected.push(paper.clone());
            }
        }
    }

    selected
}

struct BuiltErrors {
    outcome: Outcome,
    has_pdf: bool,
    errors: Vec<TexError>,
    duration_ms: u64,
}

fn extract_tex_errors(
    built: &latex::Compiled,
    log: &str,
    strip_prefix: Option<&str>,
) -> Vec<TexError> {
    let contexts = latex::log::error_contexts(log, 40);
    let normalize = |file: &str| {
        let f = file.trim_start_matches("./").replace('\\', "/");
        match strip_prefix {
            Some(prefix) => f
                .strip_prefix(prefix)
                .map(|r| r.trim_start_matches('/').to_owned())
                .unwrap_or(f),
            None => f,
        }
    };
    let mut errors: Vec<TexError> = built
        .issues
        .iter()
        .filter(|i| i.severity == Severity::Error)
        .filter(|i| {
            i.file.is_some() || i.line.is_some() || contexts.iter().any(|c| c.message == i.message)
        })
        .map(|i| {
            let file = i.file.as_deref().map(normalize);
            let context = contexts
                .iter()
                .find(|c| c.message == i.message && c.line == i.line)
                .map(|c| c.context.clone())
                .unwrap_or_default();
            TexError {
                line: i.line.map(|l| l as usize),
                file_line: None,
                file,
                message: i.message.clone(),
                context,
            }
        })
        .collect();
    if errors.is_empty() && matches!(built.outcome, Outcome::Failed | Outcome::TimedOut) {
        let tail_lines: Vec<&str> = built.output.lines().collect();
        errors.push(TexError {
            line: None,
            file: None,
            file_line: None,
            message: match built.outcome {
                Outcome::TimedOut => "The build did not finish in time.".to_owned(),
                _ => "No PDF was produced.".to_owned(),
            },
            context: tail_lines[tail_lines.len().saturating_sub(15)..].join("\n"),
        });
    }
    errors
}

fn copy_prebuilt_bbl(dir: &Path, stem: &str, out_dir: &Path) {
    let src = dir.join(format!("{stem}.bbl"));
    if src.is_file() {
        let _ = fs::create_dir_all(out_dir);
        let _ = fs::copy(src, out_dir.join(format!("{stem}.bbl")));
    }
}

async fn compile_baseline(
    tc: &Toolchain,
    dir: &Path,
    root_rel: &str,
    engine: Engine,
    timeout: Duration,
) -> BuiltErrors {
    let folder = latex::CHECK_BASELINE_DIR;
    let out_dir = dir.join(folder);
    let _ = fs::remove_dir_all(&out_dir);
    let stem = Path::new(root_rel)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    copy_prebuilt_bbl(dir, &stem, &out_dir);

    let job = Job {
        dir: dir.to_path_buf(),
        root: PathBuf::from(root_rel),
        engine,
        out_dir: Some(PathBuf::from(folder)),
        timeout,
    };
    let built = compile(tc, &job).await.expect("compile baseline");
    let log = fs::read(out_dir.join(format!("{stem}.log")))
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let errors = extract_tex_errors(&built, &log, None);
    BuiltErrors {
        outcome: built.outcome,
        has_pdf: built.pdf.is_some(),
        errors,
        duration_ms: built.duration_ms,
    }
}

struct PreparedMirror {
    root_rel: String,
    mirror_engine: Engine,
    preamble_end_line: Option<usize>,
    files: HashMap<String, String>,
    slots: Vec<MirrorSlot>,
    translated_slots: usize,
    structure_rejected: usize,
}

fn prepare_simulated_zh_mirror(
    dir: &Path,
    root_rel: &str,
    root_text: &str,
    engine: LatexEngine,
    preamble: Option<&PreambleIndex>,
) -> PreparedMirror {
    let mut files = HashMap::new();
    let mut all_slots = Vec::new();
    let mut translated_slots = 0usize;
    let mut structure_rejected = 0usize;

    let mut targets: Vec<(String, String, bool)> =
        vec![(root_rel.to_owned(), root_text.to_owned(), true)];
    for path in tex_files(dir) {
        let rel = rel_posix(&path, dir);
        if rel == root_rel {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(tf) = TextFile::decode(bytes) else {
            continue;
        };
        let text = tf.text().to_owned();
        if latex::is_main(&text) {
            continue;
        }
        targets.push((rel, text, false));
    }

    for (rel, text, is_root) in targets {
        let mut doc = DocumentModel::with_engine(1, engine);
        doc.set_preamble(preamble.cloned());
        doc.apply(text, Mode::Latex);
        let source_text = doc.text();
        let mapped = mirror_repair::compose_mapped(&rel, &doc, is_root, |seg| {
            let orig = seg.segment.content(source_text);
            if !seg.kind().is_translatable() || orig.trim().is_empty() {
                return None;
            }
            match synth_zh_segment(orig, engine, preamble, false) {
                Ok((zh, true)) => Some(Insert::machine(zh)),
                _ => None,
            }
        });
        translated_slots += mapped.slots.iter().filter(|s| !s.untranslated).count();
        structure_rejected += mapped.structure_rejected;
        all_slots.extend(mapped.slots);
        files.insert(rel, mapped.text);
    }

    let preamble_end_line = files.get(root_rel).and_then(|txt| {
        txt.lines()
            .position(|l| {
                let code = latex::project::uncommented(l);
                code.contains("\\begin{document}")
            })
            .map(|i| i + 1)
    });

    let mirror_engine = match latex::engine_for(root_text) {
        Engine::Lualatex => Engine::Lualatex,
        _ => Engine::Xelatex,
    };

    PreparedMirror {
        root_rel: root_rel.to_owned(),
        mirror_engine,
        preamble_end_line,
        files,
        slots: all_slots,
        translated_slots,
        structure_rejected,
    }
}

fn redirect_all_includes(text: &str, redirects: &[(String, String)]) -> String {
    let mut current = text.to_owned();
    for (from, to) in redirects {
        if let Some(next) = redirect_include(&current, from, to) {
            current = next;
        }
    }
    current
}

async fn compile_mirror(
    tc: &Toolchain,
    dir: &Path,
    mirror: &PreparedMirror,
    folder: &str,
    timeout: Duration,
) -> BuiltErrors {
    let out_dir = dir.join(folder);
    let _ = fs::remove_dir_all(&out_dir);
    fs::create_dir_all(&out_dir).expect("create mirror out dir");

    let redirects: Vec<(String, String)> = mirror
        .files
        .keys()
        .filter(|rel| *rel != &mirror.root_rel)
        .map(|rel| {
            let from = rel.trim_end_matches(".tex").to_owned();
            let to = format!("{folder}/{from}");
            (from, to)
        })
        .collect();

    for (rel, content) in &mirror.files {
        if *rel == mirror.root_rel {
            continue;
        }
        let body = redirect_all_includes(content, &redirects);
        write_parent_file(&out_dir.join(rel), &body).expect("write mirror part");
    }

    let root_content = &mirror.files[&mirror.root_rel];
    let root_redirected = redirect_all_includes(root_content, &redirects);
    let prepared_root = with_chinese(&root_redirected);
    write_parent_file(&out_dir.join(&mirror.root_rel), &prepared_root).expect("write mirror root");

    let stem = Path::new(&mirror.root_rel)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    copy_prebuilt_bbl(dir, &stem, &out_dir);

    let job = Job {
        dir: dir.to_path_buf(),
        root: PathBuf::from(folder).join(&mirror.root_rel),
        engine: mirror.mirror_engine,
        out_dir: Some(PathBuf::from(folder)),
        timeout,
    };
    let built = compile(tc, &job).await.expect("compile mirror");
    let log = fs::read(out_dir.join(format!("{stem}.log")))
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let errors = extract_tex_errors(&built, &log, Some(folder));
    BuiltErrors {
        outcome: built.outcome,
        has_pdf: built.pdf.is_some(),
        errors,
        duration_ms: built.duration_ms,
    }
}

async fn require_xelatex_toolchain() -> Toolchain {
    let bin = find_bin(None).expect("No TeX Live / MacTeX toolchain found on PATH");
    let tc = detect(bin).await;
    assert!(
        tc.has(Engine::Xelatex),
        "XeLaTeX is required for Level 2 A/B arXiv tests"
    );
    tc
}

fn origin_label(origin: ErrorOrigin) -> &'static str {
    match origin {
        ErrorOrigin::TranslationSegment => "translation_segment",
        ErrorOrigin::MirrorPreamble => "mirror_preamble",
        ErrorOrigin::MirrorOther => "mirror_other",
        ErrorOrigin::InheritedSource => "inherited_source",
    }
}

#[derive(Debug, Clone, Serialize)]
struct ActionableSummary {
    origin: String,
    slot_id: Option<String>,
    file: Option<String>,
    line: Option<usize>,
    message: String,
    slot_preview: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct EngineCompileResult {
    zh_engine: String,
    status: String,
    zh_outcome: String,
    zh_has_pdf: bool,
    zh_total_errors: usize,
    zh_actionable_errors: usize,
    zh_segment_errors: usize,
    zh_preamble_errors: usize,
    zh_other_errors: usize,
    zh_inherited_errors: usize,
    zh_ms: u64,
    translated_slots: usize,
    structure_rejected: usize,
    actionable_details: Vec<ActionableSummary>,
}

fn evaluate_mirror_build(
    mirror: &PreparedMirror,
    zh_build: &BuiltErrors,
    en_errors: &[TexError],
    root_rel: &str,
) -> EngineCompileResult {
    let classified = mirror_repair::classify_errors(
        &zh_build.errors,
        en_errors,
        &mirror.slots,
        root_rel,
        mirror.preamble_end_line,
    );
    let actionable: Vec<&ClassifiedError> = classified
        .iter()
        .filter(|c| c.origin != ErrorOrigin::InheritedSource)
        .collect();
    let inherited = classified.len() - actionable.len();

    let seg_errs = actionable
        .iter()
        .filter(|c| c.origin == ErrorOrigin::TranslationSegment)
        .count();
    let pre_errs = actionable
        .iter()
        .filter(|c| c.origin == ErrorOrigin::MirrorPreamble)
        .count();
    let other_errs = actionable
        .iter()
        .filter(|c| c.origin == ErrorOrigin::MirrorOther)
        .count();

    let status = if zh_build.has_pdf && actionable.is_empty() {
        "PASS"
    } else if seg_errs > 0 {
        "MIRROR_SEGMENT_REGRESSION"
    } else if pre_errs > 0 {
        "MIRROR_PREAMBLE_COMPAT"
    } else {
        "MIRROR_OTHER_FAILURE"
    };

    let slot_by_id: HashMap<&str, &MirrorSlot> = mirror
        .slots
        .iter()
        .map(|s| (s.slot_id.as_str(), s))
        .collect();
    let actionable_details: Vec<ActionableSummary> = actionable
        .iter()
        .take(8)
        .map(|c| ActionableSummary {
            origin: origin_label(c.origin).to_owned(),
            slot_id: c.slot_id.clone(),
            file: c.error.file.clone(),
            line: c.error.line.or(c.error.file_line),
            message: c.error.message.clone(),
            slot_preview: c
                .slot_id
                .as_deref()
                .and_then(|id| slot_by_id.get(id))
                .map(|s| preview(&s.translation, 90)),
        })
        .collect();

    EngineCompileResult {
        zh_engine: mirror.mirror_engine.as_str().to_owned(),
        status: status.to_owned(),
        zh_outcome: format!("{:?}", zh_build.outcome),
        zh_has_pdf: zh_build.has_pdf,
        zh_total_errors: zh_build.errors.len(),
        zh_actionable_errors: actionable.len(),
        zh_segment_errors: seg_errs,
        zh_preamble_errors: pre_errs,
        zh_other_errors: other_errs,
        zh_inherited_errors: inherited,
        zh_ms: zh_build.duration_ms,
        translated_slots: mirror.translated_slots,
        structure_rejected: mirror.structure_rejected,
        actionable_details,
    }
}

#[derive(Debug, Serialize)]
struct AbLevel2PaperResult {
    paper: String,
    category: String,
    title: String,
    complexity_score: usize,
    complex_table_count: usize,
    table_count: usize,
    math_env_count: usize,
    tex_files: usize,
    root: Option<String>,
    en_status: String,
    en_engine: Option<String>,
    en_outcome: Option<String>,
    en_has_pdf: bool,
    en_errors: usize,
    en_ms: u64,
    top_en_error: Option<String>,
    inferred_macros: usize,
    inferred_envs: usize,
    legacy: Option<EngineCompileResult>,
    cst: Option<EngineCompileResult>,
    comparison: String,
    comparison_detail: String,
}

#[derive(Debug, Serialize)]
struct AbLevel2Report {
    toolchain: String,
    papers_selected: usize,
    en_compiled_papers: usize,
    en_skipped_counts: BTreeMap<String, usize>,
    legacy_status_counts: BTreeMap<String, usize>,
    cst_status_counts: BTreeMap<String, usize>,
    comparison_counts: BTreeMap<String, usize>,
    both_fail_sub_counts: BTreeMap<String, usize>,
    results: Vec<AbLevel2PaperResult>,
    elapsed_ms: u64,
}

#[tokio::test]
#[ignore = "needs local arXiv corpus in temp/arxiv-corpus"]
async fn ab_level2_table_heavy_compile_legacy_vs_cst() {
    let started = Instant::now();
    let tc = require_xelatex_toolchain().await;
    let corpus = corpus_dir();
    let limit = env_usize("BIWRITE_AB_L2_LIMIT", 30);
    let timeout = Duration::from_secs(env_usize("BIWRITE_ARXIV_TIMEOUT_SECS", 60) as u64);

    let selected = select_table_heavy_papers(&corpus, limit);
    let papers_root = corpus.join("papers");
    let scratch_root = corpus.join("scratch-ab-offline");
    let _ = fs::remove_dir_all(&scratch_root);
    fs::create_dir_all(&scratch_root).expect("create scratch-ab-offline");

    let mut en_skipped_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut legacy_status_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut cst_status_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut comparison_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut both_fail_sub_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut en_compiled_papers = 0usize;
    let mut results = Vec::new();

    for (idx, meta) in selected.iter().enumerate() {
        eprintln!(
            "[ab-level2 {}/{}] {} [{}] score={} (ctbl={}, tbl={}, math={})...",
            idx + 1,
            selected.len(),
            meta.id,
            meta.category,
            meta.complexity_score(),
            meta.complex_table_count,
            meta.table_count,
            meta.math_env_count,
        );

        let src_dir = papers_root.join(&meta.dir);
        let work_dir = scratch_root.join(&meta.id);
        copy_dir_all(&src_dir, &work_dir).expect("copy paper to scratch-ab-offline");

        let Some(root_path) = find_main(&work_dir) else {
            *en_skipped_counts.entry("NO_MAIN".into()).or_insert(0) += 1;
            results.push(AbLevel2PaperResult {
                paper: meta.id.clone(),
                category: meta.category.clone(),
                title: meta.title.clone(),
                complexity_score: meta.complexity_score(),
                complex_table_count: meta.complex_table_count,
                table_count: meta.table_count,
                math_env_count: meta.math_env_count,
                tex_files: meta.tex_files,
                root: None,
                en_status: "NO_MAIN".into(),
                en_engine: None,
                en_outcome: None,
                en_has_pdf: false,
                en_errors: 0,
                en_ms: 0,
                top_en_error: Some("No \\documentclass + \\begin{document} main file".into()),
                inferred_macros: 0,
                inferred_envs: 0,
                legacy: None,
                cst: None,
                comparison: "EN_SKIPPED".into(),
                comparison_detail: "NO_MAIN".into(),
            });
            let _ = fs::remove_dir_all(&work_dir);
            continue;
        };

        let root_rel = rel_posix(&root_path, &work_dir);
        let Ok(tf) = fs::read(&root_path)
            .ok()
            .and_then(|b| TextFile::decode(b).ok())
            .ok_or(())
        else {
            *en_skipped_counts.entry("NON_UTF8".into()).or_insert(0) += 1;
            results.push(AbLevel2PaperResult {
                paper: meta.id.clone(),
                category: meta.category.clone(),
                title: meta.title.clone(),
                complexity_score: meta.complexity_score(),
                complex_table_count: meta.complex_table_count,
                table_count: meta.table_count,
                math_env_count: meta.math_env_count,
                tex_files: meta.tex_files,
                root: Some(root_rel),
                en_status: "NON_UTF8".into(),
                en_engine: None,
                en_outcome: None,
                en_has_pdf: false,
                en_errors: 0,
                en_ms: 0,
                top_en_error: Some("Root file is not UTF-8".into()),
                inferred_macros: 0,
                inferred_envs: 0,
                legacy: None,
                cst: None,
                comparison: "EN_SKIPPED".into(),
                comparison_detail: "NON_UTF8".into(),
            });
            let _ = fs::remove_dir_all(&work_dir);
            continue;
        };
        let root_text = tf.text().to_owned();
        let en_engine = project_engine(&root_path, &root_text);

        // 1. Compile English baseline.
        let en_build = compile_baseline(&tc, &work_dir, &root_rel, en_engine, timeout).await;
        if !en_build.has_pdf || en_build.outcome == Outcome::TimedOut {
            let top = en_build.errors.first().map(|e| e.message.clone());
            *en_skipped_counts.entry("EN_FAILED".into()).or_insert(0) += 1;
            eprintln!(
                "  -> EN_FAILED ({:?}, {} err, {} ms): {}",
                en_build.outcome,
                en_build.errors.len(),
                en_build.duration_ms,
                top.as_deref().unwrap_or("-")
            );
            results.push(AbLevel2PaperResult {
                paper: meta.id.clone(),
                category: meta.category.clone(),
                title: meta.title.clone(),
                complexity_score: meta.complexity_score(),
                complex_table_count: meta.complex_table_count,
                table_count: meta.table_count,
                math_env_count: meta.math_env_count,
                tex_files: meta.tex_files,
                root: Some(root_rel),
                en_status: "EN_FAILED".into(),
                en_engine: Some(en_engine.as_str().to_owned()),
                en_outcome: Some(format!("{:?}", en_build.outcome)),
                en_has_pdf: en_build.has_pdf,
                en_errors: en_build.errors.len(),
                en_ms: en_build.duration_ms,
                top_en_error: top,
                inferred_macros: 0,
                inferred_envs: 0,
                legacy: None,
                cst: None,
                comparison: "EN_SKIPPED".into(),
                comparison_detail: "EN_FAILED".into(),
            });
            let _ = fs::remove_dir_all(&work_dir);
            continue;
        }

        en_compiled_papers += 1;

        // 2. Compile Legacy simulated-ZH mirror in `.biwrite/zh-legacy`.
        let legacy_mirror = prepare_simulated_zh_mirror(
            &work_dir,
            &root_rel,
            &root_text,
            LatexEngine::Legacy,
            None,
        );
        let legacy_build =
            compile_mirror(&tc, &work_dir, &legacy_mirror, LEGACY_MIRROR_DIR, timeout).await;
        let legacy_res =
            evaluate_mirror_build(&legacy_mirror, &legacy_build, &en_build.errors, &root_rel);
        let _ = fs::remove_dir_all(work_dir.join(LEGACY_MIRROR_DIR));

        // 3. Build project-level PreambleIndex & compile CST simulated-ZH mirror in `.biwrite/zh-cst`.
        let project_preamble = build_project_preamble(&work_dir);
        let cst_mirror = prepare_simulated_zh_mirror(
            &work_dir,
            &root_rel,
            &root_text,
            LatexEngine::Cst,
            Some(&project_preamble),
        );
        let cst_build = compile_mirror(&tc, &work_dir, &cst_mirror, CST_MIRROR_DIR, timeout).await;
        let cst_res = evaluate_mirror_build(&cst_mirror, &cst_build, &en_build.errors, &root_rel);
        let _ = fs::remove_dir_all(work_dir.join(CST_MIRROR_DIR));

        *legacy_status_counts
            .entry(legacy_res.status.clone())
            .or_insert(0) += 1;
        *cst_status_counts.entry(cst_res.status.clone()).or_insert(0) += 1;

        let (comparison, comparison_detail) =
            match (legacy_res.status.as_str(), cst_res.status.as_str()) {
                ("PASS", "PASS") => ("BOTH_PASS".to_owned(), "Both PASS".to_owned()),
                (_, "PASS") => (
                    "CST_FIXED_LEGACY_FAILURE".to_owned(),
                    format!("Legacy {} -> CST PASS", legacy_res.status),
                ),
                ("PASS", _) => (
                    "LEGACY_BETTER_THAN_CST".to_owned(),
                    format!("Legacy PASS -> CST {}", cst_res.status),
                ),
                _ => {
                    let sub = if legacy_res.zh_segment_errors > 0
                        && cst_res.zh_segment_errors == 0
                    {
                        "CST_FIXED_SEG_REGRESSION_PREAMBLE_REMAINS"
                    } else if legacy_res.zh_segment_errors == 0 && cst_res.zh_segment_errors > 0 {
                        "CST_INTRODUCED_SEG_REGRESSION"
                    } else if cst_res.zh_actionable_errors < legacy_res.zh_actionable_errors {
                        "CST_FEWER_ACTIONABLE_ERRORS"
                    } else if cst_res.zh_actionable_errors > legacy_res.zh_actionable_errors {
                        "LEGACY_FEWER_ACTIONABLE_ERRORS"
                    } else {
                        "TIE_BOTH_FAIL"
                    };
                    *both_fail_sub_counts.entry(sub.to_owned()).or_insert(0) += 1;
                    (
                        "BOTH_FAIL".to_owned(),
                        format!(
                            "{sub} (Leg:{} {}a/{}seg | CST:{} {}a/{}seg)",
                            legacy_res.status,
                            legacy_res.zh_actionable_errors,
                            legacy_res.zh_segment_errors,
                            cst_res.status,
                            cst_res.zh_actionable_errors,
                            cst_res.zh_segment_errors,
                        ),
                    )
                }
            };
        *comparison_counts.entry(comparison.clone()).or_insert(0) += 1;

        eprintln!(
            "  -> {comparison} | EN={:?}({}e) | Leg={}({}a/{}seg, rej={}) | CST={}({}a/{}seg, rej={})",
            en_build.outcome,
            en_build.errors.len(),
            legacy_res.status,
            legacy_res.zh_actionable_errors,
            legacy_res.zh_segment_errors,
            legacy_res.structure_rejected,
            cst_res.status,
            cst_res.zh_actionable_errors,
            cst_res.zh_segment_errors,
            cst_res.structure_rejected,
        );

        results.push(AbLevel2PaperResult {
            paper: meta.id.clone(),
            category: meta.category.clone(),
            title: meta.title.clone(),
            complexity_score: meta.complexity_score(),
            complex_table_count: meta.complex_table_count,
            table_count: meta.table_count,
            math_env_count: meta.math_env_count,
            tex_files: meta.tex_files,
            root: Some(root_rel),
            en_status: "EN_OK".into(),
            en_engine: Some(en_engine.as_str().to_owned()),
            en_outcome: Some(format!("{:?}", en_build.outcome)),
            en_has_pdf: en_build.has_pdf,
            en_errors: en_build.errors.len(),
            en_ms: en_build.duration_ms,
            top_en_error: en_build.errors.first().map(|e| e.message.clone()),
            inferred_macros: project_preamble.macro_count(),
            inferred_envs: project_preamble.env_count(),
            legacy: Some(legacy_res),
            cst: Some(cst_res),
            comparison,
            comparison_detail,
        });

        let _ = fs::remove_dir_all(&work_dir);
    }
    let _ = fs::remove_dir_all(&scratch_root);

    let report = AbLevel2Report {
        toolchain: format!("{} ({})", tc.distribution, tc.bin.display()),
        papers_selected: selected.len(),
        en_compiled_papers,
        en_skipped_counts,
        legacy_status_counts,
        cst_status_counts,
        comparison_counts,
        both_fail_sub_counts,
        results,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    };

    write_ab_level2_reports(&reports_dir(&corpus), &report);

    eprintln!(
        "\n=== A/B Level 2 Table-Heavy Compile Summary ({} ms) ===\n\
         Selected: {} | EN compiled: {} | EN skipped: {:?}\n\
         Legacy statuses: {:?}\n\
         CST statuses:    {:?}\n\
         Comparison:      {:?}\n\
         Both-fail sub:   {:?}\n\
         Report: {}/ab-level2-report.md\n",
        report.elapsed_ms,
        report.papers_selected,
        report.en_compiled_papers,
        report.en_skipped_counts,
        report.legacy_status_counts,
        report.cst_status_counts,
        report.comparison_counts,
        report.both_fail_sub_counts,
        reports_dir(&corpus).display(),
    );
}

fn write_ab_level2_reports(dir: &Path, r: &AbLevel2Report) {
    let json = serde_json::to_string_pretty(r).unwrap();
    fs::write(dir.join("ab-level2-report.json"), json).unwrap();

    let mut md = String::new();
    md.push_str("# BiWrite A/B Level 2 Report — Legacy vs CST (Table-Heavy TeX Compilation)\n\n");
    md.push_str(&format!(
        "- Toolchain: `{}`\n\
         - Papers selected (ranked by `complexTableCount * 2 + tableCount + mathEnvCount`, diverse AI categories): **{}**\n\
         - English baseline built (`en_has_pdf`): **{}** (skipped: `{:?}`)\n\
         - Total elapsed: **{} ms**\n\n",
        r.toolchain,
        r.papers_selected,
        r.en_compiled_papers,
        r.en_skipped_counts,
        r.elapsed_ms,
    ));

    md.push_str("## Status Breakdown (Among English-Compiling Papers)\n\n");
    md.push_str("| Status | Legacy | CST | Delta |\n|---|---:|---:|---:|\n");
    for status in [
        "PASS",
        "MIRROR_SEGMENT_REGRESSION",
        "MIRROR_PREAMBLE_COMPAT",
        "MIRROR_OTHER_FAILURE",
    ] {
        let leg = r.legacy_status_counts.get(status).copied().unwrap_or(0);
        let cst = r.cst_status_counts.get(status).copied().unwrap_or(0);
        md.push_str(&format!(
            "| `{status}` | {leg} | {cst} | {} |\n",
            fmt_delta(leg, cst)
        ));
    }
    md.push('\n');

    // Aggregate numeric metrics across EN-compiling papers.
    let mut leg_pdf = 0usize;
    let mut cst_pdf = 0usize;
    let mut leg_act = 0usize;
    let mut cst_act = 0usize;
    let mut leg_seg = 0usize;
    let mut cst_seg = 0usize;
    let mut leg_pre = 0usize;
    let mut cst_pre = 0usize;
    let mut leg_oth = 0usize;
    let mut cst_oth = 0usize;
    let mut leg_rej = 0usize;
    let mut cst_rej = 0usize;
    let mut leg_slots = 0usize;
    let mut cst_slots = 0usize;
    for p in &r.results {
        if let (Some(l), Some(c)) = (&p.legacy, &p.cst) {
            if l.zh_has_pdf {
                leg_pdf += 1;
            }
            if c.zh_has_pdf {
                cst_pdf += 1;
            }
            leg_act += l.zh_actionable_errors;
            cst_act += c.zh_actionable_errors;
            leg_seg += l.zh_segment_errors;
            cst_seg += c.zh_segment_errors;
            leg_pre += l.zh_preamble_errors;
            cst_pre += c.zh_preamble_errors;
            leg_oth += l.zh_other_errors;
            cst_oth += c.zh_other_errors;
            leg_rej += l.structure_rejected;
            cst_rej += c.structure_rejected;
            leg_slots += l.translated_slots;
            cst_slots += c.translated_slots;
        }
    }

    md.push_str("## Aggregate Error & Slot Metrics\n\n");
    md.push_str("| Metric | Legacy | CST | Delta |\n|---|---:|---:|---:|\n");
    for (label, lv, cv) in [
        ("Papers producing ZH PDF", leg_pdf, cst_pdf),
        ("Total actionable errors", leg_act, cst_act),
        ("  - Translation-segment errors", leg_seg, cst_seg),
        ("  - Mirror-preamble compat errors", leg_pre, cst_pre),
        ("  - Mirror-other errors", leg_oth, cst_oth),
        ("Structure-rejected segments", leg_rej, cst_rej),
        ("Translated slots", leg_slots, cst_slots),
    ] {
        md.push_str(&format!(
            "| {label} | {lv} | {cv} | {} |\n",
            fmt_delta(lv, cv)
        ));
    }
    md.push('\n');

    md.push_str("## Head-to-Head Win / Loss / Tie Breakdown\n\n");
    md.push_str("| Comparison Bucket | Papers |\n|---|---:|\n");
    for (key, label) in [
        ("BOTH_PASS", "Both PASS"),
        ("CST_FIXED_LEGACY_FAILURE", "CST fixed Legacy failure"),
        ("LEGACY_BETTER_THAN_CST", "Legacy better than CST"),
        ("BOTH_FAIL", "Both FAIL"),
    ] {
        let cnt = r.comparison_counts.get(key).copied().unwrap_or(0);
        md.push_str(&format!("| {label} (`{key}`) | {cnt} |\n"));
    }
    if !r.both_fail_sub_counts.is_empty() {
        md.push_str("\n### `BOTH_FAIL` Sub-Breakdown\n\n| Sub-category | Papers |\n|---|---:|\n");
        for (k, v) in &r.both_fail_sub_counts {
            md.push_str(&format!("| `{k}` | {v} |\n"));
        }
    }
    md.push('\n');

    md.push_str("## Per-Paper Side-by-Side Results\n\n");
    md.push_str("| Paper | Cat | Score (ctbl/tbl/math) | EN | Legacy ZH | CST ZH | Outcome |\n|---|---|---:|---|---|---|---|\n");
    for p in &r.results {
        let en_col = match (&p.en_engine, &p.en_outcome) {
            (Some(e), Some(o)) => format!("{e} {o} ({}e)", p.en_errors),
            _ => p.en_status.clone(),
        };
        let leg_col = match &p.legacy {
            Some(l) => format!(
                "`{}` ({}a/{}seg, rej={}, slots={})",
                l.status,
                l.zh_actionable_errors,
                l.zh_segment_errors,
                l.structure_rejected,
                l.translated_slots,
            ),
            None => "-".into(),
        };
        let cst_col = match &p.cst {
            Some(c) => format!(
                "`{}` ({}a/{}seg, rej={}, slots={})",
                c.status,
                c.zh_actionable_errors,
                c.zh_segment_errors,
                c.structure_rejected,
                c.translated_slots,
            ),
            None => "-".into(),
        };
        md.push_str(&format!(
            "| `{}` | `{}` | {} ({}/{}/{}) | {} | {} | {} | `{}` |\n",
            p.paper,
            p.category,
            p.complexity_score,
            p.complex_table_count,
            p.table_count,
            p.math_env_count,
            en_col,
            leg_col,
            cst_col,
            p.comparison,
        ));
    }
    md.push('\n');

    // Detailed diagnostics for wins, regressions, and both-fail cases.
    let write_details = |md: &mut String, heading: &str, items: Vec<&AbLevel2PaperResult>| {
        if items.is_empty() {
            return;
        }
        md.push_str(&format!("## {heading} ({})\n\n", items.len()));
        for p in items {
            md.push_str(&format!(
                "### `{}` (`{}` — {})\n\n",
                p.paper, p.category, p.comparison_detail
            ));
            for (eng_label, res_opt) in [("Legacy", &p.legacy), ("CST", &p.cst)] {
                if let Some(res) = res_opt {
                    md.push_str(&format!(
                        "- **{eng_label}**: status=`{}`, outcome=`{}`, pdf=`{}`, actionable={} (seg={}, pre={}, other={}), inherited={}, rej={}, slots={}\n",
                        res.status,
                        res.zh_outcome,
                        res.zh_has_pdf,
                        res.zh_actionable_errors,
                        res.zh_segment_errors,
                        res.zh_preamble_errors,
                        res.zh_other_errors,
                        res.zh_inherited_errors,
                        res.structure_rejected,
                        res.translated_slots,
                    ));
                    for d in &res.actionable_details {
                        let loc = match (&d.file, d.line) {
                            (Some(f), Some(l)) => format!("{f}:{l}"),
                            (Some(f), None) => f.clone(),
                            (None, Some(l)) => format!("line {l}"),
                            (None, None) => "unknown".into(),
                        };
                        md.push_str(&format!(
                            "  - `[{}]` `{loc}` (slot: `{}`): {}\n",
                            d.origin,
                            d.slot_id.as_deref().unwrap_or("-"),
                            d.message,
                        ));
                        if let Some(prev) = &d.slot_preview {
                            md.push_str(&format!(
                                "    - slot preview: `{}`\n",
                                md_escape(prev)
                            ));
                        }
                    }
                }
            }
            md.push('\n');
        }
    };

    let cst_wins: Vec<_> = r
        .results
        .iter()
        .filter(|p| p.comparison == "CST_FIXED_LEGACY_FAILURE")
        .collect();
    write_details(&mut md, "CST Fixed Legacy Failure", cst_wins);

    let cst_losses: Vec<_> = r
        .results
        .iter()
        .filter(|p| {
            p.comparison == "LEGACY_BETTER_THAN_CST"
                || matches!(
                    (&p.legacy, &p.cst),
                    (Some(l), Some(c)) if c.zh_actionable_errors > l.zh_actionable_errors
                )
        })
        .collect();
    write_details(
        &mut md,
        "Legacy Better Than CST or CST Had More Actionable Errors",
        cst_losses,
    );

    let both_fail: Vec<_> = r
        .results
        .iter()
        .filter(|p| p.comparison == "BOTH_FAIL")
        .collect();
    write_details(&mut md, "Both Failed (Actionable Error Details)", both_fail);

    fs::write(dir.join("ab-level2-report.md"), md).unwrap();
}
