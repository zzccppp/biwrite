//! Pure logic for diagnosing and repairing a translated (mirror) LaTeX PDF
//! without ever modifying the source document.
//!
//! Architecture invariants:
//! - The source document is strictly read-only. Proposals may only target
//!   translated segment slots (`<segment_fix>`) or a mirror-only preamble
//!   compatibility layer (`<preamble_compat>`).
//! - Every composed mirror file carries an exact `MirrorSlot` map from line
//!   ranges back to `(file, segment_id, source_hash, original, translation)`.
//! - Every model proposal passes programmatic guardrails before acceptance:
//!   structure preservation (`compose`), protected-span preservation (math,
//!   citations, references, labels, URLs), anti-truncation, and
//!   anti-language-reversion checks.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::assist::{DiffPart, block, diff, lines, strip_fence, tag};
use crate::compose::{ComposeError, Insert, compose, fit};
use crate::document::{DocSegment, DocumentModel};
use crate::lang::{Direction, is_cjk};
use crate::mode::Mode;
use crate::protect::{SpanKind, spans};
use crate::repair::{self, TexError};
use crate::segment::SegmentKind;

/// Maximum errors sent to the model in one round.
const MAX_ERRORS: usize = 16;
/// Maximum segment slots sent to the model in one round.
const MAX_SLOTS: usize = 16;
/// Line distance around an error within which translated segments are shown
/// as candidate culprits (catches runaway braces / missing `$` reported a few
/// lines below the offending paragraph).
const SLOT_NEAR_LINES: usize = 15;
/// Lines shown before/after error lines in file excerpts.
const EXCERPT_AROUND: usize = 20;

const MIRROR_SYSTEM: &str = "You are the translated-PDF diagnostic and repair assistant of BiWrite, an academic bilingual LaTeX editor. \
The author's source document is strictly READ-ONLY and must NEVER be edited. \
The translated (mirror) LaTeX PDF failed to compile. Your job is to:\n\
1. Diagnose the exact root cause from the TeX errors, log context, preamble, and source-vs-translation segments.\n\
2. Produce minimal, targeted fixes ONLY to the broken translated segments (or, when the error is a XeLaTeX/LuaLaTeX/ctex preamble compatibility conflict rather than a segment translation error, a minimal mirror-only preamble compatibility patch).\n\
3. Preserve every mathematical formula ($...$, \\(...\\), \\[...\\]), citation (\\cite...), cross-reference (\\ref, \\eqref, \\cref, \\autoref, \\label), URL, and the full semantic meaning of the translation.\n\
4. NEVER delete content, truncate paragraphs, or revert a translated paragraph back to the source language just to silence a TeX error.\n\
5. If an error already exists in the source baseline, do NOT attempt to hide or work around it by corrupting translations — explain it in the diagnosis instead.";

/// One translatable segment mapped into a composed mirror `.tex` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorSlot {
    /// Stable identifier used in prompts and `<segment_fix id="...">`, e.g.
    /// `"main.tex#4"` or `"sections/method.tex#12"`.
    pub slot_id: String,
    /// Project-relative `.tex` file path.
    pub file: String,
    /// 1-based ordinal among translatable segments in `file`.
    pub ordinal: usize,
    /// Engine `SegmentId` when this slot belongs to the open document (`None`
    /// for included files composed from the translation cache).
    pub segment_id: Option<u64>,
    /// Hex content hash of `original`, used to reject stale patches if the
    /// source paragraph changed while diagnosis was running.
    pub source_hash: String,
    pub kind: SegmentKind,
    /// 1-based inclusive line range in the composed mirror file.
    pub mirror_lines: RangeInclusive<usize>,
    /// 1-based inclusive line range in the source file.
    pub source_lines: RangeInclusive<usize>,
    /// Source-language content (strictly read-only reference).
    pub original: String,
    /// Translation currently placed in the mirror (or `original` if kept).
    pub translation: String,
    /// True when the mirror fell back to `original` (untranslated or
    /// structure-rejected).
    pub untranslated: bool,
    /// True when a translation existed but failed `compose::verify`.
    pub structure_rejected: bool,
}

/// Composed mirror of one `.tex` file together with its exact slot line map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappedMirror {
    pub file: String,
    pub text: String,
    pub slots: Vec<MirrorSlot>,
    pub untranslated: usize,
    pub structure_rejected: usize,
}

