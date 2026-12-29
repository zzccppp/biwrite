//! Diagnosing and repairing a translated (mirror) LaTeX PDF with the model's
//! help, without EVER modifying the author's source document.
//!
//! Flow:
//! 1. Snapshot the open document and cached translated project parts in memory.
//! 2. Build the translated mirror in `.biwrite/check-mirror` (never touching
//!    project files or the live `.biwrite/zh` PDF).
//! 3. If errors occur, build the source baseline in `.biwrite/check-baseline`
//!    to separate translation/mirror errors from pre-existing source errors.
//! 4. Loop up to `MAX_ROUNDS` times: send errors + log context + affected
//!    source/translation segments + preamble to the model, run programmatic
//!    guardrails, verify candidates in the sandbox, and keep only verified
//!    improvements.
//! 5. Return a structured `MirrorFixReport` so the user can inspect every
//!    segment diff side-by-side with the English original, check/uncheck each
//!    fix, apply only selected fixes to engine/cache (never source), and
//!    revert in one click.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use biwrite_core::assist::{Action, Answer};
use biwrite_core::compose::Insert;
use biwrite_core::mirror_repair::{
    self, ClassifiedError, ErrorOrigin, MappedMirror, MirrorPreamblePatch, MirrorSegmentPatch,
    MirrorSlot,
};
use biwrite_core::repair::TexError;
use biwrite_core::{Direction, DocumentModel, Mode, SegmentId};
use biwrite_engine::TokenUsage;
use biwrite_latex::{self as latex, Outcome};
use biwrite_providers::{ChatModel, ChatRequest};
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::assist_commands::{AssistEvent, AssistResult, AssistStarted, AssistTarget, emit};
use crate::error::{CommandError, CommandResult};
use crate::latex_commands::{
    Lang, Project, canonical, check_baseline_source, check_mirror_files, mirror_preamble_of,
    project, relative, set_mirror_preamble,
};
use crate::repair_commands::ask;
use crate::state::{Doc, Document};

/// Maximum diagnosis/repair rounds in the sandbox.
const MAX_ROUNDS: u32 = 3;

/// Complete, reviewable report of a translated-PDF diagnosis and repair job.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorFixReport {
    /// Target language of the diagnosed PDF (`zh` or `en`).
    pub lang: Lang,
    /// Translation direction (`en-zh` or `zh-en`).
    pub direction: Direction,
    /// TeX engine used for the mirror build (`xelatex`, `lualatex`, `pdflatex`).
    pub engine: String,
    /// Actionable mirror-only errors before repair.
    pub before: usize,
    /// Actionable mirror-only errors remaining after the final verified round.
    pub remaining_errors: Vec<ClassifiedError>,
    /// Pre-existing errors also present in the source baseline (read-only).
    pub inherited_errors: Vec<TexError>,
    /// Whether the source-language baseline compiled with 0 errors.
    pub baseline_clean: Option<bool>,
    /// Whether the final sandbox build produced a PDF.
    pub has_pdf: bool,
    /// Rounds of model repair executed.
    pub rounds: u32,
    /// Root-cause diagnosis in Chinese and English.
    pub diagnosis_zh: Vec<String>,
    pub diagnosis_en: Vec<String>,
    /// Selectable segment translation patches (never touch the source).
    pub segment_patches: Vec<MirrorSegmentPatch>,
    /// Optional mirror-only preamble compatibility patch (never touches source).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preamble_patch: Option<MirrorPreamblePatch>,
    /// Notes about open-doc segments that failed translation or structure checks.
    pub translation_notes: Vec<String>,
    /// Paragraphs still in the source language in the mirror.
    pub untranslated: usize,
}

/// One file participating in the mirror workspace (open doc, root, or cached part).
struct MirrorFile {
    rel: String,
    is_open: bool,
    doc: DocumentModel,
    /// Initial translation per 1-based translatable ordinal (`None` = untranslated).
    initial: HashMap<usize, Insert>,
}

struct MirrorWorkspace {
    p: Project,
    root_rel: String,
    doc_rel: String,
    target_lang: Lang,
    direction: Direction,
    files: Vec<MirrorFile>,
    translation_notes: Vec<String>,
}

