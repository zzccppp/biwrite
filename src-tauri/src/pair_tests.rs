//! Pairing end to end through the app state: open a document with its
//! mirror, edit a paragraph, save, swap, edit the other side, save again.
//! Each save may change only the paragraphs that were edited.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use biwrite_core::{Direction, TextFile};
use biwrite_engine::{Engine, EngineSettings, MemoryCache, MockTranslator, NullSink};

use crate::pairing;
use crate::request_log::{LogSettings, NoSink, RequestLog};
use crate::secrets::{MemoryStore, SecretStore};
use crate::settings::{AppSettings, Paths};
use crate::state::{Doc, Document};

pub(crate) fn app_state(dir: &Path) -> Doc {
    app_state_with(dir, EngineSettings::default())
}

pub(crate) fn app_state_with(dir: &Path, settings: EngineSettings) -> Doc {
    let engine = Engine::new(
        Arc::new(MockTranslator::with_delay(
            Duration::from_millis(1),
            Duration::from_millis(3),
        )),
        Arc::new(MemoryCache::default()),
        Arc::new(NullSink),
        settings,
        tokio::runtime::Handle::current(),
    );
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::default());
    crate::state::test_doc(
        engine,
        Arc::new(MemoryCache::default()),
        AppSettings::default(),
        Paths::in_dir(dir),
        secrets,
        Arc::new(RequestLog::new(
            LogSettings::default(),
            None,
            Arc::new(NoSink),
        )),
        crate::skills::SkillStore::new(None, None),
        crate::latex_commands::LatexState::new(dir.join("t"), dir.join("u")),
    )
}

pub(crate) async fn settle(state: &Document) {
    for _ in 0..2000 {
        if state.engine.pending() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("translations did not finish");
}

fn read(path: &Path) -> TextFile {
    TextFile::decode(std::fs::read(path).unwrap()).unwrap()
}

/// The paragraphs (units) of `a` and `b` that differ.
fn changed_units(a: &str, b: &str) -> Vec<usize> {
    let ua = biwrite_core::pair::units(a, biwrite_core::Mode::Latex);
    let ub = biwrite_core::pair::units(b, biwrite_core::Mode::Latex);
    assert_eq!(ua.len(), ub.len(), "the number of paragraphs changed");
    ua.iter()
        .zip(&ub)
        .enumerate()
        .filter(|(_, (x, y))| a[x.content.clone()] != b[y.content.clone()])
        .map(|(i, _)| i)
        .collect()
}

pub(crate) const EN: &str = "\\section{Method}\\label{sec:method}\n\
Our method prepares tables for TabPFN \\cite{hollmann2025} in three steps.\n\n\
First, it profiles each column and records $k=5$ statistics per value.\n\n\
\\begin{equation}\n  s(v) = \\sum_i w_i f_i(v)\n\\end{equation}\n\n\
Second, it decides one action per record (Table~\\ref{tab:actions}).\n";

pub(crate) const ZH: &str = "\\section{方法}\\label{sec:method}\n\
我们的方法分三步为 TabPFN \\cite{hollmann2025} 准备表格。\n\n\
第一步，逐列画像，并为每个取值记录 $k=5$ 个统计量。\n\n\
\\begin{equation}\n  s(v) = \\sum_i w_i f_i(v)\n\\end{equation}\n\n\
第二步，为每条记录决定一个动作（表~\\ref{tab:actions}）。\n";

fn project(name: &str, en: &str, zh: &str) -> (PathBuf, PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("biwrite-pairs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sections_en")).unwrap();
    std::fs::create_dir_all(dir.join("sections_zh")).unwrap();
    let (a, b) = (
        dir.join("sections_en/method.tex"),
        dir.join("sections_zh/method.tex"),
    );
    std::fs::write(&a, en).unwrap();
    std::fs::write(&b, zh).unwrap();
    (dir, a, b)
}

/// Unpaired from either of its two files, a manual pair is forgotten.
#[tokio::test]
async fn a_manual_pair_is_forgotten_from_either_side() {
    let (dir, a, b) = project("forget-reverse", EN, ZH);
    let other = dir.join("translation.tex");
    std::fs::rename(b, &other).unwrap();
    let state = app_state(&dir);
    state
        .settings()
        .pairs
        .insert("else".into(), "another".into());
    let view = crate::commands::open_path(&state, a.clone()).await.unwrap();
    pairing::pair_with(
        &state,
        view.text,
        state.engine.document(),
        a.clone(),
        other.clone(),
    )
    .await
    .unwrap();
    pairing::swap(&state, EN.into(), false).unwrap();
    pairing::close_mirror(state.clone()).await.unwrap();
    for path in [other, a] {
        let view = crate::commands::open_path(&state, path).await.unwrap();
        assert!(
            view.pair.is_none(),
            "manual pairing restored after cancellation"
        );
    }
    assert_eq!(state.settings().pairs["else"], "another");
    std::fs::remove_dir_all(dir).unwrap();
}

