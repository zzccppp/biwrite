//! Real DeepSeek API live translation + XeLaTeX compilation A/B benchmark
//! comparing `LatexEngine::Legacy` vs `LatexEngine::Cst` (with project-merged
//! `PreambleIndex`) through BiWrite's production translation pipeline
//! (`biwrite-providers` + `Protector` + `compose_mapped` + `with_chinese` +
//! `biwrite-latex::compile`) on complex, table-heavy AI arXiv papers.
//!
//! Run with:
//! `DEEPSEEK_API_KEY=... BIWRITE_DEEPSEEK_PAPERS=10 BIWRITE_DEEPSEEK_MAX_SEGS=35 \`
//! `cargo test --release -p biwrite-latex --test arxiv_ab_deepseek ab_deepseek_live_legacy_vs_cst -- --ignored --nocapture --test-threads=1`

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use biwrite_core::compose::Insert;
use biwrite_core::mirror_repair::{self, ClassifiedError, ErrorOrigin, MirrorSlot};
use biwrite_core::protect::{SpanKind, spans_with};
use biwrite_core::repair::TexError;
use biwrite_core::{
    Direction, DocumentModel, LatexEngine, Mode, PreambleIndex, Protector, SegmentKind, TextFile,
};
use biwrite_engine::{TokenUsage, TranslateError, TranslationRequest, Translator};
use biwrite_latex::{
    self as latex, Engine, Job, Outcome, Severity, Toolchain, compile, detect, find_bin, find_main,
    project_engine, redirect_include, tex_files, with_chinese,
};
use biwrite_providers::{
    DefaultPrompts, Effort, KeyFn, ProviderConfig, ProviderKind, WireApi, build_translator,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

/// Environments that must never leak bare `\begin{...}` / `\end{...}` into
/// translatable prose.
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

fn clip_context(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        text.chars().take(max_chars).collect()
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

fn kind_label(kind: SegmentKind) -> &'static str {
    match kind {
        SegmentKind::Paragraph => "paragraph",
        SegmentKind::Heading { .. } => "heading",
        SegmentKind::Caption => "caption",
        SegmentKind::Skipped { .. } => "skipped",
    }
}

fn engine_label(engine: LatexEngine) -> &'static str {
    match engine {
        LatexEngine::Legacy => "legacy",
        LatexEngine::Cst => "cst",
    }
}

fn origin_label(origin: ErrorOrigin) -> &'static str {
    match origin {
        ErrorOrigin::TranslationSegment => "translation_segment",
        ErrorOrigin::MirrorPreamble => "mirror_preamble",
        ErrorOrigin::MirrorOther => "mirror_other",
        ErrorOrigin::InheritedSource => "inherited_source",
    }
}

// ── Manifest & project file loading ────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    papers: Vec<ManifestPaper>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestPaper {
    id: String,
    category: String,
    title: String,
    dir: String,
    status: String,
    #[serde(default)]
    tex_files: usize,
    #[serde(default)]
    total_lines: usize,
    #[serde(default)]
    table_count: usize,
    #[serde(default)]
    complex_table_count: usize,
    #[serde(default)]
    math_env_count: usize,
    #[serde(default)]
    macro_def_count: usize,
}

#[derive(Clone)]
struct ProjectFile {
    rel: String,
    text: String,
    is_root: bool,
}

fn load_project_files(dir: &Path) -> Option<(String, Vec<ProjectFile>)> {
    let root_path = find_main(dir)?;
    let root_rel = rel_posix(&root_path, dir);
    let root_bytes = fs::read(&root_path).ok()?;
    let root_tf = TextFile::decode(root_bytes).ok()?;
    let root_text = root_tf.text().to_owned();

    let mut files = vec![ProjectFile {
        rel: root_rel.clone(),
        text: root_text,
        is_root: true,
    }];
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
        files.push(ProjectFile {
            rel,
            text,
            is_root: false,
        });
    }
    Some((root_rel, files))
}

fn build_project_preamble(files: &[ProjectFile]) -> PreambleIndex {
    let mut index = PreambleIndex::default();
    // Root first, then included `.tex` files (e.g. `macros.tex`, `math_commands.tex`),
    // followed by a second pass of root so cross-file transitive defs resolve cleanly.
    for f in files.iter().filter(|f| f.is_root) {
        index.merge(&PreambleIndex::from_latex(&f.text));
    }
    for f in files.iter().filter(|f| !f.is_root) {
        index.merge(&PreambleIndex::from_latex(&f.text));
    }
    index
}

// ── Leak detection (engine-aware) ──────────────────────────────────────

