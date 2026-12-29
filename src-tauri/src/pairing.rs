//! A document paired with its hand-made mirror in the other language: an
//! English `paper.tex` with a Chinese `paper_zh.tex`, `sections_en/x.tex`
//! with `sections_zh/x.tex`. The mirror's paragraphs are the translations,
//! so nothing is translated until a paragraph changes; saving writes the
//! changed paragraphs back into the mirror in place and leaves the rest of
//! it byte for byte.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use biwrite_core::lang::{chinese_of_two, written_in};
use biwrite_core::pair::{Edit, Origin, align, patch_checked, units};
use biwrite_core::{Direction, Mode, SegmentId, SegmentKind, TextFile};
use serde::Serialize;
use tauri::{AppHandle, WebviewWindow};

use crate::commands::home_text;
use crate::error::{CommandError, CommandResult};
use crate::files;
use crate::state::{Doc, Document, SessionView, display_name};

/// Least share of paragraphs that must pair up for two files to count as
/// translations of each other.
const MIN_COVERAGE: f64 = 0.5;

/// The mirror of the open document.
pub struct PairState {
    pub path: PathBuf,
    /// The file as on disk (encoding, line endings).
    pub file: TextFile,
    /// The mirror's current text (differs from `file` after a swap).
    pub text: String,
    /// Segment of the open document → unit of `text`.
    pub links: HashMap<SegmentId, usize>,
    /// Segments without a partner when paired: their translations stay out
    /// of the mirror.
    pub unpaired: HashSet<SegmentId>,
    /// The mirror lags behind the saved document: it waits for translations,
    /// or its write failed or was refused. Unsaved until it is written.
    pub behind: bool,
    /// The file is on disk. Not after a Save As whose mirror couldn't be
    /// written: it is still to be created there (and nothing else may be).
    pub exists: bool,
    /// The bytes it had on disk, changed elsewhere, when the author chose
    /// not to load them (see [`crate::state::FileState::ignored`]).
    pub ignored: Option<Vec<u8>>,
}

impl PairState {
    /// Something of the mirror is not on disk.
    pub fn unsaved(&self) -> bool {
        self.behind || self.text != self.file.text()
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairView {
    pub path: String,
    pub name: String,
    /// Paragraphs paired, of the open document's.
    pub paired: usize,
    pub units: usize,
    /// Paragraphs the mirror takes nothing from: it does not wait for their
    /// translations.
    pub unpaired: Vec<SegmentId>,
    /// The mirror has changes not written yet.
    pub dirty: bool,
}

/// What a save did with the mirror.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorSaved {
    pub name: String,
    /// The mirror was written.
    pub written: bool,
    /// Paragraphs whose translation is still on its way (the mirror waits).
    pub pending: usize,
    /// Paragraphs changed in the mirror.
    pub changed: usize,
    /// New headings, captions and list items, which have no place of their
    /// own in the mirror: left out, to be added there by hand.
    pub left_out: usize,
    /// Why a mirror that was ready was not written.
    pub problem: Option<MirrorProblem>,
    /// The document was edited since it was saved: the mirror, which
    /// follows the saved document, is written with the next save.
    pub deferred: bool,
    /// The mirror still lags behind the saved document after this.
    pub behind: bool,
    /// The pair as it is now ([`with_pair`]).
    pub pair: Option<PairView>,
}

impl MirrorSaved {
    fn new(name: String) -> Self {
        Self {
            name,
            written: false,
            pending: 0,
            changed: 0,
            left_out: 0,
            problem: None,
            deferred: false,
            behind: false,
            pair: None,
        }
    }
}

/// Why the mirror was not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MirrorProblem {
    /// It changed on disk since it was read: not overwritten.
    ChangedOnDisk,
    /// The changes would not fit its structure (a translation that adds a
    /// heading, say): written, the paragraphs would land in wrong places.
    Structure,
}

fn fail(message: impl Into<String>) -> CommandError {
    CommandError::Settings(message.into())
}

pub use biwrite_core::lang::is_chinese;

/// Folder names of a language and their counterparts.
const FOLDERS: &[(&str, &str)] = &[
    ("en", "zh"),
    ("english", "chinese"),
    ("sections_en", "sections_zh"),
    ("sections-en", "sections-zh"),
    ("en_sections", "zh_sections"),
    ("sec_en", "sec_zh"),
];
/// File name suffixes of the Chinese version.
const SUFFIXES: &[&str] = &["_zh", ".zh", "-zh", "_cn", "-cn", "_chinese"];
/// File name suffixes of the English version.
const EN_SUFFIXES: &[&str] = &["_en", ".en", "-en", "_english"];

/// `stem` without the first of `suffixes` it ends with, in any case, and
/// that suffix as written.
fn split_suffix<'a>(stem: &'a str, suffixes: &[&str]) -> Option<(&'a str, &'a str)> {
    suffixes.iter().find_map(|suffix| {
        let at = stem.len().checked_sub(suffix.len()).filter(|&at| at > 0)?;
        let tail = stem.get(at..)?;
        tail.eq_ignore_ascii_case(suffix)
            .then(|| (&stem[..at], tail))
    })
}

/// The name of the translation of a file named `stem`, without extension:
/// `paper` and `paper_en` → `paper_zh`, `paper_zh` → `paper_en`. `extra`
/// goes before the language.
pub(crate) fn translation_stem(stem: &str, extra: &str, chinese: bool) -> String {
    let (own, tag) = if chinese {
        (EN_SUFFIXES, "_zh")
    } else {
        (SUFFIXES, "_en")
    };
    let base = split_suffix(stem, own).map_or(stem, |(base, _)| base);
    format!("{base}{extra}{tag}")
}

/// The existing file that mirrors `path` by name: `x.tex` ↔ `x_zh.tex`,
/// `x_en.tex` ↔ `x_zh.tex`, `x.tex` ↔ `x_en.tex` (a Chinese `x.tex`),
/// `sections_en/x.tex` ↔ `sections_zh/x.tex`, `en/x.tex` ↔ `zh/x.tex`.
pub fn counterpart(path: &Path) -> Option<PathBuf> {
    let dir = path.parent()?;
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let mut candidates: Vec<PathBuf> = Vec::new();
    let with = |base: &str, suffixes: &[&str]| {
        let names = suffixes.iter().map(|s| dir.join(format!("{base}{s}{ext}")));
        names.collect::<Vec<_>>()
    };
    if let Some((base, _)) = split_suffix(&stem, SUFFIXES) {
        // x_zh.tex → x.tex, x_en.tex.
        candidates.extend(with(base, &[""]));
        candidates.extend(with(base, EN_SUFFIXES));
    } else {
        // x.tex → x_zh.tex, x_en.tex; x_en.tex → x_zh.tex, x.tex.
        candidates.extend(with(&stem, SUFFIXES));
        match split_suffix(&stem, EN_SUFFIXES) {
            Some((base, _)) => {
                candidates.extend(with(base, SUFFIXES));
                candidates.extend(with(base, &[""]));
            }
            None => candidates.extend(with(&stem, EN_SUFFIXES)),
        }
    }
    // A language folder anywhere in the path.
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    for (i, part) in parts.iter().enumerate().take(parts.len().saturating_sub(1)) {
        let lower = part.to_lowercase();
        for (en, zh) in FOLDERS {
            let other = if lower == *en {
                Some(zh)
            } else if lower == *zh {
                Some(en)
            } else {
                None
            };
            if let Some(other) = other {
                let mut swapped = parts.clone();
                swapped[i] = (*other).to_owned();
                candidates.push(swapped.iter().collect());
            }
        }
    }
    candidates
        .into_iter()
        .find(|p| p != path && p.is_file() && !same_file(p, path))
}