/// Compose `doc` in the target language using `lookup`, recording exact
/// 1-based line ranges for every translatable segment in both source and
/// composed mirror. Translations that would change document structure fall
/// back to the source text and are marked `structure_rejected = true`.
pub fn compose_mapped<F>(
    file: &str,
    doc: &DocumentModel,
    is_open_doc: bool,
    mut lookup: F,
) -> MappedMirror
where
    F: FnMut(&DocSegment) -> Option<Insert>,
{
    let source_text = doc.text();
    let index: HashMap<_, usize> = doc
        .segments()
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, i))
        .collect();
    let mut keep: HashSet<usize> = HashSet::new();
    let mut rejected: HashSet<usize> = HashSet::new();

    // First determine which segments must fall back to their source to keep
    // segmentation structure intact (mirroring `biwrite_engine::swap::mirror_of`).
    let mut resolved: Vec<Option<Insert>> = doc.segments().iter().map(&mut lookup).collect();
    for _ in 0..=doc.segments().len() {
        let composed = compose(doc, |seg| {
            let i = index[&seg.id];
            if keep.contains(&i) {
                Some(Insert::exact(seg.segment.content(source_text)))
            } else {
                resolved[i]
                    .clone()
                    .or_else(|| Some(Insert::exact(seg.segment.content(source_text))))
            }
        });
        match composed {
            Ok(_) => break,
            Err(ComposeError::Structure { index: bad }) => {
                let last = bad.min(doc.segments().len().saturating_sub(1));
                match (0..=last).rev().find(|i| !keep.contains(i)) {
                    Some(i) => {
                        keep.insert(i);
                        if resolved[i].is_some() {
                            rejected.insert(i);
                        }
                    }
                    None => break,
                }
            }
            Err(ComposeError::NotReady { .. }) => break,
        }
    }

    // Splice once while recording exact byte -> line ranges for every slot.
    let mut out = String::with_capacity(source_text.len() * 2);
    let mut pos = 0usize;
    let mut ordinal = 0usize;
    let mut slots = Vec::new();
    let mut untranslated = 0usize;
    let mut structure_rejected = 0usize;

    for (i, seg) in doc.segments().iter().enumerate() {
        let s = &seg.segment;
        let original = s.content(source_text);
        if !s.kind.is_translatable() || original.trim().is_empty() {
            continue;
        }
        ordinal += 1;
        let is_rejected = rejected.contains(&i);
        let fitted = if keep.contains(&i) {
            None
        } else {
            resolved[i]
                .take()
                .map(|ins| {
                    if ins.exact {
                        ins.text
                    } else {
                        fit(&ins.text, s.kind, doc.mode(), original)
                    }
                })
                .filter(|t| !t.trim().is_empty())
        };
        let (placed, is_untranslated) = match fitted {
            Some(t) => (t, false),
            None => {
                untranslated += 1;
                if is_rejected {
                    structure_rejected += 1;
                }
                (original.to_owned(), true)
            }
        };
        out.push_str(&source_text[pos..s.content.start]);
        let mirror_start = out.len();
        out.push_str(&placed);
        let mirror_end = out.len();
        pos = s.content.end;

        let mirror_lines = inclusive_lines(&out, mirror_start..mirror_end);
        let source_lines = inclusive_lines(source_text, s.content.clone());
        slots.push(MirrorSlot {
            slot_id: format!("{file}#{ordinal}"),
            file: file.to_owned(),
            ordinal,
            segment_id: is_open_doc.then_some(seg.id.0),
            source_hash: seg.hash.to_hex(),
            kind: s.kind,
            mirror_lines,
            source_lines,
            original: original.to_owned(),
            translation: placed,
            untranslated: is_untranslated,
            structure_rejected: is_rejected,
        });
    }
    out.push_str(&source_text[pos..]);

    MappedMirror {
        file: file.to_owned(),
        text: out,
        slots,
        untranslated,
        structure_rejected,
    }
}

fn inclusive_lines(text: &str, range: std::ops::Range<usize>) -> RangeInclusive<usize> {
    let r = repair::lines_of(text, &range);
    r.start..=r.end.saturating_sub(1).max(r.start)
}

/// Classification of where a TeX compilation error originates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorOrigin {
    /// Lies inside (or immediately after) a translated segment and is absent
    /// from the source-language baseline.
    TranslationSegment,
    /// Lies in the preamble or CJK/engine compatibility layer and is absent
    /// from the source-language baseline.
    MirrorPreamble,
    /// Mirror-only error outside a directly matched segment or preamble
    /// (e.g. runaway argument or macro expansion triggered earlier).
    MirrorOther,
    /// Also occurs in the source-language baseline build; not caused by
    /// translation and must NOT be silenced by modifying the original.
    InheritedSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassifiedError {
    pub error: TexError,
    pub origin: ErrorOrigin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
}

