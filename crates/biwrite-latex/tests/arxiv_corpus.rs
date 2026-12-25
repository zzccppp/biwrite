//! Automated local benchmark & regression tests against a corpus of real arXiv
//! LaTeX papers stored under `temp/arxiv-corpus/` (git-ignored).
//!
//! All tests are `#[ignore]` so `cargo test --workspace` stays fast, offline,
//! and hermetic. See `tools/arxiv-bench/README.md` for usage instructions.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use biwrite_core::compose::Insert;
use biwrite_core::mirror_repair::{
    self, ClassifiedError, ErrorOrigin, GuardrailCode, MirrorSlot,
};
use biwrite_core::protect::{SpanKind, placeholder_at, spans};
use biwrite_core::repair::TexError;
use biwrite_core::segment;
use biwrite_core::{
    Direction, DocumentModel, Mode, Protector, SegmentKind, TextFile, compose,
};
use biwrite_latex::{
    self as latex, Engine, Job, Outcome, Severity, Toolchain, compile, detect, find_bin, find_main,
    project_engine, redirect_include, tex_files, with_chinese,
};
use serde::Serialize;

/// Environments that `biwrite_core::segment::latex` should skip (never leak
/// bare `\begin{...}` / `\end{...}` into translatable prose).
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

fn strict_mode() -> bool {
    env::var("BIWRITE_ARXIV_STRICT")
        .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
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
    if !papers_root.is_dir() {
        panic!(
            "No arXiv corpus found at {}. Run `python3 tools/arxiv-bench/fetch.py --per-category 3` first.",
            papers_root.display()
        );
    }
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
    if dirs.is_empty() {
        panic!(
            "arXiv corpus folder {} has 0 papers. Run `python3 tools/arxiv-bench/fetch.py --per-category 3` first.",
            papers_root.display()
        );
    }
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

// ── LaTeX-safe synthetic Chinese translator ────────────────────────────

/// Translate plain English prose words inside a single LaTeX segment into
/// deterministic Chinese academic vocabulary while preserving all protected
/// spans (math, citations, refs, labels, URLs, comments, verbs), LaTeX
/// commands, key=value options, and non-prose command arguments intact.
fn synth_zh_segment(original: &str, adversarial_percent: bool) -> Result<(String, bool), String> {
    let mut protector = Protector::new(Mode::Latex);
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

#[derive(Debug, Serialize)]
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
struct Level1Summary {
    papers_scanned: usize,
    tex_files_utf8: usize,
    tex_files_non_utf8: usize,
    total_segments: usize,
    translatable_segments: usize,
    skipped_segments: usize,
    invariant_failures: Vec<String>,
    protector_failures: Vec<String>,
    roundtrip_failures: Vec<String>,
    structure_rejected_segments: usize,
    leak_counts: BTreeMap<String, usize>,
    leak_examples: Vec<LeakExample>,
    structure_rejected_examples: Vec<LeakExample>,
    elapsed_ms: u64,
}

fn strip_protected(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut pos = 0usize;
    for sp in spans(content, Mode::Latex) {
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

fn detect_leaks(raw: &str) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    let stripped = strip_protected(raw);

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

fn check_segmentation_invariants(paper: &str, file: &str, text: &str) -> Result<(), String> {
    let segs = segment::segment(text, Mode::Latex);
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

    let mut model = DocumentModel::new(1);
    model.apply(text.to_owned(), Mode::Latex);
    if model.segments().len() != segs.len() {
        return Err(format!(
            "{paper}/{file}: DocumentModel count {} != segment() count {}",
            model.segments().len(),
            segs.len()
        ));
    }
    Ok(())
}

fn kind_label(kind: SegmentKind) -> &'static str {
    match kind {
        SegmentKind::Paragraph => "paragraph",
        SegmentKind::Heading { .. } => "heading",
        SegmentKind::Caption => "caption",
        SegmentKind::Skipped { .. } => "skipped",
    }
}

#[test]
#[ignore = "needs local arXiv corpus in temp/arxiv-corpus"]
fn arxiv_level1_segmentation_protection_and_roundtrip() {
    let started = Instant::now();
    let corpus = corpus_dir();
    let papers = paper_dirs(&corpus);

    let mut summary = Level1Summary {
        papers_scanned: papers.len(),
        tex_files_utf8: 0,
        tex_files_non_utf8: 0,
        total_segments: 0,
        translatable_segments: 0,
        skipped_segments: 0,
        invariant_failures: Vec::new(),
        protector_failures: Vec::new(),
        roundtrip_failures: Vec::new(),
        structure_rejected_segments: 0,
        leak_counts: BTreeMap::new(),
        leak_examples: Vec::new(),
        structure_rejected_examples: Vec::new(),
        elapsed_ms: 0,
    };

    const MAX_EXAMPLES: usize = 120;

    for (paper_id, paper_dir) in &papers {
        for tex_path in collect_tex_files(paper_dir) {
            let rel = rel_posix(&tex_path, paper_dir);
            let Ok(bytes) = fs::read(&tex_path) else {
                continue;
            };
            let Ok(tf) = TextFile::decode(bytes) else {
                summary.tex_files_non_utf8 += 1;
                continue;
            };
            summary.tex_files_utf8 += 1;
            let text = tf.text();

            // 1. Hard segmentation invariants.
            if let Err(err) = check_segmentation_invariants(paper_id, &rel, text) {
                summary.invariant_failures.push(err);
                continue;
            }

            let mut doc = DocumentModel::new(1);
            doc.apply(text.to_owned(), Mode::Latex);
            let starts = line_starts(text);

            // 2. Leak detection + Protector fidelity on every translatable segment.
            let mut synth_by_seg_id: HashMap<u64, String> = HashMap::new();
            for seg in doc.segments() {
                summary.total_segments += 1;
                let s = &seg.segment;
                if !s.kind.is_translatable() {
                    summary.skipped_segments += 1;
                    continue;
                }
                summary.translatable_segments += 1;
                let orig = s.content(text);
                if orig.trim().is_empty() {
                    continue;
                }

                // 2a. Leak detection.
                for (category, detail) in detect_leaks(orig) {
                    *summary.leak_counts.entry(category.to_owned()).or_insert(0) += 1;
                    if summary.leak_examples.len() < MAX_EXAMPLES {
                        summary.leak_examples.push(LeakExample {
                            paper: paper_id.clone(),
                            file: rel.clone(),
                            line: line_at_offset(&starts, s.content.start),
                            kind: kind_label(s.kind).to_owned(),
                            category: category.to_owned(),
                            detail,
                            preview: preview(orig, 100),
                        });
                    }
                }

                // 2b. Protector exact identity + adversarial `%` round-trip.
                let mut p_id = Protector::new(Mode::Latex);
                let masked = p_id.mask(orig);
                match p_id.restore(&masked) {
                    Ok(back) if back == orig => {}
                    Ok(_) => {
                        summary.protector_failures.push(format!(
                            "{paper_id}/{rel}:{}: Protector identity restore altered text",
                            line_at_offset(&starts, s.content.start)
                        ));
                    }
                    Err(e) => {
                        summary.protector_failures.push(format!(
                            "{paper_id}/{rel}:{}: Protector identity restore error: {e}",
                            line_at_offset(&starts, s.content.start)
                        ));
                    }
                }

                if let Err(e) = synth_zh_segment(orig, true) {
                    summary.protector_failures.push(format!(
                        "{paper_id}/{rel}:{}: adversarial restore failed: {e}",
                        line_at_offset(&starts, s.content.start)
                    ));
                }

                if let Ok((zh, _)) = synth_zh_segment(orig, false) {
                    synth_by_seg_id.insert(seg.id.0, zh);
                }
            }

            // 3. EN -> simulated ZH -> EN byte-exact round-trip via `compose_mapped` + `compose`.
            let mapped = mirror_repair::compose_mapped(&rel, &doc, true, |seg| {
                synth_by_seg_id
                    .get(&seg.id.0)
                    .map(|zh| Insert::machine(zh.clone()))
            });
            summary.structure_rejected_segments += mapped.structure_rejected;
            for slot in mapped.slots.iter().filter(|s| s.structure_rejected) {
                if summary.structure_rejected_examples.len() < 40 {
                    summary.structure_rejected_examples.push(LeakExample {
                        paper: paper_id.clone(),
                        file: rel.clone(),
                        line: *slot.source_lines.start(),
                        kind: kind_label(slot.kind).to_owned(),
                        category: "structure_rejected".to_owned(),
                        detail: "compose::verify rejected synthetic translation".into(),
                        preview: preview(&slot.original, 100),
                    });
                }
            }

            let mut zh_doc = DocumentModel::new(1);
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
                    summary.roundtrip_failures.push(format!(
                        "{paper_id}/{rel}: ZH->EN round-trip differed from original bytes"
                    ));
                }
                Err(e) => {
                    summary.roundtrip_failures.push(format!(
                        "{paper_id}/{rel}: ZH->EN round-trip compose failed: {e}"
                    ));
                }
            }
        }
    }

    summary.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    write_level1_reports(&reports_dir(&corpus), &summary);

    let total_leaks: usize = summary.leak_counts.values().sum();
    eprintln!(
        "\n=== Level 1 arXiv Corpus Summary ({} ms) ===\n\
         Papers: {} | UTF-8 .tex: {} (non-UTF-8 skipped: {})\n\
         Segments: {} total ({} translatable, {} skipped)\n\
         Hard failures -> invariants: {}, protector: {}, roundtrip: {}\n\
         Structure-rejected segments: {}\n\
         Leak findings: {} ({:?})\n\
         Report: {}/level1-report.md\n",
        summary.elapsed_ms,
        summary.papers_scanned,
        summary.tex_files_utf8,
        summary.tex_files_non_utf8,
        summary.total_segments,
        summary.translatable_segments,
        summary.skipped_segments,
        summary.invariant_failures.len(),
        summary.protector_failures.len(),
        summary.roundtrip_failures.len(),
        summary.structure_rejected_segments,
        total_leaks,
        summary.leak_counts,
        reports_dir(&corpus).display(),
    );

    assert!(
        summary.invariant_failures.is_empty(),
        "Segmentation invariant failures: {:?}",
        &summary.invariant_failures[..summary.invariant_failures.len().min(10)]
    );
    assert!(
        summary.protector_failures.is_empty(),
        "Protector failures: {:?}",
        &summary.protector_failures[..summary.protector_failures.len().min(10)]
    );
    assert!(
        summary.roundtrip_failures.is_empty(),
        "Round-trip failures: {:?}",
        &summary.roundtrip_failures[..summary.roundtrip_failures.len().min(10)]
    );
    if strict_mode() {
        assert_eq!(
            total_leaks, 0,
            "Strict mode failed: {total_leaks} leak findings"
        );
        assert_eq!(
            summary.structure_rejected_segments, 0,
            "Strict mode failed: {} structure-rejected segments",
            summary.structure_rejected_segments
        );
    }
}

fn write_level1_reports(dir: &Path, s: &Level1Summary) {
    let json = serde_json::to_string_pretty(s).unwrap();
    fs::write(dir.join("level1-report.json"), json).unwrap();

    let total_leaks: usize = s.leak_counts.values().sum();
    let mut md = String::new();
    md.push_str("# BiWrite arXiv Corpus — Level 1 Report\n\n");
    md.push_str(&format!(
        "- Papers scanned: **{}**\n\
         - UTF-8 `.tex` files: **{}** (non-UTF-8 skipped: {})\n\
         - Segments: **{}** total (**{}** translatable, **{}** skipped)\n\
         - Hard invariant failures: **{}** | Protector failures: **{}** | Byte-exact round-trip failures: **{}**\n\
         - Structure-rejected synthetic translations: **{}**\n\
         - Total leak signals: **{}**\n\
         - Elapsed: **{} ms**\n\n",
        s.papers_scanned,
        s.tex_files_utf8,
        s.tex_files_non_utf8,
        s.total_segments,
        s.translatable_segments,
        s.skipped_segments,
        s.invariant_failures.len(),
        s.protector_failures.len(),
        s.roundtrip_failures.len(),
        s.structure_rejected_segments,
        total_leaks,
        s.elapsed_ms,
    ));

    if !s.leak_counts.is_empty() {
        md.push_str("## Leak Counts by Category\n\n| Category | Count |\n|---|---:|\n");
        for (cat, cnt) in &s.leak_counts {
            md.push_str(&format!("| `{cat}` | {cnt} |\n"));
        }
        md.push('\n');
    }

    if !s.leak_examples.is_empty() {
        md.push_str("## Sample Leak Findings (first 120)\n\n");
        md.push_str("| Paper | File:Line | Kind | Category | Detail | Preview |\n|---|---|---|---|---|---|\n");
        for ex in &s.leak_examples {
            md.push_str(&format!(
                "| `{}` | `{}:{}` | `{}` | `{}` | `{}` | `{}` |\n",
                ex.paper,
                ex.file,
                ex.line,
                ex.kind,
                ex.category,
                ex.detail.replace('|', "\\|"),
                ex.preview.replace('|', "\\|").replace('`', "'"),
            ));
        }
        md.push('\n');
    }

    if !s.structure_rejected_examples.is_empty() {
        md.push_str("## Structure-Rejected Segments (first 40)\n\n");
        md.push_str("| Paper | File:Line | Kind | Preview |\n|---|---|---|---|\n");
        for ex in &s.structure_rejected_examples {
            md.push_str(&format!(
                "| `{}` | `{}:{}` | `{}` | `{}` |\n",
                ex.paper,
                ex.file,
                ex.line,
                ex.kind,
                ex.preview.replace('|', "\\|").replace('`', "'"),
            ));
        }
        md.push('\n');
    }

    fs::write(dir.join("level1-report.md"), md).unwrap();
}

// ── Shared TeX build + mirror staging helpers for Level 2 & Level 3 ────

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
    slot_overrides: &HashMap<String, String>,
) -> PreparedMirror {
    let mut files = HashMap::new();
    let mut all_slots = Vec::new();
    let mut translated_slots = 0usize;
    let mut structure_rejected = 0usize;

    let mut targets: Vec<(String, String, bool)> = vec![(root_rel.to_owned(), root_text.to_owned(), true)];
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
        let mut doc = DocumentModel::new(1);
        doc.apply(text, Mode::Latex);
        let mut ord = 0usize;
        let source_text = doc.text();
        let mapped = mirror_repair::compose_mapped(&rel, &doc, is_root, |seg| {
            let orig = seg.segment.content(source_text);
            if !seg.kind().is_translatable() || orig.trim().is_empty() {
                return None;
            }
            ord += 1;
            let slot_id = format!("{rel}#{ord}");
            if let Some(custom) = slot_overrides.get(&slot_id) {
                return Some(Insert::machine(custom.clone()));
            }
            match synth_zh_segment(orig, false) {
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
        "XeLaTeX is required for Level 2/3 arXiv tests"
    );
    tc
}

// ── Level 2: Real English vs Simulated Chinese Compilation ─────────────

#[derive(Debug, Serialize)]
struct ActionableSummary {
    origin: String,
    slot_id: Option<String>,
    file: Option<String>,
    line: Option<usize>,
    message: String,
    slot_preview: Option<String>,
}

#[derive(Debug, Serialize)]
struct Level2PaperResult {
    paper: String,
    root: Option<String>,
    en_engine: Option<String>,
    zh_engine: Option<String>,
    status: String,
    en_outcome: Option<String>,
    en_has_pdf: bool,
    en_errors: usize,
    en_ms: u64,
    zh_outcome: Option<String>,
    zh_has_pdf: bool,
    zh_total_errors: usize,
    zh_actionable_errors: usize,
    zh_inherited_errors: usize,
    zh_ms: u64,
    translated_slots: usize,
    structure_rejected: usize,
    top_en_error: Option<String>,
    actionable_details: Vec<ActionableSummary>,
}

#[derive(Debug, Serialize)]
struct Level2Report {
    toolchain: String,
    papers_tested: usize,
    counts: BTreeMap<String, usize>,
    results: Vec<Level2PaperResult>,
    elapsed_ms: u64,
}

fn origin_label(origin: ErrorOrigin) -> &'static str {
    match origin {
        ErrorOrigin::TranslationSegment => "translation_segment",
        ErrorOrigin::MirrorPreamble => "mirror_preamble",
        ErrorOrigin::MirrorOther => "mirror_other",
        ErrorOrigin::InheritedSource => "inherited_source",
    }
}

#[tokio::test]
#[ignore = "needs local arXiv corpus and TeX Live"]
async fn arxiv_level2_compile_en_vs_simulated_zh() {
    let started = Instant::now();
    let tc = require_xelatex_toolchain().await;
    let corpus = corpus_dir();
    let limit = env_usize("BIWRITE_ARXIV_LIMIT", 20);
    let timeout = Duration::from_secs(env_usize("BIWRITE_ARXIV_TIMEOUT_SECS", 60) as u64);

    let papers: Vec<_> = paper_dirs(&corpus).into_iter().take(limit).collect();
    let scratch_root = corpus.join("scratch-level2");
    let _ = fs::remove_dir_all(&scratch_root);
    fs::create_dir_all(&scratch_root).expect("create scratch-level2");

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut results = Vec::new();

    for (idx, (paper_id, paper_dir)) in papers.iter().enumerate() {
        eprintln!(
            "[level2 {}/{}] Testing paper {paper_id}...",
            idx + 1,
            papers.len()
        );
        let work_dir = scratch_root.join(paper_id);
        copy_dir_all(paper_dir, &work_dir).expect("copy paper to scratch");

        let Some(root_path) = find_main(&work_dir) else {
            *counts.entry("NO_MAIN".into()).or_insert(0) += 1;
            results.push(Level2PaperResult {
                paper: paper_id.clone(),
                root: None,
                en_engine: None,
                zh_engine: None,
                status: "NO_MAIN".into(),
                en_outcome: None,
                en_has_pdf: false,
                en_errors: 0,
                en_ms: 0,
                zh_outcome: None,
                zh_has_pdf: false,
                zh_total_errors: 0,
                zh_actionable_errors: 0,
                zh_inherited_errors: 0,
                zh_ms: 0,
                translated_slots: 0,
                structure_rejected: 0,
                top_en_error: Some("No \\documentclass + \\begin{document} main file".into()),
                actionable_details: Vec::new(),
            });
            let _ = fs::remove_dir_all(&work_dir);
            continue;
        };

        let root_rel = rel_posix(&root_path, &work_dir);
        let Ok(tf) = fs::read(&root_path).ok().and_then(|b| TextFile::decode(b).ok()).ok_or(()) else {
            *counts.entry("NON_UTF8".into()).or_insert(0) += 1;
            results.push(Level2PaperResult {
                paper: paper_id.clone(),
                root: Some(root_rel),
                en_engine: None,
                zh_engine: None,
                status: "NON_UTF8".into(),
                en_outcome: None,
                en_has_pdf: false,
                en_errors: 0,
                en_ms: 0,
                zh_outcome: None,
                zh_has_pdf: false,
                zh_total_errors: 0,
                zh_actionable_errors: 0,
                zh_inherited_errors: 0,
                zh_ms: 0,
                translated_slots: 0,
                structure_rejected: 0,
                top_en_error: Some("Root file is not UTF-8".into()),
                actionable_details: Vec::new(),
            });
            let _ = fs::remove_dir_all(&work_dir);
            continue;
        };
        let root_text = tf.text().to_owned();
        let en_engine = project_engine(&root_path, &root_text);

        // 1. Compile original English baseline.
        let en_build = compile_baseline(&tc, &work_dir, &root_rel, en_engine, timeout).await;
        if !en_build.has_pdf || en_build.outcome == Outcome::TimedOut {
            let top = en_build.errors.first().map(|e| e.message.clone());
            *counts.entry("EN_FAILED".into()).or_insert(0) += 1;
            results.push(Level2PaperResult {
                paper: paper_id.clone(),
                root: Some(root_rel),
                en_engine: Some(en_engine.as_str().to_owned()),
                zh_engine: None,
                status: "EN_FAILED".into(),
                en_outcome: Some(format!("{:?}", en_build.outcome)),
                en_has_pdf: en_build.has_pdf,
                en_errors: en_build.errors.len(),
                en_ms: en_build.duration_ms,
                zh_outcome: None,
                zh_has_pdf: false,
                zh_total_errors: 0,
                zh_actionable_errors: 0,
                zh_inherited_errors: 0,
                zh_ms: 0,
                translated_slots: 0,
                structure_rejected: 0,
                top_en_error: top,
                actionable_details: Vec::new(),
            });
            let _ = fs::remove_dir_all(&work_dir);
            continue;
        }

        // 2. Build & compile simulated Chinese mirror.
        let mirror = prepare_simulated_zh_mirror(&work_dir, &root_rel, &root_text, &HashMap::new());
        let zh_build = compile_mirror(&tc, &work_dir, &mirror, latex::MIRROR_DIR, timeout).await;

        let classified = mirror_repair::classify_errors(
            &zh_build.errors,
            &en_build.errors,
            &mirror.slots,
            &root_rel,
            mirror.preamble_end_line,
        );
        let actionable: Vec<&ClassifiedError> = classified
            .iter()
            .filter(|c| c.origin != ErrorOrigin::InheritedSource)
            .collect();
        let inherited = classified.len() - actionable.len();

        let has_seg_err = actionable
            .iter()
            .any(|c| c.origin == ErrorOrigin::TranslationSegment);
        let has_preamble_err = actionable
            .iter()
            .any(|c| c.origin == ErrorOrigin::MirrorPreamble);

        let status = if zh_build.has_pdf && actionable.is_empty() {
            "PASS"
        } else if has_seg_err {
            "MIRROR_SEGMENT_REGRESSION"
        } else if has_preamble_err {
            "MIRROR_PREAMBLE_COMPAT"
        } else {
            "MIRROR_OTHER_FAILURE"
        };
        *counts.entry(status.to_owned()).or_insert(0) += 1;

        let slot_by_id: HashMap<&str, &MirrorSlot> = mirror
            .slots
            .iter()
            .map(|s| (s.slot_id.as_str(), s))
            .collect();
        let actionable_details: Vec<ActionableSummary> = actionable
            .iter()
            .take(6)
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
                    .map(|s| preview(&s.translation, 80)),
            })
            .collect();

        eprintln!(
            "  -> {paper_id}: {status} (EN={:?} {}err {}ms | ZH={:?} {}act/{}inh {}ms | {} translated slots)",
            en_build.outcome,
            en_build.errors.len(),
            en_build.duration_ms,
            zh_build.outcome,
            actionable.len(),
            inherited,
            zh_build.duration_ms,
            mirror.translated_slots,
        );

        results.push(Level2PaperResult {
            paper: paper_id.clone(),
            root: Some(root_rel),
            en_engine: Some(en_engine.as_str().to_owned()),
            zh_engine: Some(mirror.mirror_engine.as_str().to_owned()),
            status: status.to_owned(),
            en_outcome: Some(format!("{:?}", en_build.outcome)),
            en_has_pdf: en_build.has_pdf,
            en_errors: en_build.errors.len(),
            en_ms: en_build.duration_ms,
            zh_outcome: Some(format!("{:?}", zh_build.outcome)),
            zh_has_pdf: zh_build.has_pdf,
            zh_total_errors: zh_build.errors.len(),
            zh_actionable_errors: actionable.len(),
            zh_inherited_errors: inherited,
            zh_ms: zh_build.duration_ms,
            translated_slots: mirror.translated_slots,
            structure_rejected: mirror.structure_rejected,
            top_en_error: en_build.errors.first().map(|e| e.message.clone()),
            actionable_details,
        });

        let _ = fs::remove_dir_all(&work_dir);
    }
    let _ = fs::remove_dir_all(&scratch_root);

    let report = Level2Report {
        toolchain: format!("{} ({})", tc.distribution, tc.bin.display()),
        papers_tested: results.len(),
        counts: counts.clone(),
        results,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    };
    write_level2_reports(&reports_dir(&corpus), &report);

    eprintln!(
        "\n=== Level 2 Compile Comparison Summary ({} ms) ===\n\
         Tested: {} | Breakdown: {:?}\n\
         Report: {}/level2-report.md\n",
        report.elapsed_ms,
        report.papers_tested,
        report.counts,
        reports_dir(&corpus).display(),
    );

    if strict_mode() {
        let seg_regs = counts.get("MIRROR_SEGMENT_REGRESSION").copied().unwrap_or(0);
        assert_eq!(
            seg_regs, 0,
            "Strict mode failed: {seg_regs} paper(s) had MIRROR_SEGMENT_REGRESSION"
        );
    }
}