/// Snapshot all files that participate in the translated mirror without
/// modifying any live engine state or project file.
fn snapshot_workspace(state: &Document, open_source_text: &str) -> CommandResult<MirrorWorkspace> {
    let p = project(state)?;
    let doc_rel = relative(&p.path, &p.dir)
        .ok_or_else(|| CommandError::Latex("The document is outside its project folder.".into()))?;
    let root_rel = relative(&p.root, &p.dir).unwrap_or_default();
    let direction = state.file().home;
    let target_lang = match direction {
        Direction::EnZh => Lang::Zh,
        Direction::ZhEn => Lang::En,
    };

    // Flush any held edits so recent translations are included.
    state.engine.translate_held();

    let mut files = Vec::new();

    // 1. Open document.
    let open_mapped = state.engine.compose_mirror_mapped(&doc_rel);
    let mut open_doc = DocumentModel::new(1);
    open_doc.apply(open_source_text.to_owned(), Mode::Latex);
    let mut open_initial = HashMap::new();
    for slot in &open_mapped.slots {
        if !slot.untranslated {
            open_initial.insert(slot.ordinal, Insert::machine(slot.translation.clone()));
        }
    }
    let mut translation_notes = state.engine.segment_error_notes(&doc_rel);
    for slot in open_mapped.slots.iter().filter(|s| s.structure_rejected) {
        translation_notes.push(format!(
            "{} translation was skipped in the mirror because it would change document structure",
            slot.slot_id
        ));
    }
    files.push(MirrorFile {
        rel: doc_rel.clone(),
        is_open: true,
        doc: open_doc,
        initial: open_initial,
    });

    // 2. Root file (if open document is an included part) and other project parts
    //    that have cached translations in `direction`.
    let open_canon = canonical(&p.path);
    let root_canon = canonical(&p.root);
    let in_target_lang = |text: &str| crate::pairing::is_chinese(text) == (target_lang == Lang::Zh);

    if p.path != p.root {
        let root_mapped =
            state
                .engine
                .compose_cached_mapped(&root_rel, &p.root_text, Mode::Latex, direction);
        let mut root_doc = DocumentModel::new(1);
        root_doc.apply(p.root_text.clone(), Mode::Latex);
        let mut init = HashMap::new();
        for slot in &root_mapped.slots {
            if !slot.untranslated {
                init.insert(slot.ordinal, Insert::machine(slot.translation.clone()));
            }
        }
        files.push(MirrorFile {
            rel: root_rel.clone(),
            is_open: false,
            doc: root_doc,
            initial: init,
        });
    }

    for file in latex::tex_files(&p.dir) {
        let canon = canonical(&file);
        if canon == open_canon || canon == root_canon {
            continue;
        }
        let Some(rel) = relative(&canon, &p.dir) else {
            continue;
        };
        let Ok(src) = std::fs::read_to_string(&canon) else {
            continue;
        };
        if in_target_lang(&src) || latex::is_main(&src) {
            continue;
        }
        // Skip parts that already have a hand-made file in the target language.
        let has_paired = crate::pairing::mirror_path(state, &canon)
            .is_some_and(|m| std::fs::read_to_string(m).is_ok_and(|t| in_target_lang(&t)));
        if has_paired {
            continue;
        }
        let mapped = state
            .engine
            .compose_cached_mapped(&rel, &src, Mode::Latex, direction);
        if mapped.slots.len() <= mapped.untranslated {
            continue;
        }
        let mut part_doc = DocumentModel::new(1);
        part_doc.apply(src, Mode::Latex);
        let mut init = HashMap::new();
        for slot in &mapped.slots {
            if !slot.untranslated {
                init.insert(slot.ordinal, Insert::machine(slot.translation.clone()));
            }
        }
        files.push(MirrorFile {
            rel,
            is_open: false,
            doc: part_doc,
            initial: init,
        });
    }

    Ok(MirrorWorkspace {
        p,
        root_rel,
        doc_rel,
        target_lang,
        direction,
        files,
        translation_notes,
    })
}

/// Candidate override for one slot: `(new_translation, reason_zh, reason_en)`.
type SlotOverrides = HashMap<String, (String, String, String)>;

/// Re-compose every file in `ws` with `overrides` applied in memory, returning
/// the map of `rel -> composed_text`, all `MirrorSlot`s (with fresh exact line
/// numbers), and total untranslated count.
fn compose_workspace(
    ws: &MirrorWorkspace,
    overrides: &SlotOverrides,
) -> (HashMap<String, String>, Vec<MirrorSlot>, usize) {
    let mut texts = HashMap::with_capacity(ws.files.len());
    let mut slots = Vec::new();
    let mut untranslated = 0usize;

    for f in &ws.files {
        let mut ord = 0usize;
        let source_text = f.doc.text();
        let mapped: MappedMirror = mirror_repair::compose_mapped(&f.rel, &f.doc, f.is_open, |seg| {
            let orig = seg.segment.content(source_text);
            if !seg.kind().is_translatable() || orig.trim().is_empty() {
                return None;
            }
            ord += 1;
            let slot_id = format!("{}#{ord}", f.rel);
            if let Some((patched, _, _)) = overrides.get(&slot_id) {
                Some(Insert::machine(patched.clone()))
            } else {
                f.initial.get(&ord).cloned()
            }
        });
        untranslated += mapped.untranslated;
        texts.insert(f.rel.clone(), mapped.text);
        slots.extend(mapped.slots);
    }

    // Attach real Engine SegmentIds for the open document (since `open_doc`
    // above was constructed fresh with sequential IDs, look them up from
    // `compose_mirror_mapped`? Handled cleanly below via `sync_open_segment_ids`).
    (texts, slots, untranslated)
}