/// Classify `mirror_errors` against `baseline_errors` (from the source-language
/// build, if available) and the composed `slots` / preamble end lines.
pub fn classify_errors(
    mirror_errors: &[TexError],
    baseline_errors: &[TexError],
    slots: &[MirrorSlot],
    root_file: &str,
    preamble_end_line: Option<usize>,
) -> Vec<ClassifiedError> {
    // Count baseline errors by `(file, message)` and by `message` alone.
    let mut base_exact: HashMap<(Option<&str>, &str), usize> = HashMap::new();
    let mut base_msg: HashMap<&str, usize> = HashMap::new();
    for e in baseline_errors {
        *base_exact
            .entry((e.file.as_deref(), e.message.as_str()))
            .or_insert(0) += 1;
        *base_msg.entry(e.message.as_str()).or_insert(0) += 1;
    }

    mirror_errors
        .iter()
        .map(|e| {
            let file = e.file.as_deref().unwrap_or(root_file);
            let line = e.line.or(e.file_line);
            let preamble_compat_msg = looks_like_cjk_or_engine_compat(e);

            // An error already present in the source-language baseline build
            // (same file+message, or same message) is inherited from source
            // rather than introduced by translation, unless it explicitly
            // names CJK/XeTeX compatibility machinery.
            if !preamble_compat_msg {
                if let Some(n) = base_exact.get_mut(&(e.file.as_deref(), e.message.as_str()))
                    && *n > 0
                {
                    *n -= 1;
                    if let Some(m) = base_msg.get_mut(e.message.as_str()) {
                        *m = m.saturating_sub(1);
                    }
                    return ClassifiedError {
                        error: e.clone(),
                        origin: ErrorOrigin::InheritedSource,
                        slot_id: None,
                    };
                }
                if let Some(m) = base_msg.get_mut(e.message.as_str())
                    && *m > 0
                {
                    *m -= 1;
                    return ClassifiedError {
                        error: e.clone(),
                        origin: ErrorOrigin::InheritedSource,
                        slot_id: None,
                    };
                }
            }

            let direct_slot = line.and_then(|l| find_slot_at(slots, file, l));
            let is_preamble = file == root_file
                && preamble_end_line.is_some_and(|end| line.is_some_and(|l| l <= end));

            if let Some(slot) = direct_slot {
                ClassifiedError {
                    error: e.clone(),
                    origin: ErrorOrigin::TranslationSegment,
                    slot_id: Some(slot.slot_id.clone()),
                }
            } else if is_preamble || preamble_compat_msg {
                ClassifiedError {
                    error: e.clone(),
                    origin: ErrorOrigin::MirrorPreamble,
                    slot_id: None,
                }
            } else {
                ClassifiedError {
                    error: e.clone(),
                    origin: ErrorOrigin::MirrorOther,
                    slot_id: None,
                }
            }
        })
        .collect()
}

fn find_slot_at<'a>(slots: &'a [MirrorSlot], file: &str, line: usize) -> Option<&'a MirrorSlot> {
    slots
        .iter()
        .find(|s| s.file == file && s.mirror_lines.contains(&line))
        .or_else(|| {
            // An unclosed brace or math delimiter at the end of a paragraph is
            // frequently reported on the blank line immediately after it.
            slots
                .iter()
                .find(|s| s.file == file && *s.mirror_lines.end() + 1 == line)
        })
}

fn looks_like_cjk_or_engine_compat(e: &TexError) -> bool {
    let text = format!("{}\n{}", e.message, e.context);
    [
        "ctex",
        "xeCJK",
        "fontspec",
        "fontenc",
        "inputenc",
        "microtype",
        "Unicode character",
        "Missing character",
        "cannot be found",
        "Option clash for package",
        "pdfoutput",
        "pdfminorversion",
        "XeTeX",
        "LuaTeX",
        "Fandol",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// Select the subset of `slots` relevant to `actionable` errors (direct hits
/// plus nearby translated segments within `SLOT_NEAR_LINES`), in document order.
pub fn relevant_slots<'a>(
    all_slots: &'a [MirrorSlot],
    actionable: &[ClassifiedError],
    root_file: &str,
) -> Vec<&'a MirrorSlot> {
    let mut picked: Vec<&'a MirrorSlot> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();

    // First: directly matched slots.
    for ce in actionable {
        if let Some(id) = &ce.slot_id
            && let Some(slot) = all_slots.iter().find(|s| s.slot_id == *id)
            && seen.insert(slot.slot_id.as_str())
        {
            picked.push(slot);
        }
    }

    // Second: slots near any actionable error line in the same file.
    for ce in actionable {
        let file = ce.error.file.as_deref().unwrap_or(root_file);
        let Some(line) = ce.error.line.or(ce.error.file_line) else {
            continue;
        };
        for slot in all_slots.iter().filter(|s| s.file == file) {
            let start = *slot.mirror_lines.start();
            let end = *slot.mirror_lines.end();
            let dist = if line < start {
                start - line
            } else {
                line.saturating_sub(end)
            };
            if dist <= SLOT_NEAR_LINES && seen.insert(slot.slot_id.as_str()) {
                picked.push(slot);
                if picked.len() >= MAX_SLOTS {
                    break;
                }
            }
        }
        if picked.len() >= MAX_SLOTS {
            break;
        }
    }

    // Third: structure-rejected slots (help explain untranslated gaps).
    for slot in all_slots.iter().filter(|s| s.structure_rejected) {
        if picked.len() >= MAX_SLOTS {
            break;
        }
        if seen.insert(slot.slot_id.as_str()) {
            picked.push(slot);
        }
    }

    // Sort back into document order (`all_slots` order).
    let order: HashMap<&str, usize> = all_slots
        .iter()
        .enumerate()
        .map(|(i, s)| (s.slot_id.as_str(), i))
        .collect();
    picked.sort_by_key(|s| order.get(s.slot_id.as_str()).copied().unwrap_or(usize::MAX));
    picked
}