fn write_level2_reports(dir: &Path, r: &Level2Report) {
    let json = serde_json::to_string_pretty(r).unwrap();
    fs::write(dir.join("level2-report.json"), json).unwrap();

    let mut md = String::new();
    md.push_str("# BiWrite arXiv Corpus — Level 2 Compile Report (EN vs Simulated ZH)\n\n");
    md.push_str(&format!(
        "- Toolchain: `{}`\n\
         - Papers tested: **{}**\n\
         - Elapsed: **{} ms**\n\n",
        r.toolchain, r.papers_tested, r.elapsed_ms
    ));
    md.push_str("## Status Breakdown\n\n| Status | Count |\n|---|---:|\n");
    for (k, v) in &r.counts {
        md.push_str(&format!("| `{k}` | {v} |\n"));
    }
    md.push_str("\n## Per-Paper Results\n\n");
    md.push_str("| Paper | Root | EN | ZH | Status | Translated Slots | Top Error |\n|---|---|---|---|---|---:|---|\n");
    for p in &r.results {
        let en_col = match (&p.en_engine, &p.en_outcome) {
            (Some(e), Some(o)) => format!("{e} {o} ({}e)", p.en_errors),
            _ => "-".into(),
        };
        let zh_col = match (&p.zh_engine, &p.zh_outcome) {
            (Some(e), Some(o)) => format!("{e} {o} ({}a/{}i)", p.zh_actionable_errors, p.zh_inherited_errors),
            _ => "-".into(),
        };
        let top = p
            .actionable_details
            .first()
            .map(|d| format!("[{}] {}", d.origin, preview(&d.message, 60)))
            .or_else(|| p.top_en_error.as_deref().map(|m| preview(m, 60)))
            .unwrap_or_else(|| "-".into());
        md.push_str(&format!(
            "| `{}` | `{}` | {} | {} | `{}` | {} | {} |\n",
            p.paper,
            p.root.as_deref().unwrap_or("-"),
            en_col,
            zh_col,
            p.status,
            p.translated_slots,
            top.replace('|', "\\|"),
        ));
    }

    let regressions: Vec<_> = r
        .results
        .iter()
        .filter(|p| !p.actionable_details.is_empty())
        .collect();
    if !regressions.is_empty() {
        md.push_str("\n## Actionable Mirror Error Details\n\n");
        for p in regressions {
            md.push_str(&format!("### `{}` (`{}`)\n\n", p.paper, p.status));
            for d in &p.actionable_details {
                let loc = match (&d.file, d.line) {
                    (Some(f), Some(l)) => format!("{f}:{l}"),
                    (Some(f), None) => f.clone(),
                    (None, Some(l)) => format!("line {l}"),
                    (None, None) => "unknown".into(),
                };
                md.push_str(&format!(
                    "- `[{}]` `{loc}` (slot: `{}`): {}\n",
                    d.origin,
                    d.slot_id.as_deref().unwrap_or("-"),
                    d.message
                ));
                if let Some(prev) = &d.slot_preview {
                    md.push_str(&format!("  - slot translation preview: `{prev}`\n"));
                }
            }
            md.push('\n');
        }
    }

    fs::write(dir.join("level2-report.md"), md).unwrap();
}