/// Populate `MirrorSlot::segment_id` for the open document from the real
/// engine snapshot (matching by 1-based translatable ordinal).
fn attach_open_segment_ids(state: &Document, doc_rel: &str, slots: &mut [MirrorSlot]) {
    let ids: Vec<SegmentId> = state
        .engine
        .translations()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    for slot in slots.iter_mut() {
        if slot.file == doc_rel {
            slot.segment_id = ids.get(slot.ordinal.saturating_sub(1)).map(|id| id.0);
        }
    }
}

fn add_usage(total: &mut TokenUsage, more: TokenUsage) {
    total.input_tokens += more.input_tokens;
    total.output_tokens += more.output_tokens;
}

fn push_unique(dst: &mut Vec<String>, lines: Vec<String>) {
    for l in lines {
        if !dst.contains(&l) {
            dst.push(l);
        }
    }
}

fn preamble_end_line(root_text: &str) -> Option<usize> {
    root_text
        .lines()
        .position(|l| {
            let code = l.find('%').map_or(l, |i| &l[..i]);
            code.contains("\\begin{document}")
        })
        .map(|i| i + 1)
}

type OnStage<'a> = &'a (dyn Fn(bool, u32) + Send + Sync);

pub(crate) struct MirrorFixed {
    pub(crate) report: MirrorFixReport,
    pub(crate) usage: TokenUsage,
}

