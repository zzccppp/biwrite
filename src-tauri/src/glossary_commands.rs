//! Glossary and export commands. The glossary lives in `settings.json`;
//! CSV and export files are chosen in native dialogs on the Rust side.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use biwrite_core::GlossaryEntry;
use biwrite_core::glossary::{self, GlossaryError};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewWindow};

use crate::error::{CommandError, CommandResult};
use crate::files;
use crate::state::{Doc, Document, display_name};
use crate::{tray, windows};

/// Glossary CSVs are small (at most `MAX_ENTRIES` rows); refuse anything
/// this large.
const MAX_CSV_BYTES: u64 = 2_000_000;

/// The entries stay in the panel until Save. Discard during quit is
/// provisional: another window (or the document) can still cancel.
#[derive(Default)]
pub(crate) struct GlossaryDraft {
    /// Entries at the time this panel last opened or saved.
    base: Option<Vec<GlossaryEntry>>,
    pub dirty: bool,
    pub confirmed: bool,
    pub pending: Option<CloseQuestion>,
}

impl GlossaryDraft {
    pub fn needs_confirmation(&self) -> bool {
        self.dirty && !self.confirmed
    }
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct CloseQuestion {
    id: u32,
    quit: bool,
    #[serde(skip)]
    delivery: Delivery,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    AwaitingReceipt,
    Panel,
    Native,
}

#[tauri::command]
pub fn set_glossary_dirty(state: Doc, dirty: bool) {
    let mut draft = state.glossary_draft();
    if draft.base.is_none() {
        return; // A late report from a panel that has already gone away.
    }
    draft.dirty = dirty;
    draft.confirmed = false;
}

#[tauri::command]
pub fn close_glossary(state: Doc) {
    state.reset_glossary_draft();
}

#[tauri::command]
pub fn acknowledge_glossary_close(state: Doc, id: u32) -> bool {
    let mut draft = state.glossary_draft();
    let Some(question) = draft.pending.as_mut() else {
        return false;
    };
    if question.id != id || question.delivery != Delivery::AwaitingReceipt {
        return false;
    }
    question.delivery = Delivery::Panel;
    true
}

/// A second gesture before receipt transfers the question to the native
/// dialog. Late replies from the panel can no longer complete it.
pub(crate) fn focus_pending<R: Runtime>(
    app: &AppHandle<R>,
    doc: &Arc<Document>,
    quit: bool,
) -> bool {
    let fallback = {
        let mut draft = doc.glossary_draft();
        if !draft.needs_confirmation() {
            return false;
        }
        let Some(question) = draft.pending.as_mut() else {
            return false;
        };
        if question.delivery == Delivery::AwaitingReceipt {
            question.delivery = Delivery::Native;
            question.quit = quit;
            Some(question.id)
        } else {
            None
        }
    };
    let window = app.get_webview_window(&doc.label);
    if let Some(window) = &window {
        windows::bring_forward(window);
    }
    if let Some(id) = fallback {
        let handle = app.clone();
        let doc = Arc::clone(doc);
        let parent = window.map(|w| w.as_ref().window());
        files::ask_discard(
            app,
            parent.as_ref(),
            files::Unsaved::Glossary,
            move |discard| {
                resolve_close(&handle, &doc, id, Delivery::Native, discard);
            },
        );
    }
    true
}

/// Ask only the panel that owns the draft, including when hidden in the tray.
pub(crate) fn ask_to_close<R: Runtime>(app: &AppHandle<R>, doc: &Document, quit: bool) {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let Some(window) = app.get_webview_window(&doc.label) else {
        doc.withdraw_discards();
        return;
    };
    let question = {
        let mut draft = doc.glossary_draft();
        if draft.pending.is_some() || !draft.needs_confirmation() {
            return;
        }
        let question = CloseQuestion {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            quit,
            delivery: Delivery::AwaitingReceipt,
        };
        draft.pending = Some(question);
        question
    };
    windows::bring_forward(&window);
    if let Err(e) = app.emit_to(&doc.label, "glossary-close-requested", question) {
        log::error!("failed to ask about glossary changes: {e}");
        // Leave it unacknowledged so a retry can use the native dialog.
    }
}

#[tauri::command]
pub async fn answer_glossary_close<R: Runtime>(
    app: AppHandle<R>,
    state: Doc,
    id: u32,
    proceed: bool,
) {
    resolve_close(&app, &state, id, Delivery::Panel, proceed);
}

fn resolve_close<R: Runtime>(
    app: &AppHandle<R>,
    state: &Document,
    id: u32,
    delivery: Delivery,
    proceed: bool,
) {
    let question = {
        let mut draft = state.glossary_draft();
        let Some(question) = draft
            .pending
            .filter(|q| q.id == id && q.delivery == delivery)
        else {
            return;
        };
        draft.pending = None;
        draft.confirmed = proceed;
        question
    };
    if !proceed {
        state.withdraw_discards();
    } else if question.quit {
        tray::quit_app(app);
    } else if let Some(window) = app.get_webview_window(&state.label) {
        crate::finish_close(&window.as_ref().window());
    }
}

#[tauri::command]
pub fn get_glossary(state: Doc) -> Vec<GlossaryEntry> {
    let entries = state.settings().glossary.clone();
    state.glossary_draft().base = Some(entries.clone());
    entries
}

/// Take this panel's changes, including deletions. For terms it left
/// untouched, keep the latest saved version. Match keys as in `glossary::normalized`.
fn merge_glossary(
    base: &[GlossaryEntry],
    edited: Vec<GlossaryEntry>,
    current: &[GlossaryEntry],
) -> Vec<GlossaryEntry> {
    if base == current {
        return edited;
    }
    fn index(entries: &[GlossaryEntry]) -> HashMap<String, &GlossaryEntry> {
        entries.iter().map(|e| (e.term.to_lowercase(), e)).collect()
    }
    let original = index(base);
    let mut remaining = index(current);
    let mut merged = Vec::new();
    for entry in edited {
        let key = entry.term.to_lowercase();
        let saved = remaining.remove(&key);
        if original.get(&key).copied() == Some(&entry) {
            merged.extend(saved.cloned());
        } else {
            merged.push(entry);
        }
    }
    // Only append terms added elsewhere, in their saved order.
    for entry in current {
        let key = entry.term.to_lowercase();
        if remaining.contains_key(&key) && !original.contains_key(&key) {
            merged.push(entry.clone());
        }
    }
    merged
}

/// Save the glossary (cleaned up: trimmed, empty terms dropped, duplicates
/// merged). Paragraphs whose terms changed are retranslated.
#[tauri::command]
pub async fn save_glossary(
    state: Doc,
    entries: Vec<GlossaryEntry>,
) -> CommandResult<Vec<GlossaryEntry>> {
    let entries = glossary::normalized(entries);
    // Persist first, then commit to memory and the engines under one guard,
    // so a failed write or two overlapping saves can't leave settings and
    // engines disagreeing. (The engines never take the settings lock.)
    let mut settings = state.settings();
    let mut draft = state.glossary_draft();
    let entries = match &draft.base {
        Some(base) => merge_glossary(base, entries, &settings.glossary),
        None => entries,
    };
    glossary::check_size(&entries).map_err(|e| CommandError::Settings(e.to_string()))?;
    let mut next = settings.clone();
    next.glossary = entries.clone();
    state.persist(&next)?;
    *settings = next;
    if let Some(base) = &mut draft.base {
        base.clone_from(&entries);
    }
    draft.dirty = false;
    drop(draft);
    state.each_engine(|engine| engine.set_glossary(entries.clone()));
    log::info!("glossary saved ({} terms)", entries.len());
    Ok(entries)
}

/// Read a CSV chosen in the Open dialog. The entries are returned for review
/// and only take effect when saved. `None` if cancelled.
#[tauri::command]
pub async fn import_glossary(
    app: AppHandle,
    window: WebviewWindow,
) -> CommandResult<Option<Vec<GlossaryEntry>>> {
    let Some(path) = files::pick_open_kind(&app, &window, "CSV (term,translation)", &["csv"]).await
    else {
        return Ok(None);
    };
    let bytes = files::read_small_file(path.clone(), MAX_CSV_BYTES).await?;
    let parsed = tokio::task::spawn_blocking(move || glossary::from_csv(&bytes))
        .await
        .map_err(|e| CommandError::Task(e.to_string()))?;
    let entries = parsed
        .map_err(|e: GlossaryError| CommandError::Settings(format!("{}: {e}", path.display())))?;
    log::info!(
        "read {} glossary terms from {}",
        entries.len(),
        display_name(Some(&path))
    );
    Ok(Some(entries))
}

/// Write the saved glossary to a CSV chosen in the Save dialog. Returns the
/// file name, or `None` if cancelled.
#[tauri::command]
pub async fn export_glossary(
    app: AppHandle,
    window: WebviewWindow,
    state: Doc,
) -> CommandResult<Option<String>> {
    let csv = glossary::to_csv(&state.settings().glossary);
    let Some(path) =
        files::pick_save_kind(&app, &window, "CSV", &["csv"], None, "glossary.csv").await
    else {
        return Ok(None);
    };
    files::write_file_atomic(path.clone(), csv.into_bytes()).await?;
    log::info!("glossary exported to {}", display_name(Some(&path)));
    Ok(Some(display_name(Some(&path))))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportView {
    pub name: String,
    /// Paragraphs exported without a translation.
    pub missing: usize,
}

/// Export the document as bilingual Markdown (each paragraph in English,
/// then Chinese) to a file chosen in the Save dialog. `None` if cancelled.
#[tauri::command]
pub async fn export_bilingual(
    app: AppHandle,
    window: WebviewWindow,
    state: Doc,
    text: String,
    document: u64,
) -> CommandResult<Option<ExportView>> {
    // Normally a no-op: the frontend flushes edits first.
    state.sync_text(document, &text)?;
    // Paragraphs waiting out the translation delay go now.
    state.engine.translate_held();
    let current = state.file().path.clone();
    let suggested = format!("{}.bilingual.md", file_stem(current.as_deref()));
    let dir = current.as_deref().and_then(Path::parent);
    let Some(path) =
        files::pick_save_kind(&app, &window, "Markdown", &["md"], dir, &suggested).await
    else {
        return Ok(None);
    };
    crate::commands::not_open_elsewhere(&state, [&path])?;
    // Built after the dialog, so translations that finished meanwhile count.
    let export = state.engine.bilingual_markdown();
    files::write_file_atomic(path.clone(), export.text.into_bytes()).await?;
    log::info!(
        "exported {} ({} paragraphs not translated yet)",
        display_name(Some(&path)),
        export.missing
    );
    Ok(Some(ExportView {
        name: display_name(Some(&path)),
        missing: export.missing,
    }))
}

fn file_stem(path: Option<&Path>) -> String {
    path.and_then(Path::file_stem)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_names_follow_the_document() {
        assert_eq!(file_stem(Some(Path::new("/a/paper.tex"))), "paper");
        assert_eq!(file_stem(Some(Path::new("/a/notes.v2.md"))), "notes.v2");
        assert_eq!(file_stem(None), "Untitled");
    }
}