/// Build numbered excerpts around `error_lines` (1-based) in `text`.
pub fn numbered_excerpt(text: &str, error_lines: &[usize]) -> String {
    let all = repair::split_lines(text);
    if all.is_empty() {
        return String::new();
    }
    let n = all.len();
    let mut spans: Vec<std::ops::Range<usize>> = Vec::new();
    for &line in error_lines {
        let i = line.saturating_sub(1).min(n.saturating_sub(1));
        spans.push(i.saturating_sub(EXCERPT_AROUND)..(i + EXCERPT_AROUND + 1).min(n));
    }
    if spans.is_empty() {
        spans.push(0..n.min(40));
    }
    spans.sort_by_key(|r| r.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
    for r in spans {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
        .into_iter()
        .map(|r| repair::numbered(&all, r))
        .collect::<Vec<_>>()
        .join("\n…\n")
}

/// Numbered preamble of `root_text` (up to and including `\begin{document}`).
pub fn numbered_preamble(root_text: &str) -> String {
    let all = repair::split_lines(root_text);
    let end = repair::begin_document_line(&all)
        .map(|i| i + 1)
        .unwrap_or_else(|| all.len().min(60));
    repair::numbered(&all, 0..end)
}

/// Request context for generating one round of mirror-repair prompt.
#[derive(Clone, Debug)]
pub struct MirrorFixRequest<'a> {
    pub direction: Direction,
    pub engine: &'a str,
    pub cjk_injected: bool,
    pub packages: Option<&'a [String]>,
    pub baseline_errors_count: Option<usize>,
    pub root_file: &'a str,
    pub root_preamble: &'a str,
    pub current_compat_preamble: &'a str,
    pub file_excerpts: &'a [(String, String)],
    pub slots: &'a [&'a MirrorSlot],
    pub actionable_errors: &'a [ClassifiedError],
    pub inherited_errors: &'a [TexError],
    pub translation_issues: &'a [String],
    pub instruction: &'a str,
    pub prior_feedback: &'a [String],
}

const MIRROR_REPLY_FORMAT: &str = "\n\nReply in EXACTLY this XML structure:\n\
<diagnosis_zh>\n\
1 to 4 concise lines in Chinese explaining the root cause(s) of the compilation failure\n\
</diagnosis_zh>\n\
<diagnosis_en>\n\
1 to 4 concise lines in English explaining the same\n\
</diagnosis_en>\n\
For each broken translated segment you repair (zero or more blocks; ONLY use ids from <segments>):\n\
<segment_fix id=\"SLOT_ID\">\n\
<reason_zh>One short sentence in Chinese on what was wrong and fixed in this segment</reason_zh>\n\
<reason_en>One short sentence in English</reason_en>\n\
<translation>\n\
The complete corrected translation for this segment (no line numbers, no XML tags)\n\
</translation>\n\
</segment_fix>\n\
ONLY when the error is a XeLaTeX/LuaLaTeX/ctex preamble compatibility conflict (not a segment error), optionally include a mirror-only preamble patch injected right before \\begin{document} of the translated build (it never modifies the author's source file):\n\
<preamble_compat>\n\
complete mirror-only LaTeX preamble compatibility lines (or omit / leave empty if not needed)\n\
</preamble_compat>\n\
<preamble_reason_zh>One short sentence in Chinese on why this preamble compatibility patch is needed</preamble_reason_zh>\n\
<preamble_reason_en>One short sentence in English</preamble_reason_en>";