/// The file paired with `path`: the one the author paired it with (while
/// it is there), else its counterpart by name ([`counterpart`]).
pub fn mirror_path(state: &Document, path: &Path) -> Option<PathBuf> {
    let key = pair_key(path);
    let remembered = {
        let s = state.settings();
        // Either way round: the other-language file opened pairs too.
        s.pairs.get(&key).cloned().or_else(|| {
            s.pairs
                .iter()
                .find(|(_, m)| **m == key)
                .map(|(d, _)| d.clone())
        })
    }
    .map(PathBuf::from);
    remembered
        .filter(|m| m.is_file() && !same_file(m, path))
        .or_else(|| counterpart(path))
}

/// A manual pair can be closed from either of its two files.
fn set_pair_record(state: &Document, path: &Path, mirror: &Path, paired: bool) {
    let key = pair_key(path);
    let other = pair_key(mirror);
    let mut s = state.settings();
    let changed = if paired {
        s.pairs.insert(key, other.clone()).as_ref() != Some(&other)
    } else {
        let before = s.pairs.len();
        s.pairs
            .retain(|a, b| !(a == &key && *b == other || a == &other && *b == key));
        s.pairs.len() != before
    };
    if changed
        && !s.keep_file
        && let Err(e) = state.persist(&s)
    {
        log::warn!("could not note the pair: {e}");
    }
}

/// The pairs the author made among files under `from`, made again for
/// their copies under `to` (a paper saved into a new folder).
pub(crate) fn remember_copies(state: &Document, from: &Path, to: &Path) {
    let from = std::fs::canonicalize(from).unwrap_or_else(|_| from.to_owned());
    let mut s = state.settings();
    let copies: Vec<(String, String)> = s
        .pairs
        .iter()
        .filter_map(|(a, b)| {
            let a = Path::new(a).strip_prefix(&from).ok()?;
            let b = Path::new(b).strip_prefix(&from).ok()?;
            let (a, b) = (to.join(a), to.join(b));
            (a.is_file() && b.is_file()).then(|| (pair_key(&a), pair_key(&b)))
        })
        .collect();
    if copies.is_empty() {
        return;
    }
    s.pairs.extend(copies);
    if !s.keep_file
        && let Err(e) = state.persist(&s)
    {
        log::warn!("could not note the pairs of the copy: {e}");
    }
}

/// How a remembered pair names `path`: the same for every spelling of it.
fn pair_key(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_owned())
        .to_string_lossy()
        .into_owned()
}

/// `a` and `b` are the same file (through a link, or spelled differently).
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// `path` with its language folder swapped (`sections_en/x.tex` →
/// `sections_zh/x.tex`), if it is in one.
fn in_other_folder(path: &Path) -> Option<PathBuf> {
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    for (i, part) in parts
        .iter()
        .enumerate()
        .take(parts.len().saturating_sub(1))
        .rev()
    {
        let lower = part.to_lowercase();
        let other = FOLDERS.iter().find_map(|(en, zh)| {
            (lower == *en)
                .then_some(*zh)
                .or((lower == *zh).then_some(*en))
        });
        if let Some(other) = other {
            let mut swapped = parts.clone();
            swapped[i] = other.to_owned();
            let swapped: PathBuf = swapped.iter().collect();
            // Only a folder that is there (`English/` needn't have a `chinese/`).
            return swapped
                .parent()
                .is_some_and(Path::is_dir)
                .then_some(swapped);
        }
    }
    None
}

/// Pair `text` (the open document, at `path`) with the mirror at
/// `mirror_path`, and load the engine with the mirror's paragraphs as
/// translations. The two must plainly read as two languages, the one with
/// more Chinese being Chinese: a copy in the same language (a translation
/// just started with `cp paper.tex paper_zh.tex`) is never written into as
/// the translation.
pub fn load_paired(
    state: &Document,
    path: &Path,
    text: &str,
    mode: Mode,
    mirror_path: PathBuf,
    mirror: TextFile,
) -> CommandResult<(biwrite_engine::Snapshot, PairState)> {
    load_paired_except(
        state,
        path,
        text,
        mode,
        mirror_path,
        mirror,
        &HashSet::new(),
    )
}

/// [`load_paired`], but the paragraphs of `text` in `fresh` (by their
/// unit index) take no translation from the mirror and are never left unpaired:
/// they are translated afresh and go into the mirror (see
/// [`behind_paragraphs`]). The engine is loaded only if they pair up.
pub fn load_paired_except(
    state: &Document,
    path: &Path,
    text: &str,
    mode: Mode,
    mirror_path: PathBuf,
    mirror: TextFile,
    fresh: &HashSet<usize>,
) -> CommandResult<(biwrite_engine::Snapshot, PairState)> {
    let other = mirror.text().to_owned();
    let direction = match chinese_of_two(text, &other, mode) {
        Some(true) => Direction::ZhEn,
        Some(false) => Direction::EnZh,
        None => {
            return Err(fail(format!(
                "{} and {} are not one in English and one in Chinese",
                display_name(Some(path)),
                display_name(Some(&mirror_path)),
            )));
        }
    };
    let pairing = align(text, &other, mode);
    if pairing.pairs.is_empty() || pairing.coverage() < MIN_COVERAGE {
        return Err(fail(format!(
            "{} does not look like a translation of {}: only {} of {} paragraphs pair up",
            display_name(Some(&mirror_path)),
            display_name(Some(path)),
            pairing.pairs.len(),
            pairing.a_units.max(pairing.b_units)
        )));
    }
    let (ua, ub) = (units(text, mode), units(&other, mode));
    let is_fresh = |i: usize| fresh.contains(&i);
    let known: Vec<(usize, String)> = pairing
        .pairs
        .iter()
        .filter(|(i, _)| !is_fresh(*i))
        .map(|(i, j)| (ua[*i].segment, other[ub[*j].content.clone()].to_owned()))
        .collect();
    state.engine.set_paired(true);
    let snapshot = state
        .engine
        .load_known(text.to_owned(), mode, direction, known);
    state.engine.remember_pair(text);
    let ids: Vec<SegmentId> = snapshot.layout.iter().map(|s| s.id).collect();
    let unit_ids: Vec<SegmentId> = ua
        .iter()
        .filter_map(|u| ids.get(u.segment).copied())
        .collect();
    let links: HashMap<SegmentId, usize> = pairing
        .pairs
        .iter()
        .filter_map(|(i, j)| unit_ids.get(*i).map(|id| (*id, *j)))
        .collect();
    let unpaired = unit_ids
        .iter()
        .enumerate()
        .filter(|(i, id)| !links.contains_key(id) && !is_fresh(*i))
        .map(|(_, id)| *id)
        .collect();
    log::info!(
        "paired {} with {}: {} of {} paragraphs",
        display_name(Some(path)),
        display_name(Some(&mirror_path)),
        links.len(),
        unit_ids.len()
    );
    Ok((
        snapshot,
        PairState {
            path: mirror_path,
            file: mirror,
            text: other,
            links,
            unpaired,
            behind: false,
            exists: true,
            ignored: None,
        },
    ))
}

