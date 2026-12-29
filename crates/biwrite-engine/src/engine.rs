//! Public engine API: document updates, reconciliation against the cache,
//! and user commands (retranslate, pause, concurrency).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use biwrite_core::glossary::Glossary;
use biwrite_core::lang::{moved_into, plainly_written_in};
use biwrite_core::{
    ComposeError, ContentHash, Direction, GlossaryEntry, Mode, PreambleIndex, SegmentId,
};
use tokio::runtime::Handle;

use crate::cache::TranslationCache;
use crate::events::{EventSink, SegmentStatus, SessionUsage, Snapshot};
use crate::state::{EngineSettings, Priority, SegMeta, State};
use crate::translator::Translator;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EngineError {
    #[error("segment {} does not exist", .0.0)]
    UnknownSegment(SegmentId),
    #[error("segment {} is not translatable", .0.0)]
    NotTranslatable(SegmentId),
    #[error(
        "{missing} paragraph(s) are not translated yet; wait for them to finish \
         (or retry the failed ones) and try again"
    )]
    NotReady { missing: usize },
    #[error(
        "the translation of paragraph {} would change the document structure; \
         retranslate or edit it and try again",
        .index + 1
    )]
    UnsafeTranslation { index: usize },
    #[error(
        "the document changed while this was on its way (another file was opened or the \
         languages were swapped); try again"
    )]
    Stale,
}

impl From<ComposeError> for EngineError {
    fn from(e: ComposeError) -> Self {
        match e {
            ComposeError::NotReady { missing } => Self::NotReady { missing },
            ComposeError::Structure { index } => Self::UnsafeTranslation { index },
        }
    }
}

pub(crate) struct Inner {
    pub state: Mutex<State>,
    pub cache: Arc<dyn TranslationCache>,
    pub sink: Arc<dyn EventSink>,
    pub runtime: Handle,
}