/// Construct `(system, user)` prompt messages for one diagnosis/repair round.
pub fn fix_prompt(req: &MirrorFixRequest<'_>) -> (String, String) {
    let (src_lang, tgt_lang) = match req.direction {
        Direction::EnZh => ("English", "Chinese (Simplified)"),
        Direction::ZhEn => ("Chinese (Simplified)", "English"),
    };
    let mut user = String::new();

    // Build environment background.
    let baseline = match req.baseline_errors_count {
        Some(0) => "source-language PDF builds with 0 errors (all errors below were introduced by translation or mirror build environment)".to_owned(),
        Some(n) => format!("source-language PDF has {n} pre-existing error(s) (excluded from <errors> and listed in <inherited_source_errors>)"),
        None => "source-language baseline was not built".to_owned(),
    };
    let env_info = format!(
        "Source language (READ-ONLY): {src_lang}\n\
         Translated PDF language: {tgt_lang}\n\
         Root file: {}\n\
         TeX engine: {}\n\
         Automatic ctex injection (with_chinese): {}\n\
         Source baseline check: {baseline}",
        req.root_file,
        req.engine,
        if req.cjk_injected {
            "yes (\\usepackage[UTF8,scheme=plain]{ctex} added before \\begin{document})"
        } else {
            "no (preamble already loads CJK support or target is English)"
        }
    );
    block(&mut user, "build_environment", &env_info);

    if let Some(pkgs) = req.packages.filter(|p| !p.is_empty()) {
        block(&mut user, "loaded_packages", &pkgs.join(", "));
    }

    if !req.root_preamble.trim().is_empty() {
        user.push_str(&format!(
            "<root_preamble file=\"{}\">\n{}\n</root_preamble>\n\n",
            req.root_file,
            req.root_preamble.trim_matches('\n')
        ));
    }

    if !req.current_compat_preamble.trim().is_empty() {
        block(&mut user, "current_preamble_compat", req.current_compat_preamble);
    }

    // Errors to repair.
    let err_text = req
        .actionable_errors
        .iter()
        .take(MAX_ERRORS)
        .map(format_classified_error)
        .collect::<Vec<_>>()
        .join("\n\n");
    block(&mut user, "errors", &err_text);

    if !req.inherited_errors.is_empty() {
        let inh = req
            .inherited_errors
            .iter()
            .take(8)
            .map(format_tex_error)
            .collect::<Vec<_>>()
            .join("\n\n");
        block(&mut user, "inherited_source_errors", &inh);
    }

    if !req.translation_issues.is_empty() {
        block(&mut user, "translation_pipeline_notes", &req.translation_issues.join("\n"));
    }

    // Mirror excerpts around error lines.
    for (file, excerpt) in req.file_excerpts {
        if !excerpt.trim().is_empty() {
            user.push_str(&format!(
                "<mirror_excerpt file=\"{file}\">\n{}\n</mirror_excerpt>\n\n",
                excerpt.trim_matches('\n')
            ));
        }
    }

    // Affected & nearby segments with read-only original vs current translation.
    if !req.slots.is_empty() {
        user.push_str("<segments>\n");
        for slot in req.slots {
            let kind = match slot.kind {
                SegmentKind::Paragraph => "paragraph",
                SegmentKind::Heading { .. } => "heading",
                SegmentKind::Caption => "caption",
                SegmentKind::Skipped { .. } => "skipped",
            };
            user.push_str(&format!(
                "<segment id=\"{}\" file=\"{}\" kind=\"{kind}\" mirror_lines=\"{}-{}\" untranslated=\"{}\">\n\
                 <original>\n{}\n</original>\n\
                 <translation>\n{}\n</translation>\n\
                 </segment>\n",
                slot.slot_id,
                slot.file,
                slot.mirror_lines.start(),
                slot.mirror_lines.end(),
                slot.untranslated,
                slot.original.trim_matches('\n'),
                slot.translation.trim_matches('\n'),
            ));
        }
        user.push_str("</segments>\n\n");
    }

    if !req.prior_feedback.is_empty() {
        block(&mut user, "previous_round_feedback", &req.prior_feedback.join("\n"));
    }

    if !req.instruction.trim().is_empty() {
        block(&mut user, "instruction", req.instruction);
    }

    user.push_str(
        "Diagnose why the translated LaTeX PDF failed to compile with the errors in <errors>, and repair ONLY the broken translated segments in <segments> (and/or provide <preamble_compat> if the error is a XeLaTeX/ctex preamble conflict). \
         The numbers before | in excerpts are line numbers for reference, not part of the text. \
         Change as little as possible in each segment: fix syntax errors (such as unbalanced braces { }, unescaped _, &, #, %, ^, broken commands, full-width punctuation inside commands, or invalid math delimiters) while keeping all formulas, citations, references, labels and complete meaning intact.",
    );
    user.push_str(&mirror_hints(req.actionable_errors));
    user.push_str(MIRROR_REPLY_FORMAT);
    (MIRROR_SYSTEM.to_owned(), user)
}

fn format_tex_error(e: &TexError) -> String {
    let place = match (&e.file, e.line.or(e.file_line)) {
        (Some(f), Some(l)) => format!("{f}:{l}: "),
        (None, Some(l)) => format!("line {l}: "),
        (Some(f), None) => format!("in {f}: "),
        (None, None) => String::new(),
    };
    let mut out = format!("{place}{}", e.message);
    if !e.context.trim().is_empty() {
        out.push('\n');
        out.push_str(e.context.trim_end());
    }
    out
}

fn format_classified_error(ce: &ClassifiedError) -> String {
    let tag = match (ce.origin, &ce.slot_id) {
        (ErrorOrigin::TranslationSegment, Some(id)) => format!("[segment {id}] "),
        (ErrorOrigin::TranslationSegment, None) => "[translation] ".to_owned(),
        (ErrorOrigin::MirrorPreamble, _) => "[preamble/compat] ".to_owned(),
        (ErrorOrigin::MirrorOther, _) => "[mirror] ".to_owned(),
        (ErrorOrigin::InheritedSource, _) => "[inherited] ".to_owned(),
    };
    format!("{tag}{}", format_tex_error(&ce.error))
}

