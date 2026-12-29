//! Whole-project background LaTeX translation and project-level preamble
//! merging.
//!
//! Translates every `.tex` file reachable from a project's main file in
//! document order directly into the shared translation cache, without
//! interrupting file switching. Open files are owned by their window's
//! foreground engine and handed off seamlessly if the user switches away.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use biwrite_core::glossary::{self, Glossary};
use biwrite_core::lang::written_in;
use biwrite_core::segment::segment_with;
use biwrite_core::{
    ContentHash, Direction, LatexEngine, Mode, PreambleIndex, Protector, TextFile,
};
use biwrite_engine::{CacheKey, SegmentStatus, TranslateError, TranslationRequest};
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::Notify;
use tokio::task::JoinSet;

use crate::error::CommandResult;
use crate::latex_commands::{Project, canonical, project, project_of, relative};
use crate::sink::EVENT_PROJECT_TRANSLATE;
use crate::state::{AppState, Doc, Document};

/// Maximum include nesting depth when collecting project files.
const COLLECT_MAX_DEPTH: usize = 6;
/// Maximum total bytes read across included project files (8 MiB).
const COLLECT_BUDGET: usize = 8 << 20;

/// Maximum include nesting depth when merging preamble files.
const PREAMBLE_MAX_DEPTH: usize = 3;
/// Maximum number of preamble include files read.
const PREAMBLE_MAX_FILES: usize = 30;
/// Maximum total bytes read while merging preamble files (2 MiB).
const PREAMBLE_BUDGET: usize = 2 << 20;

/// Minimum interval between routine progress events emitted to webviews.
const EMIT_THROTTLE: Duration = Duration::from_millis(350);
/// Poll interval while waiting on a window's foreground engine to finish an
/// open project file in the deferred hand-off pass.
const DEFERRED_POLL: Duration = Duration::from_millis(400);
/// Brief yield when global concurrency is 1 and a foreground window has work.
const FG_YIELD_DELAY: Duration = Duration::from_millis(150);

/// Retry parameters for background translation requests.
const BG_MAX_RETRIES: u32 = 3;
const BG_BACKOFF_BASE: Duration = Duration::from_secs(1);
const BG_BACKOFF_MAX: Duration = Duration::from_secs(15);
const BG_SERVER_RETRY_MAX: Duration = Duration::from_secs(5);

/// Environments whose body contains tabular/graphics/code data fragments
/// rather than prose sections: `\input`s that only appear inside them are
/// skipped during include-tree discovery.
const SKIP_ENVS: &[&str] = &[
    "tabular",
    "tabular*",
    "tabularx",
    "tabulary",
    "longtable",
    "tikzpicture",
    "pgfpicture",
    "verbatim",
    "verbatim*",
    "lstlisting",
    "minted",
    "comment",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectTranslateStatus {
    Running,
    Paused,
    Done,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectFailedFile {
    pub file: String,
    pub failed: usize,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTranslateView {
    /// Matches `ProjectView.folder` (`p.dir.display().to_string()`).
    pub project_dir: String,
    pub direction: Direction,
    pub status: ProjectTranslateStatus,
    pub total_files: usize,
    pub completed_files: usize,
    pub total_segments: usize,
    pub completed_segments: usize,
    pub cached_segments: usize,
    pub failed_segments: usize,
    pub current_file: Option<String>,
    pub failed_files: Vec<ProjectFailedFile>,
}

/// Callback delivering [`ProjectTranslateView`] updates to windows (or a test
/// recorder).
pub type ProjectEmit = Arc<dyn Fn(&ProjectTranslateView) + Send + Sync>;

fn tauri_emitter(app: AppHandle) -> ProjectEmit {
    Arc::new(move |view: &ProjectTranslateView| {
        if let Err(e) = app.emit(EVENT_PROJECT_TRANSLATE, view) {
            log::warn!("failed to emit {EVENT_PROJECT_TRANSLATE}: {e}");
        }
    })
}

// ── Project-level PreambleIndex merging ──────────────────────────────

/// Strip a `%` comment from a single line, preserving escaped `\%`.
fn uncommented_line(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'%' => return &line[..i],
            _ => i += 1,
        }
    }
    line
}

/// Byte offset of `\begin{document}` outside `%` comments, if present.
fn find_begin_document(text: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let code = uncommented_line(line);
        if let Some(pos) = code.find("\\begin{document}") {
            return Some(offset + pos);
        }
        offset += line.len();
    }
    None
}

/// Slice of `text` before `\begin{document}` (outside comments), or all of
/// `text` if `\begin{document}` does not appear.
fn preamble_slice(text: &str) -> &str {
    match find_begin_document(text) {
        Some(pos) => &text[..pos],
        None => text,
    }
}

/// Extract `\input{...}` and `\include{...}` arguments from preamble text,
/// outside `%` comments, in order of appearance.
fn preamble_inputs(text: &str) -> Vec<String> {
    const CMDS: [&str; 2] = ["\\input{", "\\include{"];
    let mut out = Vec::new();
    for line in text.split_inclusive('\n') {
        let code = uncommented_line(line);
        let mut at = 0;
        while let Some((rel, len)) = CMDS
            .iter()
            .filter_map(|c| code[at..].find(c).map(|i| (at + i, c.len())))
            .min_by_key(|(i, _)| *i)
        {
            let rest = &code[rel + len..];
            let Some(close) = rest.find('}') else {
                break;
            };
            let arg = rest[..close].trim();
            if !arg.is_empty() {
                out.push(arg.to_owned());
            }
            at = rel + len + close + 1;
        }
    }
    out
}

/// Resolve an included LaTeX filename relative to canonical project `dir`.
fn resolve_include(canon_dir: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('\\') || name.contains('#') {
        return None;
    }
    let plain = canon_dir.join(name);
    let candidate = if plain.extension().is_some() && plain.is_file() {
        plain
    } else {
        canon_dir.join(format!("{name}.tex"))
    };
    let canon = canonical(&candidate);
    (canon.starts_with(canon_dir) && canon.is_file()).then_some(canon)
}

/// Read a UTF-8 LaTeX file from disk within a shared byte budget.
fn read_tex_budgeted(path: &Path, budget: &mut usize) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    *budget = budget.checked_sub(bytes.len())?;
    TextFile::decode(bytes)
        .ok()
        .map(|f| f.text().to_owned())
}

/// Build the merged [`PreambleIndex`] for a LaTeX project: parses `root_text`
/// and merges every `\input`/`\include` file referenced in its preamble
/// (before `\begin{document}`, up to depth 3, max 30 files).
pub(crate) fn project_preamble(dir: &Path, root: &Path, root_text: &str) -> PreambleIndex {
    let canon_dir = canonical(dir);
    let canon_root = canonical(root);
    let mut index = PreambleIndex::from_latex(root_text);
    let mut seen: HashSet<PathBuf> = HashSet::new();
    seen.insert(canon_root);
    let mut files_read = 0usize;
    let mut budget = PREAMBLE_BUDGET;

    fn walk(
        canon_dir: &Path,
        pre_text: &str,
        depth: usize,
        seen: &mut HashSet<PathBuf>,
        files_read: &mut usize,
        budget: &mut usize,
        index: &mut PreambleIndex,
    ) {
        if depth >= PREAMBLE_MAX_DEPTH || *files_read >= PREAMBLE_MAX_FILES {
            return;
        }
        for name in preamble_inputs(pre_text) {
            if *files_read >= PREAMBLE_MAX_FILES {
                break;
            }
            let Some(sub_path) = resolve_include(canon_dir, &name) else {
                continue;
            };
            if !seen.insert(sub_path.clone()) {
                continue;
            }
            let Some(sub_text) = read_tex_budgeted(&sub_path, budget) else {
                continue;
            };
            *files_read += 1;
            index.merge(&PreambleIndex::from_latex(&sub_text));
            walk(
                canon_dir,
                preamble_slice(&sub_text),
                depth + 1,
                seen,
                files_read,
                budget,
                index,
            );
        }
    }

    walk(
        &canon_dir,
        preamble_slice(root_text),
        0,
        &mut seen,
        &mut files_read,
        &mut budget,
        &mut index,
    );
    index
}

/// Compute the merged project [`PreambleIndex`] for a `.tex` file at `path`
/// whose text is `saved`, before `state.file()` has been updated.
pub(crate) fn preamble_for_path(
    state: &Document,
    path: &Path,
    saved: &str,
) -> Option<PreambleIndex> {
    if Mode::from_path(path) != Mode::Latex {
        return None;
    }
    let p = project_of(state, path, saved.to_owned()).ok()?;
    Some(project_preamble(&p.dir, &p.root, &p.root_text))
}

/// Resolve and apply the current document's merged project [`PreambleIndex`]
/// onto its engine (clears it for non-LaTeX documents).
#[allow(dead_code)]
pub(crate) fn apply_project_preamble(state: &Document) {
    if state.engine.mode() != Mode::Latex {
        state.engine.set_preamble(None);
        return;
    }
    if let Ok(p) = project(state) {
        let preamble = project_preamble(&p.dir, &p.root, &p.root_text);
        state.engine.set_preamble(Some(preamble));
    }
}

// ── Include-tree discovery ───────────────────────────────────────────

fn is_skipped_env(name: &str) -> bool {
    SKIP_ENVS.contains(&name) || SKIP_ENVS.contains(&name.trim_end_matches('*'))
}

#[derive(Clone, Copy)]
enum ScanToken {
    Begin,
    End,
    Include,
}

/// Scan `text` for `\input{...}`, `\include{...}`, and `\subfile{...}`
/// directives outside `%` comments and outside skipped environments
/// (`tabular`, `tikzpicture`, `verbatim`, `lstlisting`, `minted`, `comment`,
/// etc.). If `text` contains `\begin{document}`, scanning starts after it and
/// stops at `\end{document}` so preamble macro files are not treated as body
/// sections.
pub(crate) fn scan_includes_outside_skipped(text: &str) -> Vec<String> {
    const TOKENS: [(&str, ScanToken); 5] = [
        ("\\begin{", ScanToken::Begin),
        ("\\end{", ScanToken::End),
        ("\\input{", ScanToken::Include),
        ("\\include{", ScanToken::Include),
        ("\\subfile{", ScanToken::Include),
    ];

    let body = match find_begin_document(text) {
        Some(pos) => &text[pos + "\\begin{document}".len()..],
        None => text,
    };

    let mut out = Vec::new();
    let mut skip_depth = 0usize;

    'lines: for line in body.split_inclusive('\n') {
        let code = uncommented_line(line);
        let mut at = 0;
        while let Some((pos, len, kind)) = TOKENS
            .iter()
            .filter_map(|&(pat, kind)| code[at..].find(pat).map(|i| (at + i, pat.len(), kind)))
            .min_by_key(|&(i, _, _)| i)
        {
            let rest = &code[pos + len..];
            let Some(close) = rest.find('}') else {
                break;
            };
            let arg = rest[..close].trim();
            match kind {
                ScanToken::Begin => {
                    if is_skipped_env(arg) {
                        skip_depth += 1;
                    }
                }
                ScanToken::End => {
                    if skip_depth == 0 && arg == "document" {
                        break 'lines;
                    }
                    if is_skipped_env(arg) {
                        skip_depth = skip_depth.saturating_sub(1);
                    }
                }
                ScanToken::Include => {
                    if skip_depth == 0 && !arg.is_empty() {
                        out.push(arg.to_owned());
                    }
                }
            }
            at = pos + len + close + 1;
        }
    }

    out
}