/// Make `file` (at `path`) the open document, paired with `mirror` (its
/// counterpart by name, read by the caller) when the two pair up.
pub fn open(
    state: &Document,
    path: PathBuf,
    file: TextFile,
    mirror: Option<(PathBuf, TextFile)>,
) -> biwrite_engine::Snapshot {
    // The note must be in place before the first requests start.
    state.engine.set_doc_note(Some(state.note_for(Some(&path))));
    let mode = Mode::from_path(&path);
    let preamble = if mode == Mode::Latex {
        crate::project_translate::preamble_for_path(state, &path, file.text())
    } else {
        None
    };
    let mut pair = None;
    // A Chinese file is the Chinese side: translated into English.
    let alone = |state: &Document, text: &str, preamble: Option<biwrite_core::PreambleIndex>| {
        state.engine.set_paired(false);
        state.engine.set_preamble(preamble);
        let home = written_in(text, mode).unwrap_or_default();
        state
            .engine
            .load_known(text.to_owned(), mode, home, Vec::new())
    };
    let snapshot = match mirror {
        Some((mirror_path, mirror)) => {
            state.engine.set_preamble(None);
            match load_paired(state, &path, file.text(), mode, mirror_path, mirror) {
                Ok((snapshot, p)) => {
                    state.engine.set_preamble(preamble);
                    pair = Some(p);
                    snapshot
                }
                Err(e) => {
                    log::info!("not paired: {e}");
                    alone(state, file.text(), preamble)
                }
            }
        }
        None => alone(state, file.text(), preamble),
    };
    log::info!(
        "opened {} ({:?}, {})",
        display_name(Some(&path)),
        snapshot.mode,
        snapshot.direction.as_str()
    );
    *state.file() = crate::state::FileState {
        path: Some(path),
        file,
        dirty: false,
        pair,
        home: snapshot.direction,
        ignored: None,
    };
    state.project_translate.cleanup_orphaned(&state.app_arc());
    snapshot
}

/// `saved` with the pair as it is now, for the window: Save As moved it, and
/// paragraphs added since it was opened are in it.
pub fn with_pair(state: &Document, saved: Option<MirrorSaved>) -> Option<MirrorSaved> {
    let mut saved = saved?;
    let units = state.engine.translations().len();
    saved.pair = state.file().pair.as_ref().map(|p| view(p, units));
    Some(saved)
}

pub fn view(pair: &PairState, units_total: usize) -> PairView {
    PairView {
        path: pair.path.display().to_string(),
        name: display_name(Some(&pair.path)),
        paired: pair.links.len(),
        units: units_total,
        unpaired: pair.unpaired.iter().copied().collect(),
        dirty: pair.unsaved(),
    }
}

/// The units of the saved document whose translations
/// the mirror lacks: linked to a unit that reads otherwise, new, or with
/// their translation on its way. Paired again with the mirror as changed
/// elsewhere, they are translated afresh instead of taking its text, so a
/// saved edit the mirror was refused still reaches it.
pub fn behind_paragraphs(state: &Document, pair: &PairState, saved: &str) -> HashSet<usize> {
    let mode = state.engine.mode();
    let (text, current) = state.engine.text_and_translations();
    let ua = units(&text, mode);
    let ub = units(&pair.text, mode);
    let behind: HashSet<_> = current
        .iter()
        .enumerate()
        .filter(|(_, (id, translation))| match pair.links.get(id) {
            Some(&j) => ub.get(j).map(|u| &pair.text[u.content.clone()]) != translation.as_deref(),
            None => !pair.unpaired.contains(id),
        })
        .map(|(k, _)| k)
        .collect();
    if text == saved {
        return behind;
    }
    let saved_units = units(saved, mode);
    let mut correspondence = biwrite_core::document::DocumentModel::new(0);
    correspondence.apply(saved.to_owned(), mode);
    let by_id: HashMap<_, _> = saved_units
        .iter()
        .enumerate()
        .filter_map(|(i, u)| Some((correspondence.segments().get(u.segment)?.id, i)))
        .collect();
    correspondence.apply(text.clone(), mode);
    behind
        .into_iter()
        .filter_map(|i| {
            let unit = ua.get(i)?;
            let id = correspondence.segments().get(unit.segment)?.id;
            let j = *by_id.get(&id)?;
            (text[unit.content.clone()] == saved[saved_units[j].content.clone()]).then_some(j)
        })
        .collect()
}

/// The edits that bring the mirror in line with the open document's
/// current translations.
struct Plan {
    edits: Vec<Edit>,
    /// Insert tags → the segment inserted.
    tags: HashMap<u64, SegmentId>,
    /// The open document's segments now.
    present: HashSet<SegmentId>,
    left_out: usize,
    /// Paragraphs put into the mirror as they are, their translation not
    /// there yet (`keep`).
    kept: HashSet<SegmentId>,
}

/// Where a new paragraph goes in the mirror: next to one of its units.
enum Spot {
    After(usize),
    Before(usize),
}

/// Why there is no plan yet.
enum Wait {
    /// Paragraphs whose translation is on its way.
    Pending(usize),
    /// The document is no longer the saved one.
    Moved,
    /// Nothing the mirror has belongs to the document any more, and what the
    /// document has now has no place in it.
    Emptied,
}