fn mirror_hints(errors: &[ClassifiedError]) -> String {
    let says = |needle: &str| {
        errors
            .iter()
            .any(|c| c.error.message.contains(needle) || c.error.context.contains(needle))
    };
    let mut out = Vec::new();
    if says("Missing $ inserted") || says("Extra alignment tab") || says("Misplaced alignment tab") {
        out.push(" \"Missing $ inserted\" or alignment tab errors in translations usually come from an unescaped underscore `_`, caret `^`, ampersand `&`, or a missing `$` delimiter in translated prose.");
    }
    if says("Runaway argument")
        || says("Paragraph ended before")
        || says("Too many }'s")
        || says("Missing } inserted")
    {
        out.push(" Brace/runaway errors are often reported a few lines after the offending translated paragraph: check every `{` and `}` inside the preceding segments in <segments>.");
    }
    if says("Undefined color model") {
        out.push(" \"Undefined color model\" in TikZ happens when a color was defined before xcolor loaded.");
    }
    if says("ctex") || says("xeCJK") || says("fontspec") || says("fontenc") || says("inputenc") {
        out.push(" For XeLaTeX/ctex/font package conflicts, prefer a minimal mirror-only <preamble_compat> fix (for example `\\ctexset{...}`, `\\xeCJKsetup{...}`, or macro guards) rather than altering translated prose.");
    }
    out.concat()
}

/// One segment repair proposed by the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentFixProposal {
    pub slot_id: String,
    pub translation: String,
    pub reason_zh: String,
    pub reason_en: String,
}

/// Parsed model reply for one mirror-repair round.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MirrorFixReply {
    pub diagnosis_zh: Vec<String>,
    pub diagnosis_en: Vec<String>,
    pub segment_fixes: Vec<SegmentFixProposal>,
    pub preamble_compat: Option<String>,
    pub preamble_reason_zh: String,
    pub preamble_reason_en: String,
}

/// Parse `<diagnosis_zh>`, `<diagnosis_en>`, `<segment_fix id="...">`, and
/// `<preamble_compat>` blocks from the model reply.
pub fn parse_reply(reply: &str) -> MirrorFixReply {
    let diagnosis_zh = lines(tag(reply, "diagnosis_zh"));
    let diagnosis_en = lines(tag(reply, "diagnosis_en"));
    let preamble_compat = repair::inner(reply, "preamble_compat")
        .map(|s| repair::unnumbered(&s))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let preamble_reason_zh = tag(reply, "preamble_reason_zh")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let preamble_reason_en = tag(reply, "preamble_reason_en")
        .unwrap_or_default()
        .trim()
        .to_owned();

    let mut segment_fixes = Vec::new();
    let mut rest = reply;
    while let Some(start) = rest.find("<segment_fix") {
        let after = &rest[start + "<segment_fix".len()..];
        let Some(gt) = after.find('>') else {
            break;
        };
        let attrs = &after[..gt];
        let body_start = &after[gt + 1..];
        let end = body_start.find("</segment_fix>").unwrap_or(body_start.len());
        let body = &body_start[..end];
        if let Some(id) = parse_id_attr(attrs)
            && let Some(raw) = repair::inner(body, "translation")
        {
            let translation = repair::unnumbered(&raw).trim().to_owned();
            if !translation.is_empty() {
                let reason_zh = tag(body, "reason_zh").unwrap_or_default().trim().to_owned();
                let reason_en = tag(body, "reason_en").unwrap_or_default().trim().to_owned();
                segment_fixes.push(SegmentFixProposal {
                    slot_id: id,
                    translation,
                    reason_zh,
                    reason_en,
                });
            }
        }
        rest = &body_start[(end + "</segment_fix>".len()).min(body_start.len())..];
    }

    MirrorFixReply {
        diagnosis_zh,
        diagnosis_en,
        segment_fixes,
        preamble_compat,
        preamble_reason_zh,
        preamble_reason_en,
    }
}

fn parse_id_attr(attrs: &str) -> Option<String> {
    let at = attrs.find("id=")?;
    let rest = attrs[at + 3..].trim_start();
    let (val, _) = if let Some(quoted) = rest.strip_prefix('"') {
        quoted.split_once('"')?
    } else if let Some(quoted) = rest.strip_prefix('\'') {
        quoted.split_once('\'')?
    } else {
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '>')
            .unwrap_or(rest.len());
        (&rest[..end], "")
    };
    let val = val.trim();
    (!val.is_empty()).then(|| val.to_owned())
}