/// Whether `text` is already written in the target language of `direction`.
fn is_target_language(text: &str, direction: Direction) -> bool {
    match written_in(text, Mode::Latex) {
        Some(dir) => dir != direction,
        None => match direction {
            Direction::EnZh => crate::pairing::is_chinese(text),
            Direction::ZhEn => false,
        },
    }
}

/// Whether a paired mirror file's text is in the target language of `direction`.
fn mirror_is_in_target(mirror_text: &str, direction: Direction) -> bool {
    if mirror_text.trim().is_empty() {
        return false;
    }
    match written_in(mirror_text, Mode::Latex) {
        Some(dir) => dir != direction,
        None => crate::pairing::is_chinese(mirror_text) == (direction == Direction::EnZh),
    }
}

/// Whether `path` already has a target-language paired mirror file on disk.
fn has_target_mirror(state: &Document, path: &Path, direction: Direction) -> bool {
    let Some(mirror) = crate::pairing::mirror_path(state, path) else {
        return false;
    };
    let Ok(bytes) = std::fs::read(&mirror) else {
        return false;
    };
    let Ok(file) = TextFile::decode(bytes) else {
        return false;
    };
    mirror_is_in_target(file.text(), direction)
}

/// Walk the LaTeX project's include tree in document order starting from
/// `p.root`, skipping files inside tabular/TikZ/verbatim/comment environments,
/// files already written in `direction`'s target language, and files that
/// already have a paired target-language mirror file on disk.
pub(crate) fn collect_project_files(
    state: &Document,
    p: &Project,
    direction: Direction,
) -> Vec<(PathBuf, String)> {
    let canon_dir = canonical(&p.dir);
    let canon_root = canonical(&p.root);
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut budget = COLLECT_BUDGET;
    let mut out: Vec<(PathBuf, String)> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn visit(
        state: &Document,
        canon_dir: &Path,
        path: PathBuf,
        text: String,
        direction: Direction,
        depth: usize,
        seen: &mut HashSet<PathBuf>,
        budget: &mut usize,
        out: &mut Vec<(PathBuf, String)>,
    ) {
        if !is_target_language(&text, direction) && !has_target_mirror(state, &path, direction) {
            if let Some(rel) = relative(&path, canon_dir) {
                out.push((path.clone(), rel));
            }
        }
        if depth >= COLLECT_MAX_DEPTH {
            return;
        }
        for name in scan_includes_outside_skipped(&text) {
            let Some(sub_path) = resolve_include(canon_dir, &name) else {
                continue;
            };
            if !seen.insert(sub_path.clone()) {
                continue;
            }
            let Some(sub_text) = read_tex_budgeted(&sub_path, budget) else {
                continue;
            };
            visit(
                state,
                canon_dir,
                sub_path,
                sub_text,
                direction,
                depth + 1,
                seen,
                budget,
                out,
            );
        }
    }

    seen.insert(canon_root.clone());
    budget = budget.saturating_sub(p.root_text.len());
    visit(
        state,
        &canon_dir,
        canon_root,
        p.root_text.clone(),
        direction,
        0,
        &mut seen,
        &mut budget,
        &mut out,
    );
    out
}

// ── Background job control & manager ─────────────────────────────────

struct JobControl {
    cancelled: AtomicBool,
    paused: AtomicBool,
    notify: Notify,
}

impl JobControl {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

struct JobEntry {
    id: u64,
    ctrl: Arc<JobControl>,
    view: ProjectTranslateView,
    emit: ProjectEmit,
}

#[derive(Default)]
pub struct ProjectTranslateManager {
    jobs: Mutex<HashMap<PathBuf, JobEntry>>,
    next_id: AtomicU64,
}

impl ProjectTranslateManager {
    fn lock_jobs(&self) -> MutexGuard<'_, HashMap<PathBuf, JobEntry>> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start (or deduplicate / resume) whole-project background translation for
    /// `doc`'s LaTeX project.
    pub(crate) async fn start(
        &self,
        app_state: Arc<AppState>,
        doc: &Document,
        emit: ProjectEmit,
    ) -> CommandResult<ProjectTranslateView> {
        let p = project(doc)?;
        let canonical_dir = canonical(&p.dir);
        let project_dir = canonical_dir.display().to_string();

        // Fast path: already running or paused for this project directory.
        {
            let mut jobs = self.lock_jobs();
            if let Some(entry) = jobs.get_mut(&canonical_dir) {
                match entry.view.status {
                    ProjectTranslateStatus::Running => {
                        let view = entry.view.clone();
                        drop(jobs);
                        ensure_foreground_running(doc);
                        return Ok(view);
                    }
                    ProjectTranslateStatus::Paused => {
                        entry.ctrl.set_paused(false);
                        entry.view.status = ProjectTranslateStatus::Running;
                        entry.emit = Arc::clone(&emit);
                        let view = entry.view.clone();
                        drop(jobs);
                        ensure_foreground_running(doc);
                        emit(&view);
                        return Ok(view);
                    }
                    ProjectTranslateStatus::Done | ProjectTranslateStatus::Stopped => {}
                }
            }
        }

        let direction = doc.file().home;
        let preamble = project_preamble(&canonical_dir, &p.root, &p.root_text);
        doc.engine.set_preamble(Some(preamble.clone()));
        let files = collect_project_files(doc, &p, direction);
        let progress = initial_file_progress(&app_state, &files, direction, &preamble);
        let all_done = progress.iter().all(|f| f.done);

        let initial_status = if all_done {
            ProjectTranslateStatus::Done
        } else {
            ProjectTranslateStatus::Running
        };
        let first_file = if all_done {
            None
        } else {
            progress.iter().find(|f| !f.done).map(|f| f.rel.clone())
        };
        let initial_view =
            build_view(&project_dir, direction, initial_status, first_file, &progress);

        let (job_id, ctrl) = {
            let mut jobs = self.lock_jobs();
            // Re-check after scanning in case a concurrent start won the race.
            if let Some(entry) = jobs.get_mut(&canonical_dir) {
                match entry.view.status {
                    ProjectTranslateStatus::Running => {
                        let view = entry.view.clone();
                        drop(jobs);
                        ensure_foreground_running(doc);
                        return Ok(view);
                    }
                    ProjectTranslateStatus::Paused => {
                        entry.ctrl.set_paused(false);
                        entry.view.status = ProjectTranslateStatus::Running;
                        entry.emit = Arc::clone(&emit);
                        let view = entry.view.clone();
                        drop(jobs);
                        ensure_foreground_running(doc);
                        emit(&view);
                        return Ok(view);
                    }
                    ProjectTranslateStatus::Done | ProjectTranslateStatus::Stopped => {}
                }
            }
            let job_id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
            let ctrl = Arc::new(JobControl::new());
            jobs.insert(
                canonical_dir.clone(),
                JobEntry {
                    id: job_id,
                    ctrl: Arc::clone(&ctrl),
                    view: initial_view.clone(),
                    emit: Arc::clone(&emit),
                },
            );
            (job_id, ctrl)
        };

        if all_done {
            emit(&initial_view);
            return Ok(initial_view);
        }

        ensure_project_windows_running(&app_state, &canonical_dir);
        emit(&initial_view);

        let root_path = canonical(&p.root);
        let worker_ctx = WorkerContext {
            app: app_state,
            canonical_dir,
            project_dir,
            root_path,
            direction,
            preamble,
            job_id,
            ctrl,
            emit,
        };
        tokio::spawn(run_worker(worker_ctx, progress));
        Ok(initial_view)
    }

    /// Stop an active (`Running` or `Paused`) project translation job for
    /// `doc`'s project. Returns the updated `Stopped` view if a job was active.
    pub(crate) fn stop_for_doc(&self, doc: &Document) -> Option<ProjectTranslateView> {
        let canonical_dir = project_dir_of(doc)?;
        self.stop_dir(&canonical_dir)
    }

    /// Return the current [`ProjectTranslateView`] for `doc`'s project, if any.
    pub(crate) fn status_for_doc(&self, doc: &Document) -> Option<ProjectTranslateView> {
        let canonical_dir = project_dir_of(doc)?;
        self.lock_jobs()
            .get(&canonical_dir)
            .map(|entry| entry.view.clone())
    }

    /// Pause or resume the active background job for `doc`'s project (coupled
    /// to the window's auto-translate toggle).
    pub(crate) fn set_paused_for_doc(&self, doc: &Document, paused: bool) {
        let Some(canonical_dir) = project_dir_of(doc) else {
            return;
        };
        let to_emit = {
            let mut jobs = self.lock_jobs();
            let Some(entry) = jobs.get_mut(&canonical_dir) else {
                return;
            };
            if paused && entry.view.status == ProjectTranslateStatus::Running {
                entry.ctrl.set_paused(true);
                entry.view.status = ProjectTranslateStatus::Paused;
                Some((entry.view.clone(), Arc::clone(&entry.emit)))
            } else if !paused && entry.view.status == ProjectTranslateStatus::Paused {
                entry.ctrl.set_paused(false);
                entry.view.status = ProjectTranslateStatus::Running;
                Some((entry.view.clone(), Arc::clone(&entry.emit)))
            } else {
                None
            }
        };
        if let Some((view, emit)) = to_emit {
            emit(&view);
        }
    }

    /// Stop any active background job whose project directory is no longer
    /// held by any live window in `app`.
    pub(crate) fn cleanup_orphaned(&self, app: &AppState) {
        let live_docs: Vec<Arc<Document>> = app
            .documents()
            .into_iter()
            .filter(|d| !d.is_shut_down())
            .collect();
        let active_dirs: Vec<PathBuf> = {
            let jobs = self.lock_jobs();
            jobs.iter()
                .filter(|(_, e)| {
                    matches!(
                        e.view.status,
                        ProjectTranslateStatus::Running | ProjectTranslateStatus::Paused
                    )
                })
                .map(|(dir, _)| dir.clone())
                .collect()
        };
        for dir in active_dirs {
            let held = live_docs
                .iter()
                .any(|d| doc_belongs_to_project(d, &dir));
            if !held {
                let _ = self.stop_dir(&dir);
            }
        }
    }