/// The [`Plan`] for the document as it is, or only if its text is
/// `saved` (the mirror follows the saved document). A new paragraph goes
/// into the mirror next to a paired paragraph or heading it sits next to in
/// the document (nothing but blank lines between, other new paragraphs
/// aside): right after or before that one's counterpart, so it lands in
/// the same place, inside a list or around the whole body alike. New
/// headings, captions, list items and paragraphs with no such neighbour
/// are left out (`left_out`), to be added by hand. With `keep`, a
/// paragraph whose translation is not there yet goes into the mirror as it
/// is (`kept`) instead of making the plan wait.
fn plan(state: &Document, pair: &PairState, saved: Option<&str>, keep: bool) -> Result<Plan, Wait> {
    let mode = state.engine.mode();
    let (text, current) = state.engine.text_and_translations();
    if saved.is_some_and(|saved| saved != text) {
        return Err(Wait::Moved);
    }
    let pending = current
        .iter()
        .filter(|(id, t)| t.is_none() && !pair.unpaired.contains(id))
        .count();
    if pending > 0 && !keep {
        return Err(Wait::Pending(pending));
    }
    let ua = units(&text, mode);
    let ub = units(&pair.text, mode);
    // A mirror unit a new paragraph can go next to.
    let beside = |j: usize| {
        ub.get(j).is_some_and(|u| {
            u.is_plain_paragraph(&pair.text) || matches!(u.kind, SegmentKind::Heading { .. })
        })
    };
    let linked = |k: usize| {
        current
            .get(k)
            .and_then(|(id, _)| pair.links.get(id))
            .copied()
    };
    let new_paragraph = |k: usize| {
        current
            .get(k)
            .is_some_and(|(id, _)| !pair.links.contains_key(id) && !pair.unpaired.contains(id))
            && ua.get(k).is_some_and(|u| u.is_plain_paragraph(&text))
    };
    // Units k and k + 1 of the document with only blank lines between.
    let adjacent = |k: usize| match (ua.get(k), ua.get(k + 1)) {
        (Some(a), Some(b)) => text[a.range.end..b.range.start].trim().is_empty(),
        _ => false,
    };
    // Where new paragraph `k` goes: after the paired unit before its run of
    // new paragraphs, else before the one after it.
    let place = |k: usize| -> Option<Spot> {
        let mut j = k;
        while j > 0 && adjacent(j - 1) {
            match linked(j - 1) {
                Some(unit) if beside(unit) => return Some(Spot::After(unit)),
                None if new_paragraph(j - 1) => j -= 1,
                _ => break,
            }
        }
        let mut j = k;
        while adjacent(j) {
            match linked(j + 1) {
                Some(unit) if beside(unit) => return Some(Spot::Before(unit)),
                None if new_paragraph(j + 1) => j += 1,
                _ => break,
            }
        }
        None
    };
    let present: HashSet<SegmentId> = current.iter().map(|(id, _)| *id).collect();
    // Their translation is their own text, which goes in as it is.
    let standins = state.engine.standins();
    let mut edits = Vec::new();
    let mut tags = HashMap::new();
    let mut left_out = Vec::new();
    let mut kept = HashSet::new();
    for (k, (id, translation)) in current.iter().enumerate() {
        let mut exact = standins.contains(id);
        let translation = match translation {
            Some(translation) => translation.clone(),
            // Swapping now, the paragraph goes over as it is and is put in
            // the other language once its translation arrives.
            None if keep && !pair.unpaired.contains(id) => {
                let Some(unit) = ua.get(k) else {
                    continue;
                };
                kept.insert(*id);
                exact = true;
                text[unit.content.clone()].to_owned()
            }
            None => continue,
        };
        if let Some(&unit) = pair.links.get(id) {
            let now = ub.get(unit).map(|u| &pair.text[u.content.clone()]);
            if now != Some(translation.as_str()) {
                edits.push(Edit::Replace {
                    unit,
                    text: translation,
                    exact,
                });
            }
            continue;
        }
        if pair.unpaired.contains(id) {
            continue;
        }
        let tag = id.0;
        match place(k).filter(|_| new_paragraph(k)) {
            Some(Spot::After(unit)) => edits.push(Edit::InsertAfter {
                unit: Some(unit),
                text: translation,
                tag,
                exact,
            }),
            Some(Spot::Before(unit)) => edits.push(Edit::InsertBefore {
                unit,
                text: translation,
                tag,
                exact,
            }),
            None => {
                left_out.push(*id);
                continue;
            }
        }
        tags.insert(tag, *id);
    }
    // With nothing left of it and the new text left out, the mirror would
    // be emptied.
    if !left_out.is_empty() && !pair.links.keys().any(|id| present.contains(id)) {
        return Err(Wait::Emptied);
    }
    for (id, unit) in &pair.links {
        // A paragraph left out that was here before (moved, or brought
        // back) still has its translation there, to be put in its place.
        if !present.contains(id) && !left_out.iter().any(|now| state.engine.read_as(*id, *now)) {
            edits.push(Edit::Delete { unit: *unit });
        }
    }
    Ok(Plan {
        edits,
        tags,
        present,
        left_out: left_out.len(),
        kept,
    })
}

/// The mirror with the open document's current translations.
pub enum Patched {
    Ready {
        text: String,
        /// Segment of the open document → unit of `text`.
        links: HashMap<SegmentId, usize>,
        changed: usize,
        left_out: usize,
        /// Paragraphs of the open document put in as they are (`keep`).
        kept: HashSet<SegmentId>,
    },
    /// Paragraphs whose translation is on its way.
    Pending(usize),
    /// The document is no longer the saved text asked for.
    Moved,
    /// The changes would not fit the mirror's structure.
    Unsafe,
}

/// The mirror patched with the document's translations; with `saved`, only
/// while the document's text is that. With `keep`, paragraphs whose
/// translation is on its way go in as they are (see [`plan`]).
pub fn patched(state: &Document, pair: &PairState, saved: Option<&str>, keep: bool) -> Patched {
    let plan = match plan(state, pair, saved, keep) {
        Ok(plan) => plan,
        Err(Wait::Pending(pending)) => return Patched::Pending(pending),
        Err(Wait::Moved) => return Patched::Moved,
        Err(Wait::Emptied) => return Patched::Unsafe,
    };
    let changed = plan.edits.len();
    let left_out = plan.left_out;
    if plan.edits.is_empty() {
        return Patched::Ready {
            text: pair.text.clone(),
            links: pair.links.clone(),
            changed,
            left_out,
            kept: plan.kept,
        };
    }
    let Some((text, origin)) = patch_checked(&pair.text, state.engine.mode(), &plan.edits) else {
        log::warn!("the paired file would change structure; not patched");
        return Patched::Unsafe;
    };
    let by_unit: HashMap<usize, SegmentId> = pair.links.iter().map(|(id, u)| (*u, *id)).collect();
    let mut links = HashMap::new();
    for (k, o) in origin.iter().enumerate() {
        let id = match o {
            Origin::Kept(old) => by_unit.get(old).copied(),
            Origin::Inserted(tag) => plan.tags.get(tag).copied(),
        };
        if let Some(id) = id.filter(|id| plan.present.contains(id)) {
            links.insert(id, k);
        }
    }
    Patched::Ready {
        text,
        links,
        changed,
        left_out,
        kept: plan.kept,
    }
}