/// Category of safety guardrail violation on a proposed mirror repair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardrailCode {
    /// A protected span (math, citation, ref, label, URL, verb) from the
    /// source is missing or altered in the repaired translation.
    ProtectedSpanChanged,
    /// Splicing the repaired translation changes document segmentation.
    StructureBroken,
    /// Repaired translation is empty or severely truncated.
    ContentTruncated,
    /// Repaired translation reverted to the source language instead of fixing
    /// the target-language translation.
    RevertedToSource,
    /// Unsafe TeX primitive (e.g. `\write18`) in preamble compatibility code.
    UnsafePreamble,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardrailWarning {
    pub code: GuardrailCode,
    pub message_zh: String,
    pub message_en: String,
    /// Blocking warnings are rejected during the sandbox loop and returned to
    /// the model as feedback; if kept after the final round, the patch defaults
    /// to unchecked in the review UI.
    pub blocking: bool,
}

/// Count protected spans (math, commands, code) in `text` for LaTeX mode.
/// Comments (`%`) are excluded because TeX line-join comments are not semantic
/// content, and literals are excluded.
fn protected_counts(text: &str) -> BTreeMap<String, usize> {
    let mut map = BTreeMap::new();
    for s in spans(text, Mode::Latex) {
        if matches!(s.kind, SpanKind::Math | SpanKind::Command | SpanKind::Code) {
            *map.entry(text[s.range].to_owned()).or_insert(0) += 1;
        }
    }
    map
}

/// Validate one proposed segment fix against the read-only source document and
/// its original/current slot text.
pub fn validate_segment_fix(
    slot: &MirrorSlot,
    file_doc: &DocumentModel,
    direction: Direction,
    proposed: &str,
) -> Vec<GuardrailWarning> {
    let mut warnings = Vec::new();
    let fitted = fit(proposed.trim(), slot.kind, Mode::Latex, &slot.original);

    // 1. Empty or severely truncated check.
    if fitted.trim().is_empty() {
        warnings.push(GuardrailWarning {
            code: GuardrailCode::ContentTruncated,
            message_zh: "修复后的译文为空，已拒绝。".into(),
            message_en: "Repaired translation is empty.".into(),
            blocking: true,
        });
        return warnings;
    }

    let old_chars = slot.translation.chars().count();
    let new_chars = fitted.chars().count();
    if !slot.untranslated && old_chars >= 20 {
        let ratio = new_chars as f64 / old_chars as f64;
        if ratio < 0.45 {
            warnings.push(GuardrailWarning {
                code: GuardrailCode::ContentTruncated,
                message_zh: format!(
                    "修复后字数骤减至原来的 {}%，疑似删减了原文内容。",
                    (ratio * 100.0).round() as usize
                ),
                message_en: format!(
                    "Repaired translation shrank to {}% of its previous length.",
                    (ratio * 100.0).round() as usize
                ),
                blocking: true,
            });
        } else if ratio < 0.70 {
            warnings.push(GuardrailWarning {
                code: GuardrailCode::ContentTruncated,
                message_zh: format!(
                    "修复后长度缩减至原来的 {}%，请确认未漏译内容。",
                    (ratio * 100.0).round() as usize
                ),
                message_en: format!(
                    "Repaired translation shrank to {}% of its previous length; please verify.",
                    (ratio * 100.0).round() as usize
                ),
                blocking: false,
            });
        }
    }

    // 2. Anti-reversion to source language check (don't silence errors by
    // replacing Chinese back with untranslated English).
    if direction == Direction::EnZh && !slot.untranslated {
        let old_cjk = slot.translation.chars().filter(|&c| is_cjk(c)).count();
        let new_cjk = fitted.chars().filter(|&c| is_cjk(c)).count();
        if old_cjk >= 6 && (new_cjk == 0 || fitted.trim() == slot.original.trim()) {
            warnings.push(GuardrailWarning {
                code: GuardrailCode::RevertedToSource,
                message_zh: "修复结果退回成了英文原文而非中文译文。".into(),
                message_en: "Repaired text reverted to the English source instead of fixing the Chinese translation.".into(),
                blocking: true,
            });
        }
    }

    // 3. Protected-span preservation check against the read-only source.
    let expected = protected_counts(&slot.original);
    let actual = protected_counts(&fitted);
    let mut missing = Vec::new();
    for (span, &need) in &expected {
        let got = actual.get(span).copied().unwrap_or(0);
        if got < need {
            missing.push(shorten_span(span));
        }
    }
    if !missing.is_empty() {
        let list = missing.into_iter().take(4).collect::<Vec<_>>().join(", ");
        warnings.push(GuardrailWarning {
            code: GuardrailCode::ProtectedSpanChanged,
            message_zh: format!("公式或引用与原文不一致（缺失或被改动：{list}）。"),
            message_en: format!("Protected math/citation differs from source (missing/altered: {list})."),
            blocking: true,
        });
    }

    // 4. Document structure invariance check (`compose::verify`).
    let mut ord = 0usize;
    let source_text = file_doc.text();
    let structure = compose(file_doc, |seg| {
        let orig = seg.segment.content(source_text);
        if !seg.kind().is_translatable() || orig.trim().is_empty() {
            return None;
        }
        ord += 1;
        if ord == slot.ordinal {
            Some(Insert::machine(fitted.clone()))
        } else {
            Some(Insert::exact(orig))
        }
    });
    if structure.is_err() {
        warnings.push(GuardrailWarning {
            code: GuardrailCode::StructureBroken,
            message_zh: "该修改会破坏文档分段结构（例如标题内花括号不匹配或引入独立环境行），已拦截。".into(),
            message_en: "This change would break document segmentation structure and was rejected.".into(),
            blocking: true,
        });
    }

    warnings
}