    fn stop_dir(&self, canonical_dir: &Path) -> Option<ProjectTranslateView> {
        let stopped = {
            let mut jobs = self.lock_jobs();
            let entry = jobs.get_mut(canonical_dir)?;
            if !matches!(
                entry.view.status,
                ProjectTranslateStatus::Running | ProjectTranslateStatus::Paused
            ) {
                return None;
            }
            entry.ctrl.cancel();
            entry.view.status = ProjectTranslateStatus::Stopped;
            entry.view.current_file = None;
            (entry.view.clone(), Arc::clone(&entry.emit))
        };
        (stopped.1)(&stopped.0);
        Some(stopped.0)
    }

    fn update_view(&self, canonical_dir: &Path, job_id: u64, view: ProjectTranslateView) -> bool {
        let mut jobs = self.lock_jobs();
        let Some(entry) = jobs.get_mut(canonical_dir) else {
            return false;
        };
        if entry.id != job_id {
            return false;
        }
        // Never resurrect a cancelled job to Running/Paused/Done.
        if entry.ctrl.is_cancelled() && view.status != ProjectTranslateStatus::Stopped {
            return false;
        }
        entry.view = view;
        true
    }

    /// Mark job stopped from the worker if `stop_dir` did not already emit
    /// `Stopped`. Returns `true` if the worker should emit `Stopped`.
    fn finalize_stopped(
        &self,
        canonical_dir: &Path,
        job_id: u64,
        view: ProjectTranslateView,
    ) -> bool {
        let mut jobs = self.lock_jobs();
        let Some(entry) = jobs.get_mut(canonical_dir) else {
            return false;
        };
        if entry.id != job_id {
            return false;
        }
        let already_stopped = entry.view.status == ProjectTranslateStatus::Stopped;
        entry.view = view;
        !already_stopped
    }
}

fn ensure_foreground_running(doc: &Document) {
    if !doc.engine.settings().auto_translate {
        doc.engine.set_auto_translate(true);
    } else {
        doc.engine.continue_translation(false);
    }
}

fn ensure_project_windows_running(app: &AppState, canonical_dir: &Path) {
    for d in app.documents() {
        if !d.is_shut_down() && doc_belongs_to_project(&d, canonical_dir) {
            ensure_foreground_running(&d);
        }
    }
}

fn is_tex_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("tex"))
}

fn doc_belongs_to_project(doc: &Document, canonical_dir: &Path) -> bool {
    doc.files()
        .iter()
        .any(|f| is_tex_path(f) && canonical(f).starts_with(canonical_dir))
}

fn project_dir_of(doc: &Document) -> Option<PathBuf> {
    project(doc).ok().map(|p| canonical(&p.dir))
}

// ── Per-file progress & segment extraction ───────────────────────────

#[derive(Clone, Debug)]
struct FileProgress {
    path: PathBuf,
    rel: String,
    total_segments: usize,
    completed_segments: usize,
    cached_segments: usize,
    failed_segments: usize,
    last_error: Option<String>,
    done: bool,
}

#[derive(Clone, Debug)]
struct SegmentWork {
    source: String,
    hash: ContentHash,
    context_before: Option<String>,
    context_after: Option<String>,
}

fn build_view(
    project_dir: &str,
    direction: Direction,
    status: ProjectTranslateStatus,
    current_file: Option<String>,
    progress: &[FileProgress],
) -> ProjectTranslateView {
    let total_files = progress.len();
    let completed_files = progress.iter().filter(|f| f.done).count();
    let total_segments = progress.iter().map(|f| f.total_segments).sum();
    let completed_segments = progress.iter().map(|f| f.completed_segments).sum();
    let cached_segments = progress.iter().map(|f| f.cached_segments).sum();
    let failed_segments = progress.iter().map(|f| f.failed_segments).sum();
    let failed_files = progress
        .iter()
        .filter(|f| f.failed_segments > 0)
        .map(|f| ProjectFailedFile {
            file: f.rel.clone(),
            failed: f.failed_segments,
            error: f.last_error.clone().unwrap_or_default(),
        })
        .collect();
    ProjectTranslateView {
        project_dir: project_dir.to_owned(),
        direction,
        status,
        total_files,
        completed_files,
        total_segments,
        completed_segments,
        cached_segments,
        failed_segments,
        current_file,
        failed_files,
    }
}

/// Extract translatable non-empty segments from LaTeX `text` using the merged
/// project `preamble` (exact same CST projection and neighbour context as
/// `biwrite-engine`).
fn extract_segments(text: &str, preamble: &PreambleIndex) -> Vec<SegmentWork> {
    let segs = segment_with(text, Mode::Latex, LatexEngine::Cst, Some(preamble));
    let mut out = Vec::new();
    for (idx, seg) in segs.iter().enumerate() {
        if !seg.kind.is_translatable() {
            continue;
        }
        let content = seg.content(text);
        if content.trim().is_empty() {
            continue;
        }
        let context_before = (0..idx)
            .rev()
            .map(|i| &segs[i])
            .find(|s| s.kind.is_translatable())
            .map(|s| s.content(text).to_owned());
        let context_after = (idx + 1..segs.len())
            .map(|i| &segs[i])
            .find(|s| s.kind.is_translatable())
            .map(|s| s.content(text).to_owned());
        out.push(SegmentWork {
            source: content.to_owned(),
            hash: ContentHash::of_content(content, Mode::Latex),
            context_before,
            context_after,
        });
    }
    out
}

/// Compute glossary fingerprint and cache key matching `biwrite-engine`
/// (`State::glossary_fp_toward` and `State::cache_key_toward`) identically.
fn cache_key_for(
    provider: &str,
    model: &str,
    direction: Direction,
    source: &str,
    hash: ContentHash,
    glossary: &Glossary,
    preamble: &PreambleIndex,
) -> (CacheKey, Vec<biwrite_core::GlossaryEntry>) {
    let relevant = if glossary.is_empty() {
        Vec::new()
    } else {
        let masked = Protector::with_engine(Mode::Latex, LatexEngine::Cst)
            .with_preamble(preamble.clone())
            .mask(source);
        glossary.relevant(&masked, direction)
    };
    let fp = glossary::fingerprint(&relevant);
    let key = CacheKey {
        hash,
        direction,
        provider: provider.to_owned(),
        model: model.to_owned(),
        glossary: fp,
    };
    (key, relevant)
}

fn find_holding_doc(app: &AppState, path: &Path) -> Option<Arc<Document>> {
    app.documents()
        .into_iter()
        .filter(|d| !d.is_shut_down())
        .find(|d| d.holds(path))
}

fn initial_file_progress(
    app: &AppState,
    files: &[(PathBuf, String)],
    direction: Direction,
    preamble: &PreambleIndex,
) -> Vec<FileProgress> {
    let translator = Arc::clone(
        &app.translator
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    let provider = translator.provider().to_owned();
    let model = translator.model().to_owned();
    let glossary = Glossary::new(app.settings().glossary.clone());

    files
        .iter()
        .map(|(path, rel)| {
            if let Some(holding) = find_holding_doc(app, path)
                && holding.engine.direction() == direction
            {
                let trans = holding.engine.translations();
                let total = trans.len();
                let translated = trans.iter().filter(|(_, t)| t.is_some()).count();
                let pending = holding.engine.pending();
                let done = total == 0 || (translated == total && pending == 0);
                return FileProgress {
                    path: path.clone(),
                    rel: rel.clone(),
                    total_segments: total,
                    completed_segments: translated,
                    cached_segments: translated,
                    failed_segments: 0,
                    last_error: None,
                    done,
                };
            }

            let text = std::fs::read(path)
                .ok()
                .and_then(|b| TextFile::decode(b).ok())
                .map(|f| f.text().to_owned())
                .unwrap_or_default();
            let segs = extract_segments(&text, preamble);
            let total = segs.len();
            let mut cached = 0usize;
            for seg in &segs {
                let (key, _) = cache_key_for(
                    &provider,
                    &model,
                    direction,
                    &seg.source,
                    seg.hash,
                    &glossary,
                    preamble,
                );
                if app.cache.get(&key).ok().flatten().is_some() {
                    cached += 1;
                }
            }
            FileProgress {
                path: path.clone(),
                rel: rel.clone(),
                total_segments: total,
                completed_segments: cached,
                cached_segments: cached,
                failed_segments: 0,
                last_error: None,
                done: cached == total,
            }
        })
        .collect()
}

// ── Background worker execution ──────────────────────────────────────

struct WorkerContext {
    app: Arc<AppState>,
    canonical_dir: PathBuf,
    project_dir: String,
    root_path: PathBuf,
    direction: Direction,
    preamble: PreambleIndex,
    job_id: u64,
    ctrl: Arc<JobControl>,
    emit: ProjectEmit,
}

impl WorkerContext {
    fn sync_and_emit(
        &self,
        progress: &[FileProgress],
        current_file: Option<String>,
        last_emit: &mut Instant,
        force: bool,
    ) {
        if !force && last_emit.elapsed() < EMIT_THROTTLE {
            return;
        }
        let status = if self.ctrl.is_cancelled() {
            return;
        } else if self.ctrl.is_paused() {
            ProjectTranslateStatus::Paused
        } else {
            ProjectTranslateStatus::Running
        };
        let view = build_view(
            &self.project_dir,
            self.direction,
            status,
            current_file,
            progress,
        );
        if self
            .app
            .project_translate
            .update_view(&self.canonical_dir, self.job_id, view.clone())
        {
            *last_emit = Instant::now();
            (self.emit)(&view);
        }
    }

    fn finish_stopped(&self, progress: &[FileProgress]) {
        let view = build_view(
            &self.project_dir,
            self.direction,
            ProjectTranslateStatus::Stopped,
            None,
            progress,
        );
        if self
            .app
            .project_translate
            .finalize_stopped(&self.canonical_dir, self.job_id, view.clone())
        {
            (self.emit)(&view);
        }
    }

    fn finish_done(&self, progress: &[FileProgress]) {
        let view = build_view(
            &self.project_dir,
            self.direction,
            ProjectTranslateStatus::Done,
            None,
            progress,
        );
        if self
            .app
            .project_translate
            .update_view(&self.canonical_dir, self.job_id, view.clone())
        {
            (self.emit)(&view);
        }
    }

    fn doc_note_for(&self, file_path: &Path) -> Option<String> {
        let s = self.app.settings();
        s.doc_notes
            .get(&file_path.display().to_string())
            .or_else(|| s.doc_notes.get(&self.root_path.display().to_string()))
            .cloned()
            .filter(|n| !n.trim().is_empty())
    }
}

/// Wait while paused. Returns `false` if cancelled.
async fn wait_if_paused(ctrl: &JobControl) -> bool {
    loop {
        let notify = ctrl.notify.notified();
        tokio::pin!(notify);
        notify.as_mut().enable();
        if ctrl.is_cancelled() {
            return false;
        }
        if !ctrl.is_paused() {
            return true;
        }
        notify.await;
    }
}

/// Sleep for `delay`, returning `false` immediately if cancelled.
async fn sleep_cancelable(ctrl: &JobControl, delay: Duration) -> bool {
    let sleep = tokio::time::sleep(delay);
    tokio::pin!(sleep);
    loop {
        let notify = ctrl.notify.notified();
        tokio::pin!(notify);
        notify.as_mut().enable();
        if ctrl.is_cancelled() {
            return false;
        }
        tokio::select! {
            biased;
            () = &mut notify => {
                if ctrl.is_cancelled() {
                    return false;
                }
            }
            () = &mut sleep => return !ctrl.is_cancelled(),
        }
    }
}

/// Await `fut`, aborting and returning `None` immediately if cancelled.
async fn run_cancelable<F, T>(ctrl: &JobControl, fut: F) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    tokio::pin!(fut);
    loop {
        let notify = ctrl.notify.notified();
        tokio::pin!(notify);
        notify.as_mut().enable();
        if ctrl.is_cancelled() {
            return None;
        }
        tokio::select! {
            biased;
            () = &mut notify => {
                if ctrl.is_cancelled() {
                    return None;
                }
            }
            out = &mut fut => return Some(out),
        }
    }
}