// ── Level 3: Fault Injection & Mirror Diagnosis Accuracy ───────────────

#[derive(Debug, Serialize)]
struct GuardrailAudit {
    segments_checked: usize,
    protected_drop_tested: usize,
    protected_drop_caught: usize,
    truncation_tested: usize,
    truncation_caught: usize,
    reversion_tested: usize,
    reversion_caught: usize,
    unsafe_preamble_tested: usize,
    unsafe_preamble_caught: usize,
}

#[derive(Debug, Serialize)]
struct FaultInjectionCase {
    paper: String,
    fault: String,
    target_slot: String,
    detected: bool,
    exact_slot_hit: bool,
    in_relevant_slots: bool,
    actionable_count: usize,
    first_error: Option<String>,
}

#[derive(Debug, Serialize)]
struct Level3Report {
    guardrails: GuardrailAudit,
    clean_papers_used: usize,
    fault_cases: Vec<FaultInjectionCase>,
    elapsed_ms: u64,
}

fn run_guardrail_audit(papers: &[(String, PathBuf)]) -> GuardrailAudit {
    let mut audit = GuardrailAudit {
        segments_checked: 0,
        protected_drop_tested: 0,
        protected_drop_caught: 0,
        truncation_tested: 0,
        truncation_caught: 0,
        reversion_tested: 0,
        reversion_caught: 0,
        unsafe_preamble_tested: 0,
        unsafe_preamble_caught: 0,
    };

    for (_, paper_dir) in papers.iter().take(20) {
        if audit.segments_checked >= 100 {
            break;
        }
        for tex_path in collect_tex_files(paper_dir) {
            if audit.segments_checked >= 100 {
                break;
            }
            let Ok(bytes) = fs::read(&tex_path) else {
                continue;
            };
            let Ok(tf) = TextFile::decode(bytes) else {
                continue;
            };
            let rel = rel_posix(&tex_path, paper_dir);
            let mut doc = DocumentModel::new(1);
            doc.apply(tf.text().to_owned(), Mode::Latex);
            let source_text = doc.text();
            let mapped = mirror_repair::compose_mapped(&rel, &doc, true, |seg| {
                let orig = seg.segment.content(source_text);
                if !seg.kind().is_translatable() || orig.trim().is_empty() {
                    return None;
                }
                match synth_zh_segment(orig, false) {
                    Ok((zh, true)) => Some(Insert::machine(zh)),
                    _ => None,
                }
            });

            for slot in &mapped.slots {
                if audit.segments_checked >= 100 {
                    break;
                }
                if slot.untranslated
                    || slot.kind != SegmentKind::Paragraph
                    || slot.translation.chars().count() < 30
                {
                    continue;
                }
                let protected: Vec<_> = spans(&slot.original, Mode::Latex)
                    .into_iter()
                    .filter(|s| matches!(s.kind, SpanKind::Math | SpanKind::Command | SpanKind::Code))
                    .collect();
                if protected.is_empty() {
                    continue;
                }

                audit.segments_checked += 1;

                // 1. Drop first protected span from translated text.
                let needle = &slot.original[protected[0].range.clone()];
                if let Some(dropped) = slot.translation.replacen(needle, "", 1).into() {
                    let dropped: String = dropped;
                    if dropped != slot.translation && !dropped.trim().is_empty() {
                        audit.protected_drop_tested += 1;
                        let warns = mirror_repair::validate_segment_fix(
                            slot,
                            &doc,
                            Direction::EnZh,
                            &dropped,
                        );
                        if warns
                            .iter()
                            .any(|w| w.blocking && w.code == GuardrailCode::ProtectedSpanChanged)
                        {
                            audit.protected_drop_caught += 1;
                        }
                    }
                }

                // 2. Severe truncation (keep only 4 Chinese chars).
                audit.truncation_tested += 1;
                let warns =
                    mirror_repair::validate_segment_fix(slot, &doc, Direction::EnZh, "简短内容。");
                if warns
                    .iter()
                    .any(|w| w.blocking && w.code == GuardrailCode::ContentTruncated)
                {
                    audit.truncation_caught += 1;
                }

                // 3. Reversion to original English.
                let orig_cjk = slot
                    .original
                    .chars()
                    .filter(|&c| biwrite_core::lang::is_cjk(c))
                    .count();
                let zh_cjk = slot
                    .translation
                    .chars()
                    .filter(|&c| biwrite_core::lang::is_cjk(c))
                    .count();
                if orig_cjk == 0 && zh_cjk >= 6 {
                    audit.reversion_tested += 1;
                    let warns = mirror_repair::validate_segment_fix(
                        slot,
                        &doc,
                        Direction::EnZh,
                        &slot.original,
                    );
                    if warns
                        .iter()
                        .any(|w| w.blocking && w.code == GuardrailCode::RevertedToSource)
                    {
                        audit.reversion_caught += 1;
                    }
                }
            }
        }
    }

    for bad_preamble in [
        "\\immediate\\write18{id}",
        "\\openout1=evil.txt",
        "\\input|sh",
        "\\directlua{os.execute('ls')}",
        "\\begin{document}\n\\end{document}",
    ] {
        audit.unsafe_preamble_tested += 1;
        let warns = mirror_repair::validate_preamble_compat(bad_preamble);
        if warns
            .iter()
            .any(|w| w.blocking && w.code == GuardrailCode::UnsafePreamble)
        {
            audit.unsafe_preamble_caught += 1;
        }
    }

    audit
}