fn strip_protected(content: &str, engine: LatexEngine, preamble: Option<&PreambleIndex>) -> String {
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

fn ranges_overlap(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

// ── Level-1 prescan & smart paper ranking ──────────────────────────────

struct PaperPrescan {
    meta: ManifestPaper,
    paper_dir: PathBuf,
    legacy_leaks: usize,
    cst_leaks: usize,
    legacy_leak_cats: BTreeMap<String, usize>,
    cst_leak_cats: BTreeMap<String, usize>,
    divergent_segments: usize,
    captions: usize,
    preamble_macros: usize,
    preamble_envs: usize,
}

fn build_docs(
    files: &[ProjectFile],
    engine: LatexEngine,
    preamble: Option<&PreambleIndex>,
) -> Vec<DocumentModel> {
    files
        .iter()
        .map(|f| {
            let mut doc = DocumentModel::with_engine(1, engine);
            if engine == LatexEngine::Cst {
                doc.set_preamble(preamble.cloned());
            }
            doc.apply(f.text.clone(), Mode::Latex);
            doc
        })
        .collect()
}

fn prescan_paper(meta: ManifestPaper, paper_dir: PathBuf) -> Option<PaperPrescan> {
    let (_, files) = load_project_files(&paper_dir)?;
    let preamble = build_project_preamble(&files);
    let legacy_docs = build_docs(&files, LatexEngine::Legacy, None);
    let cst_docs = build_docs(&files, LatexEngine::Cst, Some(&preamble));

    let mut legacy_translatable = 0usize;
    let mut cst_translatable = 0usize;
    let mut legacy_leaks = 0usize;
    let mut cst_leaks = 0usize;
    let mut legacy_leak_cats: BTreeMap<String, usize> = BTreeMap::new();
    let mut cst_leak_cats: BTreeMap<String, usize> = BTreeMap::new();
    let mut divergent_segments = 0usize;
    let mut captions = 0usize;

    for (f_idx, f) in files.iter().enumerate() {
        let ldoc = &legacy_docs[f_idx];
        let cdoc = &cst_docs[f_idx];

        let mut lset: HashSet<(SegmentKind, usize, usize)> = HashSet::new();
        let mut cset: HashSet<(SegmentKind, usize, usize)> = HashSet::new();

        for seg in ldoc.segments() {
            let s = &seg.segment;
            let content = s.content(&f.text);
            if !s.kind.is_translatable() || content.trim().is_empty() {
                continue;
            }
            legacy_translatable += 1;
            lset.insert((s.kind, s.content.start, s.content.end));
            for (cat, _) in detect_leaks(content, LatexEngine::Legacy, None) {
                legacy_leaks += 1;
                *legacy_leak_cats.entry(cat.to_owned()).or_insert(0) += 1;
            }
        }

        for seg in cdoc.segments() {
            let s = &seg.segment;
            let content = s.content(&f.text);
            if !s.kind.is_translatable() || content.trim().is_empty() {
                continue;
            }
            cst_translatable += 1;
            if s.kind == SegmentKind::Caption {
                captions += 1;
            }
            cset.insert((s.kind, s.content.start, s.content.end));
            for (cat, _) in detect_leaks(content, LatexEngine::Cst, Some(&preamble)) {
                cst_leaks += 1;
                *cst_leak_cats.entry(cat.to_owned()).or_insert(0) += 1;
            }
        }

        divergent_segments += lset.symmetric_difference(&cset).count();
    }

    if legacy_translatable < 10 || cst_translatable < 10 {
        return None;
    }

    Some(PaperPrescan {
        meta,
        paper_dir,
        legacy_leaks,
        cst_leaks,
        legacy_leak_cats,
        cst_leak_cats,
        divergent_segments,
        captions,
        preamble_macros: preamble.macro_count(),
        preamble_envs: preamble.env_count(),
    })
}

fn is_ai_category(cat: &str) -> bool {
    cat.starts_with("cs.") || cat.starts_with("stat.ML")
}

fn leaky_score(p: &PaperPrescan) -> usize {
    let leak_reduction = p.legacy_leaks.saturating_sub(p.cst_leaks);
    let severe = p.legacy_leak_cats.get("bare_skip_env").copied().unwrap_or(0) * 60
        + p.legacy_leak_cats
            .get("bare_ampersand")
            .copied()
            .unwrap_or(0)
            * 50
        + p.legacy_leak_cats
            .get("unbalanced_braces")
            .copied()
            .unwrap_or(0)
            * 25
        + p.legacy_leak_cats
            .get("dangling_wrapper")
            .copied()
            .unwrap_or(0)
            * 20;
    let table_bonus = p.meta.complex_table_count.min(300) * 2;
    let math_bonus = p.meta.math_env_count.min(100);
    let div_bonus = p.divergent_segments.min(100) * 3;
    let sweet_size_bonus = if (600..=3200).contains(&p.meta.total_lines) {
        150
    } else {
        0
    };
    leak_reduction.min(40) * 40 + severe.min(800) + table_bonus + math_bonus + div_bonus + sweet_size_bonus
}

fn clean_score(p: &PaperPrescan) -> usize {
    let table_bonus = p.meta.complex_table_count.min(400) * 3;
    let math_bonus = p.meta.math_env_count.min(120) * 2;
    let div_bonus = p.divergent_segments.min(80) * 4;
    let macro_bonus = p.preamble_macros.min(60) * 2;
    let cap_bonus = p.captions.min(40) * 3;
    let sweet_size_bonus = if (600..=3200).contains(&p.meta.total_lines) {
        150
    } else {
        0
    };
    table_bonus + math_bonus + div_bonus + macro_bonus + cap_bonus + sweet_size_bonus
}

// ── Priority segment selection (fair across Legacy & CST) ──────────────

struct TranslationTask {
    file_rel: String,
    seg_id: u64,
    kind: SegmentKind,
    line: usize,
    priority: &'static str,
    own_leaks: Vec<String>,
    original: String,
    context_before: Option<String>,
    context_after: Option<String>,
}

struct SelectionStats {
    total_translatable: usize,
    leak_overlap_picked: usize,
    divergent_picked: usize,
    caption_picked: usize,
    heading_picked: usize,
    paragraph_picked: usize,
}

fn pick_evenly(indices: &[usize], limit: usize) -> Vec<usize> {
    if limit == 0 || indices.is_empty() {
        return Vec::new();
    }
    if indices.len() <= limit {
        return indices.to_vec();
    }
    if limit == 1 {
        return vec![indices[0]];
    }
    let mut out = Vec::with_capacity(limit);
    let n = indices.len();
    for k in 0..limit {
        let pos = (k * (n - 1)) / (limit - 1);
        out.push(indices[pos]);
    }
    out
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn looks_like_table_caption(file_text: &str, seg_range: &Range<usize>) -> bool {
    let start = floor_char_boundary(file_text, seg_range.start.saturating_sub(240));
    let end = ceil_char_boundary(file_text, (seg_range.end + 240).min(file_text.len()));
    let around = &file_text[start..end];
    around.contains("\\begin{table")
        || around.contains("\\begin{tabular")
        || around.contains("\\captionof{table}")
        || around.contains("Table~")
        || around.contains("table")
}

fn add_picked(
    chosen: &mut Vec<(usize, &'static str)>,
    picked_set: &mut HashSet<usize>,
    max_segs: usize,
    idxs: Vec<usize>,
    tag: &'static str,
) {
    for idx in idxs {
        if chosen.len() >= max_segs {
            break;
        }
        if picked_set.insert(idx) {
            chosen.push((idx, tag));
        }
    }
}

fn select_segments_for_engine(
    files: &[ProjectFile],
    legacy_docs: &[DocumentModel],
    cst_docs: &[DocumentModel],
    preamble: &PreambleIndex,
    engine: LatexEngine,
    max_segs: usize,
) -> (Vec<TranslationTask>, SelectionStats) {
    // 1. Collect leak byte ranges from BOTH engines + boundary/kind sets per file.
    let mut leak_ranges_by_file: Vec<Vec<Range<usize>>> = Vec::with_capacity(files.len());
    let mut legacy_keys_by_file: Vec<HashSet<(SegmentKind, usize, usize)>> =
        Vec::with_capacity(files.len());
    let mut cst_keys_by_file: Vec<HashSet<(SegmentKind, usize, usize)>> =
        Vec::with_capacity(files.len());

    for (f_idx, f) in files.iter().enumerate() {
        let mut lr = Vec::new();
        let mut lkeys = HashSet::new();
        let mut ckeys = HashSet::new();

        for seg in legacy_docs[f_idx].segments() {
            let s = &seg.segment;
            let content = s.content(&f.text);
            if !s.kind.is_translatable() || content.trim().is_empty() {
                continue;
            }
            lkeys.insert((s.kind, s.content.start, s.content.end));
            if !detect_leaks(content, LatexEngine::Legacy, None).is_empty() {
                lr.push(s.range.clone());
            }
        }
        for seg in cst_docs[f_idx].segments() {
            let s = &seg.segment;
            let content = s.content(&f.text);
            if !s.kind.is_translatable() || content.trim().is_empty() {
                continue;
            }
            ckeys.insert((s.kind, s.content.start, s.content.end));
            if !detect_leaks(content, LatexEngine::Cst, Some(preamble)).is_empty() {
                lr.push(s.range.clone());
            }
        }
        leak_ranges_by_file.push(lr);
        legacy_keys_by_file.push(lkeys);
        cst_keys_by_file.push(ckeys);
    }

    // 2. Build candidate list for `engine`.
    struct Candidate {
        file_idx: usize,
        seg_idx: usize,
        seg_id: u64,
        kind: SegmentKind,
        line: usize,
        overlaps_leak: bool,
        is_divergent: bool,
        own_leaks: Vec<String>,
        is_table_caption: bool,
        original: String,
    }

    let docs = match engine {
        LatexEngine::Legacy => legacy_docs,
        LatexEngine::Cst => cst_docs,
    };
    let other_keys = match engine {
        LatexEngine::Legacy => &cst_keys_by_file,
        LatexEngine::Cst => &legacy_keys_by_file,
    };

    let mut candidates: Vec<Candidate> = Vec::new();
    for (f_idx, f) in files.iter().enumerate() {
        let doc = &docs[f_idx];
        let starts = line_starts(&f.text);
        let file_leaks = &leak_ranges_by_file[f_idx];
        let other = &other_keys[f_idx];

        for (seg_idx, seg) in doc.segments().iter().enumerate() {
            let s = &seg.segment;
            let content = s.content(&f.text);
            if !s.kind.is_translatable() || content.trim().is_empty() {
                continue;
            }
            let own_leaks: Vec<String> = detect_leaks(
                content,
                engine,
                (engine == LatexEngine::Cst).then_some(preamble),
            )
            .into_iter()
            .map(|(cat, detail)| format!("{cat}({detail})"))
            .collect();
            let overlaps_leak = !own_leaks.is_empty()
                || file_leaks.iter().any(|r| ranges_overlap(&s.range, r));
            let is_divergent = !other.contains(&(s.kind, s.content.start, s.content.end));
            let is_table_caption =
                s.kind == SegmentKind::Caption && looks_like_table_caption(&f.text, &s.range);

            candidates.push(Candidate {
                file_idx: f_idx,
                seg_idx,
                seg_id: seg.id.0,
                kind: s.kind,
                line: line_at_offset(&starts, s.content.start),
                overlaps_leak,
                is_divergent,
                own_leaks,
                is_table_caption,
                original: content.to_owned(),
            });
        }
    }

    let total_translatable = candidates.len();
    let mut chosen: Vec<(usize, &'static str)> = Vec::new();
    let mut picked_set: HashSet<usize> = HashSet::new();

    if candidates.len() <= max_segs {
        for (i, c) in candidates.iter().enumerate() {
            let tag = if c.overlaps_leak {
                "leak_overlap"
            } else if c.is_divergent {
                "divergent"
            } else if c.kind == SegmentKind::Caption {
                "caption"
            } else if matches!(c.kind, SegmentKind::Heading { .. }) {
                "heading"
            } else {
                "paragraph"
            };
            chosen.push((i, tag));
        }
    } else {
        // Priority 1a: segments overlapping any Legacy or CST leak.
        let mut leak_own: Vec<usize> = Vec::new();
        let mut leak_other: Vec<usize> = Vec::new();
        for (i, c) in candidates.iter().enumerate() {
            if c.overlaps_leak {
                if !c.own_leaks.is_empty() {
                    leak_own.push(i);
                } else {
                    leak_other.push(i);
                }
            }
        }
        let rem = max_segs.saturating_sub(chosen.len());
        add_picked(
            &mut chosen,
            &mut picked_set,
            max_segs,
            pick_evenly(&leak_own, rem),
            "leak_overlap",
        );
        let rem = max_segs.saturating_sub(chosen.len());
        add_picked(
            &mut chosen,
            &mut picked_set,
            max_segs,
            pick_evenly(&leak_other, rem),
            "leak_overlap",
        );

        // Priority 1b: segments differing in boundary/kind between Legacy & CST
        // (captions first, then headings, then evenly sampled paragraphs).
        let mut div_caps = Vec::new();
        let mut div_heads = Vec::new();
        let mut div_paras = Vec::new();
        for (i, c) in candidates.iter().enumerate() {
            if picked_set.contains(&i) || !c.is_divergent {
                continue;
            }
            match c.kind {
                SegmentKind::Caption => div_caps.push(i),
                SegmentKind::Heading { .. } => div_heads.push(i),
                _ => div_paras.push(i),
            }
        }
        let rem = max_segs.saturating_sub(chosen.len());
        add_picked(
            &mut chosen,
            &mut picked_set,
            max_segs,
            pick_evenly(&div_caps, rem),
            "divergent",
        );
        let rem = max_segs.saturating_sub(chosen.len());
        add_picked(
            &mut chosen,
            &mut picked_set,
            max_segs,
            pick_evenly(&div_heads, rem),
            "divergent",
        );
        let rem = max_segs.saturating_sub(chosen.len());
        add_picked(
            &mut chosen,
            &mut picked_set,
            max_segs,
            pick_evenly(&div_paras, rem),
            "divergent",
        );

        // Priority 2a: All remaining Caption segments (table captions first!).
        let mut table_caps = Vec::new();
        let mut other_caps = Vec::new();
        for (i, c) in candidates.iter().enumerate() {
            if picked_set.contains(&i) || c.kind != SegmentKind::Caption {
                continue;
            }
            if c.is_table_caption {
                table_caps.push(i);
            } else {
                other_caps.push(i);
            }
        }
        let rem = max_segs.saturating_sub(chosen.len());
        add_picked(
            &mut chosen,
            &mut picked_set,
            max_segs,
            pick_evenly(&table_caps, rem),
            "caption",
        );
        let rem = max_segs.saturating_sub(chosen.len());
        add_picked(
            &mut chosen,
            &mut picked_set,
            max_segs,
            pick_evenly(&other_caps, rem),
            "caption",
        );

        // Priority 2b: Top Heading segments (cap at 6 so body paragraphs still get coverage).
        let heads: Vec<usize> = candidates
            .iter()
            .enumerate()
            .filter(|(i, c)| {
                !picked_set.contains(i) && matches!(c.kind, SegmentKind::Heading { .. })
            })
            .map(|(i, _)| i)
            .collect();
        let head_budget = max_segs.saturating_sub(chosen.len()).min(6);
        add_picked(
            &mut chosen,
            &mut picked_set,
            max_segs,
            heads.into_iter().take(head_budget).collect(),
            "heading",
        );

        // Priority 3: Evenly sampled body Paragraph segments across the paper.
        let paras: Vec<usize> = candidates
            .iter()
            .enumerate()
            .filter(|(i, c)| !picked_set.contains(i) && c.kind == SegmentKind::Paragraph)
            .map(|(i, _)| i)
            .collect();
        let rem = max_segs.saturating_sub(chosen.len());
        add_picked(
            &mut chosen,
            &mut picked_set,
            max_segs,
            pick_evenly(&paras, rem),
            "paragraph",
        );

        // If still under budget, top up with any remaining headings.
        if chosen.len() < max_segs {
            let rem = max_segs - chosen.len();
            let more_heads: Vec<usize> = candidates
                .iter()
                .enumerate()
                .filter(|(i, _)| !picked_set.contains(i))
                .map(|(i, _)| i)
                .collect();
            add_picked(
                &mut chosen,
                &mut picked_set,
                max_segs,
                pick_evenly(&more_heads, rem),
                "heading",
            );
        }
    }

    // Sort back into document order for clean logging.
    chosen.sort_by_key(|(idx, _)| *idx);

    let mut stats = SelectionStats {
        total_translatable,
        leak_overlap_picked: 0,
        divergent_picked: 0,
        caption_picked: 0,
        heading_picked: 0,
        paragraph_picked: 0,
    };

    let tasks: Vec<TranslationTask> = chosen
        .into_iter()
        .map(|(idx, priority)| {
            match priority {
                "leak_overlap" => stats.leak_overlap_picked += 1,
                "divergent" => stats.divergent_picked += 1,
                "caption" => stats.caption_picked += 1,
                "heading" => stats.heading_picked += 1,
                _ => stats.paragraph_picked += 1,
            }
            let c = &candidates[idx];
            let doc = &docs[c.file_idx];
            let text = doc.text();
            let segments = doc.segments();
            let neighbor = |range: &mut dyn Iterator<Item = usize>| {
                range
                    .map(|i| &segments[i])
                    .find(|s| {
                        s.kind().is_translatable() && !s.segment.content(text).trim().is_empty()
                    })
                    .map(|s| clip_context(s.segment.content(text), 1800))
            };
            let context_before = neighbor(&mut (0..c.seg_idx).rev());
            let context_after = neighbor(&mut (c.seg_idx + 1..segments.len()));

            TranslationTask {
                file_rel: files[c.file_idx].rel.clone(),
                seg_id: c.seg_id,
                kind: c.kind,
                line: c.line,
                priority,
                own_leaks: c.own_leaks.clone(),
                original: c.original.clone(),
                context_before,
                context_after,
            }
        })
        .collect();

    (tasks, stats)
}

// ── Live DeepSeek translation runner ───────────────────────────────────

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticExample {
    paper: String,
    engine: String,
    category: String,
    file: String,
    line: Option<usize>,
    slot_id: Option<String>,
    kind: Option<String>,
    priority: Option<String>,
    error: String,
    original_preview: Option<String>,
    masked_preview: Option<String>,
    translation_preview: Option<String>,
}

struct LiveTranslateResult {
    translations: HashMap<(String, u64), String>,
    segments_sent: usize,
    segments_translated: usize,
    api_errors: usize,
    placeholder_errors: usize,
    usage: TokenUsage,
    api_wall_ms: u64,
    diagnostics: Vec<DiagnosticExample>,
}

async fn translate_with_retry(
    translator: &Arc<dyn Translator>,
    req: &TranslationRequest,
    max_retries: u32,
) -> Result<(String, TokenUsage), TranslateError> {
    let mut attempt = 0u32;
    loop {
        match translator.translate(req, &|_| {}).await {
            Ok(out) => return Ok((out.text, out.usage)),
            Err(err) if err.is_retryable() && attempt < max_retries => {
                let backoff = err
                    .retry_after()
                    .unwrap_or_else(|| Duration::from_secs(1u64 << attempt.min(3)))
                    .min(Duration::from_secs(15));
                tokio::time::sleep(backoff).await;
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

async fn run_live_translations(
    paper_id: &str,
    engine: LatexEngine,
    preamble: &PreambleIndex,
    tasks: Vec<TranslationTask>,
    translator: Arc<dyn Translator>,
    concurrency: usize,
) -> LiveTranslateResult {
    let started = Instant::now();
    let segments_sent = tasks.len();
    let sem = Arc::new(Semaphore::new(concurrency.max(1)));
    let mut join_set = JoinSet::new();
    let preamble_arc = Arc::new(preamble.clone());
    let paper_arc = Arc::new(paper_id.to_owned());

    enum TaskOutcome {
        Ok {
            file_rel: String,
            seg_id: u64,
            zh: String,
            usage: TokenUsage,
        },
        PlaceholderErr {
            usage: TokenUsage,
            diag: DiagnosticExample,
        },
        ApiErr {
            diag: DiagnosticExample,
        },
    }

    for task in tasks {
        let sem = Arc::clone(&sem);
        let translator = Arc::clone(&translator);
        let preamble = Arc::clone(&preamble_arc);
        let paper = Arc::clone(&paper_arc);

        join_set.spawn(async move {
            let _permit = sem.acquire_owned().await.expect("semaphore open");
            let mut prot = match engine {
                LatexEngine::Legacy => Protector::with_engine(Mode::Latex, LatexEngine::Legacy),
                LatexEngine::Cst => Protector::with_engine(Mode::Latex, LatexEngine::Cst)
                    .with_preamble((*preamble).clone()),
            };
            let masked = prot.mask(&task.original);
            let req = TranslationRequest {
                direction: Direction::EnZh,
                source: masked.clone(),
                context_before: task.context_before.clone(),
                context_after: task.context_after.clone(),
                ..Default::default()
            };

            match translate_with_retry(&translator, &req, 3).await {
                Ok((model_out, usage)) => match prot.restore(&model_out) {
                    Ok(zh) => TaskOutcome::Ok {
                        file_rel: task.file_rel,
                        seg_id: task.seg_id,
                        zh,
                        usage,
                    },
                    Err(ph_err) => {
                        let leak_note = if task.own_leaks.is_empty() {
                            String::new()
                        } else {
                            format!(" [leaks: {}]", task.own_leaks.join(", "))
                        };
                        TaskOutcome::PlaceholderErr {
                            usage,
                            diag: DiagnosticExample {
                                paper: (*paper).clone(),
                                engine: engine_label(engine).to_owned(),
                                category: "placeholder_restore_error".to_owned(),
                                file: task.file_rel,
                                line: Some(task.line),
                                slot_id: None,
                                kind: Some(kind_label(task.kind).to_owned()),
                                priority: Some(task.priority.to_owned()),
                                error: format!("{ph_err}{leak_note}"),
                                original_preview: Some(preview(&task.original, 200)),
                                masked_preview: Some(preview(&masked, 200)),
                                translation_preview: Some(preview(&model_out, 200)),
                            },
                        }
                    }
                },
                Err(api_err) => {
                    let leak_note = if task.own_leaks.is_empty() {
                        String::new()
                    } else {
                        format!(" [leaks: {}]", task.own_leaks.join(", "))
                    };
                    TaskOutcome::ApiErr {
                        diag: DiagnosticExample {
                            paper: (*paper).clone(),
                            engine: engine_label(engine).to_owned(),
                            category: "deepseek_api_error".to_owned(),
                            file: task.file_rel,
                            line: Some(task.line),
                            slot_id: None,
                            kind: Some(kind_label(task.kind).to_owned()),
                            priority: Some(task.priority.to_owned()),
                            error: format!("{api_err}{leak_note}"),
                            original_preview: Some(preview(&task.original, 200)),
                            masked_preview: Some(preview(&masked, 200)),
                            translation_preview: None,
                        },
                    }
                }
            }
        });
    }

    let mut translations = HashMap::new();
    let mut segments_translated = 0usize;
    let mut api_errors = 0usize;
    let mut placeholder_errors = 0usize;
    let mut usage = TokenUsage::default();
    let mut diagnostics = Vec::new();

    while let Some(joined) = join_set.join_next().await {
        match joined.expect("translation task panicked") {
            TaskOutcome::Ok {
                file_rel,
                seg_id,
                zh,
                usage: u,
            } => {
                segments_translated += 1;
                usage.input_tokens += u.input_tokens;
                usage.output_tokens += u.output_tokens;
                translations.insert((file_rel, seg_id), zh);
            }
            TaskOutcome::PlaceholderErr { usage: u, diag } => {
                placeholder_errors += 1;
                usage.input_tokens += u.input_tokens;
                usage.output_tokens += u.output_tokens;
                diagnostics.push(diag);
            }
            TaskOutcome::ApiErr { diag } => {
                api_errors += 1;
                diagnostics.push(diag);
            }
        }
    }

    LiveTranslateResult {
        translations,
        segments_sent,
        segments_translated,
        api_errors,
        placeholder_errors,
        usage,
        api_wall_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        diagnostics,
    }
}

// ── TeX compilation & mirror staging helpers ───────────────────────────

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
    structure_rejected_diags: Vec<DiagnosticExample>,
}

fn prepare_live_mirror(
    paper_id: &str,
    root_rel: &str,
    files: &[ProjectFile],
    docs: &[DocumentModel],
    engine: LatexEngine,
    translations: &HashMap<(String, u64), String>,
) -> PreparedMirror {
    let mut composed_files = HashMap::new();
    let mut all_slots = Vec::new();
    let mut translated_slots = 0usize;
    let mut structure_rejected = 0usize;
    let mut structure_rejected_diags = Vec::new();

    for (f_idx, f) in files.iter().enumerate() {
        let doc = &docs[f_idx];
        let mapped = mirror_repair::compose_mapped(&f.rel, doc, f.is_root, |seg| {
            translations
                .get(&(f.rel.clone(), seg.id.0))
                .map(|zh| Insert::machine(zh.clone()))
        });
        translated_slots += mapped.slots.iter().filter(|s| !s.untranslated).count();
        structure_rejected += mapped.structure_rejected;

        // Collect concrete diagnostics for structure-rejected segments.
        let mut ord = 0usize;
        for seg in doc.segments() {
            let s = &seg.segment;
            let orig = s.content(&f.text);
            if !s.kind.is_translatable() || orig.trim().is_empty() {
                continue;
            }
            ord += 1;
            let slot_id = format!("{}#{ord}", f.rel);
            if let Some(slot) = mapped
                .slots
                .iter()
                .find(|sl| sl.slot_id == slot_id && sl.structure_rejected)
            {
                let attempted = translations
                    .get(&(f.rel.clone(), seg.id.0))
                    .map(|z| preview(z, 200));
                structure_rejected_diags.push(DiagnosticExample {
                    paper: paper_id.to_owned(),
                    engine: engine_label(engine).to_owned(),
                    category: "compose_structure_rejected".to_owned(),
                    file: f.rel.clone(),
                    line: Some(*slot.source_lines.start()),
                    slot_id: Some(slot.slot_id.clone()),
                    kind: Some(kind_label(slot.kind).to_owned()),
                    priority: None,
                    error: "compose::verify rejected translation (structure/segmentation changed)"
                        .to_owned(),
                    original_preview: Some(preview(&slot.original, 200)),
                    masked_preview: None,
                    translation_preview: attempted,
                });
            }
        }

        all_slots.extend(mapped.slots);
        composed_files.insert(f.rel.clone(), mapped.text);
    }

    let preamble_end_line = composed_files.get(root_rel).and_then(|txt| {
        txt.lines()
            .position(|l| latex::project::uncommented(l).contains("\\begin{document}"))
            .map(|i| i + 1)
    });

    let root_text = files
        .iter()
        .find(|f| f.is_root)
        .map_or("", |f| f.text.as_str());
    let mirror_engine = match latex::engine_for(root_text) {
        Engine::Lualatex => Engine::Lualatex,
        _ => Engine::Xelatex,
    };

    PreparedMirror {
        root_rel: root_rel.to_owned(),
        mirror_engine,
        preamble_end_line,
        files: composed_files,
        slots: all_slots,
        translated_slots,
        structure_rejected,
        structure_rejected_diags,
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
        "XeLaTeX is required for DeepSeek A/B live benchmark"
    );
    tc
}

// ── Report Data Structures ─────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct EnginePaperMetrics {
    engine: String,
    total_translatable: usize,
    leaks_detected: usize,
    leak_categories: BTreeMap<String, usize>,
    segments_sent: usize,
    leak_overlap_sent: usize,
    divergent_sent: usize,
    caption_sent: usize,
    heading_sent: usize,
    paragraph_sent: usize,
    segments_translated: usize,
    translated_slots_placed: usize,
    api_errors: usize,
    placeholder_errors: usize,
    structure_rejected: usize,
    input_tokens: u64,
    output_tokens: u64,
    api_wall_ms: u64,
    zh_engine: String,
    zh_outcome: String,
    zh_has_pdf: bool,
    zh_compile_ms: u64,
    zh_total_errors: usize,
    actionable_total: usize,
    actionable_segment: usize,
    actionable_preamble: usize,
    actionable_other: usize,
    inherited_errors: usize,
    compile_pass: bool,
    status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PaperAbResult {
    paper: String,
    category: String,
    title: String,
    bucket: String,
    root: String,
    tex_files: usize,
    total_lines: usize,
    table_count: usize,
    complex_table_count: usize,
    math_env_count: usize,
    macro_def_count: usize,
    preamble_macros_inferred: usize,
    preamble_envs_inferred: usize,
    divergent_segments: usize,
    en_engine: String,
    en_outcome: String,
    en_errors: usize,
    en_compile_ms: u64,
    legacy: EnginePaperMetrics,
    cst: EnginePaperMetrics,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct EngineAggregate {
    papers_tested: usize,
    total_translatable: usize,
    total_leaks: usize,
    leak_categories: BTreeMap<String, usize>,
    segments_sent: usize,
    segments_translated: usize,
    translated_slots_placed: usize,
    api_errors: usize,
    placeholder_errors: usize,
    structure_rejected: usize,
    compile_pass_count: usize,
    compile_pass_rate_pct: f64,
    actionable_total: usize,
    actionable_segment: usize,
    actionable_preamble: usize,
    actionable_other: usize,
    inherited_errors: usize,
    input_tokens: u64,
    output_tokens: u64,
    api_wall_ms: u64,
    compile_wall_ms: u64,
}

impl EngineAggregate {
    fn add(&mut self, m: &EnginePaperMetrics) {
        self.papers_tested += 1;
        self.total_translatable += m.total_translatable;
        self.total_leaks += m.leaks_detected;
        for (k, &v) in &m.leak_categories {
            *self.leak_categories.entry(k.clone()).or_insert(0) += v;
        }
        self.segments_sent += m.segments_sent;
        self.segments_translated += m.segments_translated;
        self.translated_slots_placed += m.translated_slots_placed;
        self.api_errors += m.api_errors;
        self.placeholder_errors += m.placeholder_errors;
        self.structure_rejected += m.structure_rejected;
        if m.compile_pass {
            self.compile_pass_count += 1;
        }
        self.actionable_total += m.actionable_total;
        self.actionable_segment += m.actionable_segment;
        self.actionable_preamble += m.actionable_preamble;
        self.actionable_other += m.actionable_other;
        self.inherited_errors += m.inherited_errors;
        self.input_tokens += m.input_tokens;
        self.output_tokens += m.output_tokens;
        self.api_wall_ms += m.api_wall_ms;
        self.compile_wall_ms += m.zh_compile_ms;
        self.compile_pass_rate_pct = if self.papers_tested > 0 {
            (self.compile_pass_count as f64) * 100.0 / (self.papers_tested as f64)
        } else {
            0.0
        };
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeepSeekAbReport {
    toolchain: String,
    model: String,
    base_url: String,
    temperature: f32,
    concurrency: usize,
    max_segs_per_paper: usize,
    candidates_prescanned: usize,
    en_baselines_skipped: usize,
    papers_tested: usize,
    leaky_papers_tested: usize,
    clean_papers_tested: usize,
    total_wall_ms: u64,
    legacy: EngineAggregate,
    cst: EngineAggregate,
    papers: Vec<PaperAbResult>,
    diagnostics: Vec<DiagnosticExample>,
}

// ── Per-engine runner for one paper ────────────────────────────────────

struct EngineRunOutput {
    metrics: EnginePaperMetrics,
    diagnostics: Vec<DiagnosticExample>,
}

#[allow(clippy::too_many_arguments)]
async fn run_engine_on_paper(
    tc: &Toolchain,
    work_dir: &Path,
    paper_id: &str,
    root_rel: &str,
    files: &[ProjectFile],
    legacy_docs: &[DocumentModel],
    cst_docs: &[DocumentModel],
    preamble: &PreambleIndex,
    engine: LatexEngine,
    leaks_detected: usize,
    leak_categories: BTreeMap<String, usize>,
    en_build: &BuiltErrors,
    translator: Arc<dyn Translator>,
    max_segs: usize,
    concurrency: usize,
    timeout: Duration,
) -> EngineRunOutput {
    let (tasks, sel_stats) =
        select_segments_for_engine(files, legacy_docs, cst_docs, preamble, engine, max_segs);

    eprintln!(
        "    [{}] translating {}/{} segments (leak_overlap={}, divergent={}, caption={}, heading={}, para={})...",
        engine_label(engine),
        tasks.len(),
        sel_stats.total_translatable,
        sel_stats.leak_overlap_picked,
        sel_stats.divergent_picked,
        sel_stats.caption_picked,
        sel_stats.heading_picked,
        sel_stats.paragraph_picked,
    );

    let live = run_live_translations(
        paper_id,
        engine,
        preamble,
        tasks,
        translator,
        concurrency,
    )
    .await;

    let docs = match engine {
        LatexEngine::Legacy => legacy_docs,
        LatexEngine::Cst => cst_docs,
    };
    let mirror = prepare_live_mirror(
        paper_id,
        root_rel,
        files,
        docs,
        engine,
        &live.translations,
    );

    let folder = match engine {
        LatexEngine::Legacy => ".biwrite/zh-legacy",
        LatexEngine::Cst => ".biwrite/zh-cst",
    };
    let zh_build = compile_mirror(tc, work_dir, &mirror, folder, timeout).await;

    let classified = mirror_repair::classify_errors(
        &zh_build.errors,
        &en_build.errors,
        &mirror.slots,
        root_rel,
        mirror.preamble_end_line,
    );
    let actionable: Vec<&ClassifiedError> = classified
        .iter()
        .filter(|c| c.origin != ErrorOrigin::InheritedSource)
        .collect();
    let inherited_errors = classified.len() - actionable.len();
    let actionable_segment = actionable
        .iter()
        .filter(|c| c.origin == ErrorOrigin::TranslationSegment)
        .count();
    let actionable_preamble = actionable
        .iter()
        .filter(|c| c.origin == ErrorOrigin::MirrorPreamble)
        .count();
    let actionable_other = actionable
        .iter()
        .filter(|c| c.origin == ErrorOrigin::MirrorOther)
        .count();

    let compile_pass =
        zh_build.has_pdf && zh_build.outcome != Outcome::TimedOut && actionable.is_empty();
    let status = if compile_pass {
        "PASS"
    } else if actionable_segment > 0 {
        "SEGMENT_ERROR"
    } else if actionable_preamble > 0 {
        "PREAMBLE_COMPAT"
    } else if zh_build.outcome == Outcome::TimedOut {
        "TIMEOUT"
    } else {
        "MIRROR_OTHER"
    };

    let mut diagnostics = Vec::new();
    let slot_by_id: HashMap<&str, &MirrorSlot> = mirror
        .slots
        .iter()
        .map(|s| (s.slot_id.as_str(), s))
        .collect();

    // Capture concrete actionable TeX errors first (highest signal).
    for ce in actionable.iter().take(6) {
        let slot = ce
            .slot_id
            .as_deref()
            .and_then(|id| slot_by_id.get(id).copied());
        let err_msg = if ce.error.context.trim().is_empty() {
            format!("[{}] {}", origin_label(ce.origin), ce.error.message)
        } else {
            format!(
                "[{}] {} | ctx: {}",
                origin_label(ce.origin),
                ce.error.message,
                preview(&ce.error.context, 140)
            )
        };
        diagnostics.push(DiagnosticExample {
            paper: paper_id.to_owned(),
            engine: engine_label(engine).to_owned(),
            category: format!("tex_{}", origin_label(ce.origin)),
            file: ce
                .error
                .file
                .clone()
                .unwrap_or_else(|| root_rel.to_owned()),
            line: ce.error.line.or(ce.error.file_line),
            slot_id: ce.slot_id.clone(),
            kind: slot.map(|s| kind_label(s.kind).to_owned()),
            priority: None,
            error: err_msg,
            original_preview: slot.map(|s| preview(&s.original, 200)),
            masked_preview: None,
            translation_preview: slot.map(|s| preview(&s.translation, 200)),
        });
    }
    diagnostics.extend(live.diagnostics);
    diagnostics.extend(mirror.structure_rejected_diags);

    eprintln!(
        "    [{}] done: {} | translated={}/{} ph_err={} api_err={} struct_rej={} | XeLaTeX={:?} pdf={} act={} (seg={}, pre={}, oth={}) inh={} | tok={}in/{}out | api={}ms tex={}ms",
        engine_label(engine),
        status,
        live.segments_translated,
        live.segments_sent,
        live.placeholder_errors,
        live.api_errors,
        mirror.structure_rejected,
        zh_build.outcome,
        zh_build.has_pdf,
        actionable.len(),
        actionable_segment,
        actionable_preamble,
        actionable_other,
        inherited_errors,
        live.usage.input_tokens,
        live.usage.output_tokens,
        live.api_wall_ms,
        zh_build.duration_ms,
    );

    let metrics = EnginePaperMetrics {
        engine: engine_label(engine).to_owned(),
        total_translatable: sel_stats.total_translatable,
        leaks_detected,
        leak_categories,
        segments_sent: live.segments_sent,
        leak_overlap_sent: sel_stats.leak_overlap_picked,
        divergent_sent: sel_stats.divergent_picked,
        caption_sent: sel_stats.caption_picked,
        heading_sent: sel_stats.heading_picked,
        paragraph_sent: sel_stats.paragraph_picked,
        segments_translated: live.segments_translated,
        translated_slots_placed: mirror.translated_slots,
        api_errors: live.api_errors,
        placeholder_errors: live.placeholder_errors,
        structure_rejected: mirror.structure_rejected,
        input_tokens: live.usage.input_tokens,
        output_tokens: live.usage.output_tokens,
        api_wall_ms: live.api_wall_ms,
        zh_engine: mirror.mirror_engine.as_str().to_owned(),
        zh_outcome: format!("{:?}", zh_build.outcome),
        zh_has_pdf: zh_build.has_pdf,
        zh_compile_ms: zh_build.duration_ms,
        zh_total_errors: zh_build.errors.len(),
        actionable_total: actionable.len(),
        actionable_segment,
        actionable_preamble,
        actionable_other,
        inherited_errors,
        compile_pass,
        status: status.to_owned(),
    };

    EngineRunOutput {
        metrics,
        diagnostics,
    }
}

// ── Report generation ──────────────────────────────────────────────────

fn md_escape(s: &str) -> String {
    s.replace('|', "\\|").replace('`', "'").replace('\n', " ⏎ ")
}

fn select_top_diagnostics(all: &[DiagnosticExample], limit: usize) -> Vec<DiagnosticExample> {
    // Prioritize diverse, concrete failure categories:
    // 1. TeX translation_segment / mirror_other errors
    // 2. Placeholder restore errors
    // 3. Compose structure rejections
    // 4. API errors (e.g. cut-off due to giant leaked blocks)
    // 5. TeX mirror_preamble errors
    let rank = |cat: &str| -> usize {
        match cat {
            "tex_translation_segment" => 0,
            "placeholder_restore_error" => 1,
            "compose_structure_rejected" => 2,
            "tex_mirror_other" => 3,
            "deepseek_api_error" => 4,
            "tex_mirror_preamble" => 5,
            _ => 6,
        }
    };
    let mut indexed: Vec<(usize, &DiagnosticExample)> = all.iter().enumerate().collect();
    indexed.sort_by_key(|(i, d)| (rank(&d.category), d.engine != "legacy", *i));

    // Take up to `limit` while keeping variety across papers & categories.
    let mut picked = Vec::new();
    let mut per_key: HashMap<(String, String, String), usize> = HashMap::new();
    for (_, d) in &indexed {
        if picked.len() >= limit {
            break;
        }
        let key = (d.paper.clone(), d.engine.clone(), d.category.clone());
        let count = per_key.entry(key).or_insert(0);
        if *count >= 2 {
            continue;
        }
        *count += 1;
        picked.push((*d).clone());
    }
    if picked.len() < limit {
        for (_, d) in &indexed {
            if picked.len() >= limit {
                break;
            }
            if !picked.iter().any(|p| {
                p.paper == d.paper
                    && p.engine == d.engine
                    && p.file == d.file
                    && p.line == d.line
                    && p.error == d.error
            }) {
                picked.push((*d).clone());
            }
        }
    }
    picked
}

fn write_reports(dir: &Path, report: &DeepSeekAbReport, secret_check: &str) {
    let json = serde_json::to_string_pretty(report).expect("serialize JSON report");
    assert!(
        !json.contains(secret_check),
        "SECURITY VIOLATION: API key found in JSON report!"
    );
    fs::write(dir.join("deepseek-ab-report.json"), &json).expect("write JSON report");

    let l = &report.legacy;
    let c = &report.cst;

    let mut md = String::new();
    md.push_str("# BiWrite DeepSeek Live A/B Benchmark — Legacy vs CST (`PreambleIndex`)\n\n");
    md.push_str(&format!(
        "- **Toolchain**: `{}`\n\
         - **Model**: `{}` (`{}` | `temperature={}` | concurrency=`{}`)\n\
         - **Segment Budget**: up to **{}** segments/paper/engine (100% if paper has ≤ {})\n\
         - **Candidate Papers Prescanned**: **{}** (EN baselines skipped due to EN build failure: **{}**)\n\
         - **Compiling Papers Tested (EN Baseline OK)**: **{}** (**{}** leaky complex-table papers + **{}** clean complex-table papers)\n\
         - **Total Wall-Clock Time**: **{:.1} s** ({} ms)\n\n",
        report.toolchain,
        report.model,
        report.base_url,
        report.temperature,
        report.concurrency,
        report.max_segs_per_paper,
        report.max_segs_per_paper,
        report.candidates_prescanned,
        report.en_baselines_skipped,
        report.papers_tested,
        report.leaky_papers_tested,
        report.clean_papers_tested,
        (report.total_wall_ms as f64) / 1000.0,
        report.total_wall_ms,
    ));

    // Aggregate A/B Table
    md.push_str("## Aggregate A/B Comparison (Legacy vs CST + PreambleIndex)\n\n");
    md.push_str("| Metric | `LatexEngine::Legacy` | `LatexEngine::Cst` | Delta (CST − Legacy) |\n");
    md.push_str("|---|---:|---:|---:|\n");

    let signed_delta = |a: usize, b: usize| -> String {
        let d = (b as isize) - (a as isize);
        if d > 0 {
            format!("+{d}")
        } else {
            format!("{d}")
        }
    };
    let signed_delta_u64 = |a: u64, b: u64| -> String {
        let d = (b as i128) - (a as i128);
        if d > 0 {
            format!("+{d}")
        } else {
            format!("{d}")
        }
    };

    md.push_str(&format!(
        "| Papers tested (EN baseline OK) | {} | {} | 0 |\n\
         | Total translatable segments (corpus subset) | {} | {} | {} |\n\
         | Level-1 segmentation leak signals | **{}** | **{}** | **{}** |\n\
         | Segments sent to real DeepSeek API | {} | {} | {} |\n\
         | Segments restored cleanly | {} | {} | {} |\n\
         | DeepSeek API errors (net/rate/cutoff) | {} | {} | {} |\n\
         | **Placeholder restore failures (`Protector::restore`)** | **{}** | **{}** | **{}** |\n\
         | **`compose::verify` structure rejections** | **{}** | **{}** | **{}** |\n\
         | **XeLaTeX Chinese PDF compile PASS** | **{} / {} ({:.1}%)** | **{} / {} ({:.1}%)** | **{:+.1} pp** |\n\
         | **Total actionable TeX errors** | **{}** | **{}** | **{}** |\n\
         | ↳ `TranslationSegment` errors | {} | {} | {} |\n\
         | ↳ `MirrorPreamble` errors | {} | {} | {} |\n\
         | ↳ `MirrorOther` errors | {} | {} | {} |\n\
         | Inherited source errors (excluded) | {} | {} | {} |\n\
         | DeepSeek input tokens | {} | {} | {} |\n\
         | DeepSeek output tokens | {} | {} | {} |\n\
         | DeepSeek API wall-clock time (ms) | {} | {} | {} |\n\
         | XeLaTeX compile time (ms) | {} | {} | {} |\n\n",
        l.papers_tested,
        c.papers_tested,
        l.total_translatable,
        c.total_translatable,
        signed_delta(l.total_translatable, c.total_translatable),
        l.total_leaks,
        c.total_leaks,
        signed_delta(l.total_leaks, c.total_leaks),
        l.segments_sent,
        c.segments_sent,
        signed_delta(l.segments_sent, c.segments_sent),
        l.segments_translated,
        c.segments_translated,
        signed_delta(l.segments_translated, c.segments_translated),
        l.api_errors,
        c.api_errors,
        signed_delta(l.api_errors, c.api_errors),
        l.placeholder_errors,
        c.placeholder_errors,
        signed_delta(l.placeholder_errors, c.placeholder_errors),
        l.structure_rejected,
        c.structure_rejected,
        signed_delta(l.structure_rejected, c.structure_rejected),
        l.compile_pass_count,
        l.papers_tested,
        l.compile_pass_rate_pct,
        c.compile_pass_count,
        c.papers_tested,
        c.compile_pass_rate_pct,
        c.compile_pass_rate_pct - l.compile_pass_rate_pct,
        l.actionable_total,
        c.actionable_total,
        signed_delta(l.actionable_total, c.actionable_total),
        l.actionable_segment,
        c.actionable_segment,
        signed_delta(l.actionable_segment, c.actionable_segment),
        l.actionable_preamble,
        c.actionable_preamble,
        signed_delta(l.actionable_preamble, c.actionable_preamble),
        l.actionable_other,
        c.actionable_other,
        signed_delta(l.actionable_other, c.actionable_other),
        l.inherited_errors,
        c.inherited_errors,
        signed_delta(l.inherited_errors, c.inherited_errors),
        l.input_tokens,
        c.input_tokens,
        signed_delta_u64(l.input_tokens, c.input_tokens),
        l.output_tokens,
        c.output_tokens,
        signed_delta_u64(l.output_tokens, c.output_tokens),
        l.api_wall_ms,
        c.api_wall_ms,
        signed_delta_u64(l.api_wall_ms, c.api_wall_ms),
        l.compile_wall_ms,
        c.compile_wall_ms,
        signed_delta_u64(l.compile_wall_ms, c.compile_wall_ms),
    ));

    // Leak breakdown
    if !l.leak_categories.is_empty() || !c.leak_categories.is_empty() {
        md.push_str("### Level-1 Leak Breakdown on Tested Papers\n\n");
        md.push_str("| Leak Category | Legacy | CST |\n|---|---:|---:|\n");
        let mut all_cats: Vec<String> = l
            .leak_categories
            .keys()
            .chain(c.leak_categories.keys())
            .cloned()
            .collect();
        all_cats.sort();
        all_cats.dedup();
        for cat in all_cats {
            let lv = l.leak_categories.get(&cat).copied().unwrap_or(0);
            let cv = c.leak_categories.get(&cat).copied().unwrap_or(0);
            md.push_str(&format!("| `{cat}` | {lv} | {cv} |\n"));
        }
        md.push('\n');
    }

    // Per-paper side-by-side table
    md.push_str("## Per-Paper Side-by-Side Results\n\n");
    md.push_str(
        "| Paper | Cat | Bucket | Lines | Complex Tables | Leaks (L→C) | Div Segs | Legacy (Sent / PH / Rej / Status / ActErr) | CST (Sent / PH / Rej / Status / ActErr) |\n",
    );
    md.push_str("|---|---|---|---:|---:|---:|---:|---|---|\n");
    for p in &report.papers {
        let leg = format!(
            "{} / {} / {} / `{}` / {} ({}s/{}p/{}o)",
            p.legacy.segments_sent,
            p.legacy.placeholder_errors,
            p.legacy.structure_rejected,
            p.legacy.status,
            p.legacy.actionable_total,
            p.legacy.actionable_segment,
            p.legacy.actionable_preamble,
            p.legacy.actionable_other,
        );
        let cst = format!(
            "{} / {} / {} / `{}` / {} ({}s/{}p/{}o)",
            p.cst.segments_sent,
            p.cst.placeholder_errors,
            p.cst.structure_rejected,
            p.cst.status,
            p.cst.actionable_total,
            p.cst.actionable_segment,
            p.cst.actionable_preamble,
            p.cst.actionable_other,
        );
        md.push_str(&format!(
            "| `{}` | `{}` | `{}` | {} | {} | {} → {} | {} | {} | {} |\n",
            p.paper,
            p.category,
            p.bucket,
            p.total_lines,
            p.complex_table_count,
            p.legacy.leaks_detected,
            p.cst.leaks_detected,
            p.divergent_segments,
            leg,
            cst,
        ));
    }
    md.push('\n');

    // Concrete real failure diagnostics (up to 15)
    let top_diags = select_top_diagnostics(&report.diagnostics, 15);
    md.push_str(&format!(
        "## Concrete Real Failure Diagnostics ({} of {} total)\n\n",
        top_diags.len(),
        report.diagnostics.len()
    ));
    if top_diags.is_empty() {
        md.push_str("_No placeholder, structure, API, or actionable XeLaTeX errors occurred in either engine._\n\n");
    } else {
        for (idx, d) in top_diags.iter().enumerate() {
            let loc = match d.line {
                Some(line) => format!("{}:{line}", d.file),
                None => d.file.clone(),
            };
            md.push_str(&format!(
                "### {}. `{}` · `{}` · `{}` (`{}`)\n\n",
                idx + 1,
                d.paper,
                d.engine,
                d.category,
                loc
            ));
            if let Some(slot_id) = &d.slot_id {
                md.push_str(&format!("- **Slot**: `{slot_id}`"));
                if let Some(kind) = &d.kind {
                    md.push_str(&format!(" (`{kind}`)"));
                }
                md.push('\n');
            } else if let Some(kind) = &d.kind {
                md.push_str(&format!(
                    "- **Kind**: `{kind}`{}\n",
                    d.priority
                        .as_deref()
                        .map(|p| format!(" (priority: `{p}`)"))
                        .unwrap_or_default()
                ));
            }
            md.push_str(&format!("- **Error**: {}\n", md_escape(&d.error)));
            if let Some(orig) = &d.original_preview {
                md.push_str(&format!("- **Original**: `{}`\n", md_escape(orig)));
            }
            if let Some(masked) = &d.masked_preview {
                md.push_str(&format!("- **Masked sent to DeepSeek**: `{}`\n", md_escape(masked)));
            }
            if let Some(trans) = &d.translation_preview {
                md.push_str(&format!("- **DeepSeek output / mirror**: `{}`\n", md_escape(trans)));
            }
            md.push('\n');
        }
    }

    assert!(
        !md.contains(secret_check),
        "SECURITY VIOLATION: API key found in Markdown report!"
    );
    fs::write(dir.join("deepseek-ab-report.md"), md).expect("write Markdown report");
}

// ── Main live A/B benchmark test ───────────────────────────────────────

#[tokio::test]
#[ignore = "needs local arXiv corpus, TeX Live, and DEEPSEEK_API_KEY"]
async fn ab_deepseek_live_legacy_vs_cst() {
    let started = Instant::now();

    // 1. Read DeepSeek API key strictly from runtime env (never hardcode or print!).
    let api_key = env::var("DEEPSEEK_API_KEY")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .expect(
            "DEEPSEEK_API_KEY environment variable is required to run ab_deepseek_live_legacy_vs_cst",
        );
    let secret_check = api_key.clone();

    let target_papers = env_usize("BIWRITE_DEEPSEEK_PAPERS", 10);
    let max_segs = env_usize("BIWRITE_DEEPSEEK_MAX_SEGS", 35);
    let concurrency = env_usize("BIWRITE_DEEPSEEK_CONCURRENCY", 8);
    let timeout = Duration::from_secs(env_usize("BIWRITE_ARXIV_TIMEOUT_SECS", 75) as u64);

    // 2. Build real BiWrite production DeepSeek translator via `biwrite_providers`.
    let base_url = "https://api.deepseek.com/v1".to_owned();
    let model = "deepseek-chat".to_owned();
    let temperature = 0.1_f32;
    let config = ProviderConfig {
        id: "deepseek-bench".into(),
        name: "DeepSeek Bench".into(),
        kind: ProviderKind::OpenaiCompatible,
        base_url: base_url.clone(),
        model: model.clone(),
        temperature,
        effort: Effort::Low,
        wire_api: WireApi::Chat,
        service_tier: None,
        key_concurrency: Some(u32::try_from(concurrency).unwrap_or(8)),
        max_retries: Some(3),
        long_context: None,
    }
    .validated()
    .expect("valid DeepSeek ProviderConfig");

    let keys: KeyFn = Arc::new(move || Ok(vec![api_key.clone()]));
    let translator =
        build_translator(&config, keys, Arc::new(DefaultPrompts)).expect("build DeepSeek translator");

    // 3. Detect TeX Live / XeLaTeX toolchain & read arXiv manifest.
    let tc = require_xelatex_toolchain().await;
    let corpus = corpus_dir();
    let manifest_path = corpus.join("manifest.json");
    let manifest_raw = fs::read_to_string(&manifest_path)
        .unwrap_or_else(|e| panic!("Failed to read {}: {e}", manifest_path.display()));
    let manifest: Manifest = serde_json::from_str(&manifest_raw).expect("parse manifest.json");

    // 4. Filter & Level-1 prescan candidate complex-table AI papers.
    let papers_root = corpus.join("papers");
    let mut eligible: Vec<(ManifestPaper, PathBuf)> = manifest
        .papers
        .into_iter()
        .filter(|p| {
            p.status == "ok"
                && is_ai_category(&p.category)
                && p.complex_table_count >= 20
                && (400..=4500).contains(&p.total_lines)
        })
        .filter_map(|p| {
            let dir = papers_root.join(&p.dir);
            dir.is_dir().then_some((p, dir))
        })
        .collect();
    eligible.sort_by(|a, b| {
        b.0.complex_table_count
            .cmp(&a.0.complex_table_count)
            .then_with(|| a.0.id.cmp(&b.0.id))
    });

    eprintln!(
        "\n=== DeepSeek Live A/B Benchmark (Legacy vs CST) ===\n\
         Target papers: {target_papers} | Max segs/paper/engine: {max_segs} | Concurrency: {concurrency}\n\
         Prescanning {} complex-table AI candidate papers (complexTableCount >= 20, lines 400..=4500)...",
        eligible.len()
    );

    let mut leaky_pool: Vec<PaperPrescan> = Vec::new();
    let mut clean_pool: Vec<PaperPrescan> = Vec::new();
    let mut prescanned = 0usize;
    for (meta, dir) in eligible {
        if let Some(scan) = prescan_paper(meta, dir) {
            prescanned += 1;
            if scan.legacy_leaks > 0 {
                leaky_pool.push(scan);
            } else {
                clean_pool.push(scan);
            }
        }
    }
    leaky_pool.sort_by(|a, b| {
        leaky_score(b)
            .cmp(&leaky_score(a))
            .then_with(|| a.meta.id.cmp(&b.meta.id))
    });
    clean_pool.sort_by(|a, b| {
        clean_score(b)
            .cmp(&clean_score(a))
            .then_with(|| a.meta.id.cmp(&b.meta.id))
    });

    eprintln!(
        "Prescanned {prescanned} valid papers: {} with real Legacy leaks, {} clean complex-table papers.",
        leaky_pool.len(),
        clean_pool.len()
    );

    // At least half (60% rounded up, min ceil(N/2)) from leaky complex-table pool,
    // remainder from clean complex-table pool.
    let leaky_quota = ((target_papers * 6).div_ceil(10)).max(target_papers.div_ceil(2));
    let clean_quota = target_papers.saturating_sub(leaky_quota);

    let scratch_root = corpus.join("scratch-ab-deepseek");
    let _ = fs::remove_dir_all(&scratch_root);
    fs::create_dir_all(&scratch_root).expect("create scratch-ab-deepseek");

    let mut tested_papers: Vec<PaperAbResult> = Vec::new();
    let mut all_diagnostics: Vec<DiagnosticExample> = Vec::new();
    let mut legacy_agg = EngineAggregate::default();
    let mut cst_agg = EngineAggregate::default();
    let mut en_baselines_skipped = 0usize;
    let mut leaky_tested = 0usize;
    let mut clean_tested = 0usize;
    let mut tried_ids: HashSet<String> = HashSet::new();

    // Ordered queue: try leaky pool up to leaky_quota, then clean pool up to clean_quota,
    // then spill over to either pool if needed to reach target_papers.
    let mut phases: Vec<(&'static str, Vec<PaperPrescan>, usize)> = vec![
        ("leaky_complex_table", leaky_pool, leaky_quota),
        ("clean_complex_table", clean_pool, clean_quota),
    ];

    for pass in 0..2 {
        for (bucket_name, pool, quota) in &mut phases {
            let bucket_target = if pass == 0 { *quota } else { target_papers };
            for cand in pool.iter() {
                if tested_papers.len() >= target_papers {
                    break;
                }
                let bucket_done = if *bucket_name == "leaky_complex_table" {
                    leaky_tested
                } else {
                    clean_tested
                };
                if pass == 0 && bucket_done >= bucket_target {
                    break;
                }
                if !tried_ids.insert(cand.meta.id.clone()) {
                    continue;
                }

                let work_dir = scratch_root.join(&cand.meta.id);
                copy_dir_all(&cand.paper_dir, &work_dir).expect("copy paper to scratch");

                let Some((root_rel, files)) = load_project_files(&work_dir) else {
                    let _ = fs::remove_dir_all(&work_dir);
                    continue;
                };
                let root_path = work_dir.join(&root_rel);
                let root_text = &files[0].text;
                let en_engine = project_engine(&root_path, root_text);

                eprintln!(
                    "\n[candidate {} | {} | ctbl={} lines={} leaks={}->{} div={}] Verifying EN baseline ({})...",
                    cand.meta.id,
                    cand.meta.category,
                    cand.meta.complex_table_count,
                    cand.meta.total_lines,
                    cand.legacy_leaks,
                    cand.cst_leaks,
                    cand.divergent_segments,
                    en_engine.as_str(),
                );

                // Verify English baseline compiles cleanly BEFORE spending DeepSeek tokens!
                let en_build = compile_baseline(&tc, &work_dir, &root_rel, en_engine, timeout).await;
                if !en_build.has_pdf || en_build.outcome == Outcome::TimedOut {
                    en_baselines_skipped += 1;
                    eprintln!(
                        "  -> SKIPPED (EN baseline failed: {:?}, pdf={}, {}ms, top_err={:?})",
                        en_build.outcome,
                        en_build.has_pdf,
                        en_build.duration_ms,
                        en_build.errors.first().map(|e| preview(&e.message, 80)),
                    );
                    let _ = fs::remove_dir_all(&work_dir);
                    continue;
                }

                eprintln!(
                    "  -> EN baseline OK ({:?}, {}err, {}ms). Running Paper #{}/{} through DeepSeek Legacy vs CST...",
                    en_build.outcome,
                    en_build.errors.len(),
                    en_build.duration_ms,
                    tested_papers.len() + 1,
                    target_papers,
                );

                let preamble = build_project_preamble(&files);
                let legacy_docs = build_docs(&files, LatexEngine::Legacy, None);
                let cst_docs = build_docs(&files, LatexEngine::Cst, Some(&preamble));

                let legacy_out = run_engine_on_paper(
                    &tc,
                    &work_dir,
                    &cand.meta.id,
                    &root_rel,
                    &files,
                    &legacy_docs,
                    &cst_docs,
                    &preamble,
                    LatexEngine::Legacy,
                    cand.legacy_leaks,
                    cand.legacy_leak_cats.clone(),
                    &en_build,
                    Arc::clone(&translator),
                    max_segs,
                    concurrency,
                    timeout,
                )
                .await;

                let cst_out = run_engine_on_paper(
                    &tc,
                    &work_dir,
                    &cand.meta.id,
                    &root_rel,
                    &files,
                    &legacy_docs,
                    &cst_docs,
                    &preamble,
                    LatexEngine::Cst,
                    cand.cst_leaks,
                    cand.cst_leak_cats.clone(),
                    &en_build,
                    Arc::clone(&translator),
                    max_segs,
                    concurrency,
                    timeout,
                )
                .await;

                legacy_agg.add(&legacy_out.metrics);
                cst_agg.add(&cst_out.metrics);
                all_diagnostics.extend(legacy_out.diagnostics);
                all_diagnostics.extend(cst_out.diagnostics);

                if *bucket_name == "leaky_complex_table" {
                    leaky_tested += 1;
                } else {
                    clean_tested += 1;
                }

                tested_papers.push(PaperAbResult {
                    paper: cand.meta.id.clone(),
                    category: cand.meta.category.clone(),
                    title: cand.meta.title.clone(),
                    bucket: (*bucket_name).to_owned(),
                    root: root_rel,
                    tex_files: files.len().max(cand.meta.tex_files),
                    total_lines: cand.meta.total_lines,
                    table_count: cand.meta.table_count,
                    complex_table_count: cand.meta.complex_table_count,
                    math_env_count: cand.meta.math_env_count,
                    macro_def_count: cand.meta.macro_def_count,
                    preamble_macros_inferred: cand.preamble_macros,
                    preamble_envs_inferred: cand.preamble_envs,
                    divergent_segments: cand.divergent_segments,
                    en_engine: en_engine.as_str().to_owned(),
                    en_outcome: format!("{:?}", en_build.outcome),
                    en_errors: en_build.errors.len(),
                    en_compile_ms: en_build.duration_ms,
                    legacy: legacy_out.metrics,
                    cst: cst_out.metrics,
                });

                let _ = fs::remove_dir_all(&work_dir);
            }
        }
    }

    let _ = fs::remove_dir_all(&scratch_root);

    assert!(
        !tested_papers.is_empty(),
        "No compiling papers could be tested!"
    );

    let report = DeepSeekAbReport {
        toolchain: format!("{} ({})", tc.distribution, tc.bin.display()),
        model,
        base_url,
        temperature,
        concurrency,
        max_segs_per_paper: max_segs,
        candidates_prescanned: prescanned,
        en_baselines_skipped,
        papers_tested: tested_papers.len(),
        leaky_papers_tested: leaky_tested,
        clean_papers_tested: clean_tested,
        total_wall_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        legacy: legacy_agg,
        cst: cst_agg,
        papers: tested_papers,
        diagnostics: all_diagnostics,
    };

    let rep_dir = reports_dir(&corpus);
    write_reports(&rep_dir, &report, &secret_check);

    eprintln!(
        "\n=================================================================\n\
         DeepSeek Live A/B Benchmark Complete ({:.1}s)\n\
         Papers tested: {} (leaky={}, clean={}, EN skipped={})\n\
         LEGACY -> leaks={}, sent={}, api_err={}, ph_err={}, struct_rej={}, PASS={}/{} ({:.1}%), act_err={} (seg={} pre={} oth={}), tok={}in/{}out\n\
         CST    -> leaks={}, sent={}, api_err={}, ph_err={}, struct_rej={}, PASS={}/{} ({:.1}%), act_err={} (seg={} pre={} oth={}), tok={}in/{}out\n\
         Reports: {}/deepseek-ab-report.md & .json\n\
         =================================================================\n",
        (report.total_wall_ms as f64) / 1000.0,
        report.papers_tested,
        report.leaky_papers_tested,
        report.clean_papers_tested,
        report.en_baselines_skipped,
        report.legacy.total_leaks,
        report.legacy.segments_sent,
        report.legacy.api_errors,
        report.legacy.placeholder_errors,
        report.legacy.structure_rejected,
        report.legacy.compile_pass_count,
        report.legacy.papers_tested,
        report.legacy.compile_pass_rate_pct,
        report.legacy.actionable_total,
        report.legacy.actionable_segment,
        report.legacy.actionable_preamble,
        report.legacy.actionable_other,
        report.legacy.input_tokens,
        report.legacy.output_tokens,
        report.cst.total_leaks,
        report.cst.segments_sent,
        report.cst.api_errors,
        report.cst.placeholder_errors,
        report.cst.structure_rejected,
        report.cst.compile_pass_count,
        report.cst.papers_tested,
        report.cst.compile_pass_rate_pct,
        report.cst.actionable_total,
        report.cst.actionable_segment,
        report.cst.actionable_preamble,
        report.cst.actionable_other,
        report.cst.input_tokens,
        report.cst.output_tokens,
        rep_dir.display(),
    );
}