/// Run the isolated diagnosis and repair loop for the translated PDF.
pub(crate) async fn mirror_fix_loop(
    state: &Document,
    model: &dyn ChatModel,
    open_source_text: &str,
    instruction: &str,
    stream: Option<(&AppHandle, u64)>,
    on_stage: OnStage<'_>,
) -> CommandResult<MirrorFixed> {
    let ws = snapshot_workspace(state, open_source_text)?;
    let initial_compat = mirror_preamble_of(state, &ws.p.root);
    let packages = crate::latex_commands::document_packages(state, open_source_text)
        .map(|(p, _)| p.into_iter().collect::<Vec<_>>());

    let (initial_texts, mut initial_slots, initial_untranslated) =
        compose_workspace(&ws, &HashMap::new());
    attach_open_segment_ids(state, &ws.doc_rel, &mut initial_slots);

    // Stage 0: build the current mirror in the sandbox.
    on_stage(false, 0);
    let initial_build = check_mirror_files(
        state,
        &ws.p,
        ws.target_lang,
        &initial_texts,
        &initial_compat,
    )
    .await?;

    let mut usage = TokenUsage::default();
    if initial_build.errors.is_empty() && initial_build.outcome == Outcome::Ok {
        return Ok(MirrorFixed {
            report: MirrorFixReport {
                lang: ws.target_lang,
                direction: ws.direction,
                engine: initial_build.engine.as_str().to_owned(),
                before: 0,
                remaining_errors: Vec::new(),
                inherited_errors: Vec::new(),
                baseline_clean: None,
                has_pdf: initial_build.has_pdf,
                rounds: 0,
                diagnosis_zh: vec!["译文版 PDF 在沙盒编译中未发现错误，可以直接编译预览。".into()],
                diagnosis_en: vec!["The translated PDF compiled cleanly with no errors.".into()],
                segment_patches: Vec::new(),
                preamble_patch: None,
                translation_notes: ws.translation_notes,
                untranslated: initial_untranslated,
            },
            usage,
        });
    }

    // Build source-language baseline to separate translation-only errors from
    // pre-existing errors in the source document.
    let baseline_res = check_baseline_source(state, &ws.p, open_source_text).await;
    let (baseline_errors, baseline_clean) = match baseline_res {
        Ok(errs) => {
            let clean = errs.is_empty();
            (errs, Some(clean))
        }
        Err(_) => (Vec::new(), None),
    };

    let root_text_initial = initial_texts
        .get(&ws.root_rel)
        .map(String::as_str)
        .unwrap_or(ws.p.root_text.as_str());
    let pre_end = preamble_end_line(root_text_initial);

    let initial_classified = mirror_repair::classify_errors(
        &initial_build.errors,
        &baseline_errors,
        &initial_slots,
        &ws.root_rel,
        pre_end,
    );
    let (mut actionable, inherited_classified): (Vec<_>, Vec<_>) = initial_classified
        .into_iter()
        .partition(|c| c.origin != ErrorOrigin::InheritedSource);
    let inherited_errors: Vec<TexError> = inherited_classified
        .into_iter()
        .map(|c| c.error)
        .collect();
    let before = actionable.len();

    // Every error already exists in the source baseline: report cleanly and
    // never touch the source or invent fake translation edits.
    if actionable.is_empty() {
        return Ok(MirrorFixed {
            report: MirrorFixReport {
                lang: ws.target_lang,
                direction: ws.direction,
                engine: initial_build.engine.as_str().to_owned(),
                before: 0,
                remaining_errors: Vec::new(),
                inherited_errors,
                baseline_clean,
                has_pdf: initial_build.has_pdf,
                rounds: 0,
                diagnosis_zh: vec![
                    "检测到的编译错误均已存在于原文中，并非译文引入；为保护原文质量，未自动改动原文。请查看下方原文报错列表定位修正。".into(),
                ],
                diagnosis_en: vec![
                    "All detected compilation errors already exist in the source document rather than the translation. The source was left untouched; inspect the inherited source errors below.".into(),
                ],
                segment_patches: Vec::new(),
                preamble_patch: None,
                translation_notes: ws.translation_notes,
                untranslated: initial_untranslated,
            },
            usage,
        });
    }

    // Iterative diagnosis + guardrail + sandbox verification loop.
    let mut best_overrides: SlotOverrides = HashMap::new();
    let mut best_compat: String = initial_compat.clone();
    let mut best_compat_reasons: (String, String) = (String::new(), String::new());
    let mut best_texts = initial_texts;
    let mut best_slots = initial_slots.clone();
    let mut best_actionable = actionable.clone();
    let mut best_has_pdf = initial_build.has_pdf;
    let mut best_untranslated = initial_untranslated;
    let mut diagnosis_zh: Vec<String> = Vec::new();
    let mut diagnosis_en: Vec<String> = Vec::new();
    let mut prior_feedback: Vec<String> = Vec::new();
    let mut rounds = 0u32;

    while !actionable.is_empty() && rounds < MAX_ROUNDS {
        rounds += 1;
        on_stage(true, rounds);

        let relevant = mirror_repair::relevant_slots(&best_slots, &actionable, &ws.root_rel);
        let excerpts = build_file_excerpts(&best_texts, &actionable, &ws.root_rel);
        let root_now = best_texts
            .get(&ws.root_rel)
            .map(String::as_str)
            .unwrap_or(ws.p.root_text.as_str());
        let root_pre = mirror_repair::numbered_preamble(root_now);

        let (system, user) = mirror_repair::fix_prompt(&mirror_repair::MirrorFixRequest {
            direction: ws.direction,
            engine: initial_build.engine.as_str(),
            cjk_injected: initial_build.cjk_injected,
            packages: packages.as_deref(),
            baseline_errors_count: baseline_clean.map(|_| baseline_errors.len()),
            root_file: &ws.root_rel,
            root_preamble: &root_pre,
            current_compat_preamble: &best_compat,
            file_excerpts: &excerpts,
            slots: &relevant,
            actionable_errors: &actionable,
            inherited_errors: &inherited_errors,
            translation_issues: &ws.translation_notes,
            instruction,
            prior_feedback: &prior_feedback,
        });
        let chat = ChatRequest {
            purpose: Action::FixMirror.purpose().to_owned(),
            system,
            user,
            images: Vec::new(),
        };
        let out = ask(
            stream.map(|(app, _)| (app, state.label.as_str())),
            stream.map_or(0, |s| s.1),
            model,
            &chat,
        )
        .await
        .map_err(|e| CommandError::Settings(e.to_string()))?;
        add_usage(&mut usage, out.usage);

        let parsed = mirror_repair::parse_reply(&out.text);
        push_unique(&mut diagnosis_zh, parsed.diagnosis_zh);
        push_unique(&mut diagnosis_en, parsed.diagnosis_en);

        let mut trial_overrides = best_overrides.clone();
        let mut trial_compat = best_compat.clone();
        let mut trial_compat_reasons = best_compat_reasons.clone();
        let mut round_feedback = Vec::new();
        let mut changed = false;

        for proposal in parsed.segment_fixes {
            let Some(initial_slot) = initial_slots.iter().find(|s| s.slot_id == proposal.slot_id)
            else {
                round_feedback.push(format!(
                    "Unknown segment id `{}` ignored (use only ids listed in <segments>).",
                    proposal.slot_id
                ));
                continue;
            };
            let Some(file) = ws.files.iter().find(|f| f.rel == initial_slot.file) else {
                continue;
            };
            let warnings = mirror_repair::validate_segment_fix(
                initial_slot,
                &file.doc,
                ws.direction,
                &proposal.translation,
            );
            let blockers: Vec<&str> = warnings
                .iter()
                .filter(|w| w.blocking)
                .map(|w| w.message_en.as_str())
                .collect();
            if !blockers.is_empty() {
                round_feedback.push(format!(
                    "Proposal for `{}` rejected by safety guardrails: {}. Fix ONLY the TeX syntax error without losing math/citations or truncating/reverting the translation.",
                    proposal.slot_id,
                    blockers.join(" ")
                ));
                continue;
            }
            let fitted = biwrite_core::compose::fit(
                proposal.translation.trim(),
                initial_slot.kind,
                Mode::Latex,
                &initial_slot.original,
            );
            if trial_overrides
                .get(&proposal.slot_id)
                .map(|(t, _, _)| t.as_str())
                != Some(fitted.as_str())
                && fitted != initial_slot.translation
            {
                trial_overrides.insert(
                    proposal.slot_id,
                    (fitted, proposal.reason_zh, proposal.reason_en),
                );
                changed = true;
            }
        }

        if let Some(compat) = parsed.preamble_compat {
            let warnings = mirror_repair::validate_preamble_compat(&compat);
            let blockers: Vec<&str> = warnings
                .iter()
                .filter(|w| w.blocking)
                .map(|w| w.message_en.as_str())
                .collect();
            if !blockers.is_empty() {
                round_feedback.push(format!(
                    "Preamble compatibility patch rejected: {}",
                    blockers.join(" ")
                ));
            } else if compat != trial_compat {
                trial_compat = compat;
                trial_compat_reasons = (parsed.preamble_reason_zh, parsed.preamble_reason_en);
                changed = true;
            }
        }

        if !changed {
            if !round_feedback.is_empty() && rounds < MAX_ROUNDS {
                prior_feedback = round_feedback;
                continue;
            }
            break;
        }

        // Verify candidate changes in the isolated sandbox.
        on_stage(false, rounds);
        let (trial_texts, mut trial_slots, trial_untranslated) =
            compose_workspace(&ws, &trial_overrides);
        attach_open_segment_ids(state, &ws.doc_rel, &mut trial_slots);

        let trial_build = check_mirror_files(
            state,
            &ws.p,
            ws.target_lang,
            &trial_texts,
            &trial_compat,
        )
        .await?;
        let trial_root = trial_texts
            .get(&ws.root_rel)
            .map(String::as_str)
            .unwrap_or(ws.p.root_text.as_str());
        let trial_classified = mirror_repair::classify_errors(
            &trial_build.errors,
            &baseline_errors,
            &trial_slots,
            &ws.root_rel,
            preamble_end_line(trial_root),
        );
        let trial_actionable: Vec<ClassifiedError> = trial_classified
            .into_iter()
            .filter(|c| c.origin != ErrorOrigin::InheritedSource)
            .collect();

        if trial_actionable.len() < best_actionable.len()
            || (trial_actionable.len() == best_actionable.len()
                && trial_build.has_pdf
                && !best_has_pdf)
        {
            best_overrides = trial_overrides;
            best_compat = trial_compat;
            best_compat_reasons = trial_compat_reasons;
            best_texts = trial_texts;
            best_slots = trial_slots;
            best_actionable = trial_actionable.clone();
            best_has_pdf = trial_build.has_pdf;
            best_untranslated = trial_untranslated;
            actionable = trial_actionable;
            prior_feedback = round_feedback;
            if actionable.is_empty() {
                break;
            }
        } else {
            round_feedback.push(format!(
                "The previous round did not reduce compilation errors ({} -> {}); try a different minimal fix.",
                best_actionable.len(),
                trial_actionable.len()
            ));
            prior_feedback = round_feedback;
        }
    }

    // Build final reviewable patches in document order.
    let mut segment_patches = Vec::new();
    for slot in &initial_slots {
        if let Some((new_tr, reason_zh, reason_en)) = best_overrides.get(&slot.slot_id)
            && *new_tr != slot.translation
            && let Some(file) = ws.files.iter().find(|f| f.rel == slot.file)
        {
            segment_patches.push(mirror_repair::build_segment_patch(
                slot,
                &file.doc,
                ws.direction,
                new_tr.clone(),
                reason_zh.clone(),
                reason_en.clone(),
            ));
        }
    }

    let preamble_patch = (best_compat != initial_compat).then(|| {
        mirror_repair::build_preamble_patch(
            &initial_compat,
            best_compat,
            best_compat_reasons.0,
            best_compat_reasons.1,
        )
    });

    Ok(MirrorFixed {
        report: MirrorFixReport {
            lang: ws.target_lang,
            direction: ws.direction,
            engine: initial_build.engine.as_str().to_owned(),
            before,
            remaining_errors: best_actionable,
            inherited_errors,
            baseline_clean,
            has_pdf: best_has_pdf,
            rounds,
            diagnosis_zh,
            diagnosis_en,
            segment_patches,
            preamble_patch,
            translation_notes: ws.translation_notes,
            untranslated: best_untranslated,
        },
        usage,
    })
}