/// Set whether the mirror at `path` lags behind (if it is still the pair's).
fn set_behind(state: &Document, path: &Path, behind: bool) {
    if let Some(pair) = state.file().pair.as_mut().filter(|p| p.path == path) {
        pair.behind = behind;
    }
}

/// A save writes the mirror, so the paragraphs waiting out the translation
/// delay are sent for translation now instead of after the delay.
fn translate_held_for_mirror(state: &Document) {
    let paired = state.file().pair.is_some();
    if paired {
        state.engine.translate_held();
    }
}

/// Write the mirror if its translations are ready and it is as it was read
/// (changes made to it elsewhere are never overwritten).
#[cfg(test)]
pub async fn save_mirror(state: &Document) -> CommandResult<Option<MirrorSaved>> {
    save_mirror_with(state, false).await
}

/// [`save_mirror`], over changes made to it elsewhere if `overwrite` (the
/// author chose to).
pub async fn save_mirror_with(
    state: &Document,
    overwrite: bool,
) -> CommandResult<Option<MirrorSaved>> {
    translate_held_for_mirror(state);
    let (path, mut saved, text, links, bytes, expected) = {
        let mut guard = state.file();
        let fs = &mut *guard;
        let Some(pair) = fs.pair.as_mut() else {
            return Ok(None);
        };
        let mut saved = MirrorSaved::new(display_name(Some(&pair.path)));
        match patched(state, pair, Some(fs.file.text()), false) {
            Patched::Ready {
                text,
                links,
                changed,
                left_out,
                ..
            } => {
                saved.left_out = left_out;
                if text == pair.file.text() && pair.exists {
                    pair.text = text;
                    pair.links = links;
                    pair.behind = false;
                    state.engine.remember_pair(fs.file.text());
                    return Ok(Some(saved));
                }
                saved.changed = changed;
                let bytes = pair.file.encode(&text);
                // As read, or (still to be created) not there at all.
                let expected = pair.exists.then(|| pair.file.text().to_owned());
                (pair.path.clone(), saved, text, links, bytes, expected)
            }
            Patched::Pending(pending) => {
                pair.behind = true;
                saved.pending = pending;
                saved.behind = true;
                return Ok(Some(saved));
            }
            Patched::Moved => {
                pair.behind = true;
                saved.deferred = true;
                saved.behind = true;
                return Ok(Some(saved));
            }
            Patched::Unsafe => {
                pair.behind = true;
                saved.problem = Some(MirrorProblem::Structure);
                saved.behind = true;
                return Ok(Some(saved));
            }
        }
    };
    let on_disk = files::read_text_file(path.clone()).await;
    let as_expected = overwrite
        || match (&expected, on_disk) {
            // As read, or ours already, from a write that reported a failure
            // after landing.
            (Some(expected), Ok(disk)) => disk.text() == expected || disk.text() == text,
            (None, Err(_)) => !path.exists(),
            // Ours already, from a write that reported a failure after landing.
            (None, Ok(disk)) => disk.text() == text,
            _ => false,
        };
    if !as_expected {
        log::warn!("{} changed on disk; not overwritten", saved.name);
        set_behind(state, &path, true);
        saved.problem = Some(MirrorProblem::ChangedOnDisk);
        saved.behind = true;
        return Ok(Some(saved));
    }
    if let Err(e) = files::write_file_atomic(path.clone(), bytes.clone()).await {
        set_behind(state, &path, true);
        return Err(e);
    }
    {
        let mut fs = state.file();
        if let Some(pair) = fs.pair.as_mut().filter(|p| p.path == path) {
            pair.file = pair.file.saved(text.clone(), bytes);
            pair.text = text;
            pair.links = links;
            pair.behind = false;
            pair.exists = true;
            pair.ignored = None;
            state.engine.remember_pair(fs.file.text());
        }
    }
    log::info!(
        "saved the mirror {} ({} paragraphs changed)",
        saved.name,
        saved.changed
    );
    saved.written = true;
    Ok(Some(saved))
}