#[derive(Debug)]
enum ItemOutcome {
    Translated,
    Cached,
    Failed(String),
    Cancelled,
}

#[derive(Debug)]
enum FileRunResult {
    Completed,
    YieldedToOpen,
    Cancelled,
}

async fn run_worker(ctx: WorkerContext, mut progress: Vec<FileProgress>) {
    let mut last_emit = Instant::now();
    let mut deferred_open: Vec<usize> = Vec::new();

    // Main pass: process every unopened file in document order, deferring
    // currently open files to avoid duplicating work with foreground engines.
    for idx in 0..progress.len() {
        if !wait_if_paused(&ctx.ctrl).await {
            ctx.finish_stopped(&progress);
            return;
        }
        if progress[idx].done {
            continue;
        }
        let path = progress[idx].path.clone();
        if find_holding_doc(&ctx.app, &path).is_some() {
            deferred_open.push(idx);
            continue;
        }
        match translate_unopened_file(&ctx, &mut progress, idx, &mut last_emit).await {
            FileRunResult::Completed => {}
            FileRunResult::YieldedToOpen => {
                deferred_open.push(idx);
            }
            FileRunResult::Cancelled => {
                ctx.finish_stopped(&progress);
                return;
            }
        }
    }

    // Hand-off pass for deferred open files: wait while foreground translates
    // them, or immediately take over if the user switches away.
    while !deferred_open.is_empty() {
        if !wait_if_paused(&ctx.ctrl).await {
            ctx.finish_stopped(&progress);
            return;
        }
        let mut still_waiting = Vec::new();
        for idx in deferred_open {
            if !wait_if_paused(&ctx.ctrl).await {
                ctx.finish_stopped(&progress);
                return;
            }
            if progress[idx].done {
                continue;
            }
            let path = progress[idx].path.clone();
            if let Some(holding) = find_holding_doc(&ctx.app, &path) {
                let pending = sync_open_file_progress(&ctx, &holding, &mut progress[idx]);
                if pending > 0 {
                    let rel = progress[idx].rel.clone();
                    ctx.sync_and_emit(&progress, Some(rel), &mut last_emit, false);
                    still_waiting.push(idx);
                } else {
                    progress[idx].done = true;
                    ctx.sync_and_emit(&progress, None, &mut last_emit, true);
                }
            } else {
                // User switched away from this file: background worker takes
                // over any remaining uncached segments right now.
                match translate_unopened_file(&ctx, &mut progress, idx, &mut last_emit).await {
                    FileRunResult::Completed => {}
                    FileRunResult::YieldedToOpen => {
                        still_waiting.push(idx);
                    }
                    FileRunResult::Cancelled => {
                        ctx.finish_stopped(&progress);
                        return;
                    }
                }
            }
        }
        deferred_open = still_waiting;
        if !deferred_open.is_empty() && !sleep_cancelable(&ctx.ctrl, DEFERRED_POLL).await {
            ctx.finish_stopped(&progress);
            return;
        }
    }

    if ctx.ctrl.is_cancelled() {
        ctx.finish_stopped(&progress);
    } else {
        ctx.finish_done(&progress);
    }
}