fn build_file_excerpts(
    texts: &HashMap<String, String>,
    actionable: &[ClassifiedError],
    root_rel: &str,
) -> Vec<(String, String)> {
    let mut by_file: HashMap<String, Vec<usize>> = HashMap::new();
    for ce in actionable {
        let file = ce.error.file.as_deref().unwrap_or(root_rel).to_owned();
        if let Some(line) = ce.error.line.or(ce.error.file_line) {
            by_file.entry(file).or_default().push(line);
        } else {
            by_file.entry(file).or_default();
        }
    }
    let mut files: Vec<String> = by_file.keys().cloned().collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|f| {
            let text = texts.get(&f)?;
            let lines = by_file.get(&f)?;
            Some((f, mirror_repair::numbered_excerpt(text, lines)))
        })
        .collect()
}

// ── Tauri Commands ──────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FixMirrorStart {
    pub text: String,
    pub document: u64,
    #[serde(default)]
    pub instruction: String,
}

/// Start diagnosing and repairing the translated (mirror) PDF without ever
/// modifying the source document.
#[tauri::command]
pub async fn assist_fix_mirror(
    app: AppHandle,
    state: Doc,
    request: FixMirrorStart,
) -> CommandResult<AssistStarted> {
    if state.engine.mode() != Mode::Latex {
        return Err(CommandError::Settings(
            "only a LaTeX document can be compiled".into(),
        ));
    }
    if !state.editing_own_language() {
        return Err(CommandError::Settings(
            "Switch back to editing the original language before diagnosing the translated PDF so the original text stays untouched.".into(),
        ));
    }
    state.sync_text(request.document, &request.text)?;
    crate::latex_commands::project(&state)?;
    let model: Arc<dyn ChatModel> = state.assistant_model()?;
    let id = state.assist.next_job.fetch_add(1, Ordering::Relaxed) + 1;
    let started = AssistStarted {
        id,
        target: AssistTarget {
            from: 0,
            to: 0,
            text: String::new(),
            whole_paragraph: false,
            insert: false,
        },
        model: model.label(),
        skill: String::new(),
    };
    let handle = tauri::async_runtime::spawn(run_mirror_fix(app, state.clone(), id, request, model));
    state
        .assist
        .jobs()
        .insert(id, handle.inner().abort_handle());
    Ok(started)
}