impl Inner {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Release the lock and deliver queued notices (deduplicated, so a broken
    /// cache doesn't produce one notice per segment) and fills.
    pub fn release(&self, mut st: MutexGuard<'_, State>) {
        let mut notices = std::mem::take(&mut st.notices);
        notices.dedup();
        let fills = std::mem::take(&mut st.fills);
        drop(st);
        for notice in notices {
            self.sink.notice(&notice);
        }
        if !fills.is_empty() {
            self.sink.fills(&fills);
        }
    }

    /// Queue the edited paragraphs whose quiet time is over, or (`all`)
    /// every held one, ahead of the backlog. Returns how many were released.
    pub fn release_held(self: &Arc<Self>, all: bool) -> usize {
        let mut st = self.lock();
        let now = tokio::time::Instant::now();
        let due: Vec<SegmentId> = st
            .held
            .iter()
            .filter(|(_, until)| all || **until <= now)
            .map(|(id, _)| *id)
            .collect();
        if due.is_empty() {
            return 0;
        }
        for id in &due {
            st.held.remove(id);
        }
        // In document order, the order the author wrote them in.
        let order: Vec<SegmentId> = st
            .doc
            .segments()
            .iter()
            .map(|s| s.id)
            .filter(|id| due.contains(id))
            .collect();
        let ready: Vec<SegmentId> = order
            .into_iter()
            .filter(|&id| self.reconcile_one(&mut st, id))
            .collect();
        st.enqueue_all(&ready, Priority::Urgent);
        self.pump(&mut st);
        let states = st.take_touched();
        self.release(st);
        if !states.is_empty() {
            self.sink.segment_states(&states);
        }
        due.len()
    }

    /// Bring every segment's translation state in line with the current text.
    /// Segments in `urgent` (just edited) jump the queue; the rest keep their
    /// place or join the back.
    pub fn reconcile(&self, st: &mut State, urgent: &HashSet<SegmentId>) {
        let ids: Vec<SegmentId> = st.doc.segments().iter().map(|s| s.id).collect();
        let (mut now, mut later) = (Vec::new(), Vec::new());
        for id in ids {
            if self.reconcile_one(st, id) {
                if st.held.contains_key(&id) {
                    // Edited moments ago, so queued once its quiet time is over.
                    st.set_status(id, SegmentStatus::Queued);
                } else if urgent.contains(&id) {
                    now.push(id);
                } else {
                    later.push(id);
                }
            }
        }
        st.enqueue_all(&later, Priority::Normal);
        st.enqueue_all(&now, Priority::Urgent);
    }

    /// Returns `true` if the segment must be queued.
    fn reconcile_one(&self, st: &mut State, id: SegmentId) -> bool {
        let Some(seg) = st.doc.get(id) else {
            return false;
        };
        let (hash, kind) = (seg.hash, seg.kind());
        let content = seg.segment.content(st.doc.text()).to_owned();
        if let std::collections::hash_map::Entry::Vacant(slot) = st.meta.entry(id) {
            let mut meta = SegMeta::new();
            if let Some(seed) = st.in_step.get(&id) {
                meta.seed = Some(seed.clone());
            }
            // An ID restored by undo must not accept a previous request's result.
            meta.generation = st.version_seq + 1;
            slot.insert(meta);
            st.update(id, |_| {});
        }

        if !kind.is_translatable() {
            st.cancel(id);
            st.set_status(id, SegmentStatus::Skipped);
            return false;
        }
        if content.trim().is_empty() {
            st.cancel(id);
            st.update(id, |m| {
                m.translation = Some(String::new());
                m.translated_hash = Some(hash);
                m.status = SegmentStatus::Translated;
                m.forced = false;
                m.error = None;
            });
            return false;
        }

        let Some(meta) = st.meta.get(&id) else {
            return false;
        };
        let mut forced = meta.forced;
        match meta.fill {
            Some(fill) if fill == hash => {
                return self.reconcile_fill(st, id, hash, content, forced);
            }
            // Edited since: a paragraph of the edited language like any
            // other. What forced the fill (Continue) is done with too.
            Some(_) => {
                st.update(id, |m| {
                    m.fill = None;
                    m.forced = false;
                });
                forced = false;
            }
            None => {}
        }
        // A stand-in edited before its fill: still in the language of the
        // translations (and the edit no step towards the edited one), or a
        // stand-in's text back (an undo, a paragraph deleted and put back
        // under a new ID), it is one, its own text its translation exactly
        // (what the other side's file gets). Filled (its fill's text has the
        // author's original as seed) or translated afresh on request, it is
        // a paragraph like any other. Being put into the edited language by
        // hand, the mark stays with its old text, for an undo.
        if let Some(meta) = st.meta.get(&id)
            && !meta.is_standin(hash)
            && (meta.standin.is_some() || st.standin_texts.contains(&hash))
        {
            // A fill's seed is the author's original under the fill's hash
            // (an early swap's is the stand-in's own text).
            let filled = meta
                .seed
                .as_ref()
                .is_some_and(|(h, original)| *h == hash && *original != content);
            let mode = st.doc.mode();
            // Its translation is its text before the edit.
            let towards_edited = meta
                .translation
                .as_deref()
                .is_some_and(|before| moved_into(st.direction, before, &content, mode));
            let still_other =
                plainly_written_in(st.direction.flipped(), &content, mode) && !towards_edited;
            let marked = meta.standin.is_some();
            if forced || filled {
                if marked {
                    st.update(id, |m| m.standin = None);
                }
            } else if st.standin_texts.contains(&hash) || still_other {
                st.update(id, |m| m.standin = Some(hash));
                st.standin_texts.insert(hash);
                adopt(st, id, hash, content.clone(), content, true);
                return false;
            }
        }
        let Some(meta) = st.meta.get(&id) else {
            return false;
        };
        if meta.translated_hash == Some(hash) && !forced {
            st.cancel(id);
            st.set_status(id, SegmentStatus::Translated);
            return false;
        }
        // Permanent failures stick until the text changes or the user retries;
        // transient ones (network, 429, 5xx) are retried on the next pass.
        let sticky_error = meta
            .error
            .as_ref()
            .is_some_and(|e| e.hash == hash && !e.retryable);

        if !forced {
            let seed = meta
                .seed
                .as_ref()
                .filter(|(h, _)| *h == hash)
                .map(|(_, original)| original.clone())
                .or_else(|| st.seeds.get(&hash).cloned().flatten());
            if let Some(original) = seed {
                adopt(st, id, hash, content, original, true);
                return false;
            }
            let glossary_fp = st.glossary_fp(&content);
            let other_mode = meta.other_mode == Some(hash);
            match self.cache.get(&st.cache_key(hash, glossary_fp)) {
                Ok(Some(translation)) if !other_mode => {
                    st.usage.cache_hits += 1;
                    let placeholder = st.translator.is_placeholder();
                    adopt(st, id, hash, content, translation, false);
                    st.update(id, |m| {
                        m.placeholder = placeholder;
                        m.glossary_fp = glossary_fp;
                    });
                    return false;
                }
                Ok(_) => {}
                Err(e) => st.notices.push(e.to_string()),
            }
        }

        // A translation is needed.
        match st.running.get(&id) {
            Some(running) if running.hash == hash => return false,
            Some(_) => st.cancel(id),
            None => {}
        }
        if sticky_error && !forced {
            st.set_status(id, SegmentStatus::Error);
            false
        } else if forced || st.settings.auto_translate {
            true
        } else {
            st.set_status(id, SegmentStatus::Stale);
            false
        }
    }

    /// A paragraph still in the language of the translations (left so by
    /// an early swap). Its translation is the original it was swapped with,
    /// exactly; its translation the other way round, from the cache or a
    /// request, replaces it in the editor. Returns `true` if a request must
    /// be queued.
    fn reconcile_fill(
        &self,
        st: &mut State,
        id: SegmentId,
        hash: ContentHash,
        content: String,
        forced: bool,
    ) -> bool {
        if st.running.get(&id).is_some_and(|r| r.hash == hash) {
            return false;
        }
        let seed = st
            .meta
            .get(&id)
            .filter(|m| m.translated_hash != Some(hash))
            .and_then(|m| m.seed.as_ref())
            .filter(|(h, _)| *h == hash)
            .map(|(_, original)| original.clone());
        if let Some(original) = seed {
            adopt(st, id, hash, content.clone(), original, true);
        }
        // The offline translator's answers are no translations to put in.
        if st.translator.is_placeholder() {
            return forced || st.settings.auto_translate;
        }
        let toward = st.direction.flipped();
        let key = st.cache_key_toward(toward, hash, st.glossary_fp_toward(toward, &content));
        match self.cache.get(&key) {
            Ok(Some(translation)) => {
                st.usage.cache_hits += 1;
                st.fill(id, &translation);
                return false;
            }
            Ok(None) => {}
            Err(e) => st.notices.push(e.to_string()),
        }
        forced || st.settings.auto_translate
    }
}

/// Use a known translation (cache hit, or an `exact` swap seed) for `id`.
fn adopt(
    st: &mut State,
    id: SegmentId,
    hash: ContentHash,
    source: String,
    translation: String,
    exact: bool,
) {
    st.cancel(id);
    st.update(id, |m| {
        m.exact = exact;
        m.placeholder = false;
        m.translation = Some(translation);
        m.translated_hash = Some(hash);
        m.translated_source = Some(source);
        m.status = SegmentStatus::Translated;
        m.partial = None;
        m.error = None;
    });
}

/// After a change of mode: translations that lack text protected only now
/// (inline code of a text so far plain) are made again.
fn drop_other_mode(st: &mut State) {
    let text = st.doc.text();
    let lacking: Vec<(SegmentId, ContentHash)> = st
        .doc
        .segments()
        .iter()
        .filter(|s| s.kind().is_translatable())
        .filter(|s| {
            st.meta.get(&s.id).is_some_and(|m| {
                !m.exact
                    && m.translated_hash == Some(s.hash)
                    && m.translation
                        .as_deref()
                        .is_some_and(|t| !st.keeps_protected(s.segment.content(text), t))
            })
        })
        .map(|s| (s.id, s.hash))
        .collect();
    for (id, hash) in lacking {
        st.update(id, |m| {
            m.translated_hash = None;
            m.other_mode = Some(hash);
        });
    }
}

/// The translation engine. Cheap to clone; all clones share state.
///
/// Must be used from within (or given a handle to) a tokio runtime: jobs are
/// spawned on `runtime`.
#[derive(Clone)]
pub struct Engine {
    pub(crate) inner: Arc<Inner>,
}

impl Engine {
    pub fn new(
        translator: Arc<dyn Translator>,
        cache: Arc<dyn TranslationCache>,
        sink: Arc<dyn EventSink>,
        settings: EngineSettings,
        runtime: Handle,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State::new(translator, settings)),
                cache,
                sink,
                runtime,
            }),
        }
    }

    /// Replace the document (new file, English). In-flight work is cancelled.
    pub fn load(&self, text: String, mode: Mode) -> Snapshot {
        let mut st = self.inner.lock();
        st.cancel_all();
        st.meta.clear();
        st.direction = Direction::EnZh;
        st.seeds.clear();
        st.filled.clear();
        st.standin_texts.clear();
        st.document += 1;
        let preamble = st.dividing_preamble();
        st.doc = biwrite_core::DocumentModel::new(st.doc.next_id());
        st.doc.set_preamble(preamble);
        st.doc.apply(text, mode);
        self.inner.reconcile(&mut st, &HashSet::new());
        self.inner.pump(&mut st);
        st.revision += 1;
        let snapshot = st.snapshot(true);
        self.inner.release(st);
        snapshot
    }

    /// Replace the document, with known translations for some segments:
    /// `known` maps an index of `segment(text, mode)` to its translation
    /// (from a mirror file). Those segments start translated, exactly as
    /// given, and are revised from there when edited. The rest are
    /// translated as usual.
    pub fn load_known(
        &self,
        text: String,
        mode: Mode,
        direction: Direction,
        known: Vec<(usize, String)>,
    ) -> Snapshot {
        self.load_known_filling(text, mode, direction, known, &[])
    }

    /// [`Self::load_known`], with the segments at the indices in `fill`
    /// still written in the language of the translations (a paired swap
    /// made before their translations arrived). They are translated the
    /// other way round and replaced in the editor ([`crate::Fill`]), and
    /// their translation stays the exact one given in `known`, their own
    /// text: a stand-in until then ([`Self::standins`]).
    pub fn load_known_filling(
        &self,
        text: String,
        mode: Mode,
        direction: Direction,
        known: Vec<(usize, String)>,
        fill: &[usize],
    ) -> Snapshot {
        let mut st = self.inner.lock();
        st.cancel_all();
        st.meta.clear();
        st.direction = direction;
        st.seeds.clear();
        st.filled.clear();
        st.standin_texts.clear();
        st.document += 1;
        let preamble = st.dividing_preamble();
        st.doc = biwrite_core::DocumentModel::new(st.doc.next_id());
        st.doc.set_preamble(preamble);
        st.doc.apply(text, mode);
        let segments: Vec<(SegmentId, biwrite_core::ContentHash)> =
            st.doc.segments().iter().map(|s| (s.id, s.hash)).collect();
        for (index, translation) in known {
            let Some(&(id, hash)) = segments.get(index) else {
                continue;
            };
            let mut meta = SegMeta::new();
            meta.seed = Some((hash, translation));
            st.meta.insert(id, meta);
        }
        for &index in fill {
            let Some(&(id, hash)) = segments.get(index) else {
                continue;
            };
            let meta = st.meta.entry(id).or_insert_with(SegMeta::new);
            meta.fill = Some(hash);
            meta.standin = Some(hash);
            st.standin_texts.insert(hash);
        }
        self.inner.reconcile(&mut st, &HashSet::new());
        self.inner.pump(&mut st);
        st.revision += 1;
        let snapshot = st.snapshot(true);
        self.inner.release(st);
        snapshot
    }

    /// The two files of a pair are in step with the document `text`: brought
    /// back to it later (an undo), its paragraphs are the same ones again,
    /// with these translations.
    pub fn remember_pair(&self, text: &str) {
        let mut st = self.inner.lock();
        if st.doc.text() != text {
            return;
        }
        st.doc.remember_pair();
        st.in_step = st
            .doc
            .segments()
            .iter()
            .filter_map(|s| {
                let m = st.meta.get(&s.id)?;
                if m.translated_hash != Some(s.hash) || m.is_standin(s.hash) {
                    return None;
                }
                Some((s.id, (s.hash, m.translation.clone()?)))
            })
            .collect();
    }

    /// Whether paragraph `id`, gone from the document, read as `now` does
    /// when the pair was last in step.
    pub fn read_as(&self, id: SegmentId, now: SegmentId) -> bool {
        let st = self.inner.lock();
        let hash = st.doc.get(now).map(|s| s.hash);
        hash.is_some() && st.in_step.get(&id).map(|(hash, _)| *hash) == hash
    }

    /// Each translatable segment with text, in order: its id and its
    /// translation if up to date (`None` while one is pending).
    pub fn translations(&self) -> Vec<(SegmentId, Option<String>)> {
        Self::translations_of(&self.inner.lock())
    }

    /// The text and its [`Self::translations`], read at the same moment.
    pub fn text_and_translations(&self) -> (String, Vec<(SegmentId, Option<String>)>) {
        let st = self.inner.lock();
        (st.doc.text().to_owned(), Self::translations_of(&st))
    }

    /// Paragraphs still in the language of the translations since an early
    /// swap, whose translation is their own text until they are put into
    /// the edited language (their fill waits, failed, or is on its way). A
    /// save writes them as they are. Swapped back, they are no originals:
    /// their counterparts are translated afresh.
    pub fn standins(&self) -> HashSet<SegmentId> {
        let st = self.inner.lock();
        st.doc
            .segments()
            .iter()
            .filter(|s| st.meta.get(&s.id).is_some_and(|m| m.is_standin(s.hash)))
            .map(|s| s.id)
            .collect()
    }

    /// Whether the up-to-date translation of `id` is an exact original (a
    /// swap's, or a paired file's paragraph): text the user wrote.
    pub fn has_exact_translation(&self, id: SegmentId) -> bool {
        let st = self.inner.lock();
        let hash = st.doc.get(id).map(|s| s.hash);
        st.meta
            .get(&id)
            .is_some_and(|m| m.exact && hash.is_some() && m.translated_hash == hash)
    }

    fn translations_of(st: &State) -> Vec<(SegmentId, Option<String>)> {
        let text = st.doc.text();
        st.doc
            .segments()
            .iter()
            .filter(|s| s.kind().is_translatable() && !s.segment.content(text).trim().is_empty())
            .map(|s| {
                let current = st
                    .meta
                    .get(&s.id)
                    .filter(|m| m.translated_hash == Some(s.hash))
                    .and_then(|m| m.translation.clone());
                (s.id, current)
            })
            .collect()
    }

    /// New text from the editor (after debounce).
    pub fn update(&self, text: String) -> Snapshot {
        self.apply(self.inner.lock(), text, None)
    }

    /// [`Self::update`], only if the text is for `document` (see
    /// [`Snapshot::document`]): text the editor sent before another file
    /// was loaded or the languages were swapped is refused, not applied to
    /// the new document.
    pub fn update_in(&self, document: u64, text: String) -> Result<Snapshot, EngineError> {
        let st = self.locked_for(document)?;
        Ok(self.apply(st, text, None))
    }

    /// Change the mode (and pick up the latest text at the same time).
    pub fn set_mode(&self, mode: Mode, text: String) -> Snapshot {
        self.apply(self.inner.lock(), text, Some(mode))
    }

    /// [`Self::set_mode`] for `document` (see [`Self::update_in`]).
    pub fn set_mode_in(
        &self,
        document: u64,
        mode: Mode,
        text: String,
    ) -> Result<Snapshot, EngineError> {
        let st = self.locked_for(document)?;
        Ok(self.apply(st, text, Some(mode)))
    }

    /// The state, if `document` is still the current document.
    fn locked_for(&self, document: u64) -> Result<MutexGuard<'_, State>, EngineError> {
        let st = self.inner.lock();
        if st.document == document {
            Ok(st)
        } else {
            Err(EngineError::Stale)
        }
    }

    fn apply(&self, mut st: MutexGuard<'_, State>, text: String, mode: Option<Mode>) -> Snapshot {
        self.apply_locked(&mut st, text, mode);
        let snapshot = st.snapshot(false);
        self.inner.release(st);
        snapshot
    }

    /// The number of the current document (see [`Snapshot::document`]).
    pub fn document(&self) -> u64 {
        self.inner.lock().document
    }

    /// Re-segment, align, reconcile and schedule. No-op if nothing changed.
    pub(crate) fn apply_locked(&self, st: &mut State, text: String, mode: Option<Mode>) {
        let mode = mode.unwrap_or(st.doc.mode());
        if text == st.doc.text() && mode == st.doc.mode() {
            return;
        }
        // A new mode divides the whole text anew. Nothing was typed, so
        // nothing waits for the edit delay.
        let typed = mode == st.doc.mode();
        // A paragraph the editor put into the other language keeps its ID.
        let filled = std::mem::take(&mut st.filled);
        let before: Vec<Option<ContentHash>> = filled
            .iter()
            .map(|r| st.doc.get(r.id).map(|s| s.hash))
            .collect();
        let report = st.doc.apply_expecting(text, mode, &filled);
        // Still expected while the paragraph is untouched: the editor puts a
        // fill only over the text it was made for. Replaced, edited or gone,
        // it is expected no more.
        st.filled = filled
            .into_iter()
            .zip(before)
            .filter(|(r, before)| before.is_some() && st.doc.get(r.id).map(|s| s.hash) == *before)
            .map(|(r, _)| r)
            .collect();
        for id in &report.removed {
            st.cancel(*id);
            st.meta.remove(id);
            st.held.remove(id);
        }
        for id in &report.changed {
            if st.meta.get(id).is_some_and(|m| m.forced) {
                st.cancel(*id);
                if let Some(m) = st.meta.get_mut(id) {
                    m.forced = false;
                }
            }
        }
        // What the user just edited goes ahead of any backlog, once it has
        // stayed unchanged for the edit delay.
        let edited: HashSet<SegmentId> = report.added.into_iter().chain(report.changed).collect();
        let delay = st.settings.edit_delay;
        if typed && !delay.is_zero() && st.settings.auto_translate && !edited.is_empty() {
            let until = tokio::time::Instant::now() + delay;
            for id in &edited {
                st.held.insert(*id, until);
            }
            // One already in line would go as soon as a request slot is free.
            st.queue.retain(|id| !edited.contains(id));
            let inner = Arc::clone(&self.inner);
            self.inner.runtime.spawn(async move {
                tokio::time::sleep(delay).await;
                inner.release_held(false);
            });
        }
        if !typed {
            drop_other_mode(st);
        }
        self.inner.reconcile(st, &edited);
        self.inner.pump(st);
        st.revision += 1;
    }

    /// Layout and all segment states.
    pub fn snapshot(&self) -> Snapshot {
        let mut st = self.inner.lock();
        let snapshot = st.snapshot(true);
        self.inner.release(st);
        snapshot
    }

    pub fn text(&self) -> String {
        self.inner.lock().doc.text().to_owned()
    }

    pub fn mode(&self) -> Mode {
        self.inner.lock().doc.mode()
    }

    /// Which language is being edited.
    pub fn direction(&self) -> Direction {
        self.inner.lock().direction
    }

    /// Force a fresh translation of one segment (bypasses cache and pause).
    pub fn retranslate(&self, id: SegmentId) -> Result<(), EngineError> {
        let mut st = self.inner.lock();
        let seg = st.doc.get(id).ok_or(EngineError::UnknownSegment(id))?;
        if !seg.kind().is_translatable() {
            return Err(EngineError::NotTranslatable(id));
        }
        if seg.segment.content(st.doc.text()).trim().is_empty() {
            // Nothing to send (e.g. an empty heading); its translation is "".
            return Ok(());
        }
        self.force(&mut st, &[id], Priority::Urgent);
        self.inner.pump(&mut st);
        self.emit_touched(st);
        Ok(())
    }

    /// Force a fresh translation of every translatable segment.
    pub fn retranslate_all(&self) {
        let mut st = self.inner.lock();
        let ids: Vec<SegmentId> = st
            .doc
            .segments()
            .iter()
            .filter(|s| {
                s.kind().is_translatable() && !s.segment.content(st.doc.text()).trim().is_empty()
            })
            .map(|s| s.id)
            .collect();
        self.force(&mut st, &ids, Priority::Normal);
        self.inner.pump(&mut st);
        self.emit_touched(st);
    }

    /// Translate what is left: paragraphs without an up-to-date translation
    /// (failed, or waiting while translation is paused), stand-ins (left in
    /// the language of the translations by an early swap, see
    /// [`Self::standins`]) and, with `other_language`, any paragraph plainly
    /// written in that language. Those are translated the other way round
    /// and replaced in the editor. Work already queued or running goes on as
    /// it is. Returns how many paragraphs were taken up.
    pub fn continue_translation(&self, other_language: bool) -> usize {
        let mut st = self.inner.lock();
        // What waits out the edit delay goes now as well.
        st.held.clear();
        let mode = st.doc.mode();
        let target = st.direction.flipped();
        let text = st.doc.text();
        let (mut fills, mut rest) = (Vec::new(), Vec::new());
        for s in st.doc.segments() {
            let content = s.segment.content(text);
            if !s.kind().is_translatable()
                || content.trim().is_empty()
                || st.running.contains_key(&s.id)
                || st.queue.contains(&s.id)
            {
                continue;
            }
            let Some(m) = st.meta.get(&s.id) else {
                continue;
            };
            // Translated into the other language already, so written in the
            // edited one, however it reads (Chinese dense with English names
            // reads as English). A paragraph kept by an early swap has itself
            // as its translation.
            let translated_away = m.translated_hash == Some(s.hash)
                && m.translation
                    .as_deref()
                    .is_some_and(|t| moved_into(target, content, t, mode));
            // Plainly in the other language: Chinese dense with English
            // names reads as English, and putting it "into Chinese" would
            // make the Chinese its exact original.
            // Left by an early swap: put into the edited language whatever
            // side is edited (a pair, or back home).
            let standin = m.is_standin(s.hash);
            if standin
                || (other_language && !translated_away && plainly_written_in(target, content, mode))
            {
                fills.push((s.id, s.hash));
            } else if m.translated_hash != Some(s.hash) || m.status == SegmentStatus::Error {
                rest.push(s.id);
            }
        }
        for &(id, hash) in &fills {
            st.update(id, |m| {
                m.fill = Some(hash);
                m.forced = true;
                m.error = None;
            });
        }
        for &id in &rest {
            st.update(id, |m| {
                m.forced = true;
                m.error = None;
            });
        }
        self.inner.reconcile(&mut st, &HashSet::new());
        self.inner.pump(&mut st);
        self.emit_touched(st);
        fills.len() + rest.len()
    }

    /// Translate `ids` afresh. A stand-in is put into the edited language
    /// instead (its translation stays its own text).
    fn force(&self, st: &mut State, ids: &[SegmentId], priority: Priority) {
        for &id in ids {
            // Asked for now, so no edit delay.
            st.held.remove(&id);
            let hash = st.doc.get(id).map(|s| s.hash);
            st.cancel(id);
            st.update(id, |m| {
                m.forced = true;
                m.error = None;
                if let Some(hash) = hash.filter(|h| m.is_standin(*h)) {
                    m.fill = Some(hash);
                }
            });
        }
        st.enqueue_all(ids, priority);
    }

    /// Pause or resume automatic translation of changed segments. Pausing
    /// drops queued (not in-flight) automatic work; resuming enqueues it again.
    pub fn set_auto_translate(&self, on: bool) {
        let mut st = self.inner.lock();
        st.settings.auto_translate = on;
        if on {
            self.inner.reconcile(&mut st, &HashSet::new());
            self.inner.pump(&mut st);
        } else {
            let queued: Vec<SegmentId> = st.queue.iter().copied().collect();
            for id in queued {
                if st.meta.get(&id).is_some_and(|m| !m.forced) {
                    st.queue.retain(|q| *q != id);
                    st.set_status(id, SegmentStatus::Stale);
                }
            }
        }
        self.emit_touched(st);
    }

    /// How long an edited paragraph waits after its last change before it
    /// is translated. Zero translates at once.
    pub fn set_edit_delay(&self, delay: Duration) {
        let mut st = self.inner.lock();
        st.settings.edit_delay = delay;
        if delay.is_zero() {
            drop(st);
            self.inner.release_held(true);
        }
    }

    /// Translate the edited paragraphs still waiting out the edit delay now
    /// (before a swap, a Chinese PDF or a paired file's save, which need
    /// them). Returns how many there were.
    pub fn translate_held(&self) -> usize {
        self.inner.release_held(true)
    }

    pub fn set_concurrency(&self, n: usize) {
        let mut st = self.inner.lock();
        st.settings.concurrency = n.clamp(1, 32);
        self.inner.pump(&mut st);
        self.emit_touched(st);
    }

    /// Store `translation` as the translation of a paragraph whose content
    /// will be `source` (in the language being edited), under the current
    /// provider, direction and glossary. Used before applying an approved
    /// assistant revision: when the edit arrives, reconciling finds the
    /// approved translation in the cache instead of sending a request.
    pub fn offer_translation(&self, source: &str, translation: &str) {
        let translation = translation.trim();
        if source.trim().is_empty() || translation.is_empty() {
            return;
        }
        let mut st = self.inner.lock();
        let key = st.cache_key(
            ContentHash::of_content(source, st.doc.mode()),
            st.glossary_fp(source),
        );
        if let Err(e) = self.inner.cache.put(&key, translation) {
            st.notices.push(e.to_string());
        }
        self.inner.release(st);
    }

    /// Replace the translation of segment `id` in the open document without
    /// altering its source text, provided its current source hash matches
    /// `expected_hash_hex`. Updates both live engine state and the persistent
    /// cache, emits `segment-states`, and returns the previous translation for
    /// one-click revert.
    ///
    /// When `allow_exact` is `false`, refuses to overwrite an `exact` seed
    /// (which holds the author's original text after a language swap).
    pub fn apply_translation_patch(
        &self,
        id: SegmentId,
        expected_hash_hex: &str,
        new_translation: &str,
        allow_exact: bool,
    ) -> Result<Option<String>, EngineError> {
        let new_translation = new_translation.trim().to_owned();
        if new_translation.is_empty() {
            return Err(EngineError::NotTranslatable(id));
        }
        let mut st = self.inner.lock();
        let seg = st.doc.get(id).ok_or(EngineError::UnknownSegment(id))?;
        if !seg.kind().is_translatable() {
            return Err(EngineError::NotTranslatable(id));
        }
        if seg.hash.to_hex() != expected_hash_hex {
            return Err(EngineError::Stale);
        }
        let hash = seg.hash;
        if !allow_exact
            && st
                .meta
                .get(&id)
                .is_some_and(|m| m.exact && m.translated_hash == Some(hash))
        {
            return Err(EngineError::Stale);
        }
        let source = seg.segment.content(st.doc.text()).to_owned();
        let prev = st.meta.get(&id).and_then(|m| m.translation.clone());
        let glossary_fp = st.glossary_fp(&source);
        let key = st.cache_key(hash, glossary_fp);
        if let Err(e) = self.inner.cache.put(&key, &new_translation) {
            st.notices.push(e.to_string());
        }
        st.cancel(id);
        st.held.remove(&id);
        st.update(id, |m| {
            m.exact = false;
            m.placeholder = false;
            m.glossary_fp = glossary_fp;
            m.translation = Some(new_translation);
            m.translated_hash = Some(hash);
            m.translated_source = Some(source);
            m.status = SegmentStatus::Translated;
            m.partial = None;
            m.error = None;
            m.forced = false;
            m.single = false;
        });
        self.emit_touched(st);
        Ok(prev)
    }

    /// Replace a cached translation for an included project file's segment
    /// (`source`, translated in `direction`) without modifying the file on
    /// disk. Returns the previous cached translation for revert.
    pub fn apply_cached_patch(
        &self,
        direction: Direction,
        source: &str,
        new_translation: &str,
    ) -> Option<String> {
        let trimmed = new_translation.trim();
        if source.trim().is_empty() || trimmed.is_empty() {
            return None;
        }
        let mut st = self.inner.lock();
        let hash = ContentHash::of_content(source, st.doc.mode());
        let fp = st.glossary_fp_toward(direction, source);
        let key = st.cache_key_toward(direction, hash, fp);
        let prev = self.inner.cache.get(&key).ok().flatten();
        if let Err(e) = self.inner.cache.put(&key, trimmed) {
            st.notices.push(e.to_string());
        }
        self.inner.release(st);
        prev
    }

    /// Segments sent together in one request (1: one per request). Only
    /// fresh translations are combined.
    pub fn set_batch_size(&self, n: usize) {
        let mut st = self.inner.lock();
        st.settings.batch_size = n.clamp(1, crate::state::MAX_BATCH);
        self.inner.pump(&mut st);
        self.emit_touched(st);
    }

    pub fn set_doc_note(&self, note: Option<String>) {
        self.inner.lock().settings.doc_note = note.filter(|n| !n.trim().is_empty());
    }

    /// Current document note configured on this engine.
    pub fn doc_note(&self) -> Option<String> {
        self.inner.lock().settings.doc_note.clone()
    }

    /// Attach (or clear) the merged project LaTeX [`PreambleIndex`].
    /// Re-segments and reconciles the open document only if it is in LaTeX
    /// mode and the segmentation actually changes.
    pub fn set_preamble(&self, preamble: Option<PreambleIndex>) {
        let mut st = self.inner.lock();
        st.preamble = preamble;
        let dividing = st.dividing_preamble();
        if st.doc.preamble() == dividing.as_ref() {
            return;
        }
        st.doc.set_preamble(dividing);
        if st.doc.mode() == Mode::Latex && !st.doc.text().is_empty() {
            let text = st.doc.text().to_owned();
            let report = st.doc.apply(text, Mode::Latex);
            if !report.removed.is_empty()
                || !report.added.is_empty()
                || !report.changed.is_empty()
            {
                for id in &report.removed {
                    st.cancel(*id);
                    st.meta.remove(id);
                    st.held.remove(id);
                }
                self.inner.reconcile(&mut st, &HashSet::new());
                self.inner.pump(&mut st);
                st.revision += 1;
                self.emit_touched(st);
                return;
            }
        }
        self.inner.release(st);
    }

    /// Whether the documents loaded from now on have a file in the other
    /// language, matched to them paragraph by paragraph. The two are divided
    /// by `segment` as they are: macros of the project that make a paragraph
    /// something else on one side only would shift all after it, or make it
    /// look deleted. The preamble then only protects markup.
    pub fn set_paired(&self, paired: bool) {
        self.inner.lock().paired = paired;
    }

    /// The currently attached project LaTeX [`PreambleIndex`], if any.
    pub fn preamble(&self) -> Option<PreambleIndex> {
        self.inner.lock().preamble.clone()
    }

    /// Replace the glossary. Paragraphs whose relevant entries changed are
    /// translated again (from the cache if possible, respecting pause);
    /// everything else, and the user's own text from a swap, is kept.
    pub fn set_glossary(&self, entries: Vec<GlossaryEntry>) {
        // Index outside the lock: typing shouldn't wait for it.
        let glossary = Glossary::new(entries);
        let mut st = self.inner.lock();
        st.glossary = glossary;
        let text = st.doc.text();
        let current: Vec<(SegmentId, ContentHash, u64)> = st
            .doc
            .segments()
            .iter()
            .filter(|s| s.kind().is_translatable())
            .map(|s| (s.id, s.hash, st.glossary_fp(s.segment.content(text))))
            .collect();
        // A fill goes the other way round, matched with other entries.
        let fills: HashMap<SegmentId, u64> = st
            .doc
            .segments()
            .iter()
            .filter(|s| {
                st.running.contains_key(&s.id)
                    && st.meta.get(&s.id).is_some_and(|m| m.fill == Some(s.hash))
            })
            .map(|s| {
                let content = s.segment.content(text);
                (s.id, st.glossary_fp_toward(st.direction.flipped(), content))
            })
            .collect();
        for (id, hash, fp) in current {
            let sent = fills.get(&id).copied().unwrap_or(fp);
            if st.running.get(&id).is_some_and(|r| r.glossary_fp != sent) {
                st.cancel(id);
            }
            let outdated = st.meta.get(&id).is_some_and(|m| {
                m.translated_hash == Some(hash) && !m.exact && m.glossary_fp != fp
            });
            if outdated {
                st.update(id, |m| m.translated_hash = None);
            }
        }
        self.inner.reconcile(&mut st, &HashSet::new());
        self.inner.pump(&mut st);
        self.emit_touched(st);
    }

    /// Swap the translator. Queued and in-flight work is (re)done with it,
    /// failed segments are retried, and mock output is replaced when a real
    /// translator arrives. Other existing translations are kept.
    pub fn set_translator(&self, translator: Arc<dyn Translator>) {
        let mut st = self.inner.lock();
        let real = !translator.is_placeholder();
        st.translator = translator;
        // In-flight requests belong to the old provider: redo them.
        let running: Vec<SegmentId> = st.running.keys().copied().collect();
        for id in running {
            st.cancel(id);
        }
        // Failures may have come from the old provider or a missing key, and
        // mock output is only a stand-in once a real provider is chosen.
        let redo: Vec<SegmentId> = st
            .meta
            .iter()
            .filter(|(_, m)| m.error.is_some() || (real && m.placeholder))
            .map(|(id, _)| *id)
            .collect();
        for id in redo {
            st.update(id, |m| {
                m.error = None;
                // `placeholder` stays set until real output replaces it, so
                // the stand-in text is never sent as a basis for revision.
                if real && m.placeholder {
                    m.translated_hash = None;
                }
            });
        }
        st.rearm_failed_fills();
        self.inner.reconcile(&mut st, &HashSet::new());
        self.inner.pump(&mut st);
        self.emit_touched(st);
    }

    /// Try failed segments again (keys were added: their errors may have
    /// come from missing or rejected keys). Work in flight goes on.
    pub fn retry_failed(&self) {
        let mut st = self.inner.lock();
        let failed: Vec<SegmentId> = st
            .meta
            .iter()
            .filter(|(_, m)| m.error.is_some())
            .map(|(id, _)| *id)
            .collect();
        for id in failed {
            st.update(id, |m| m.error = None);
        }
        st.rearm_failed_fills();
        self.inner.reconcile(&mut st, &HashSet::new());
        self.inner.pump(&mut st);
        self.emit_touched(st);
    }

    pub fn settings(&self) -> EngineSettings {
        self.inner.lock().settings.clone()
    }

    pub fn usage(&self) -> SessionUsage {
        self.inner.lock().usage
    }

    /// Stop all work, for good: requests in flight are cancelled and
    /// nothing queued or held is sent (the window showing the document is
    /// gone).
    pub fn stop(&self) {
        let mut st = self.inner.lock();
        st.stopped = true;
        st.cancel_all();
        self.inner.release(st);
    }

    /// Number of queued plus in-flight jobs.
    pub fn pending(&self) -> usize {
        let st = self.inner.lock();
        st.queue.len() + st.running.len() + st.held.len()
    }

    pub(crate) fn emit_touched(&self, mut st: MutexGuard<'_, State>) {
        let states = st.take_touched();
        self.inner.release(st);
        if !states.is_empty() {
            self.inner.sink.segment_states(&states);
        }
    }
}