/// The translation saved as a file of its own, under any name, is the pair
/// at once, takes later edits, and is found again when either is opened.
#[tokio::test]
async fn a_saved_translation_is_paired_from_then_on() {
    let (dir, en_path, zh_path) = project("save-translation", EN, ZH);
    let state = app_state(&dir);
    open_pair(&state, &en_path, &zh_path);
    pairing::close_mirror(state.clone()).await.unwrap();
    std::fs::remove_file(&zh_path).unwrap();
    let dest = dir.join("my translation.tex");
    let document = state.engine.document();
    let write = |text: &str, document, to: &Path| {
        let (state, text) = (state.clone(), text.to_owned());
        let (path, to) = (en_path.clone(), to.to_owned());
        async move { pairing::write_translation(&state, text, document, path, to).await }
    };
    assert!(write(EN, document, &en_path).await.is_err());
    assert_eq!(std::fs::read_to_string(&en_path).unwrap(), EN);
    let view = write(EN, document, &dest).await.unwrap();
    let pair = view.pair.unwrap();
    assert_eq!(
        (pair.name.as_str(), pair.dirty),
        ("my translation.tex", false)
    );
    assert_eq!(pair.paired, pair.units);
    assert_eq!(view.text, EN);
    let written = std::fs::read_to_string(&dest).unwrap();
    assert_eq!(changed_units(&written, ZH), Vec::<usize>::new());
    assert!(!state.is_dirty());

    // An edit reaches it with the next save.
    let edited = EN.replace("in three steps", "in three short steps");
    state.engine.update(edited.clone());
    settle(&state).await;
    let saved = write_document(&state, en_path.clone(), edited.clone(), None)
        .await
        .unwrap();
    assert!(saved.mirror.unwrap().written);
    let after = std::fs::read_to_string(&dest).unwrap();
    assert_eq!(changed_units(&written, &after).len(), 1);

    for path in [dest.clone(), en_path] {
        let view = crate::commands::open_path(&state, path).await.unwrap();
        assert!(view.pair.is_some(), "paired when opened again");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A paragraph not translated yet is in the saved translation as it is, and
/// its translation takes its place once there.
#[tokio::test]
async fn a_saved_translation_takes_what_was_still_missing() {
    let (dir, en_path, zh_path) = project("save-translation-early", EN, ZH);
    let state = app_state(&dir);
    open_pair(&state, &en_path, &zh_path);
    pairing::close_mirror(state.clone()).await.unwrap();
    std::fs::remove_file(&zh_path).unwrap();
    state.engine.set_auto_translate(false);
    let edited = EN.replace("in three steps", "in three short steps");
    state.engine.update(edited.clone());
    write_document(&state, en_path.clone(), edited.clone(), None)
        .await
        .unwrap();
    let document = state.engine.document();
    let view = pairing::write_translation(
        &state,
        edited.clone(),
        document,
        en_path.clone(),
        zh_path.clone(),
    )
    .await
    .unwrap();
    assert!(view.pair.unwrap().dirty, "it waits for one paragraph");
    let early = std::fs::read_to_string(&zh_path).unwrap();
    assert!(early.contains("in three short steps"), "{early}");
    state.engine.set_auto_translate(true);
    settle(&state).await;
    let done = pairing::write_mirror(state.clone(), false)
        .await
        .unwrap()
        .unwrap();
    assert!(done.written);
    let late = std::fs::read_to_string(&zh_path).unwrap();
    assert!(!late.contains("in three short steps"), "{late}");
    assert_eq!(changed_units(&early, &late).len(), 1);
    assert_eq!(std::fs::read_to_string(&en_path).unwrap(), edited);
    assert!(!state.is_dirty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// With nothing translated there is no file and no pair.
#[tokio::test]
async fn an_untranslated_document_has_no_translation_to_save() {
    let (dir, en_path, zh_path) = project("save-translation-none", EN, ZH);
    std::fs::remove_file(&zh_path).unwrap();
    let state = app_state(&dir);
    state.engine.set_auto_translate(false);
    pairing::open(&state, en_path.clone(), read(&en_path), None);
    let document = state.engine.document();
    let result =
        pairing::write_translation(&state, EN.into(), document, en_path, zh_path.clone()).await;
    assert!(result.is_err());
    assert!(!zh_path.exists());
    assert!(state.file().pair.is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Save As whose document note cannot be stored still moves the pair.
#[tokio::test]
async fn a_note_not_saved_does_not_stop_the_pair_from_moving() {
    let (dir, a, b) = project("note-failure", EN, ZH);
    let state = app_state(&dir);
    pairing::open(&state, a.clone(), read(&a), Some((b.clone(), read(&b))));
    state.set_doc_note("note".into()).unwrap();
    state.settings().keep_file = true;
    let new = dir.join("draft.tex");
    let dest = dir.join("draft_zh.tex");
    let saved = crate::commands::write_document(&state, new.clone(), EN.into(), Some(dest.clone()))
        .await
        .unwrap();
    assert!(saved.note_save_failed);
    assert!(saved.mirror.unwrap().written);
    assert_eq!(state.file().pair.as_ref().unwrap().path, dest);
    crate::commands::write_document(&state, new, EN.into(), None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(a).unwrap(), EN.as_bytes());
    assert_eq!(std::fs::read(b).unwrap(), ZH.as_bytes());
    std::fs::remove_dir_all(dir).unwrap();
}

/// Save As beside an unrelated file of the paired file's usual name: the
/// pair is found again when the new file is opened.
#[tokio::test]
async fn a_pair_saved_under_a_numbered_name_is_found_again() {
    let (dir, a, b) = project("numbered", EN, ZH);
    let state = app_state(&dir);
    pairing::open(&state, a.clone(), read(&a), Some((b.clone(), read(&b))));
    let new = dir.join("draft.tex");
    let unrelated = dir.join("draft_zh.tex");
    std::fs::write(&unrelated, "unrelated").unwrap();
    let dest = pairing::mirror_path_for(&a, &new, &b);
    crate::commands::write_document(&state, new.clone(), EN.into(), Some(dest.clone()))
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(unrelated).unwrap(), "unrelated");
    let reopened = pairing::mirror_path(&state, &new).unwrap();
    assert_eq!(
        reopened.canonicalize().unwrap(),
        dest.canonicalize().unwrap()
    );
    std::fs::remove_dir_all(dir).unwrap();
}

async fn round_trip(dir: &Path, en_path: &Path, zh_path: &Path) {
    let state = app_state(dir);
    let en = std::fs::read_to_string(en_path).unwrap();
    let zh = std::fs::read_to_string(zh_path).unwrap();

    // Opening finds the mirror by its folder and takes its paragraphs.
    let mirror = pairing::counterpart(en_path).expect("a counterpart");
    assert_eq!(mirror, zh_path);
    pairing::open(
        &state,
        en_path.to_path_buf(),
        read(en_path),
        Some((mirror, read(zh_path))),
    );
    settle(&state).await;
    let units = state.engine.translations();
    let paired = state.file().pair.as_ref().unwrap().links.len();
    assert!(
        paired * 10 >= units.len() * 9,
        "{paired} of {}",
        units.len()
    );

    // Nothing edited: saving leaves the mirror byte for byte.
    let saved = pairing::save_mirror(&state).await.unwrap().unwrap();
    assert!(!saved.written, "an unchanged pair rewrote the mirror");
    assert_eq!(std::fs::read_to_string(zh_path).unwrap(), zh);

    // Edit the second English paragraph: only its Chinese changes.
    let ua = biwrite_core::pair::units(&en, biwrite_core::Mode::Latex);
    let second = &en[ua[2].content.clone()];
    let edited = en.replacen(second, &format!("{second} Edited."), 1);
    state.engine.update(edited.clone());
    settle(&state).await;
    // Saving the document writes the mirror after it.
    let saved =
        crate::commands::write_document(&state, en_path.to_path_buf(), edited.clone(), None)
            .await
            .unwrap()
            .mirror
            .unwrap();
    assert!(saved.written && saved.changed == 1, "{saved:?}");
    let zh_after = std::fs::read_to_string(zh_path).unwrap();
    let links = state.file().pair.as_ref().unwrap().links.clone();
    let id = state.engine.translations()[2].0;
    let unit = links[&id];
    assert_eq!(changed_units(&zh, &zh_after), vec![unit]);

    // Swap: edit the Chinese, and only the linked English paragraph changes.
    let view = pairing::swap(&state, edited.clone(), false).unwrap();
    assert_eq!(view.text, zh_after);
    assert_eq!(state.engine.direction(), Direction::ZhEn);
    settle(&state).await;
    let uz = biwrite_core::pair::units(&zh_after, biwrite_core::Mode::Latex);
    let first = &zh_after[uz[1].content.clone()];
    let zh_edited = zh_after.replacen(first, &format!("{first}（改）"), 1);
    state.engine.update(zh_edited.clone());
    settle(&state).await;
    let saved = crate::commands::write_document(&state, zh_path.to_path_buf(), zh_edited, None)
        .await
        .unwrap()
        .mirror
        .unwrap();
    assert!(saved.written && saved.changed == 1, "{saved:?}");
    let en_after = std::fs::read_to_string(en_path).unwrap();
    assert_eq!(changed_units(&edited, &en_after).len(), 1);
}

/// With a translation delay, saving a pair sends the edited paragraph at
/// once instead of after the delay, and the mirror is written as soon as
/// its translation is in.
#[tokio::test]
async fn saving_a_pair_does_not_wait_for_the_translation_delay() {
    let (dir, en_path, zh_path) = project("delay", EN, ZH);
    let state = app_state_with(
        &dir,
        EngineSettings {
            edit_delay: Duration::from_secs(600),
            ..EngineSettings::default()
        },
    );
    pairing::open(
        &state,
        en_path.clone(),
        read(&en_path),
        Some((zh_path.clone(), read(&zh_path))),
    );
    settle(&state).await;
    let units = biwrite_core::pair::units(EN, biwrite_core::Mode::Latex);
    let second = &EN[units[2].content.clone()];
    let edited = EN.replacen(second, &format!("{second} Edited."), 1);
    state.engine.update(edited.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(state.engine.pending(), 1, "the edit waits out the delay");

    let first = crate::commands::write_document(&state, en_path.clone(), edited, None)
        .await
        .unwrap()
        .mirror
        .unwrap();
    assert_eq!(first.pending, 1, "{first:?}");
    // The save sent it, so this takes milliseconds instead of the delay.
    settle(&state).await;
    let saved = pairing::save_mirror(&state).await.unwrap().unwrap();
    assert!(saved.written && saved.changed == 1, "{saved:?}");
    let zh_after = std::fs::read_to_string(&zh_path).unwrap();
    assert_eq!(changed_units(ZH, &zh_after).len(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The translated PDF and an export are made from the translations, so an
/// edit waiting out the delay is sent when they are asked for.
#[tokio::test]
async fn the_translated_tex_sends_what_waits() {
    let (dir, en_path, _) = project("delay-tex", EN, ZH);
    std::fs::remove_dir_all(dir.join("sections_zh")).unwrap();
    let state = app_state_with(
        &dir,
        EngineSettings {
            edit_delay: Duration::from_secs(600),
            ..EngineSettings::default()
        },
    );
    pairing::open(&state, en_path.clone(), read(&en_path), None);
    settle(&state).await;
    let edited = EN.replacen("three steps.", "three short steps.", 1);
    state.engine.update(edited.clone());
    assert_eq!(state.engine.pending(), 1);
    let document = state.engine.document();
    crate::latex_commands::translation_tex(&state, edited.clone(), document, true).unwrap();
    settle(&state).await;
    let (_, body, _) =
        crate::latex_commands::translation_tex(&state, edited, document, true).unwrap();
    // The mock translation reverses the text.
    assert!(body.contains(".spets trohs eerht"), "{body}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Saving while the other language is edited (no pair) composes the file
/// from the translations, so it sends what waits out the delay: saving
/// again a moment later works instead of failing until the delay is over.
#[tokio::test]
async fn saving_the_other_language_sends_what_waits() {
    let (dir, en_path, _) = project("delay-save", EN, ZH);
    let state = app_state_with(
        &dir,
        EngineSettings {
            edit_delay: Duration::from_secs(600),
            ..EngineSettings::default()
        },
    );
    pairing::open(&state, en_path.clone(), read(&en_path), None);
    settle(&state).await;
    let swapped = crate::commands::swap(&state, EN.to_owned(), false).unwrap();
    assert!(!state.editing_own_language());
    settle(&state).await;
    let edited = format!("{}\n\n刚刚写下的一段。\n", swapped.text.trim_end());
    state.engine.update(edited.clone());
    assert_eq!(state.engine.pending(), 1, "the edit waits out the delay");
    assert!(crate::commands::home_text(&state, edited.clone()).is_err());
    settle(&state).await;
    assert!(crate::commands::home_text(&state, edited).is_ok());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Everything deleted, then brought back: both files stay as they were.
#[tokio::test]
async fn an_undone_deletion_leaves_both_files_as_they_were() {
    for (en, zh) in [("We measure time.\r\n", "我们测量时间。\r\n"), (EN, ZH)] {
        let (dir, a, b) = project("undo-all", en, zh);
        let state = app_state(&dir);
        pairing::open(&state, a.clone(), read(&a), Some((b.clone(), read(&b))));
        let original = state.engine.text();
        state.engine.update(String::new());
        state.engine.update(original.clone());
        settle(&state).await;
        crate::commands::write_document(&state, a.clone(), original, None)
            .await
            .unwrap();
        assert_eq!(std::fs::read(a).unwrap(), en.as_bytes());
        assert_eq!(std::fs::read(b).unwrap(), zh.as_bytes());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn a_pair_saves_only_edited_paragraphs_both_ways() {
    let (dir, en, zh) = project("sample", EN, ZH);
    round_trip(&dir, &en, &zh).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The same on a real paper: `BIWRITE_PAIR_PROJECT` names a folder with
/// `sections_en/` and `sections_zh/` (a copy: the test writes into it).
#[tokio::test]
#[ignore = "needs BIWRITE_PAIR_PROJECT"]
async fn a_real_paper_pair_saves_only_edited_paragraphs() {
    let root = PathBuf::from(std::env::var("BIWRITE_PAIR_PROJECT").unwrap());
    let mut sections: Vec<String> = std::fs::read_dir(root.join("sections_en"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tex") && root.join("sections_zh").join(n).is_file())
        .collect();
    sections.sort();
    for name in sections {
        let en = std::fs::read_to_string(root.join("sections_en").join(&name)).unwrap();
        let zh = std::fs::read_to_string(root.join("sections_zh").join(&name)).unwrap();
        if biwrite_core::pair::units(&en, biwrite_core::Mode::Latex).len() < 3 {
            continue;
        }
        eprintln!("{name}");
        let (dir, a, b) = project(&name.replace(".tex", ""), &en, &zh);
        round_trip(&dir, &a, &b).await;
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A copy in the same language (a translation just started with
/// `cp paper.tex paper_zh.tex`) is not taken for the translation, so saving
/// never writes into the original.
#[tokio::test]
async fn a_copy_in_the_same_language_is_not_paired() {
    for (name, text) in [("same-en", EN), ("same-zh", ZH)] {
        let dir = std::env::temp_dir().join(format!("biwrite-pairs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (original, copy) = (dir.join("paper.tex"), dir.join("paper_zh.tex"));
        std::fs::write(&original, text).unwrap();
        std::fs::write(&copy, text).unwrap();
        let state = app_state(&dir);
        let mirror = pairing::counterpart(&copy).expect("found by name");
        assert_eq!(mirror, original);
        pairing::open(
            &state,
            copy.clone(),
            read(&copy),
            Some((mirror, read(&original))),
        );
        assert!(state.file().pair.is_none(), "{name}: paired with itself");
        settle(&state).await;
        assert!(pairing::save_mirror(&state).await.unwrap().is_none());
        assert_eq!(std::fs::read_to_string(&original).unwrap(), text);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Swapping a pair with unsaved edits: they now live in the side swapped
/// away from, and stay unsaved (closing asks) until a save writes them.
#[tokio::test]
async fn swapping_a_pair_keeps_its_unsaved_edits_unsaved() {
    let (dir, en_path, zh_path) = project("unsaved", EN, ZH);
    let state = app_state(&dir);
    pairing::open(
        &state,
        en_path.clone(),
        read(&en_path),
        Some((zh_path.clone(), read(&zh_path))),
    );
    settle(&state).await;
    // Only the equation changes: no translation changes with it.
    let edited = EN.replace("w_i f_i(v)", "w_i g_i(v)");
    state.engine.update(edited.clone());
    state.file().dirty = true; // as the editor reports it
    settle(&state).await;
    let view = pairing::swap(&state, edited.clone(), false).unwrap();
    assert!(view.dirty, "the English edit is not on disk");
    // The editor now holds the untouched Chinese file and reports it clean.
    state.file().dirty = false;
    assert!(state.is_dirty() && state.needs_close_confirmation());
    assert!(state.file().window_title().starts_with('•'));

    // Saving writes both, and everything is clean.
    crate::commands::write_document(&state, zh_path.clone(), view.text.clone(), None)
        .await
        .unwrap();
    assert!(!state.is_dirty());
    assert_eq!(std::fs::read_to_string(&en_path).unwrap(), edited);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Chinese dense with English names (under half Chinese by share) still
/// pairs with its English, either file opened.
#[tokio::test]
async fn chinese_dense_with_english_names_still_pairs() {
    let en = "\\section{Setup}\n\
We train with AdamW, a learning rate of 1e-4 and a weight decay of 0.01.\n\n\
We build on PyTorch Lightning 2.4 and HuggingFace Transformers 4.46.\n";
    let zh = "\\section{Setup}\n\
使用 AdamW optimizer，learning rate 为 1e-4，weight decay 为 0.01。\n\n\
基于 PyTorch Lightning 2.4 和 HuggingFace Transformers 4.46 实现。\n";
    assert_ne!(
        biwrite_core::lang::written_in(zh, biwrite_core::Mode::Latex),
        Some(Direction::ZhEn),
        "reads as English on its own"
    );
    let (dir, en_path, zh_path) = project("dense", en, zh);
    for (open, mirror, direction) in [
        (&en_path, &zh_path, Direction::EnZh),
        (&zh_path, &en_path, Direction::ZhEn),
    ] {
        let state = app_state(&dir);
        pairing::open(
            &state,
            open.clone(),
            read(open),
            Some((mirror.clone(), read(mirror))),
        );
        assert!(
            state.file().pair.is_some(),
            "{} did not pair",
            open.display()
        );
        assert_eq!(state.engine.direction(), direction);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

// ── Phase 2 of the review fixes: saving a pair ──────────────────────────

use tauri::Manager;

use crate::commands::write_document;
use crate::pairing::MirrorProblem;

/// The app around [`app_state`], so commands can be called.
fn app(dir: &Path) -> tauri::App<tauri::test::MockRuntime> {
    let app = tauri::test::mock_app();
    app.manage(app_state(dir));
    app
}

fn open_pair(state: &Document, en_path: &Path, zh_path: &Path) {
    pairing::open(
        state,
        en_path.to_path_buf(),
        read(en_path),
        Some((zh_path.to_path_buf(), read(zh_path))),
    );
    assert!(state.file().pair.is_some());
}

/// Changes made to the paired file elsewhere are never overwritten.
#[tokio::test]
async fn the_paired_file_is_not_overwritten_after_changes_on_disk() {
    let (dir, en_path, zh_path) = project("disk", EN, ZH);
    let state = app_state(&dir);
    open_pair(&state, &en_path, &zh_path);
    settle(&state).await;
    // A sentence of the Chinese is fixed in another editor.
    let fixed = ZH.replace("准备表格", "整理表格");
    std::fs::write(&zh_path, &fixed).unwrap();
    let edited = EN.replace("in three steps", "in three short steps");
    state.engine.update(edited.clone());
    settle(&state).await;
    let saved = write_document(&state, en_path.clone(), edited.clone(), None)
        .await
        .unwrap();
    let mirror = saved.mirror.unwrap();
    assert!(!mirror.written);
    assert_eq!(mirror.problem, Some(MirrorProblem::ChangedOnDisk));
    assert_eq!(std::fs::read_to_string(&zh_path).unwrap(), fixed);
    assert_eq!(std::fs::read_to_string(&en_path).unwrap(), edited);
    assert!(state.is_dirty(), "the paired file is behind");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A paired file waiting for translations follows the saved document, not
/// edits made after the save.
#[tokio::test]
async fn a_waiting_paired_file_follows_the_saved_text() {
    let (dir, en_path, zh_path) = project("waiting", EN, ZH);
    let app = app(&dir);
    let state = app.state::<Doc>().inner().clone();
    open_pair(&state, &en_path, &zh_path);
    settle(&state).await;
    // Save while the edited paragraph's translation is still to come.
    state.engine.set_auto_translate(false);
    let edited = EN.replace("in three steps", "in three short steps");
    state.engine.update(edited.clone());
    let saved = write_document(&state, en_path.clone(), edited.clone(), None)
        .await
        .unwrap();
    assert_eq!(saved.mirror.unwrap().pending, 1);
    assert!(state.is_dirty());
    // Then, unsaved, the last paragraph is deleted, and the translation arrives.
    let last = "Second, it decides one action per record (Table~\\ref{tab:actions}).\n";
    let later = edited.replace(last, "");
    state.engine.update(later.clone());
    state.engine.set_auto_translate(true);
    settle(&state).await;
    let done = pairing::write_mirror(state.clone(), false)
        .await
        .unwrap()
        .unwrap();
    assert!(!done.written, "not with edits that aren't saved");
    assert_eq!(std::fs::read_to_string(&zh_path).unwrap(), ZH);
    assert!(state.is_dirty());
    // The next save writes both.
    let saved = write_document(&state, en_path.clone(), later.clone(), None)
        .await
        .unwrap();
    assert!(saved.mirror.unwrap().written);
    let zh_now = std::fs::read_to_string(&zh_path).unwrap();
    assert!(!zh_now.contains("第二步"), "{zh_now}");
    assert!(
        !zh_now.contains("准备表格"),
        "the edited paragraph changed: {zh_now}"
    );
    assert!(!state.is_dirty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A new paragraph right under a heading becomes a paragraph of its own in
/// the paired file, and later saves still change the right paragraphs.
#[tokio::test]
async fn a_new_paragraph_under_a_heading_stays_its_own() {
    let (dir, en_path, zh_path) = project("insert", EN, ZH);
    let state = app_state(&dir);
    open_pair(&state, &en_path, &zh_path);
    settle(&state).await;
    let heading = "\\section{Method}\\label{sec:method}\n";
    let added = EN.replace(heading, &format!("{heading}A new opening paragraph.\n\n"));
    state.engine.update(added.clone());
    settle(&state).await;
    let saved = write_document(&state, en_path.clone(), added.clone(), None)
        .await
        .unwrap();
    assert!(saved.mirror.unwrap().written);
    let zh_after = std::fs::read_to_string(&zh_path).unwrap();
    let mode = biwrite_core::Mode::Latex;
    let (before, after) = (
        biwrite_core::pair::units(ZH, mode),
        biwrite_core::pair::units(&zh_after, mode),
    );
    assert_eq!(after.len(), before.len() + 1, "{zh_after}");
    assert_eq!(
        &zh_after[after[2].content.clone()],
        &ZH[before[1].content.clone()]
    );

    // Editing the paragraph after it changes that one, not a neighbour.
    let edited = added.replace("in three steps", "in three short steps");
    state.engine.update(edited.clone());
    settle(&state).await;
    write_document(&state, en_path.clone(), edited, None)
        .await
        .unwrap();
    let zh_again = std::fs::read_to_string(&zh_path).unwrap();
    assert_eq!(changed_units(&zh_after, &zh_again), vec![2]);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A new heading has no place of its own in the paired file: it is left
/// out and reported, not written as a paragraph.
#[tokio::test]
async fn new_headings_are_left_out_of_the_paired_file() {
    let (dir, en_path, zh_path) = project("heading", EN, ZH);
    let state = app_state(&dir);
    open_pair(&state, &en_path, &zh_path);
    settle(&state).await;
    let last = "Second, it decides one action per record (Table~\\ref{tab:actions}).\n";
    let added = EN.replace(last, &format!("{last}\n\\subsection{{Details}}\n"));
    state.engine.update(added.clone());
    settle(&state).await;
    let saved = write_document(&state, en_path.clone(), added, None)
        .await
        .unwrap();
    let mirror = saved.mirror.unwrap();
    assert_eq!(mirror.left_out, 1);
    assert_eq!(std::fs::read_to_string(&zh_path).unwrap(), ZH);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// While the other language is edited the text mode stays: divided anew,
/// the text would no longer lead back to the file.
#[tokio::test]
async fn the_mode_stays_while_the_other_language_is_edited() {
    let (dir, _, _) = project("swap-mode", EN, ZH);
    let path = dir.join("text.txt");
    let text = "~~~\nWe measure the response time.\n~~~\n";
    std::fs::write(&path, text).unwrap();
    let state = app_state(&dir);
    pairing::open(&state, path.clone(), read(&path), None);
    settle(&state).await;
    let view = crate::commands::swap(&state, text.into(), false).unwrap();
    assert_ne!(view.text, text);
    let _ = crate::commands::set_mode(
        state.clone(),
        biwrite_core::Mode::Markdown,
        view.text.clone(),
        state.engine.document(),
    )
    .await;
    state
        .sync_text(state.engine.document(), &view.text)
        .unwrap();
    let own = crate::commands::home_text(&state, view.text).unwrap();
    write_document(&state, path.clone(), own, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), text.as_bytes());
    std::fs::remove_dir_all(dir).unwrap();
}

/// A pair keeps its mode, and its own translations can't be retranslated.
#[tokio::test]
async fn a_pair_keeps_its_mode_and_its_own_translations() {
    let (dir, en_path, zh_path) = project("guards", EN, ZH);
    let app = app(&dir);
    let state = app.state::<Doc>().inner().clone();
    open_pair(&state, &en_path, &zh_path);
    settle(&state).await;
    let document = state.engine.document();
    let mode = biwrite_core::Mode::Markdown;
    assert!(
        crate::commands::set_mode(state.clone(), mode, EN.into(), document)
            .await
            .is_err()
    );
    assert_eq!(state.engine.mode(), biwrite_core::Mode::Latex);
    assert!(
        crate::commands::retranslate_all(state.clone())
            .await
            .is_err()
    );
    let id = state.engine.translations()[1].0;
    assert!(state.engine.has_exact_translation(id));
    assert!(
        crate::commands::retranslate_segment(state.clone(), id.0)
            .await
            .is_err()
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A folder linked to its counterpart is the same file, not a pair.
#[cfg(unix)]
#[test]
fn a_file_is_never_its_own_counterpart() {
    let dir = std::env::temp_dir().join(format!("biwrite-pairs-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("en")).unwrap();
    std::os::unix::fs::symlink(dir.join("en"), dir.join("zh")).unwrap();
    std::fs::write(dir.join("en/x.tex"), EN).unwrap();
    assert_eq!(pairing::counterpart(&dir.join("en/x.tex")), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Swapping makes the paired file the edited one, saved as such: not over
/// changes made to it elsewhere.
#[tokio::test]
async fn swapping_refuses_a_paired_file_changed_on_disk() {
    let (dir, en_path, zh_path) = project("swapdisk", EN, ZH);
    let state = app_state(&dir);
    open_pair(&state, &en_path, &zh_path);
    settle(&state).await;
    std::fs::write(&zh_path, ZH.replace("准备表格", "整理表格")).unwrap();
    let Err(err) = pairing::swap(&state, EN.into(), false) else {
        panic!("swapped onto a file changed elsewhere");
    };
    assert!(err.to_string().contains("changed on disk"), "{err}");
    assert_eq!(state.engine.direction(), Direction::EnZh);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A new paragraph with no paragraph before it goes before the next one,
/// outside a list the file starts with, never into it.
#[tokio::test]
async fn a_new_first_paragraph_stays_out_of_a_leading_list() {
    let en = "\\begin{itemize}\n\\item One item about TabPFN.\n\\end{itemize}\n\n\
              First paragraph with $k=5$ values.\n\nSecond paragraph at 0.86.\n";
    let zh = "\\begin{itemize}\n\\item 关于 TabPFN 的一项。\n\\end{itemize}\n\n\
              第一段，取 $k=5$ 个值。\n\n第二段，0.86。\n";
    let (dir, en_path, zh_path) = project("leading", en, zh);
    let state = app_state(&dir);
    open_pair(&state, &en_path, &zh_path);
    settle(&state).await;
    let added = en.replace(
        "\\end{itemize}\n\n",
        "\\end{itemize}\n\nA new paragraph.\n\n",
    );
    state.engine.update(added.clone());
    settle(&state).await;
    let saved = write_document(&state, en_path.clone(), added, None)
        .await
        .unwrap()
        .mirror
        .unwrap();
    assert!(saved.written, "{saved:?}");
    let zh_after = std::fs::read_to_string(&zh_path).unwrap();
    let (list_end, first) = (
        zh_after.find("\\end{itemize}").unwrap(),
        zh_after.find("第一段").unwrap(),
    );
    let new = zh_after
        .find(".hpargarap wen A")
        .expect("the new paragraph (the mock reverses)");
    assert!(list_end < new && new < first, "{zh_after}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A body wrapped in an environment (`CJK*`, `multicols`) takes new
/// paragraphs inside it, next to their neighbour: never refused for good.
#[tokio::test]
async fn a_wrapped_body_still_takes_new_paragraphs() {
    let en = "\\section{Intro}\nFirst paragraph with $k=5$.\n\nSecond paragraph at 0.86.\n";
    let zh = "\\begin{CJK*}{UTF8}{gbsn}\n\\section{引言}\n第一段，$k=5$。\n\n第二段，0.86。\n\\end{CJK*}\n";
    let (dir, en_path, zh_path) = project("wrapped", en, zh);
    let state = app_state(&dir);
    open_pair(&state, &en_path, &zh_path);
    settle(&state).await;
    let added = en.replace("$k=5$.\n\n", "$k=5$.\n\nA new paragraph.\n\n");
    state.engine.update(added.clone());
    settle(&state).await;
    let mirror = write_document(&state, en_path.clone(), added, None)
        .await
        .unwrap()
        .mirror
        .unwrap();
    assert!(mirror.written && mirror.problem.is_none(), "{mirror:?}");
    let zh_after = std::fs::read_to_string(&zh_path).unwrap();
    let (first, new, second, end) = (
        zh_after.find("第一段").unwrap(),
        zh_after.find(".hpargarap wen A").unwrap(),
        zh_after.find("第二段").unwrap(),
        zh_after.find("\\end{CJK*}").unwrap(),
    );
    assert!(first < new && new < second && second < end, "{zh_after}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A new paragraph after a list, with no paragraph of its own next to it,
/// is left out: never put before the list or into it.
#[tokio::test]
async fn a_new_paragraph_after_a_list_is_left_out() {
    let en = "First paragraph about TabPFN.\n\n\\begin{itemize}\n\\item One item at 0.86.\n\\end{itemize}\n";
    let zh = "关于 TabPFN 的第一段。\n\n\\begin{itemize}\n\\item 一项，0.86。\n\\end{itemize}\n";
    let (dir, en_path, zh_path) = project("afterlist", en, zh);
    let state = app_state(&dir);
    open_pair(&state, &en_path, &zh_path);
    settle(&state).await;
    let added = format!("{en}\nA closing paragraph.\n");
    state.engine.update(added.clone());
    settle(&state).await;
    let mirror = write_document(&state, en_path.clone(), added, None)
        .await
        .unwrap()
        .mirror
        .unwrap();
    assert_eq!(mirror.left_out, 1, "{mirror:?}");
    assert_eq!(std::fs::read_to_string(&zh_path).unwrap(), zh);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// When Save As can't write the paired file, the next save creates it
/// under the new name; the old one stays untouched.
#[tokio::test]
async fn a_paired_file_that_failed_to_save_as_is_created_later() {
    let (dir, en_path, zh_path) = project("saveasfail", EN, ZH);
    let state = app_state(&dir);
    open_pair(&state, &en_path, &zh_path);
    settle(&state).await;
    let dest = dir.join("missing/method_zh.tex");
    assert!(pairing::save_mirror_as(&state, dest.clone()).await.is_err());
    assert!(
        state.is_dirty(),
        "the new paired file is still to be written"
    );
    std::fs::create_dir_all(dir.join("missing")).unwrap();
    let mirror = pairing::save_mirror(&state).await.unwrap().unwrap();
    assert!(mirror.written, "{mirror:?}");
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), ZH);
    assert_eq!(std::fs::read_to_string(&zh_path).unwrap(), ZH);
    assert!(!state.is_dirty());
    std::fs::remove_dir_all(&dir).unwrap();
}

const SNIPPET_EN: &str =
    "\\begin{snippet}\nKeep the prompt short and ask for one action.\n\\end{snippet}\n\n";
const SNIPPET_ZH: &str = "\\begin{snippet}\n提示词保持简短，只要求一个动作。\n\\end{snippet}\n\n";

/// A pair whose project defines an environment of verbatim text, which the
/// file alone does not show.
fn project_with_macros(name: &str) -> (PathBuf, PathBuf, PathBuf, String, String) {
    let at = "\\begin{equation}";
    let en = EN.replace(at, &format!("{SNIPPET_EN}{at}"));
    let zh = ZH.replace(at, &format!("{SNIPPET_ZH}{at}"));
    let (dir, en_path, zh_path) = project(name, &en, &zh);
    std::fs::write(
        dir.join("main.tex"),
        "\\documentclass{article}\n\\newenvironment{snippet}{\\begin{verbatim}}{\\end{verbatim}}\n\
         \\begin{document}\n\\input{sections_en/method}\n\\end{document}\n",
    )
    .unwrap();
    (dir, en_path, zh_path, en, zh)
}

/// Save an edit of the first paragraph: only that one changes in the paired
/// file.
async fn edit_and_check(state: &Doc, en_path: &Path, zh_path: &Path, en: &str, zh: &str) {
    settle(state).await;
    let edited = en.replace("in three steps", "in three short steps");
    state.engine.update(edited.clone());
    settle(state).await;
    let saved = write_document(state, en_path.to_path_buf(), edited, None)
        .await
        .unwrap();
    assert!(saved.mirror.unwrap().written);
    let now = std::fs::read_to_string(zh_path).unwrap();
    assert!(now.contains(SNIPPET_ZH), "a paragraph is gone: {now}");
    assert_eq!(changed_units(zh, &now), [1], "{now}");
}

/// The project's macros, read after a pair was opened, never make its
/// paragraphs look deleted.
#[tokio::test]
async fn project_macros_never_delete_paired_paragraphs() {
    let (dir, en_path, zh_path, en, zh) = project_with_macros("macros");
    let app = app(&dir);
    let state = app.state::<Doc>().inner().clone();
    open_pair(&state, &en_path, &zh_path);
    settle(&state).await;
    let view = crate::latex_commands::latex_project(state.clone())
        .await
        .unwrap();
    assert!(view.is_some(), "the project is found");
    edit_and_check(&state, &en_path, &zh_path, &en, &zh).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A document already using its project's macros takes its paired file's
/// paragraphs in their places.
#[tokio::test]
async fn pairing_a_document_with_project_macros_keeps_paragraphs_in_place() {
    let (dir, en_path, zh_path, en, zh) = project_with_macros("macros-later");
    let state = app_state(&dir);
    pairing::open(&state, en_path.clone(), read(&en_path), None);
    settle(&state).await;
    let document = state.engine.snapshot().document;
    pairing::pair_with(
        &state,
        en.clone(),
        document,
        en_path.clone(),
        zh_path.clone(),
    )
    .await
    .unwrap();
    edit_and_check(&state, &en_path, &zh_path, &en, &zh).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What a save answers names the pair as it is now: moved by a Save As, with
/// the paragraphs added since it was opened.
#[tokio::test]
async fn a_save_reports_the_pair_as_it_is_now() {
    let (dir, en, zh) = project("report", EN, ZH);
    let state = app_state(&dir);
    open_pair(&state, &en, &zh);
    settle(&state).await;
    let opened = state.file().pair.as_ref().unwrap().links.len();
    let (new_en, new_zh) = (
        dir.join("sections_en/draft.tex"),
        dir.join("sections_zh/draft.tex"),
    );
    let saved =
        crate::commands::write_document(&state, new_en.clone(), EN.into(), Some(new_zh.clone()))
            .await
            .unwrap();
    let pair = saved.mirror.unwrap().pair.unwrap();
    assert_eq!(pair.name, "draft.tex");
    assert_eq!(Path::new(&pair.path), new_zh);
    assert_eq!(pair.paired, opened);

    let longer = format!("{EN}\nThird, it checks every record again before the model reads it.\n");
    state.engine.update(longer.clone());
    settle(&state).await;
    let saved = crate::commands::write_document(&state, new_en, longer, None)
        .await
        .unwrap();
    let mirror = saved.mirror.unwrap();
    assert!(mirror.written, "{mirror:?}");
    let pair = mirror.pair.unwrap();
    assert_eq!((pair.paired, pair.units), (opened + 1, opened + 1));
    assert!(!pair.dirty);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Unpairing waits for a swap or a save under way: in the middle of one, the
/// window and the app would disagree on what is open.
#[tokio::test]
async fn unpairing_waits_for_a_swap_or_save_under_way() {
    let (dir, en, zh) = project("unpair-turn", EN, ZH);
    let state = app_state(&dir);
    open_pair(&state, &en, &zh);
    settle(&state).await;
    let busy = state.save_lock.lock().await;
    let closing = tokio::spawn(pairing::close_mirror(state.clone()));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(state.file().pair.is_some(), "unpaired in the middle of it");
    drop(busy);
    closing.await.unwrap().unwrap();
    assert!(state.file().pair.is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A paragraph deleted and a heading added in one save: the paired file
/// loses the one and is written, the other is left out as before.
#[tokio::test]
async fn a_deletion_reaches_the_paired_file_beside_a_new_heading() {
    let (dir, en, zh) = project("delete-beside", EN, ZH);
    let state = app_state(&dir);
    open_pair(&state, &en, &zh);
    settle(&state).await;
    let gone = "Second, it decides one action per record (Table~\\ref{tab:actions}).\n";
    assert!(EN.contains(gone));
    let edited = EN.replace(gone, "\\subsection{Details}\n");
    state.engine.update(edited.clone());
    settle(&state).await;
    let saved = write_document(&state, en, edited, None).await.unwrap();
    let mirror = saved.mirror.unwrap();
    assert_eq!((mirror.written, mirror.left_out), (true, 1), "{mirror:?}");
    assert!(mirror.problem.is_none());
    let kept = pairing_units(&std::fs::read_to_string(&zh).unwrap());
    assert_eq!(kept, pairing_units(ZH) - 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A heading moved to another place is left out there, and its translation,
/// which the author wrote, stays in the paired file to be moved by hand.
#[tokio::test]
async fn a_moved_heading_keeps_its_translation_in_the_paired_file() {
    let en_text = "\\section{Data}\n\nWe use two tables.\n\nThey are small.\n\nThey are clean.\n";
    let zh_text = "\\section{数据来源}\n\n我们使用两张表。\n\n表的规模小。\n\n表中没有错误。\n";
    let (dir, en, zh) = project("moved-heading", en_text, zh_text);
    let state = app_state(&dir);
    open_pair(&state, &en, &zh);
    settle(&state).await;
    let cut = en_text.replace("\\section{Data}\n\n", "");
    state.engine.update(cut.clone());
    settle(&state).await;
    let pasted = cut.replace("They are clean.", "\\section{Data}\n\nThey are clean.");
    state.engine.update(pasted.clone());
    settle(&state).await;
    let saved = write_document(&state, en, pasted, None).await.unwrap();
    let mirror = saved.mirror.unwrap();
    let text = std::fs::read_to_string(&zh).unwrap();
    assert!(text.contains("数据来源"), "{mirror:?}\n{text}");
    assert!(text.contains("表中没有错误。"), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Everything replaced by text with no place in the paired file: that file
/// is not emptied.
#[tokio::test]
async fn a_document_written_anew_does_not_empty_the_paired_file() {
    let (dir, en, zh) = project("anew", EN, ZH);
    let state = app_state(&dir);
    open_pair(&state, &en, &zh);
    settle(&state).await;
    state.engine.update(String::new());
    let anew = "Another text altogether.\n".to_owned();
    state.engine.update(anew.clone());
    settle(&state).await;
    let saved = write_document(&state, en, anew, None).await.unwrap();
    let mirror = saved.mirror.unwrap();
    assert_eq!(mirror.problem, Some(MirrorProblem::Structure), "{mirror:?}");
    assert_eq!(std::fs::read(&zh).unwrap(), ZH.as_bytes());
    std::fs::remove_dir_all(&dir).unwrap();
}

fn pairing_units(text: &str) -> usize {
    biwrite_core::pair::units(text, biwrite_core::Mode::Latex).len()
}