fn pick_injection_slot<'a>(slots: &'a [MirrorSlot], root_rel: &str) -> Option<&'a MirrorSlot> {
    // Prefer a clean translated paragraph in the root file, otherwise any included file.
    let eligible = |s: &&MirrorSlot| {
        !s.untranslated
            && s.kind == SegmentKind::Paragraph
            && s.translation.chars().count() >= 25
            && !s.translation.contains("\\end{")
            && !s.translation.contains("\\begin{")
    };
    slots
        .iter()
        .filter(|s| s.file == root_rel)
        .find(eligible)
        .or_else(|| slots.iter().find(eligible))
}

#[tokio::test]
#[ignore = "needs local arXiv corpus and TeX Live"]
async fn arxiv_level3_fault_injection_diagnosis() {
    let started = Instant::now();
    let tc = require_xelatex_toolchain().await;
    let corpus = corpus_dir();
    let papers = paper_dirs(&corpus);
    let limit = env_usize("BIWRITE_ARXIV_LIMIT", 6);
    let timeout = Duration::from_secs(env_usize("BIWRITE_ARXIV_TIMEOUT_SECS", 60) as u64);

    // Part A: Programmatic guardrail audit on real corpus segments.
    let guardrails = run_guardrail_audit(&papers);

    // Part B: Live TeX fault injection & `classify_errors` localization accuracy.
    let scratch_root = corpus.join("scratch-level3");
    let _ = fs::remove_dir_all(&scratch_root);
    fs::create_dir_all(&scratch_root).expect("create scratch-level3");

    let mut clean_papers_used = 0usize;
    let mut fault_cases = Vec::new();
    let mut seen_papers = HashSet::new();

    for (paper_id, paper_dir) in &papers {
        if clean_papers_used >= limit {
            break;
        }
        let work_dir = scratch_root.join(paper_id);
        copy_dir_all(paper_dir, &work_dir).expect("copy paper to scratch-level3");

        let Some(root_path) = find_main(&work_dir) else {
            let _ = fs::remove_dir_all(&work_dir);
            continue;
        };
        let root_rel = rel_posix(&root_path, &work_dir);
        let Ok(tf) = fs::read(&root_path).ok().and_then(|b| TextFile::decode(b).ok()).ok_or(()) else {
            let _ = fs::remove_dir_all(&work_dir);
            continue;
        };
        let root_text = tf.text().to_owned();
        let en_engine = project_engine(&root_path, &root_text);

        let en_build = compile_baseline(&tc, &work_dir, &root_rel, en_engine, timeout).await;
        if !en_build.has_pdf || en_build.outcome == Outcome::TimedOut {
            let _ = fs::remove_dir_all(&work_dir);
            continue;
        }

        let clean_mirror =
            prepare_simulated_zh_mirror(&work_dir, &root_rel, &root_text, &HashMap::new());
        let clean_zh =
            compile_mirror(&tc, &work_dir, &clean_mirror, latex::MIRROR_DIR, timeout).await;
        let clean_classified = mirror_repair::classify_errors(
            &clean_zh.errors,
            &en_build.errors,
            &clean_mirror.slots,
            &root_rel,
            clean_mirror.preamble_end_line,
        );
        let clean_actionable = clean_classified
            .iter()
            .filter(|c| c.origin != ErrorOrigin::InheritedSource)
            .count();

        if !clean_zh.has_pdf || clean_actionable > 0 {
            let _ = fs::remove_dir_all(&work_dir);
            continue;
        }

        let Some(target) = pick_injection_slot(&clean_mirror.slots, &root_rel) else {
            let _ = fs::remove_dir_all(&work_dir);
            continue;
        };
        clean_papers_used += 1;
        seen_papers.insert(paper_id.clone());
        eprintln!(
            "[level3 #{clean_papers_used}] Injecting 3 faults into {paper_id} ({})...",
            target.slot_id
        );

        let faults = [
            (
                "unescaped_underscore",
                format!("{} 测试_下划线故障。", target.translation),
            ),
            (
                "unescaped_ampersand",
                format!("{} 甲 & 乙测试故障。", target.translation),
            ),
            (
                "unclosed_brace",
                format!("{} \\textbf{{未闭合花括号故障", target.translation),
            ),
        ];

        for (fault_name, bad_translation) in faults {
            let mut overrides = HashMap::new();
            overrides.insert(target.slot_id.clone(), bad_translation);
            let bad_mirror =
                prepare_simulated_zh_mirror(&work_dir, &root_rel, &root_text, &overrides);
            let bad_zh =
                compile_mirror(&tc, &work_dir, &bad_mirror, latex::CHECK_MIRROR_DIR, timeout).await;
            let classified = mirror_repair::classify_errors(
                &bad_zh.errors,
                &en_build.errors,
                &bad_mirror.slots,
                &root_rel,
                bad_mirror.preamble_end_line,
            );
            let actionable: Vec<ClassifiedError> = classified
                .into_iter()
                .filter(|c| c.origin != ErrorOrigin::InheritedSource)
                .collect();
            let relevant =
                mirror_repair::relevant_slots(&bad_mirror.slots, &actionable, &root_rel);
            let exact_slot_hit = actionable
                .iter()
                .any(|c| c.slot_id.as_deref() == Some(target.slot_id.as_str()));
            let in_relevant_slots = relevant.iter().any(|s| s.slot_id == target.slot_id);
            let first_error = actionable
                .first()
                .map(|c| format!("[{}] {}", origin_label(c.origin), c.error.message));

            eprintln!(
                "  -> {fault_name}: detected={}, exact_slot={exact_slot_hit}, relevant={in_relevant_slots}, err={}",
                !actionable.is_empty(),
                first_error.as_deref().unwrap_or("-")
            );

            fault_cases.push(FaultInjectionCase {
                paper: paper_id.clone(),
                fault: fault_name.to_owned(),
                target_slot: target.slot_id.clone(),
                detected: !actionable.is_empty(),
                exact_slot_hit,
                in_relevant_slots,
                actionable_count: actionable.len(),
                first_error,
            });
        }

        let _ = fs::remove_dir_all(&work_dir);
    }
    let _ = fs::remove_dir_all(&scratch_root);

    let report = Level3Report {
        guardrails,
        clean_papers_used,
        fault_cases,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    };
    write_level3_reports(&reports_dir(&corpus), &report);

    let total_cases = report.fault_cases.len();
    let detected = report.fault_cases.iter().filter(|c| c.detected).count();
    let exact = report.fault_cases.iter().filter(|c| c.exact_slot_hit).count();
    let relevant = report
        .fault_cases
        .iter()
        .filter(|c| c.in_relevant_slots)
        .count();

    eprintln!(
        "\n=== Level 3 Fault Injection & Guardrails Summary ({} ms) ===\n\
         Guardrails -> protected_drop: {}/{}, truncation: {}/{}, reversion: {}/{}, unsafe_preamble: {}/{}\n\
         Live Fault Injection ({} clean papers, {} cases) -> detected: {}/{}, exact_slot: {}/{}, in_relevant_slots: {}/{}\n\
         Report: {}/level3-report.md\n",
        report.elapsed_ms,
        report.guardrails.protected_drop_caught,
        report.guardrails.protected_drop_tested,
        report.guardrails.truncation_caught,
        report.guardrails.truncation_tested,
        report.guardrails.reversion_caught,
        report.guardrails.reversion_tested,
        report.guardrails.unsafe_preamble_caught,
        report.guardrails.unsafe_preamble_tested,
        report.clean_papers_used,
        total_cases,
        detected,
        total_cases,
        exact,
        total_cases,
        relevant,
        total_cases,
        reports_dir(&corpus).display(),
    );

    // Programmatic guardrails MUST have 100% catch rate on every tested case.
    assert_eq!(
        report.guardrails.protected_drop_caught, report.guardrails.protected_drop_tested,
        "Guardrail missed dropped protected spans"
    );
    assert_eq!(
        report.guardrails.truncation_caught, report.guardrails.truncation_tested,
        "Guardrail missed severe truncations"
    );
    assert_eq!(
        report.guardrails.reversion_caught, report.guardrails.reversion_tested,
        "Guardrail missed source-language reversions"
    );
    assert_eq!(
        report.guardrails.unsafe_preamble_caught, report.guardrails.unsafe_preamble_tested,
        "Guardrail missed unsafe preamble commands"
    );
    if total_cases > 0 {
        assert!(
            detected > 0,
            "None of the {total_cases} injected LaTeX syntax faults were detected"
        );
    }
}