async fn run_mirror_fix(
    app: AppHandle,
    state: Doc,
    id: u64,
    request: FixMirrorStart,
    model: Arc<dyn ChatModel>,
) {
    let started = Instant::now();
    let event = {
        let on_stage = |fixing: bool, round: u32| {
            emit(
                &app,
                &state.label,
                &AssistEvent::Stage { id, fixing, round },
            );
        };
        let fixed = mirror_fix_loop(
            &state,
            model.as_ref(),
            &request.text,
            &request.instruction,
            Some((&app, id)),
            &on_stage,
        )
        .await;
        state.assist.jobs().remove(&id);
        match fixed {
            Err(e) => AssistEvent::Failed {
                id,
                message: e.to_string(),
            },
            Ok(fixed) => AssistEvent::Done {
                id,
                result: Box::new(AssistResult {
                    answer: Answer {
                        changes_zh: fixed.report.diagnosis_zh.clone(),
                        changes_en: fixed.report.diagnosis_en.clone(),
                        ..Answer::default()
                    },
                    diff: Vec::new(),
                    usage: fixed.usage,
                    duration_ms: started.elapsed().as_millis() as u64,
                    missing_packages: Vec::new(),
                    libraries: Vec::new(),
                    preamble_here: false,
                    hunks: Vec::new(),
                    fix: None,
                    mirror_fix: Some(fixed.report),
                    figure: None,
                }),
            },
        }
    };
    if let AssistEvent::Failed { message, .. } = &event {
        log::warn!("translated-PDF diagnosis failed: {message}");
    }
    emit(&app, &state.label, &event);
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplySegmentPatch {
    pub slot_id: String,
    #[serde(default)]
    pub segment_id: Option<u64>,
    pub source_hash: String,
    pub original: String,
    pub new_translation: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyMirrorFixRequest {
    pub direction: Direction,
    pub patches: Vec<ApplySegmentPatch>,
    /// `Some(text)` applies a mirror-only preamble compatibility patch; `None`
    /// leaves the stored compatibility preamble unchanged.
    #[serde(default)]
    pub preamble: Option<String>,
}

/// Information captured during apply so one-click revert restores exact state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertSegmentRecord {
    pub slot_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment_id: Option<u64>,
    pub source_hash: String,
    pub original: String,
    pub previous_translation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedMirrorFix {
    pub applied_segments: usize,
    pub skipped_stale: Vec<String>,
    pub revert_records: Vec<RevertSegmentRecord>,
    /// Set when the mirror-only preamble was changed: holds its prior value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_preamble: Option<String>,
}

/// Apply user-selected translated-PDF fixes to the engine/cache (and optional
/// mirror-only preamble compatibility store). NEVER touches source text.
#[tauri::command]
pub async fn assist_apply_mirror_fix(
    state: Doc,
    request: ApplyMirrorFixRequest,
) -> CommandResult<AppliedMirrorFix> {
    apply_mirror_fix_inner(&state, request)
}

pub(crate) fn apply_mirror_fix_inner(
    state: &Document,
    request: ApplyMirrorFixRequest,
) -> CommandResult<AppliedMirrorFix> {
    if !state.editing_own_language() {
        return Err(CommandError::Settings(
            "Switch back to editing the original language before applying translated-PDF fixes.".into(),
        ));
    }
    // Refused before any paragraph changes: a failed call hands back nothing
    // to revert them with.
    let preamble = match request.preamble {
        Some(new) => {
            let warnings = mirror_repair::validate_preamble_compat(&new);
            if let Some(bad) = warnings.into_iter().find(|w| w.blocking) {
                return Err(CommandError::Settings(bad.message_en));
            }
            let root = project(state)?.root;
            let old = mirror_preamble_of(state, &root);
            set_mirror_preamble(state, &root, &new)?;
            Some(old)
        }
        None => None,
    };
    let allow_exact = state.file().pair.is_some();
    let mut applied_segments = 0usize;
    let mut skipped_stale = Vec::new();
    let mut revert_records = Vec::new();

    for patch in request.patches {
        if let Some(seg_id) = patch.segment_id {
            match state.engine.apply_translation_patch(
                SegmentId(seg_id),
                &patch.source_hash,
                &patch.new_translation,
                allow_exact,
            ) {
                Ok(prev) => {
                    applied_segments += 1;
                    revert_records.push(RevertSegmentRecord {
                        slot_id: patch.slot_id,
                        segment_id: Some(seg_id),
                        source_hash: patch.source_hash,
                        original: patch.original,
                        previous_translation: prev,
                    });
                }
                Err(_) => skipped_stale.push(patch.slot_id),
            }
        } else {
            let prev = state.engine.apply_cached_patch(
                request.direction,
                &patch.original,
                &patch.new_translation,
            );
            applied_segments += 1;
            revert_records.push(RevertSegmentRecord {
                slot_id: patch.slot_id,
                segment_id: None,
                source_hash: patch.source_hash,
                original: patch.original,
                previous_translation: prev,
            });
        }
    }

    if applied_segments > 0 {
        pair_is_behind(state);
    }

    Ok(AppliedMirrorFix {
        applied_segments,
        skipped_stale,
        revert_records,
        previous_preamble: preamble,
    })
}

/// Translations changed here: the paired file takes them with the next save.
fn pair_is_behind(state: &Document) {
    if let Some(pair) = state.file().pair.as_mut() {
        pair.behind = true;
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertMirrorFixRequest {
    pub direction: Direction,
    pub records: Vec<RevertSegmentRecord>,
    #[serde(default)]
    pub restore_preamble: Option<String>,
}

/// Revert previously applied translated-PDF fixes back to their exact prior
/// translations and mirror-only preamble state.
#[tauri::command]
pub async fn assist_revert_mirror_fix(
    state: Doc,
    request: RevertMirrorFixRequest,
) -> CommandResult<usize> {
    revert_mirror_fix_inner(&state, request)
}

pub(crate) fn revert_mirror_fix_inner(
    state: &Document,
    request: RevertMirrorFixRequest,
) -> CommandResult<usize> {
    if !state.editing_own_language() {
        return Err(CommandError::Settings(
            "Switch back to editing the original language before reverting translated-PDF fixes.".into(),
        ));
    }
    let allow_exact = state.file().pair.is_some();
    let mut restored = 0usize;
    for rec in request.records {
        let Some(prev) = rec.previous_translation else {
            continue;
        };
        if let Some(seg_id) = rec.segment_id {
            if state
                .engine
                .apply_translation_patch(SegmentId(seg_id), &rec.source_hash, &prev, allow_exact)
                .is_ok()
            {
                restored += 1;
            }
        } else {
            state
                .engine
                .apply_cached_patch(request.direction, &rec.original, &prev);
            restored += 1;
        }
    }
    if restored > 0 {
        pair_is_behind(state);
    }
    if let Some(prev_pre) = request.restore_preamble
        && let Ok(p) = project(state)
    {
        set_mirror_preamble(state, &p.root, &prev_pre)?;
    }
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use biwrite_core::TextFile;
    use tauri::Manager;

    use crate::pair_tests::{app_state, settle};
    use crate::pairing;

    /// A refused preamble refuses the whole fix: the paragraphs keep their
    /// translations, as there would be nothing to revert them with.
    #[tokio::test]
    async fn a_refused_preamble_changes_no_paragraph() {
        let dir =
            std::env::temp_dir().join(format!("biwrite-mirror-fix-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.tex");
        let src = "\\documentclass{article}\n\\begin{document}\nHello $x$ world.\n\\end{document}\n";
        std::fs::write(&path, src).unwrap();
        let state = app_state(&dir);
        let file = TextFile::decode(src.as_bytes().to_vec()).unwrap();
        pairing::open(&state, path, file, None);
        settle(&state).await;
        let before = state.engine.translations();
        let slot = state.engine.compose_mirror_mapped("main.tex").slots[0].clone();
        let refused = apply_mirror_fix_inner(
            &state,
            ApplyMirrorFixRequest {
                direction: Direction::EnZh,
                patches: vec![ApplySegmentPatch {
                    slot_id: slot.slot_id,
                    segment_id: Some(before[0].0.0),
                    source_hash: slot.source_hash,
                    original: slot.original,
                    new_translation: "你好 $x$ 世界。".into(),
                }],
                preamble: Some("\\immediate\\write18{ls}".into()),
            },
        );
        assert!(refused.is_err());
        assert_eq!(state.engine.translations(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reverted after the paired file took the fix, that file is behind again.
    #[tokio::test]
    async fn reverting_a_fix_leaves_the_paired_file_to_be_written() {
        let dir =
            std::env::temp_dir().join(format!("biwrite-mirror-fix-pair-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (en, zh) = (dir.join("paper.tex"), dir.join("paper_zh.tex"));
        std::fs::write(&en, crate::pair_tests::EN).unwrap();
        std::fs::write(&zh, crate::pair_tests::ZH).unwrap();
        let state = app_state(&dir);
        crate::commands::open_path(&state, en).await.unwrap();
        settle(&state).await;
        assert!(state.file().pair.is_some());
        let slot = state
            .engine
            .compose_mirror_mapped("paper.tex")
            .slots
            .into_iter()
            .find(|s| s.original.contains("profiles each column"))
            .unwrap();
        let id = state
            .engine
            .translations()
            .into_iter()
            .find(|(_, t)| t.as_deref() == Some(slot.translation.as_str()))
            .unwrap()
            .0;
        let applied = apply_mirror_fix_inner(
            &state,
            ApplyMirrorFixRequest {
                direction: Direction::EnZh,
                patches: vec![ApplySegmentPatch {
                    slot_id: slot.slot_id,
                    segment_id: Some(id.0),
                    source_hash: slot.source_hash,
                    original: slot.original,
                    new_translation: slot.translation.replace("第一步", "首先"),
                }],
                preamble: None,
            },
        )
        .unwrap();
        assert_eq!(applied.applied_segments, 1);
        pairing::save_mirror(&state).await.unwrap();
        assert!(
            std::fs::read_to_string(&zh)
                .unwrap()
                .contains("首先，逐列画像")
        );
        assert!(!state.file().unsaved());
        revert_mirror_fix_inner(
            &state,
            RevertMirrorFixRequest {
                direction: Direction::EnZh,
                records: applied.revert_records,
                restore_preamble: None,
            },
        )
        .unwrap();
        assert!(state.file().unsaved(), "the revert is not on disk yet");
        pairing::save_mirror(&state).await.unwrap();
        assert_eq!(std::fs::read_to_string(&zh).unwrap(), crate::pair_tests::ZH);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn apply_and_revert_mirror_fix_never_mutates_source_and_guards_stale_hashes() {
        let dir = std::env::temp_dir().join(format!(
            "biwrite-mirror-fix-apply-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.tex");
        let src = "\\documentclass{article}\n\\begin{document}\nHello $x$ world.\n\\end{document}\n";
        std::fs::write(&path, src).unwrap();

        let app = tauri::test::mock_app();
        app.manage(app_state(&dir));
        let state = app.state::<Doc>().inner().clone();
        let file = TextFile::decode(src.as_bytes().to_vec()).unwrap();
        pairing::open(&state, path.clone(), file, None);
        settle(&state).await;

        let mapped = state.engine.compose_mirror_mapped("main.tex");
        assert_eq!(mapped.slots.len(), 1);
        let seg_id = state.engine.translations()[0].0.0;
        let slot = &mapped.slots[0];
        let old_tr = slot.translation.clone();

        // Apply translation patch + mirror-only preamble compat.
        let applied = apply_mirror_fix_inner(
            &state,
            ApplyMirrorFixRequest {
                direction: Direction::EnZh,
                patches: vec![ApplySegmentPatch {
                    slot_id: slot.slot_id.clone(),
                    segment_id: Some(seg_id),
                    source_hash: slot.source_hash.clone(),
                    original: slot.original.clone(),
                    new_translation: "你好 $x$ 世界。".into(),
                }],
                preamble: Some("\\xeCJKsetup{CJKecglue={}}".into()),
            },
        )
        .unwrap();
        assert_eq!(applied.applied_segments, 1);
        assert!(applied.skipped_stale.is_empty());
        assert_eq!(applied.previous_preamble.as_deref(), Some(""));
        // Source file on disk and engine source text remain byte-identical.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), src);
        assert_eq!(state.engine.text(), src);
        assert_eq!(
            state.engine.translations()[0].1.as_deref(),
            Some("你好 $x$ 世界。")
        );
        assert_eq!(
            mirror_preamble_of(&state, &path),
            "\\xeCJKsetup{CJKecglue={}}"
        );

        // Stale hash is refused cleanly.
        let stale = apply_mirror_fix_inner(
            &state,
            ApplyMirrorFixRequest {
                direction: Direction::EnZh,
                patches: vec![ApplySegmentPatch {
                    slot_id: slot.slot_id.clone(),
                    segment_id: Some(seg_id),
                    source_hash: "0000".into(),
                    original: slot.original.clone(),
                    new_translation: "不应该写入".into(),
                }],
                preamble: None,
            },
        )
        .unwrap();
        assert_eq!(stale.applied_segments, 0);
        assert_eq!(stale.skipped_stale, vec![slot.slot_id.clone()]);
        assert_eq!(
            state.engine.translations()[0].1.as_deref(),
            Some("你好 $x$ 世界。")
        );

        // Revert restores both the exact previous translation and empty preamble.
        let restored = revert_mirror_fix_inner(
            &state,
            RevertMirrorFixRequest {
                direction: Direction::EnZh,
                records: applied.revert_records,
                restore_preamble: applied.previous_preamble,
            },
        )
        .unwrap();
        assert_eq!(restored, 1);
        assert_eq!(
            state.engine.translations()[0].1.as_deref(),
            Some(old_tr.as_str())
        );
        assert_eq!(mirror_preamble_of(&state, &path), "");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), src);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