/// Where the mirror goes when the document is saved as `new_source`: where
/// opening `new_source` looks for it, so the two pair up again. With a
/// language folder in the new path, the same name in the other folder;
/// otherwise next to it with the suffix the pair had (`paper` → `paper-2`
/// makes `paper_zh` → `paper-2_zh`), or `_zh`. Never the new file itself
/// or an existing file.
pub fn mirror_path_for(old_source: &Path, new_source: &Path, old_mirror: &Path) -> PathBuf {
    let stem = |p: &Path| {
        p.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let (os, ns, ms) = (stem(old_source), stem(new_source), stem(old_mirror));
    let ext = new_source
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let dir = new_source.parent().unwrap_or(Path::new("."));
    // `longer` is `shorter` plus one of the suffixes opening looks for.
    let suffix = |longer: &str, shorter: &str| {
        let tail = longer.get(shorter.len()..)?;
        let lower = tail.to_lowercase();
        (longer.get(..shorter.len())?.eq_ignore_ascii_case(shorter)
            && SUFFIXES.contains(&lower.as_str()))
        .then(|| tail.to_owned())
    };
    // paper_en ↔ paper_zh: the name without its language, and the other one.
    let swapped = [(EN_SUFFIXES, SUFFIXES), (SUFFIXES, EN_SUFFIXES)]
        .into_iter()
        .find_map(|(from, to)| {
            let (old, _) = split_suffix(&os, from)?;
            let (mirror, tail) = split_suffix(&ms, to)?;
            let base = split_suffix(&ns, from).map_or(ns.as_str(), |(base, _)| base);
            old.eq_ignore_ascii_case(mirror)
                .then(|| format!("{base}{tail}"))
        });
    let target = in_other_folder(new_source).unwrap_or_else(|| {
        let new_stem = match (suffix(&ms, &os), suffix(&os, &ms)) {
            _ if let Some(name) = &swapped => name.clone(),
            // paper → paper_zh: the new name with the same suffix.
            (Some(tail), _) => format!("{ns}{tail}"),
            // paper_zh → paper: the new name without it (or with it, when
            // the new name has none: opening finds `x_zh` from `x` too).
            (None, Some(tail)) => {
                let cut = ns.len().saturating_sub(tail.len());
                match ns.get(cut..) {
                    Some(end) if end.eq_ignore_ascii_case(&tail) => ns[..cut].to_owned(),
                    _ => format!("{ns}{tail}"),
                }
            }
            (None, None) => format!("{ns}_zh"),
        };
        dir.join(format!("{new_stem}{ext}"))
    });
    let target = if same_file(&target, new_source) {
        dir.join(format!("{ns}_zh{ext}"))
    } else {
        target
    };
    files::fresh_path(&target)
}

/// Write the mirror to `dest` (a Save As of the document): the pair moves
/// there, and the old mirror stays as it was.
pub async fn save_mirror_as(state: &Document, dest: PathBuf) -> CommandResult<Option<MirrorSaved>> {
    translate_held_for_mirror(state);
    let (text, links, bytes, mut saved, behind) = {
        let fs = state.file();
        let Some(pair) = fs.pair.as_ref() else {
            return Ok(None);
        };
        let mut saved = MirrorSaved::new(display_name(Some(&dest)));
        // Paragraphs still on their way (or that don't fit) follow later.
        let (text, links, behind) = match patched(state, pair, Some(fs.file.text()), false) {
            Patched::Ready {
                text,
                links,
                changed,
                left_out,
                ..
            } => {
                saved.changed = changed;
                saved.left_out = left_out;
                (text, Some(links), false)
            }
            Patched::Pending(pending) => {
                saved.pending = pending;
                (pair.text.clone(), None, true)
            }
            Patched::Moved => {
                saved.deferred = true;
                (pair.text.clone(), None, true)
            }
            Patched::Unsafe => {
                saved.problem = Some(MirrorProblem::Structure);
                (pair.text.clone(), None, true)
            }
        };
        let bytes = pair.file.encode(&text);
        (text, links, bytes, saved, behind)
    };
    if let Err(e) = files::write_file_atomic(dest.clone(), bytes.clone()).await {
        // The document lives under its new name now: its mirror is the new
        // one (to be written), never the old file left behind.
        if let Some(pair) = state.file().pair.as_mut() {
            pair.path = dest.clone();
            pair.behind = true;
            pair.exists = false;
            pair.ignored = None;
        }
        return Err(e);
    }
    {
        let mut fs = state.file();
        if let Some(pair) = fs.pair.as_mut() {
            pair.path = dest.clone();
            pair.file = pair.file.saved(text.clone(), bytes);
            pair.text = text;
            pair.behind = behind;
            pair.exists = true;
            pair.ignored = None;
            if let Some(links) = links {
                pair.links = links;
                state.engine.remember_pair(fs.file.text());
            }
        }
    }
    let source = state.file().path.clone();
    if let Some(source) = source
        && mirror_path(state, &source).is_some_and(|p| !same_file(&p, &dest))
    {
        set_pair_record(state, &source, &dest, true);
    }
    log::info!("saved the mirror as {}", display_name(Some(&dest)));
    saved.written = true;
    saved.behind = behind;
    Ok(Some(saved))
}

/// Pair the open document with a mirror the user picks.
#[tauri::command]
pub async fn import_mirror(
    app: AppHandle,
    window: WebviewWindow,
    state: Doc,
    text: String,
    document: u64,
) -> CommandResult<Option<SessionView>> {
    let Some(path) = state.file().path.clone() else {
        return Err(fail(
            "Save the document first, then import its translation.",
        ));
    };
    let label = match state.engine.direction() {
        Direction::EnZh => "Chinese version",
        Direction::ZhEn => "English version",
    };
    let Some(mirror_path) =
        files::pick_open_kind(&app, &window, label, &["tex", "md", "markdown", "txt"]).await
    else {
        return Ok(None);
    };
    pair_with(&state, text, document, path, mirror_path)
        .await
        .map(Some)
}

/// Pair the open document at `path` with the file at `mirror_path`.
pub(crate) async fn pair_with(
    state: &Document,
    text: String,
    document: u64,
    path: PathBuf,
    mirror_path: PathBuf,
) -> CommandResult<SessionView> {
    if same_file(&mirror_path, &path) {
        return Err(fail(
            "Choose the other language's file, not the document itself.",
        ));
    }
    crate::commands::not_open_elsewhere(state, [&mirror_path])?;
    let mirror = files::read_text_file(mirror_path.clone()).await?;
    let _no_save_meanwhile = state.save_lock.lock().await;
    state.sync_text(document, &text)?;
    if state.file().path.as_ref() != Some(&path) {
        return Err(CommandError::Engine(biwrite_engine::EngineError::Stale));
    }
    // The file's own text: the editor's, or composed from the translations
    // while the other language is edited.
    let text = home_text(state, text)?;
    adopt(state, path, text, mirror_path, mirror, &HashSet::new())
}

/// Save the translation of the open document as a file of its own and pair
/// the two: saving either keeps the other in step, and opened again they
/// find each other. Paragraphs not translated yet are in the new file as
/// they are, until their translations arrive.
#[tauri::command]
pub async fn save_translation(
    app: AppHandle,
    window: WebviewWindow,
    state: Doc,
    text: String,
    document: u64,
) -> CommandResult<Option<SessionView>> {
    let Some(path) = state.file().path.clone() else {
        return Err(fail("Save the document first, then its translation."));
    };
    let (name, _, _) =
        crate::latex_commands::translation_tex(&state, text.clone(), document, false)?;
    let place = in_other_folder(&path).unwrap_or_else(|| path.with_file_name(name));
    // Never offered over a file that is there.
    let place = files::fresh_path(&place);
    let Some(dest) = files::pick_save_kind(
        &app,
        &window,
        "LaTeX",
        &["tex"],
        place.parent(),
        &display_name(Some(&place)),
    )
    .await
    else {
        return Ok(None);
    };
    write_translation(&state, text, document, path, dest)
        .await
        .map(Some)
}

/// Write the translation of the open document at `path` to `dest`, and pair
/// the two (see [`save_translation`]).
pub(crate) async fn write_translation(
    state: &Document,
    text: String,
    document: u64,
    path: PathBuf,
    dest: PathBuf,
) -> CommandResult<SessionView> {
    if same_file(&dest, &path) {
        return Err(fail("Choose a new name, not the document itself."));
    }
    crate::commands::not_open_elsewhere(state, [&dest])?;
    let _no_save_meanwhile = state.save_lock.lock().await;
    state.sync_text(document, &text)?;
    if state.file().path.as_ref() != Some(&path) {
        return Err(CommandError::Engine(biwrite_engine::EngineError::Stale));
    }
    // Read before the file is made: what arrives in between is in it.
    let fresh = if state.editing_own_language() {
        let waiting = state.engine.translations().into_iter().enumerate();
        waiting
            .filter_map(|(unit, (_, done))| done.is_none().then_some(unit))
            .collect()
    } else {
        HashSet::new()
    };
    let (_, body, _) =
        crate::latex_commands::translation_tex(state, text.clone(), document, false)?;
    let text = home_text(state, text)?;
    // Checked before anything is written: they must pair up.
    if chinese_of_two(&text, &body, state.engine.mode()).is_none() {
        return Err(fail("There is no translation to save yet."));
    }
    files::write_file_atomic(dest.clone(), body.into_bytes()).await?;
    let mirror = files::read_text_file(dest.clone()).await?;
    log::info!("saved the translation as {}", display_name(Some(&dest)));
    adopt(state, path, text, dest, mirror, &fresh)
}

/// Make `mirror` (at `mirror_path`) the pair of the open document, whose own
/// text is `text`. `fresh`: see [`load_paired_except`].
fn adopt(
    state: &Document,
    path: PathBuf,
    text: String,
    mirror_path: PathBuf,
    mirror: TextFile,
    fresh: &HashSet<usize>,
) -> CommandResult<SessionView> {
    let mode = state.engine.mode();
    let (snapshot, mut pair) = load_paired_except(
        state,
        &path,
        &text,
        mode,
        mirror_path.clone(),
        mirror,
        fresh,
    )?;
    // What it lacks goes in once translated.
    pair.behind = !fresh.is_empty();
    // Opened again later, or built as a part of the project, it pairs again.
    if counterpart(&path).is_none_or(|c| !same_file(&c, &mirror_path)) {
        set_pair_record(state, &path, &mirror_path, true);
    }
    let dirty = {
        let mut fs = state.file();
        fs.pair = Some(pair);
        fs.home = snapshot.direction;
        fs.dirty = text != fs.file.text();
        fs.dirty
    };
    let mut view = state.session_view(snapshot);
    // The editor keeps its (possibly unsaved) text.
    view.dirty = dirty;
    Ok(view)
}

/// Stop writing to the mirror. Its paragraphs stay as the translations.
#[tauri::command]
pub async fn close_mirror(state: Doc) -> CommandResult<()> {
    // Not in the middle of a swap, a save or a load, which go by the pair.
    let _no_save_meanwhile = state.save_lock.lock().await;
    let mut fs = state.file();
    // After a swap, edits of the other file may live only here. (Machine
    // translations it waits for are let go.)
    if let Some(pair) = fs.pair.as_ref().filter(|p| p.text != p.file.text()) {
        return Err(fail(format!(
            "{} has unsaved changes: save first, then stop pairing.",
            display_name(Some(&pair.path))
        )));
    }
    let unpaired = fs.pair.take();
    let path = fs.path.clone();
    drop(fs);
    if let Some(pair) = unpaired {
        log::info!("unpaired {}", display_name(Some(&pair.path)));
        state.engine.set_paired(false);
        state.engine.set_preamble(state.engine.preamble());
        if let Some(path) = path {
            set_pair_record(&state, &path, &pair.path, false);
        }
    }
    Ok(())
}

/// Write the mirror now (after its translations arrived), unless the
/// document was edited since it was saved: the mirror follows the saved
/// document, and is written with the next save instead (`deferred`).
/// Over changes made to it elsewhere only if `overwrite` (the author chose
/// to after a write was refused).
#[tauri::command]
pub async fn write_mirror(state: Doc, overwrite: bool) -> CommandResult<Option<MirrorSaved>> {
    let _one_at_a_time = state.save_lock.lock().await;
    let saved = save_mirror_with(&state, overwrite).await?;
    Ok(with_pair(&state, saved))
}

/// Swap in a pair: the mirror (with the current translations) becomes the
/// edited document and the edited text becomes the mirror. With `keep`, a
/// paragraph whose translation is not there yet goes over as it is and is
/// put in the newly edited language once its translation arrives, as in an
/// early swap without a pair. Until then saving writes it as it is. Such a
/// paragraph swapped back before then (a stand-in) is no translation of its
/// counterpart, which is translated afresh and the mirror waits for it.
///
/// The engine holds `text` already ([`AppState::sync_text`]).
pub fn swap(state: &Document, text: String, keep: bool) -> CommandResult<SessionView> {
    let mode = state.engine.mode();
    // The mirror becomes the edited document and is saved as such: not
    // over changes made to it elsewhere.
    let (mirror_path, kept, ignored) = {
        let fs = state.file();
        let pair = fs.pair.as_ref().ok_or_else(|| fail("no pair"))?;
        (
            pair.path.clone(),
            pair.file.text().to_owned(),
            pair.ignored.clone(),
        )
    };
    let bytes = std::fs::read(&mirror_path).ok();
    // A version changed elsewhere that the author chose not to load: the
    // app's version becomes the edited document (and saving it asks before
    // writing over that change).
    let ignored = bytes.is_some() && bytes == ignored;
    let on_disk = bytes.and_then(|bytes| TextFile::decode(bytes).ok());
    if !ignored && on_disk.is_none_or(|disk| disk.text() != kept) {
        return Err(fail(format!(
            "{} changed on disk since it was opened. Load it again, or ignore the change, \
             before swapping.",
            display_name(Some(&mirror_path))
        )));
    }
    let standins = state.engine.standins();
    let (new_text, links, kept) = {
        let fs = state.file();
        let pair = fs.pair.as_ref().ok_or_else(|| fail("no pair"))?;
        match patched(state, pair, None, keep) {
            Patched::Ready {
                text, links, kept, ..
            } => (text, links, kept),
            Patched::Moved => return Err(biwrite_engine::EngineError::Stale.into()),
            Patched::Pending(pending) => {
                return Err(fail(format!(
                    "Swapping needs every paragraph translated: {pending} not ready yet."
                )));
            }
            Patched::Unsafe => {
                return Err(fail(format!(
                    "Swapping would put paragraphs of {} in wrong places: the changes don't fit \
                     its structure (a translation that adds a heading or a list item, or a new \
                     paragraph with no place of its own). Edit the paragraph, or update the file \
                     by hand and reopen the document.",
                    display_name(Some(&pair.path))
                )));
            }
        }
    };
    // The open document's units, and the mirror units they link to.
    let ua = units(&text, mode);
    let snapshot = state.engine.snapshot();
    let unit_ids: Vec<SegmentId> = ua
        .iter()
        .filter_map(|u| snapshot.layout.get(u.segment).map(|s| s.id))
        .collect();
    let ub = units(&new_text, mode);
    // New document: the mirror; its known translations are the old paragraphs.
    let mut known = Vec::new();
    let mut back: Vec<(usize, usize)> = Vec::new(); // (new doc unit, old doc unit)
    // A stand-in's counterpart waits for a translation, and so does the
    // file swapped away, which holds the stand-in as it is.
    let mut behind = false;
    for (i, id) in unit_ids.iter().enumerate() {
        if let Some(&j) = links.get(id) {
            if let Some(u) = ub.get(j) {
                if standins.contains(id) {
                    behind = true;
                } else {
                    known.push((u.segment, text[ua[i].content.clone()].to_owned()));
                }
                back.push((j, i));
            }
        }
    }
    // The paragraphs that went over as they are, as segments of the new
    // document, to be filled in once translated.
    let fill: Vec<usize> = kept
        .iter()
        .filter(|id| !standins.contains(id))
        .filter_map(|id| links.get(id))
        .filter_map(|&j| ub.get(j))
        .map(|u| u.segment)
        .collect();
    let direction = state.engine.direction().flipped();
    let new_snapshot =
        state
            .engine
            .load_known_filling(new_text.clone(), mode, direction, known, &fill);
    state.engine.remember_pair(&new_text);
    let new_ids: Vec<SegmentId> = new_snapshot.layout.iter().map(|s| s.id).collect();
    let new_unit_ids: Vec<SegmentId> = ub
        .iter()
        .filter_map(|u| new_ids.get(u.segment).copied())
        .collect();
    let new_links: HashMap<SegmentId, usize> = back
        .iter()
        .filter_map(|(j, i)| new_unit_ids.get(*j).map(|id| (*id, *i)))
        .collect();
    let unpaired = new_unit_ids
        .iter()
        .filter(|id| !new_links.contains_key(id))
        .copied()
        .collect();
    let dirty = {
        let mut fs = state.file();
        let old_pair = fs.pair.take().ok_or_else(|| fail("no pair"))?;
        let old_path = fs.path.take();
        let old_file = std::mem::take(&mut fs.file);
        let old_ignored = fs.ignored.take();
        fs.path = Some(old_pair.path);
        fs.file = old_pair.file;
        fs.ignored = old_pair.ignored;
        fs.home = direction;
        // Unsaved edits of the side swapped away live on in the pair.
        fs.dirty = new_text != fs.file.text() || text != old_file.text();
        fs.pair = old_path.map(|path| PairState {
            path,
            file: old_file,
            text: text.clone(),
            links: new_links,
            unpaired,
            behind,
            exists: true,
            ignored: old_ignored,
        });
        fs.dirty
    };
    state.apply_doc_note();
    let mut view = state.session_view(new_snapshot);
    view.dirty = dirty;
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("biwrite-pair-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn counterparts_by_suffix_and_folder() {
        let dir = temp("names");
        std::fs::create_dir_all(dir.join("sections_en")).unwrap();
        std::fs::create_dir_all(dir.join("sections_zh")).unwrap();
        for f in [
            "paper.tex",
            "paper_zh.tex",
            "sections_en/intro.tex",
            "sections_zh/intro.tex",
            "lone.tex",
            "essay_en.tex",
            "essay_zh.tex",
            "中文.tex",
            "中文_en.tex",
        ] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        assert_eq!(
            counterpart(&dir.join("paper.tex")),
            Some(dir.join("paper_zh.tex"))
        );
        assert_eq!(
            counterpart(&dir.join("paper_zh.tex")),
            Some(dir.join("paper.tex"))
        );
        assert_eq!(
            counterpart(&dir.join("sections_en/intro.tex")),
            Some(dir.join("sections_zh/intro.tex"))
        );
        assert_eq!(
            counterpart(&dir.join("sections_zh/intro.tex")),
            Some(dir.join("sections_en/intro.tex"))
        );
        assert_eq!(counterpart(&dir.join("lone.tex")), None);
        for (a, b) in [
            ("essay_en.tex", "essay_zh.tex"),
            ("中文.tex", "中文_en.tex"),
        ] {
            assert_eq!(counterpart(&dir.join(a)), Some(dir.join(b)));
            assert_eq!(counterpart(&dir.join(b)), Some(dir.join(a)));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_translation_is_named_after_its_paper() {
        for (stem, zh, en) in [
            ("icml_ready_en", "icml_ready_zh", "icml_ready_en_en"),
            ("paper", "paper_zh", "paper_en"),
            ("Paper-EN", "Paper_zh", "Paper-EN_en"),
            ("paper_zh", "paper_zh_zh", "paper_en"),
            ("论文", "论文_zh", "论文_en"),
            ("_en", "_en_zh", "_en_en"),
        ] {
            assert_eq!(translation_stem(stem, "", true), zh);
            assert_eq!(translation_stem(stem, "", false), en);
        }
        assert_eq!(
            translation_stem("main_en", "-merged", true),
            "main-merged_zh"
        );
    }

    #[test]
    fn saved_as_mirrors_follow_the_new_name() {
        let dir = temp("saveas");
        let p = |n: &str| dir.join(n);
        std::fs::create_dir_all(p("sections_en")).unwrap();
        std::fs::create_dir_all(p("sections_zh")).unwrap();
        std::fs::create_dir_all(p("other")).unwrap();
        // Where opening the new file looks for its counterpart.
        let cases = [
            ("paper.tex", "paper-2.tex", "paper_zh.tex", "paper-2_zh.tex"),
            ("paper.tex", "draft.tex", "paper_zh.tex", "draft_zh.tex"),
            ("paper_zh.tex", "draft_zh.tex", "paper.tex", "draft.tex"),
            ("paper_zh.tex", "draft.tex", "paper.tex", "draft_zh.tex"),
            (
                "paper_en.tex",
                "draft_en.tex",
                "paper_zh.tex",
                "draft_zh.tex",
            ),
            ("paper_en.tex", "draft.tex", "paper_zh.tex", "draft_zh.tex"),
            (
                "paper_zh.tex",
                "draft_zh.tex",
                "paper_en.tex",
                "draft_en.tex",
            ),
            ("paper_zh.tex", "draft.tex", "paper_en.tex", "draft_en.tex"),
            (
                "paper.tex",
                "other/draft.tex",
                "paper_zh.tex",
                "other/draft_zh.tex",
            ),
            (
                "sections_en/intro.tex",
                "sections_en/intro-2.tex",
                "sections_zh/intro.tex",
                "sections_zh/intro-2.tex",
            ),
            // Saved into the other language's folder: never onto itself.
            (
                "sections_en/intro.tex",
                "sections_zh/intro-2.tex",
                "sections_zh/intro.tex",
                "sections_en/intro-2.tex",
            ),
        ];
        for (old, new, mirror, expected) in cases {
            let got = mirror_path_for(&p(old), &p(new), &p(mirror));
            assert_eq!(got, p(expected), "{old} saved as {new}");
            std::fs::write(p(new), "x").unwrap();
            std::fs::write(&got, "x").unwrap();
            assert_eq!(counterpart(&p(new)), Some(got.clone()), "{new} pairs again");
            std::fs::remove_file(p(new)).unwrap();
            std::fs::remove_file(&got).unwrap();
        }
        // A language-named folder without its counterpart: the suffix rule.
        std::fs::create_dir_all(p("English")).unwrap();
        assert_eq!(
            mirror_path_for(&p("paper.tex"), &p("English/essay.tex"), &p("paper_zh.tex")),
            p("English/essay_zh.tex")
        );
        // Only the suffixes opening looks for count, in any case.
        assert_eq!(
            mirror_path_for(&p("intro.tex"), &p("draft.tex"), &p("introduction_zh.tex")),
            p("draft_zh.tex")
        );
        assert_eq!(
            mirror_path_for(&p("paper_ZH.tex"), &p("draft_ZH.tex"), &p("paper.tex")),
            p("draft.tex")
        );
        // Never an existing file.
        std::fs::write(p("draft_zh.tex"), "x").unwrap();
        assert_eq!(
            mirror_path_for(&p("paper.tex"), &p("draft.tex"), &p("paper_zh.tex")),
            p("draft_zh-2.tex")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