fn write_level3_reports(dir: &Path, r: &Level3Report) {
    let json = serde_json::to_string_pretty(r).unwrap();
    fs::write(dir.join("level3-report.json"), json).unwrap();

    let total = r.fault_cases.len();
    let detected = r.fault_cases.iter().filter(|c| c.detected).count();
    let exact = r.fault_cases.iter().filter(|c| c.exact_slot_hit).count();
    let relevant = r.fault_cases.iter().filter(|c| c.in_relevant_slots).count();

    let mut md = String::new();
    md.push_str("# BiWrite arXiv Corpus — Level 3 Fault Injection & Guardrail Report\n\n");
    md.push_str(&format!("- Elapsed: **{} ms**\n\n", r.elapsed_ms));

    md.push_str("## Part A: Programmatic Guardrails (Real Corpus Segments)\n\n");
    md.push_str("| Guardrail | Caught / Tested |\n|---|---:|\n");
    md.push_str(&format!(
        "| Dropped math/citation (`ProtectedSpanChanged`) | {} / {} |\n\
         | Severe truncation (`ContentTruncated`) | {} / {} |\n\
         | Reverted to English (`RevertedToSource`) | {} / {} |\n\
         | Unsafe preamble (`UnsafePreamble`) | {} / {} |\n\n",
        r.guardrails.protected_drop_caught,
        r.guardrails.protected_drop_tested,
        r.guardrails.truncation_caught,
        r.guardrails.truncation_tested,
        r.guardrails.reversion_caught,
        r.guardrails.reversion_tested,
        r.guardrails.unsafe_preamble_caught,
        r.guardrails.unsafe_preamble_tested,
    ));

    md.push_str("## Part B: Live TeX Fault Injection & Localization\n\n");
    md.push_str(&format!(
        "- Clean compiling papers used: **{}**\n\
         - Total injected fault cases: **{}**\n\
         - Detected as non-inherited mirror error: **{} / {}**\n\
         - Exact culprit `slot_id` matched: **{} / {}**\n\
         - Culprit slot included in `relevant_slots` sent to LLM: **{} / {}**\n\n",
        r.clean_papers_used, total, detected, total, exact, total, relevant, total,
    ));

    if !r.fault_cases.is_empty() {
        md.push_str("| Paper | Fault | Target Slot | Detected | Exact Slot | In Relevant | First Actionable Error |\n|---|---|---|---|---|---|---|\n");
        for c in &r.fault_cases {
            md.push_str(&format!(
                "| `{}` | `{}` | `{}` | {} | {} | {} | {} |\n",
                c.paper,
                c.fault,
                c.target_slot,
                if c.detected { "yes" } else { "NO" },
                if c.exact_slot_hit { "yes" } else { "no" },
                if c.in_relevant_slots { "yes" } else { "NO" },
                c.first_error
                    .as_deref()
                    .map(|s| preview(s, 70).replace('|', "\\|"))
                    .unwrap_or_else(|| "-".into()),
            ));
        }
        md.push('\n');
    }

    fs::write(dir.join("level3-report.md"), md).unwrap();
}