/// Update `fp` from a window's foreground engine holding that file. Returns
/// the foreground engine's remaining pending count if still translating in the
/// project direction.
fn sync_open_file_progress(
    ctx: &WorkerContext,
    holding: &Document,
    fp: &mut FileProgress,
) -> usize {
    if holding.engine.direction() == ctx.direction {
        let trans = holding.engine.translations();
        let snap = holding.engine.snapshot();
        let total = trans.len();
        let translated = trans.iter().filter(|(_, t)| t.is_some()).count();
        let mut failed = 0usize;
        let mut last_err: Option<String> = None;
        for st in &snap.states {
            if st.status == SegmentStatus::Error {
                failed += 1;
                if let Some(err) = &st.error {
                    last_err = Some(biwrite_providers::redact(err, ""));
                }
            }
        }
        fp.total_segments = total;
        fp.completed_segments = translated;
        fp.cached_segments = fp.cached_segments.min(translated);
        fp.failed_segments = failed;
        fp.last_error = last_err;
        holding.engine.pending()
    } else {
        // Window is swapped (editing the target language): count cache hits
        // on disk without colliding with the swapped editor.
        let translator = Arc::clone(
            &ctx.app
                .translator
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let glossary = Glossary::new(ctx.app.settings().glossary.clone());
        let text = std::fs::read(&fp.path)
            .ok()
            .and_then(|b| TextFile::decode(b).ok())
            .map(|f| f.text().to_owned())
            .unwrap_or_default();
        let segs = extract_segments(&text, &ctx.preamble);
        let mut cached = 0usize;
        for seg in &segs {
            let (key, _) = cache_key_for(
                translator.provider(),
                translator.model(),
                ctx.direction,
                &seg.source,
                seg.hash,
                &glossary,
                &ctx.preamble,
            );
            if ctx.app.cache.get(&key).ok().flatten().is_some() {
                cached += 1;
            }
        }
        fp.total_segments = segs.len();
        fp.completed_segments = cached;
        fp.cached_segments = cached;
        0
    }
}

/// Translate every uncached segment of `progress[idx]` into `ctx.app.cache`
/// using foreground-priority dynamic concurrency.
async fn translate_unopened_file(
    ctx: &WorkerContext,
    progress: &mut [FileProgress],
    idx: usize,
    last_emit: &mut Instant,
) -> FileRunResult {
    let path = progress[idx].path.clone();
    let rel = progress[idx].rel.clone();

    let Ok(bytes) = std::fs::read(&path) else {
        progress[idx].done = true;
        ctx.sync_and_emit(progress, None, last_emit, true);
        return FileRunResult::Completed;
    };
    let Ok(file) = TextFile::decode(bytes) else {
        progress[idx].failed_segments = progress[idx].total_segments.max(1);
        progress[idx].last_error = Some("file is not valid UTF-8".to_owned());
        progress[idx].done = true;
        ctx.sync_and_emit(progress, None, last_emit, true);
        return FileRunResult::Completed;
    };

    let all_segs = extract_segments(file.text(), &ctx.preamble);
    let translator = Arc::clone(
        &ctx.app
            .translator
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    let glossary = Glossary::new(ctx.app.settings().glossary.clone());

    let mut uncached: Vec<SegmentWork> = Vec::new();
    let mut already_cached = 0usize;
    for seg in all_segs {
        let (key, _) = cache_key_for(
            translator.provider(),
            translator.model(),
            ctx.direction,
            &seg.source,
            seg.hash,
            &glossary,
            &ctx.preamble,
        );
        if ctx.app.cache.get(&key).ok().flatten().is_some() {
            already_cached += 1;
        } else {
            uncached.push(seg);
        }
    }

    progress[idx].total_segments = already_cached + uncached.len();
    progress[idx].cached_segments = already_cached;
    progress[idx].completed_segments = already_cached;
    progress[idx].failed_segments = 0;
    progress[idx].last_error = None;

    if uncached.is_empty() {
        progress[idx].done = true;
        ctx.sync_and_emit(progress, None, last_emit, true);
        return FileRunResult::Completed;
    }

    ctx.sync_and_emit(progress, Some(rel.clone()), last_emit, true);

    let mut next_idx = 0usize;
    let mut in_flight: JoinSet<Vec<ItemOutcome>> = JoinSet::new();
    let mut yielded_to_open = false;

    // Once the file is open in a window, only what was sent is waited for.
    while (next_idx < uncached.len() && !yielded_to_open) || !in_flight.is_empty() {
        if ctx.ctrl.is_cancelled() {
            in_flight.abort_all();
            return FileRunResult::Cancelled;
        }

        // Dispatch new batches while we have remaining segments and the file
        // has not just been opened in a window.
        if next_idx < uncached.len() && !yielded_to_open {
            if ctx.ctrl.is_paused() {
                if !in_flight.is_empty() {
                    // Let already-running requests settle while paused, or
                    // abort immediately if cancelled.
                    if let Some(res) = reap_one(&ctx.ctrl, &mut in_flight).await {
                        apply_outcomes(&mut progress[idx], res);
                        ctx.sync_and_emit(progress, Some(rel.clone()), last_emit, false);
                    } else {
                        in_flight.abort_all();
                        return FileRunResult::Cancelled;
                    }
                    continue;
                }
                if !wait_if_paused(&ctx.ctrl).await {
                    in_flight.abort_all();
                    return FileRunResult::Cancelled;
                }
                continue;
            }

            if find_holding_doc(&ctx.app, &path).is_some() {
                yielded_to_open = true;
                continue;
            }

            // Foreground-first concurrency budget.
            let fg_pending: usize = ctx
                .app
                .documents()
                .iter()
                .filter(|d| !d.is_shut_down())
                .map(|d| d.engine.pending())
                .sum();
            let max_conc = ctx.app.settings().effective_concurrency().max(1);
            if max_conc == 1 && fg_pending > 0 {
                if !in_flight.is_empty() {
                    if let Some(res) = reap_one(&ctx.ctrl, &mut in_flight).await {
                        apply_outcomes(&mut progress[idx], res);
                        ctx.sync_and_emit(progress, Some(rel.clone()), last_emit, false);
                    } else {
                        in_flight.abort_all();
                        return FileRunResult::Cancelled;
                    }
                } else if !sleep_cancelable(&ctx.ctrl, FG_YIELD_DELAY).await {
                    in_flight.abort_all();
                    return FileRunResult::Cancelled;
                }
                continue;
            }
            let bg_conc = if fg_pending > 0 {
                (max_conc / 2).max(1)
            } else {
                max_conc
            };

            if in_flight.len() < bg_conc {
                let batch_size = ctx
                    .app
                    .settings()
                    .batch_size
                    .clamp(1, biwrite_engine::MAX_BATCH);
                let end = (next_idx + batch_size).min(uncached.len());
                let chunk = uncached[next_idx..end].to_vec();
                next_idx = end;

                let app = Arc::clone(&ctx.app);
                let ctrl = Arc::clone(&ctx.ctrl);
                let preamble = ctx.preamble.clone();
                let direction = ctx.direction;
                let doc_note = ctx.doc_note_for(&path);
                in_flight.spawn(async move {
                    translate_chunk(app, ctrl, direction, preamble, doc_note, chunk).await
                });
                continue;
            }
        }

        // Wait for one in-flight task to finish (aborting immediately on cancel).
        if let Some(res) = reap_one(&ctx.ctrl, &mut in_flight).await {
            apply_outcomes(&mut progress[idx], res);
            ctx.sync_and_emit(progress, Some(rel.clone()), last_emit, false);
        } else {
            in_flight.abort_all();
            return FileRunResult::Cancelled;
        }
    }

    if ctx.ctrl.is_cancelled() {
        return FileRunResult::Cancelled;
    }
    if yielded_to_open {
        return FileRunResult::YieldedToOpen;
    }
    progress[idx].done = true;
    ctx.sync_and_emit(progress, None, last_emit, true);
    FileRunResult::Completed
}

async fn reap_one(
    ctrl: &JobControl,
    in_flight: &mut JoinSet<Vec<ItemOutcome>>,
) -> Option<Vec<ItemOutcome>> {
    loop {
        let notify = ctrl.notify.notified();
        tokio::pin!(notify);
        notify.as_mut().enable();
        if ctrl.is_cancelled() {
            return None;
        }
        tokio::select! {
            biased;
            () = &mut notify => {
                if ctrl.is_cancelled() {
                    return None;
                }
            }
            joined = in_flight.join_next() => {
                return match joined {
                    Some(Ok(outcomes)) => Some(outcomes),
                    Some(Err(_)) | None => Some(Vec::new()),
                };
            }
        }
    }
}

fn apply_outcomes(fp: &mut FileProgress, outcomes: Vec<ItemOutcome>) {
    for outcome in outcomes {
        match outcome {
            ItemOutcome::Translated => {
                fp.completed_segments += 1;
            }
            ItemOutcome::Cached => {
                fp.cached_segments += 1;
                fp.completed_segments += 1;
            }
            ItemOutcome::Failed(err) => {
                fp.failed_segments += 1;
                fp.last_error = Some(err);
            }
            ItemOutcome::Cancelled => {}
        }
    }
}

async fn translate_chunk(
    app: Arc<AppState>,
    ctrl: Arc<JobControl>,
    direction: Direction,
    preamble: PreambleIndex,
    doc_note: Option<String>,
    chunk: Vec<SegmentWork>,
) -> Vec<ItemOutcome> {
    if chunk.len() <= 1 {
        let mut out = Vec::with_capacity(chunk.len());
        for item in chunk {
            out.push(
                translate_single(&app, &ctrl, direction, &preamble, doc_note.clone(), &item).await,
            );
        }
        return out;
    }

    if !wait_if_paused(&ctrl).await {
        return chunk.iter().map(|_| ItemOutcome::Cancelled).collect();
    }

    // Snapshot fresh translator & glossary right before dispatching so
    // provider/key/glossary changes take effect immediately.
    let translator = Arc::clone(
        &app.translator
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    let glossary = Glossary::new(app.settings().glossary.clone());

    let mut outcomes: Vec<Option<ItemOutcome>> = (0..chunk.len()).map(|_| None).collect();
    let mut pending_indices: Vec<usize> = Vec::new();
    let mut protectors: Vec<Protector> = Vec::new();
    let mut keys: Vec<CacheKey> = Vec::new();
    let mut requests: Vec<TranslationRequest> = Vec::new();
    let mut next_placeholder = 0usize;

    for (i, item) in chunk.iter().enumerate() {
        let (key, relevant) = cache_key_for(
            translator.provider(),
            translator.model(),
            direction,
            &item.source,
            item.hash,
            &glossary,
            &preamble,
        );
        if app.cache.get(&key).ok().flatten().is_some() {
            outcomes[i] = Some(ItemOutcome::Cached);
            continue;
        }
        let mut protector =
            Protector::numbered_from(Mode::Latex, next_placeholder).with_preamble(preamble.clone());
        let masked = protector.mask(&item.source);
        next_placeholder = protector.next_number();
        requests.push(TranslationRequest {
            direction,
            source: masked,
            context_before: item.context_before.clone(),
            context_after: item.context_after.clone(),
            glossary: relevant,
            doc_note: doc_note.clone(),
            revision: None,
        });
        protectors.push(protector);
        keys.push(key);
        pending_indices.push(i);
    }

    if pending_indices.is_empty() {
        return outcomes
            .into_iter()
            .map(|o| o.unwrap_or(ItemOutcome::Cached))
            .collect();
    }
    if pending_indices.len() == 1 {
        let idx = pending_indices[0];
        let single =
            translate_single(&app, &ctrl, direction, &preamble, doc_note, &chunk[idx]).await;
        outcomes[idx] = Some(single);
        return outcomes
            .into_iter()
            .map(|o| o.unwrap_or(ItemOutcome::Cancelled))
            .collect();
    }

    let mut retries = 0u32;
    let batch_result = loop {
        if !wait_if_paused(&ctrl).await {
            return chunk.iter().map(|_| ItemOutcome::Cancelled).collect();
        }
        let Some(attempt) =
            run_cancelable(&ctrl, translator.translate_batch(&requests, &|_, _| {})).await
        else {
            return chunk.iter().map(|_| ItemOutcome::Cancelled).collect();
        };
        match attempt {
            Ok(out) => break Ok(out),
            Err(e) if e.is_retryable() && retries < BG_MAX_RETRIES => {
                let delay = retry_delay(retries, &e);
                if !sleep_cancelable(&ctrl, delay).await {
                    return chunk.iter().map(|_| ItemOutcome::Cancelled).collect();
                }
                retries += 1;
            }
            Err(e) => break Err(e),
        }
    };

    let mut fallback_indices: Vec<usize> = Vec::new();
    match batch_result {
        Ok(out) => {
            // If the batch dropped any item, fall back all items individually
            // so shifted answers are never stored under the wrong segment.
            let any_missing = out.texts.len() < pending_indices.len()
                || out.texts.iter().take(pending_indices.len()).any(Option::is_none);
            if any_missing {
                fallback_indices.extend(pending_indices);
            } else {
                for (((&chunk_idx, protector), key), ans) in pending_indices
                    .iter()
                    .zip(protectors.iter())
                    .zip(keys.iter())
                    .zip(out.texts.iter())
                {
                    match ans.as_deref().map(|t| protector.restore(t)) {
                        Some(Ok(restored)) => {
                            let restored = restored.trim().to_owned();
                            if let Err(e) = app.cache.put(key, &restored) {
                                log::warn!("project-translate cache put failed: {e}");
                            }
                            outcomes[chunk_idx] = Some(ItemOutcome::Translated);
                        }
                        _ => fallback_indices.push(chunk_idx),
                    }
                }
            }
        }
        Err(e) if alone_might_work(&e) => {
            fallback_indices.extend(pending_indices);
        }
        Err(e) => {
            let msg = biwrite_providers::redact(&e.to_string(), "");
            for chunk_idx in pending_indices {
                outcomes[chunk_idx] = Some(ItemOutcome::Failed(msg.clone()));
            }
        }
    }

    for chunk_idx in fallback_indices {
        let single = translate_single(
            &app,
            &ctrl,
            direction,
            &preamble,
            doc_note.clone(),
            &chunk[chunk_idx],
        )
        .await;
        outcomes[chunk_idx] = Some(single);
    }

    outcomes
        .into_iter()
        .map(|o| o.unwrap_or(ItemOutcome::Cancelled))
        .collect()
}

async fn translate_single(
    app: &AppState,
    ctrl: &JobControl,
    direction: Direction,
    preamble: &PreambleIndex,
    doc_note: Option<String>,
    item: &SegmentWork,
) -> ItemOutcome {
    let mut retries = 0u32;
    let mut placeholder_retried = false;

    loop {
        if !wait_if_paused(ctrl).await {
            return ItemOutcome::Cancelled;
        }
        // Read fresh translator & glossary each attempt so mid-run switches
        // take effect immediately.
        let translator = Arc::clone(
            &app.translator
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let glossary = Glossary::new(app.settings().glossary.clone());
        let (key, relevant) = cache_key_for(
            translator.provider(),
            translator.model(),
            direction,
            &item.source,
            item.hash,
            &glossary,
            preamble,
        );
        if app.cache.get(&key).ok().flatten().is_some() {
            return ItemOutcome::Cached;
        }

        let mut protector =
            Protector::with_engine(Mode::Latex, LatexEngine::Cst).with_preamble(preamble.clone());
        let masked = protector.mask(&item.source);
        let request = TranslationRequest {
            direction,
            source: masked,
            context_before: item.context_before.clone(),
            context_after: item.context_after.clone(),
            glossary: relevant,
            doc_note: doc_note.clone(),
            revision: None,
        };

        let Some(attempt) = run_cancelable(ctrl, translator.translate(&request, &|_| {})).await
        else {
            return ItemOutcome::Cancelled;
        };

        match attempt {
            Ok(out) => match protector.restore(&out.text) {
                Ok(restored) => {
                    let restored = restored.trim().to_owned();
                    if let Err(e) = app.cache.put(&key, &restored) {
                        log::warn!("project-translate cache put failed: {e}");
                    }
                    return ItemOutcome::Translated;
                }
                Err(_) if !placeholder_retried => {
                    placeholder_retried = true;
                }
                Err(e) => {
                    return ItemOutcome::Failed(biwrite_providers::redact(&e.to_string(), ""));
                }
            },
            Err(e) if e.is_retryable() && retries < BG_MAX_RETRIES => {
                let delay = retry_delay(retries, &e);
                if !sleep_cancelable(ctrl, delay).await {
                    return ItemOutcome::Cancelled;
                }
                retries += 1;
            }
            Err(e) => {
                return ItemOutcome::Failed(biwrite_providers::redact(&e.to_string(), ""));
            }
        }
    }
}

fn retry_delay(attempt: u32, err: &TranslateError) -> Duration {
    let cap = match err {
        TranslateError::Server { .. } => BG_SERVER_RETRY_MAX,
        _ => BG_BACKOFF_MAX,
    };
    err.retry_after().map_or_else(
        || {
            BG_BACKOFF_BASE
                .saturating_mul(2u32.saturating_pow(attempt))
                .min(cap)
        },
        |hint| hint.min(cap),
    )
}

fn alone_might_work(e: &TranslateError) -> bool {
    match e {
        TranslateError::InvalidResponse(_) => true,
        TranslateError::Rejected { status, message } => {
            let lower = message.to_lowercase();
            let about_account = [
                "api key", "api_key", "apikey", "quota", "billing", "balance", "credit", "余额",
                "额度",
            ]
            .iter()
            .any(|needle| lower.contains(needle));
            !matches!(status, 401 | 402 | 403 | 404 | 429) && !about_account
        }
        TranslateError::RateLimited { .. }
        | TranslateError::Server { .. }
        | TranslateError::Network(_)
        | TranslateError::Config(_) => false,
    }
}

// ── Tauri commands ───────────────────────────────────────────────────

#[tauri::command]
pub async fn project_translate_start(
    app: AppHandle,
    state: Doc,
) -> CommandResult<ProjectTranslateView> {
    state
        .project_translate
        .start(state.app_arc(), &state, tauri_emitter(app))
        .await
}

#[tauri::command]
pub async fn project_translate_stop(
    app: AppHandle,
    state: Doc,
) -> CommandResult<Option<ProjectTranslateView>> {
    let _ = app;
    Ok(state.project_translate.stop_for_doc(&state))
}

#[tauri::command]
pub async fn project_translate_status(
    state: Doc,
) -> CommandResult<Option<ProjectTranslateView>> {
    Ok(state.project_translate.status_for_doc(&state))
}

// ── Unit tests ───────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::AtomicUsize;

    use biwrite_core::latex_cst::{EnvRole, MacroRole};
    use biwrite_engine::{
        BatchOutput, BatchPartialFn, BoxFuture, Engine, EngineSettings, MemoryCache,
        MockTranslator, NullSink, PartialFn, TokenUsage, TranslationCache, TranslationOutput,
        Translator,
    };

    use crate::latex_commands::LatexState;
    use crate::pairing;
    use crate::request_log::{LogSettings, NoSink, RequestLog};
    use crate::secrets::{MemoryStore, SecretStore};
    use crate::settings::{AppSettings, Paths};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "biwrite-pt-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_app_and_doc(
        dir: &Path,
        translator: Arc<dyn Translator>,
        cache: Arc<dyn TranslationCache>,
        settings: AppSettings,
    ) -> (Arc<AppState>, Doc) {
        let app = Arc::new(AppState::new(
            Arc::clone(&translator),
            Arc::clone(&cache),
            settings,
            Paths::in_dir(dir),
            Arc::new(MemoryStore::default()) as Arc<dyn SecretStore>,
            Arc::new(RequestLog::new(
                LogSettings::default(),
                None,
                Arc::new(NoSink),
            )),
            crate::skills::SkillStore::new(None, None),
            LatexState::new(dir.join("t"), dir.join("u")),
        ));
        let engine = Engine::new(
            translator,
            cache,
            Arc::new(NullSink),
            EngineSettings::default(),
            tokio::runtime::Handle::current(),
        );
        let doc = Document::create(&app, crate::MAIN_WINDOW, engine);
        (app, doc)
    }

    fn read_text(path: &Path) -> TextFile {
        TextFile::decode(std::fs::read(path).unwrap()).unwrap()
    }

    fn open_doc(doc: &Document, path: &Path) {
        let file = read_text(path);
        let mirror = pairing::mirror_path(doc, path).map(|m| {
            let f = read_text(&m);
            (m, f)
        });
        pairing::open(doc, path.to_path_buf(), file, mirror);
    }

    fn collector() -> (Arc<Mutex<Vec<ProjectTranslateView>>>, ProjectEmit) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let clone = Arc::clone(&events);
        let emit: ProjectEmit = Arc::new(move |view: &ProjectTranslateView| {
            clone.lock().unwrap().push(view.clone());
        });
        (events, emit)
    }

    async fn wait_status(
        doc: &Document,
        wanted: ProjectTranslateStatus,
    ) -> ProjectTranslateView {
        for _ in 0..400 {
            if let Some(view) = doc.project_translate.status_for_doc(doc)
                && view.status == wanted
            {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "timed out waiting for status {wanted:?}, got {:?}",
            doc.project_translate.status_for_doc(doc)
        );
    }

    #[test]
    fn scan_skips_tabular_tikz_verbatim_and_preamble_includes() {
        let tex = r"\documentclass{article}
\input{macros}
\begin{document}
\section{Intro}
\input{sections/intro}
% \input{sections/commented}
\begin{table}
\begin{tabular}{cc}
\input{tables/rows}
\end{tabular}
\end{table}
\begin{tabular*}{\linewidth}{ll}\input{tables/star_rows}\end{tabular*}
\begin{tikzpicture}
\input{figs/nodes}
\end{tikzpicture}
\begin{verbatim}
\input{code/sample}
\end{verbatim}
\begin{comment}
\input{sections/disabled}
\end{comment}
\include{sections/method}
\subfile{sections/appendix}
\end{document}
\input{sections/after_end}
";
        let found = scan_includes_outside_skipped(tex);
        assert_eq!(
            found,
            vec!["sections/intro", "sections/method", "sections/appendix"]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn collect_project_files_order_cycles_skipped_envs_and_mirrors() {
        let dir = temp_dir("collect");
        std::fs::create_dir_all(dir.join("sections")).unwrap();
        std::fs::create_dir_all(dir.join("tables")).unwrap();

        let main = dir.join("main.tex");
        std::fs::write(
            &main,
            "\\documentclass{article}\n\
             \\input{macros}\n\
             \\begin{document}\n\
             \\begin{abstract}\nThis paper introduces a fast system.\n\\end{abstract}\n\
             \\input{sections/intro}\n\
             \\begin{tabular}{cc}\\input{tables/rows}\\end{tabular}\n\
             \\include{sections/method}\n\
             \\subfile{sections/paired}\n\
             \\input{sections/already_zh}\n\
             \\end{document}\n",
        )
        .unwrap();
        std::fs::write(dir.join("macros.tex"), "\\newcommand{\\R}{\\mathbb{R}}\n").unwrap();
        // Cycle back to main.tex and nested include to sub.tex.
        std::fs::write(
            dir.join("sections/intro.tex"),
            "\\section{Introduction}\nWe study neural networks.\n\\input{sections/nested}\n\\input{main}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("sections/nested.tex"),
            "Nested details of the introduction.\n",
        )
        .unwrap();
        std::fs::write(dir.join("tables/rows.tex"), "A & B \\\\\n").unwrap();
        std::fs::write(
            dir.join("sections/method.tex"),
            "\\section{Method}\nOur approach optimizes the objective.\n",
        )
        .unwrap();
        // Has a Chinese counterpart on disk: should be skipped.
        std::fs::write(
            dir.join("sections/paired.tex"),
            "\\section{Experiments}\nWe evaluate on five benchmarks.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("sections/paired_zh.tex"),
            "\\section{实验}\n我们在五个基准上评估。\n",
        )
        .unwrap();
        // Already in Chinese: should be skipped for EnZh.
        std::fs::write(
            dir.join("sections/already_zh.tex"),
            "\\section{中文附录}\n这一节已经是中文内容，无需再次翻译。\n",
        )
        .unwrap();

        let translator: Arc<dyn Translator> = Arc::new(MockTranslator::with_delay(
            Duration::from_millis(1),
            Duration::from_millis(2),
        ));
        let cache: Arc<dyn TranslationCache> = Arc::new(MemoryCache::default());
        let (_app, doc) = make_app_and_doc(&dir, translator, cache, AppSettings::default());
        open_doc(&doc, &main);

        let p = project(&doc).unwrap();
        let files = collect_project_files(&doc, &p, Direction::EnZh);
        let rels: Vec<String> = files.into_iter().map(|(_, rel)| rel).collect();
        assert_eq!(
            rels,
            vec![
                "main.tex",
                "sections/intro.tex",
                "sections/nested.tex",
                "sections/method.tex",
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn project_preamble_merges_main_and_nested_inputs() {
        let dir = temp_dir("preamble");
        let main = dir.join("main.tex");
        let root_text = "\\documentclass{article}\n\
                         \\input{macros}\n\
                         \\newenvironment{myeq}{\\begin{equation}}{\\end{equation}}\n\
                         \\begin{document}\n\
                         Hello.\n\
                         \\end{document}\n";
        std::fs::write(&main, root_text).unwrap();
        std::fs::write(
            dir.join("macros.tex"),
            "\\newcommand{\\revised}[1]{\\textcolor{blue}{#1}}\n\\input{math_defs}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("math_defs.tex"),
            "\\newcommand{\\R}{\\mathbb{R}}\n",
        )
        .unwrap();

        let idx = project_preamble(&dir, &main, root_text);
        assert_eq!(idx.env_role("myeq"), Some(EnvRole::Skip(biwrite_core::SkipReason::Math)));
        assert_eq!(
            idx.macro_role("revised"),
            Some(MacroRole::TransparentWrapper { text_arg_index: 0 })
        );
        assert_eq!(idx.macro_role("R"), Some(MacroRole::Math));

        // Verify subfile segmentation inherits custom environment from main.tex.
        let sub = "Intro paragraph.\n\n\\begin{myeq}\nx = \\R\n\\end{myeq}\n";
        let segs = segment_with(sub, Mode::Latex, LatexEngine::Cst, Some(&idx));
        assert_eq!(segs.len(), 2);
        assert!(segs[0].kind.is_translatable());
        assert_eq!(
            segs[1].kind,
            biwrite_core::SegmentKind::Skipped {
                reason: biwrite_core::SkipReason::Math
            }
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn end_to_end_project_translate_caches_all_and_skips_cached() {
        let dir = temp_dir("e2e");
        std::fs::create_dir_all(dir.join("sections")).unwrap();
        let main = dir.join("main.tex");
        let intro = dir.join("sections/intro.tex");
        let method = dir.join("sections/method.tex");

        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\n\
             \\input{sections/intro}\n\
             \\input{sections/method}\n\
             \\end{document}\n",
        )
        .unwrap();
        let intro_text = "\\section{Introduction}\nFirst paragraph of the paper.\n\nSecond paragraph here.\n";
        let method_text = "\\section{Method}\nOur method works well.\n";
        std::fs::write(&intro, intro_text).unwrap();
        std::fs::write(&method, method_text).unwrap();

        let mock = Arc::new(
            MockTranslator::with_delay(Duration::from_millis(2), Duration::from_millis(5))
                .keeping_markup(),
        );
        let cache = Arc::new(MemoryCache::default());
        let (app, doc) = make_app_and_doc(
            &dir,
            Arc::clone(&mock) as Arc<dyn Translator>,
            Arc::clone(&cache) as Arc<dyn TranslationCache>,
            AppSettings::default(),
        );

        // Pre-populate cache with one segment from intro.tex ("Introduction").
        let pre_key = CacheKey {
            hash: ContentHash::of("Introduction"),
            direction: Direction::EnZh,
            provider: mock.provider().to_owned(),
            model: mock.model().to_owned(),
            glossary: 0,
        };
        cache.put(&pre_key, "PRE_CACHED_INTRO").unwrap();

        open_doc(&doc, &main);
        let (events, emit) = collector();
        let initial = doc
            .project_translate
            .start(Arc::clone(&app), &doc, emit)
            .await
            .unwrap();
        assert_eq!(initial.project_dir, canonical(&dir).display().to_string());
        assert_eq!(initial.total_files, 3);
        assert_eq!(initial.total_segments, 5);
        assert_eq!(initial.cached_segments, 1);

        let done = wait_status(&doc, ProjectTranslateStatus::Done).await;
        assert_eq!(done.completed_files, 3);
        assert_eq!(done.total_files, 3);
        assert_eq!(done.completed_segments, 5);
        assert_eq!(done.total_segments, 5);
        assert_eq!(done.cached_segments, 1);
        assert_eq!(done.failed_segments, 0);
        assert!(done.failed_files.is_empty());
        assert_eq!(done.current_file, None);
        // Only the 4 uncached segments should have hit the translator.
        assert_eq!(mock.calls(), 4);

        // Verify cache hits when opening intro.tex and method.tex directly!
        let cached_intro = doc
            .engine
            .cached_translations(intro_text, Mode::Latex, Direction::EnZh);
        assert_eq!(cached_intro.len(), 3);
        assert_eq!(cached_intro.get(&0).map(String::as_str), Some("PRE_CACHED_INTRO"));

        let cached_method = doc
            .engine
            .cached_translations(method_text, Mode::Latex, Direction::EnZh);
        assert_eq!(cached_method.len(), 2);

        // Starting again when everything is cached immediately finishes Done.
        let calls_before = mock.calls();
        let (_, emit2) = collector();
        let second = doc
            .project_translate
            .start(Arc::clone(&app), &doc, emit2)
            .await
            .unwrap();
        assert_eq!(second.status, ProjectTranslateStatus::Done);
        assert_eq!(second.cached_segments, 5);
        assert_eq!(second.completed_segments, 5);
        assert_eq!(mock.calls(), calls_before);

        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|v| v.status == ProjectTranslateStatus::Done));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn open_file_handoff_avoids_duplicate_requests_and_finishes_when_switched_away() {
        let dir = temp_dir("handoff");
        std::fs::create_dir_all(dir.join("sections")).unwrap();
        let main = dir.join("main.tex");
        let sec1 = dir.join("sections/s1.tex");
        let sec2 = dir.join("sections/s2.tex");

        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\n\
             \\input{sections/s1}\n\
             \\input{sections/s2}\n\
             \\end{document}\n",
        )
        .unwrap();
        std::fs::write(&sec1, "Open file paragraph one.\n\nOpen file paragraph two.\n").unwrap();
        std::fs::write(&sec2, "Background paragraph three.\n").unwrap();

        let mock = Arc::new(
            MockTranslator::with_delay(Duration::from_millis(15), Duration::from_millis(25))
                .keeping_markup(),
        );
        let cache = Arc::new(MemoryCache::default());
        let (app, doc) = make_app_and_doc(
            &dir,
            Arc::clone(&mock) as Arc<dyn Translator>,
            Arc::clone(&cache) as Arc<dyn TranslationCache>,
            AppSettings::default(),
        );

        // Open sec1 with auto_translate paused so foreground starts it only
        // when project_translate_start runs, and verify no duplicate calls.
        doc.engine.set_auto_translate(false);
        open_doc(&doc, &sec1);

        let (_events, emit) = collector();
        let view = doc
            .project_translate
            .start(Arc::clone(&app), &doc, emit)
            .await
            .unwrap();
        assert_eq!(view.status, ProjectTranslateStatus::Running);

        // Switch immediately to main.tex (interrupting foreground on sec1):
        // background job must NOT cancel and must take over sec1 cleanly!
        open_doc(&doc, &main);
        let done = wait_status(&doc, ProjectTranslateStatus::Done).await;
        assert_eq!(done.completed_files, 3);
        assert_eq!(done.completed_segments, 3);
        assert_eq!(done.failed_segments, 0);

        // All 3 segments across s1 and s2 must now be in the shared cache.
        for text in [
            "Open file paragraph one.",
            "Open file paragraph two.",
            "Background paragraph three.",
        ] {
            let key = CacheKey {
                hash: ContentHash::of(text),
                direction: Direction::EnZh,
                provider: mock.provider().to_owned(),
                model: mock.model().to_owned(),
                glossary: 0,
            };
            assert!(
                cache.get(&key).unwrap().is_some(),
                "missing cache entry for {text:?}"
            );
        }

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file opened while the job is in the middle of it is left to its
    /// window, and the job still ends.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_opened_halfway_is_handed_over_and_the_job_ends() {
        let dir = temp_dir("opened-halfway");
        let main = dir.join("main.tex");
        let section = dir.join("s1.tex");
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\n\\input{s1}\n\\end{document}\n",
        )
        .unwrap();
        let text: Vec<String> = (1..=8).map(|n| format!("Paragraph number {n}.")).collect();
        std::fs::write(&section, text.join("\n\n")).unwrap();
        let gated = Arc::new(GatedTranslator {
            delay: Duration::from_millis(40),
            calls: AtomicUsize::new(0),
            fail_substring: None,
            drop_batch_item: false,
        });
        let settings = AppSettings {
            concurrency: 1,
            batch_size: 1,
            ..AppSettings::default()
        };
        let (app, doc) = make_app_and_doc(
            &dir,
            Arc::clone(&gated) as Arc<dyn Translator>,
            Arc::new(MemoryCache::default()),
            settings,
        );
        open_doc(&doc, &main);
        let (_events, emit) = collector();
        doc.project_translate
            .start(Arc::clone(&app), &doc, emit)
            .await
            .unwrap();
        while gated.calls.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        open_doc(&doc, &section);
        let mut last = None;
        for _ in 0..500 {
            last = doc.project_translate.status_for_doc(&doc);
            if last
                .as_ref()
                .is_some_and(|v| v.status == ProjectTranslateStatus::Done)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Ends the job's task too, should it still run.
        doc.project_translate.stop_for_doc(&doc);
        let last = last.expect("a job");
        assert_eq!(last.status, ProjectTranslateStatus::Done, "{last:?}");
        assert_eq!(last.completed_segments, 8);
        // Only the paragraph on its way when the file was opened may go twice.
        assert!(gated.calls.load(Ordering::SeqCst) <= 9);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A slow/gated mock translator for testing pause, resume, stop, and
    /// partial failures deterministically.
    struct GatedTranslator {
        delay: Duration,
        calls: AtomicUsize,
        fail_substring: Option<String>,
        drop_batch_item: bool,
    }

    impl Translator for GatedTranslator {
        fn provider(&self) -> &str {
            "gated"
        }

        fn model(&self) -> &str {
            "test-model"
        }

        fn translate<'a>(
            &'a self,
            request: &'a TranslationRequest,
            _on_partial: PartialFn<'a>,
        ) -> BoxFuture<'a, Result<TranslationOutput, TranslateError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(self.delay).await;
                if let Some(needle) = &self.fail_substring
                    && request.source.contains(needle)
                {
                    return Err(TranslateError::Config(
                        "bad sk-1234567890abcdefghijklmnop key".into(),
                    ));
                }
                Ok(TranslationOutput {
                    text: format!("ZH:{}", request.source),
                    usage: TokenUsage::default(),
                })
            })
        }

        fn translate_batch<'a>(
            &'a self,
            requests: &'a [TranslationRequest],
            _on_partial: BatchPartialFn<'a>,
        ) -> BoxFuture<'a, Result<BatchOutput, TranslateError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(self.delay).await;
                if self.drop_batch_item && requests.len() > 1 {
                    let mut texts: Vec<Option<String>> = requests
                        .iter()
                        .map(|r| Some(format!("ZH:{}", r.source)))
                        .collect();
                    texts[1] = None;
                    return Ok(BatchOutput {
                        texts,
                        usage: TokenUsage::default(),
                    });
                }
                let texts = requests
                    .iter()
                    .map(|r| Some(format!("ZH:{}", r.source)))
                    .collect();
                Ok(BatchOutput {
                    texts,
                    usage: TokenUsage::default(),
                })
            })
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pause_resume_stop_and_orphan_cleanup() {
        let dir = temp_dir("lifecycle");
        std::fs::create_dir_all(dir.join("sections")).unwrap();
        let main = dir.join("main.tex");
        let sec = dir.join("sections/body.tex");

        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\n\\input{sections/body}\n\\end{document}\n",
        )
        .unwrap();
        let body = (0..8)
            .map(|i| format!("Paragraph number {i} for lifecycle testing."))
            .collect::<Vec<_>>()
            .join("\n\n");
        std::fs::write(&sec, body).unwrap();

        let gated = Arc::new(GatedTranslator {
            delay: Duration::from_millis(35),
            calls: AtomicUsize::new(0),
            fail_substring: None,
            drop_batch_item: false,
        });
        let cache = Arc::new(MemoryCache::default());
        let settings = AppSettings {
            concurrency: 1,
            ..AppSettings::default()
        };
        let (app, doc) = make_app_and_doc(
            &dir,
            Arc::clone(&gated) as Arc<dyn Translator>,
            Arc::clone(&cache) as Arc<dyn TranslationCache>,
            settings,
        );
        open_doc(&doc, &main);

        let (_events, emit) = collector();
        let started = doc
            .project_translate
            .start(Arc::clone(&app), &doc, emit)
            .await
            .unwrap();
        assert_eq!(started.status, ProjectTranslateStatus::Running);

        // Pause immediately and verify no new API calls fire while paused.
        doc.project_translate.set_paused_for_doc(&doc, true);
        let paused = doc.project_translate.status_for_doc(&doc).unwrap();
        assert_eq!(paused.status, ProjectTranslateStatus::Paused);
        tokio::time::sleep(Duration::from_millis(60)).await;
        let calls_while_paused = gated.calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            gated.calls.load(Ordering::SeqCst),
            calls_while_paused,
            "zero API calls while paused"
        );

        // Resume via start() (dedup + unpause) and then stop cleanly.
        let (_, emit2) = collector();
        let resumed = doc
            .project_translate
            .start(Arc::clone(&app), &doc, emit2)
            .await
            .unwrap();
        assert_eq!(resumed.status, ProjectTranslateStatus::Running);

        let stopped = doc.project_translate.stop_for_doc(&doc).unwrap();
        assert_eq!(stopped.status, ProjectTranslateStatus::Stopped);
        let calls_after_stop = gated.calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(gated.calls.load(Ordering::SeqCst), calls_after_stop);

        // Start a fresh job and test orphan cleanup on window shut_down.
        let (_, emit3) = collector();
        let started2 = doc
            .project_translate
            .start(Arc::clone(&app), &doc, emit3)
            .await
            .unwrap();
        assert_eq!(started2.status, ProjectTranslateStatus::Running);

        let forgotten = app.forget(crate::MAIN_WINDOW).unwrap();
        forgotten.shut_down();
        let status_after_close = app
            .project_translate
            .lock_jobs()
            .get(&canonical(&dir))
            .map(|e| e.view.status);
        assert_eq!(status_after_close, Some(ProjectTranslateStatus::Stopped));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_segment_is_redacted_and_rest_of_paper_completes() {
        let dir = temp_dir("failure");
        std::fs::create_dir_all(dir.join("sections")).unwrap();
        let main = dir.join("main.tex");
        let sec = dir.join("sections/body.tex");

        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\n\\input{sections/body}\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(
            &sec,
            "Good paragraph one.\n\nPOISON paragraph two.\n\nGood paragraph three.\n",
        )
        .unwrap();

        let gated = Arc::new(GatedTranslator {
            delay: Duration::from_millis(2),
            calls: AtomicUsize::new(0),
            fail_substring: Some("POISON".into()),
            drop_batch_item: false,
        });
        let cache = Arc::new(MemoryCache::default());
        let (app, doc) = make_app_and_doc(
            &dir,
            Arc::clone(&gated) as Arc<dyn Translator>,
            Arc::clone(&cache) as Arc<dyn TranslationCache>,
            AppSettings::default(),
        );
        open_doc(&doc, &main);

        let (_events, emit) = collector();
        doc.project_translate
            .start(Arc::clone(&app), &doc, emit)
            .await
            .unwrap();
        let done = wait_status(&doc, ProjectTranslateStatus::Done).await;
        assert_eq!(done.total_segments, 3);
        assert_eq!(done.completed_segments, 2);
        assert_eq!(done.failed_segments, 1);
        assert_eq!(done.failed_files.len(), 1);
        assert_eq!(done.failed_files[0].file, "sections/body.tex");
        assert_eq!(done.failed_files[0].failed, 1);
        assert!(
            !done.failed_files[0]
                .error
                .contains("sk-1234567890abcdefghijklmnop"),
            "API key must be redacted: {}",
            done.failed_files[0].error
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn batch_drop_falls_back_to_single_segment_translation() {
        let dir = temp_dir("batch_fallback");
        std::fs::create_dir_all(dir.join("sections")).unwrap();
        let main = dir.join("main.tex");
        let sec = dir.join("sections/body.tex");
        std::fs::write(
            &main,
            "\\documentclass{article}\n\\begin{document}\n\\input{sections/body}\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(&sec, "Alpha paragraph.\n\nBeta paragraph.\n\nGamma paragraph.\n").unwrap();

        let gated = Arc::new(GatedTranslator {
            delay: Duration::from_millis(2),
            calls: AtomicUsize::new(0),
            fail_substring: None,
            drop_batch_item: true,
        });
        let cache = Arc::new(MemoryCache::default());
        let settings = AppSettings {
            batch_size: 3,
            ..AppSettings::default()
        };
        let (app, doc) = make_app_and_doc(
            &dir,
            Arc::clone(&gated) as Arc<dyn Translator>,
            Arc::clone(&cache) as Arc<dyn TranslationCache>,
            settings,
        );
        open_doc(&doc, &main);

        let (_events, emit) = collector();
        doc.project_translate
            .start(Arc::clone(&app), &doc, emit)
            .await
            .unwrap();
        let done = wait_status(&doc, ProjectTranslateStatus::Done).await;
        assert_eq!(done.completed_segments, 3);
        assert_eq!(done.failed_segments, 0);
        // 1 batch call (which dropped item 1) + 3 single fallback calls = 4.
        assert_eq!(gated.calls.load(Ordering::SeqCst), 4);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn retarget_stops_project_job_and_multiwindow_orphan_cleanup_respects_other_window() {
        let dir1 = temp_dir("mw_proj1");
        let dir2 = temp_dir("mw_proj2");
        std::fs::create_dir_all(dir1.join("sections")).unwrap();
        let main1 = dir1.join("main.tex");
        let sec1 = dir1.join("sections/body.tex");
        std::fs::write(
            &main1,
            "\\documentclass{article}\n\\begin{document}\n\
             This is an English abstract paragraph.\n\
             \\input{sections/body}\n\\end{document}\n",
        )
        .unwrap();
        let body = (0..6)
            .map(|i| format!("Section paragraph number {i} in English prose."))
            .collect::<Vec<_>>()
            .join("\n\n");
        std::fs::write(&sec1, body).unwrap();

        let main2 = dir2.join("other.tex");
        std::fs::write(
            &main2,
            "\\documentclass{article}\n\\begin{document}\nAnother paper.\n\\end{document}\n",
        )
        .unwrap();

        let gated = Arc::new(GatedTranslator {
            delay: Duration::from_millis(40),
            calls: AtomicUsize::new(0),
            fail_substring: None,
            drop_batch_item: false,
        });
        let cache = Arc::new(MemoryCache::default());
        let settings = AppSettings {
            concurrency: 1,
            ..AppSettings::default()
        };
        let (app, doc1) = make_app_and_doc(
            &dir1,
            Arc::clone(&gated) as Arc<dyn Translator>,
            Arc::clone(&cache) as Arc<dyn TranslationCache>,
            settings,
        );
        // Second window in the same project.
        let engine2 = Engine::new(
            Arc::clone(&gated) as Arc<dyn Translator>,
            Arc::clone(&cache) as Arc<dyn TranslationCache>,
            Arc::new(NullSink),
            EngineSettings::default(),
            tokio::runtime::Handle::current(),
        );
        let doc2 = Document::create(&app, "doc-2", engine2);
        open_doc(&doc1, &main1);
        open_doc(&doc2, &sec1);

        let (_events, emit) = collector();
        let view = doc1
            .project_translate
            .start(Arc::clone(&app), &doc1, emit)
            .await
            .unwrap();
        assert_eq!(view.status, ProjectTranslateStatus::Running);

        // Verify ProjectView.folder == ProjectTranslateView.project_dir.
        let pv = crate::latex_commands::latex_project(doc1.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pv.folder, view.project_dir);

        // Closing window 1 while window 2 stays in dir1 keeps the job running!
        let forgotten1 = app.forget(crate::MAIN_WINDOW).unwrap();
        forgotten1.shut_down();
        assert_eq!(
            doc2.project_translate.status_for_doc(&doc2).map(|v| v.status),
            Some(ProjectTranslateStatus::Running)
        );

        // Switching window 2 to a different project (dir2) orphans dir1 -> stops!
        open_doc(&doc2, &main2);
        let status_dir1 = app
            .project_translate
            .lock_jobs()
            .get(&canonical(&dir1))
            .map(|e| e.view.status);
        assert_eq!(status_dir1, Some(ProjectTranslateStatus::Stopped));

        // Reopen main1 in doc2, start again, then retarget_language -> stops!
        open_doc(&doc2, &main1);
        let (_, emit2) = collector();
        let view2 = doc2
            .project_translate
            .start(Arc::clone(&app), &doc2, emit2)
            .await
            .unwrap();
        assert_eq!(view2.status, ProjectTranslateStatus::Running);

        let text = doc2.engine.text();
        crate::commands::retarget(&doc2, text, false).unwrap();
        assert_eq!(
            doc2.project_translate.status_for_doc(&doc2).map(|v| v.status),
            Some(ProjectTranslateStatus::Stopped)
        );

        std::fs::remove_dir_all(&dir1).unwrap();
        std::fs::remove_dir_all(&dir2).unwrap();
    }

    /// Translator that mangles placeholders once, then succeeds on retry.
    struct FlakyPlaceholderTranslator {
        attempts: AtomicUsize,
    }

    impl Translator for FlakyPlaceholderTranslator {
        fn provider(&self) -> &str {
            "flaky"
        }

        fn model(&self) -> &str {
            "retry-model"
        }

        fn translate<'a>(
            &'a self,
            request: &'a TranslationRequest,
            _on_partial: PartialFn<'a>,
        ) -> BoxFuture<'a, Result<TranslationOutput, TranslateError>> {
            Box::pin(async move {
                let n = self.attempts.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // Drop the placeholder on first attempt.
                    return Ok(TranslationOutput {
                        text: "Dropped placeholder output.".into(),
                        usage: TokenUsage::default(),
                    });
                }
                Ok(TranslationOutput {
                    text: format!("Translated: {}", request.source),
                    usage: TokenUsage::default(),
                })
            })
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn placeholder_error_retries_once_and_inherits_project_preamble() {
        let dir = temp_dir("placeholder_retry");
        std::fs::create_dir_all(dir.join("sections")).unwrap();
        let main = dir.join("main.tex");
        let macros = dir.join("macros.tex");
        let sec = dir.join("sections/math.tex");

        std::fs::write(
            &main,
            "\\documentclass{article}\n\\input{macros}\n\\begin{document}\n\
             \\input{sections/math}\n\\end{document}\n",
        )
        .unwrap();
        std::fs::write(&macros, "\\newcommand{\\RealSet}{\\mathbb{R}}\n").unwrap();
        let sec_text = "Consider a vector in \\RealSet with norm $x$.\n";
        std::fs::write(&sec, sec_text).unwrap();

        let flaky = Arc::new(FlakyPlaceholderTranslator {
            attempts: AtomicUsize::new(0),
        });
        let cache = Arc::new(MemoryCache::default());
        let (app, doc) = make_app_and_doc(
            &dir,
            Arc::clone(&flaky) as Arc<dyn Translator>,
            Arc::clone(&cache) as Arc<dyn TranslationCache>,
            AppSettings::default(),
        );
        open_doc(&doc, &main);

        // Engine on main.tex automatically received merged preamble from macros.tex.
        assert_eq!(
            doc.engine
                .preamble()
                .and_then(|p| p.macro_role("RealSet")),
            Some(MacroRole::Math)
        );

        let (_events, emit) = collector();
        doc.project_translate
            .start(Arc::clone(&app), &doc, emit)
            .await
            .unwrap();
        let done = wait_status(&doc, ProjectTranslateStatus::Done).await;
        assert_eq!(done.completed_segments, 1);
        assert_eq!(done.failed_segments, 0);
        // 1 mangled placeholder attempt + 1 retry = 2.
        assert_eq!(flaky.attempts.load(Ordering::SeqCst), 2);

        // Verify paper_view also sees the cached translation for the subfile.
        let pv = crate::paper_view::paper_view(&doc, &doc.engine.text()).unwrap();
        let math_inside = pv
            .inside
            .iter()
            .find(|i| i.name == "sections/math")
            .expect("sections/math in paper_view.inside");
        assert_eq!(math_inside.parts[0].blocks.len(), 1);
        let restored = math_inside.parts[0].blocks[0]
            .translation
            .as_deref()
            .unwrap();
        assert!(restored.contains("\\RealSet") && restored.contains("$x$"), "{restored}");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