/// Validate a mirror-only preamble compatibility patch.
pub fn validate_preamble_compat(preamble: &str) -> Vec<GuardrailWarning> {
    let mut warnings = Vec::new();
    let lower = preamble.to_ascii_lowercase();
    for forbidden in ["\\write18", "\\openout", "\\immediate\\write", "\\input|", "\\directlua{os."] {
        if lower.contains(forbidden) {
            warnings.push(GuardrailWarning {
                code: GuardrailCode::UnsafePreamble,
                message_zh: format!("导言区补丁包含不安全指令 `{forbidden}`，已拦截。"),
                message_en: format!("Preamble patch contains unsafe command `{forbidden}`."),
                blocking: true,
            });
        }
    }
    if preamble.contains("\\begin{document}") || preamble.contains("\\end{document}") {
        warnings.push(GuardrailWarning {
            code: GuardrailCode::UnsafePreamble,
            message_zh: "导言区补丁不能包含 \\begin{document} 或 \\end{document}。".into(),
            message_en: "Preamble patch must not contain \\begin{document} or \\end{document}.".into(),
            blocking: true,
        });
    }
    warnings
}

fn shorten_span(span: &str) -> String {
    const MAX: usize = 36;
    if span.chars().count() <= MAX {
        span.to_owned()
    } else {
        let head: String = span.chars().take(MAX - 1).collect();
        format!("{head}…")
    }
}

/// One reviewable segment translation patch presented to the user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorSegmentPatch {
    pub slot_id: String,
    pub file: String,
    pub ordinal: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment_id: Option<u64>,
    pub source_hash: String,
    /// 1-based start line in the source file (for jumping in the editor).
    pub source_line: usize,
    pub original: String,
    pub old_translation: String,
    pub new_translation: String,
    pub reason_zh: String,
    pub reason_en: String,
    pub diff: Vec<DiffPart>,
    pub warnings: Vec<GuardrailWarning>,
    /// True when no blocking guardrail fired (defaults to selected in UI).
    pub safe: bool,
}

/// Optional mirror-only preamble compatibility patch (never touches source).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorPreamblePatch {
    pub old_preamble: String,
    pub new_preamble: String,
    pub reason_zh: String,
    pub reason_en: String,
    pub diff: Vec<DiffPart>,
    pub warnings: Vec<GuardrailWarning>,
    pub safe: bool,
}

/// Build a reviewable `MirrorSegmentPatch` with word/character diff and
/// guardrail checks.
pub fn build_segment_patch(
    slot: &MirrorSlot,
    file_doc: &DocumentModel,
    direction: Direction,
    new_translation: String,
    reason_zh: String,
    reason_en: String,
) -> MirrorSegmentPatch {
    let cleaned = fit(new_translation.trim(), slot.kind, Mode::Latex, &slot.original);
    let warnings = validate_segment_fix(slot, file_doc, direction, &cleaned);
    let safe = !warnings.iter().any(|w| w.blocking);
    MirrorSegmentPatch {
        slot_id: slot.slot_id.clone(),
        file: slot.file.clone(),
        ordinal: slot.ordinal,
        segment_id: slot.segment_id,
        source_hash: slot.source_hash.clone(),
        source_line: *slot.source_lines.start(),
        original: slot.original.clone(),
        old_translation: slot.translation.clone(),
        diff: diff(&slot.translation, &cleaned),
        new_translation: cleaned,
        reason_zh,
        reason_en,
        warnings,
        safe,
    }
}

/// Build a reviewable `MirrorPreamblePatch`.
pub fn build_preamble_patch(
    old_preamble: &str,
    new_preamble: String,
    reason_zh: String,
    reason_en: String,
) -> MirrorPreamblePatch {
    let cleaned = strip_fence(new_preamble.trim()).trim().to_owned();
    let warnings = validate_preamble_compat(&cleaned);
    let safe = !warnings.iter().any(|w| w.blocking);
    MirrorPreamblePatch {
        old_preamble: old_preamble.to_owned(),
        diff: diff(old_preamble, &cleaned),
        new_preamble: cleaned,
        reason_zh,
        reason_en,
        warnings,
        safe,
    }
}

#[cfg(test)]
#[path = "mirror_repair_tests.rs"]
mod tests;
