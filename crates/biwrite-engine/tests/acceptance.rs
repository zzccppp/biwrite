//! Acceptance tests from the spec, run against the engine with a scripted
//! translator in virtual time.

mod common;

use common::{all_translated, harness, join, loaded, paragraphs, reverse, settle, state_of};

use biwrite_engine::{EngineError, EngineSettings, SegmentStatus};

#[tokio::test(start_paused = true)]
async fn editing_one_of_fifty_paragraphs_makes_exactly_one_call() {
    let h = harness(EngineSettings::default());
    let mut paras = paragraphs(50);
    loaded(&h, &join(&paras)).await;
    assert_eq!(h.translator.calls(), 50);

    paras[17] = paras[17].replace("plain words", "simple words");
    h.engine.update(join(&paras));
    settle(&h.engine).await;

    assert_eq!(h.translator.calls(), 51);
    assert!(all_translated(&h.engine));
    let snap = h.engine.snapshot();
    let id = snap.layout[17].id;
    assert_eq!(state_of(&h.engine, id).text, Some(reverse(&paras[17])));
}

#[tokio::test(start_paused = true)]
async fn undoing_an_edit_is_a_cache_hit() {
    let h = harness(EngineSettings::default());
    let original = paragraphs(50);
    loaded(&h, &join(&original)).await;

    let mut edited = original.clone();
    edited[3].push_str(" With an extra sentence.");
    h.engine.update(join(&edited));
    settle(&h.engine).await;
    let calls = h.translator.calls();

    h.engine.update(join(&original));
    settle(&h.engine).await;
    assert_eq!(
        h.translator.calls(),
        calls,
        "undo must not call the provider"
    );
    let id = h.engine.snapshot().layout[3].id;
    assert_eq!(state_of(&h.engine, id).text, Some(reverse(&original[3])));
}

#[tokio::test(start_paused = true)]
async fn undo_while_request_in_flight_makes_no_new_call() {
    let h = harness(EngineSettings::default());
    let original = paragraphs(10);
    loaded(&h, &join(&original)).await;

    let mut edited = original.clone();
    edited[2] = "Totally rewritten paragraph.".into();
    h.engine.update(join(&edited));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    h.engine.update(join(&original));
    settle(&h.engine).await;

    // One call for the edit (cancelled), none for the undo.
    assert_eq!(h.translator.calls(), 11);
    assert!(all_translated(&h.engine));
}

#[tokio::test(start_paused = true)]
async fn undo_cancels_forced_request_for_previous_text() {
    for retry in [false, true] {
        let h = harness(EngineSettings::default());
        h.engine.set_auto_translate(false);
        let original = "We measure the average response time.";
        let known = "我们测定平均响应耗时。";
        let id = h
            .engine
            .load_known(
                original.into(),
                biwrite_core::Mode::Plain,
                biwrite_core::Direction::EnZh,
                vec![(0, known.into())],
            )
            .layout[0]
            .id;
        h.engine.update(original.replace("average", "mean average"));
        if retry {
            h.engine.retranslate(id).unwrap();
        } else {
            assert_eq!(h.engine.continue_translation(false), 1);
        }
        tokio::task::yield_now().await;
        assert_eq!(h.translator.calls(), 1);
        h.engine.update(original.into());
        settle(&h.engine).await;
        assert_eq!(h.translator.calls(), 1, "undo issued another request");
        assert_eq!(h.engine.translations(), vec![(id, Some(known.into()))]);
        assert!(h.engine.has_exact_translation(id));
    }
}

#[tokio::test(start_paused = true)]
async fn moving_a_paragraph_makes_no_calls() {
    let h = harness(EngineSettings::default());
    let mut paras = paragraphs(50);
    loaded(&h, &join(&paras)).await;
    let ids_before = h.engine.snapshot().layout;

    let moved = paras.remove(5);
    paras.insert(40, moved);
    let snap = h.engine.update(join(&paras));
    settle(&h.engine).await;

    assert_eq!(h.translator.calls(), 50);
    assert!(all_translated(&h.engine));
    // The moved block keeps its identity.
    assert_eq!(snap.layout[40].id, ids_before[5].id);
}

#[tokio::test(start_paused = true)]
async fn whitespace_only_edits_make_no_calls() {
    let h = harness(EngineSettings::default());
    let paras = paragraphs(5);
    loaded(&h, &join(&paras)).await;
    let rewrapped = join(&paras).replace(" of the ", "\nof   the ");
    h.engine.update(rewrapped);
    settle(&h.engine).await;
    assert_eq!(h.translator.calls(), 5);
}

#[tokio::test(start_paused = true)]
async fn cache_is_shared_across_documents() {
    let h = harness(EngineSettings::default());
    let paras = paragraphs(5);
    loaded(&h, &join(&paras)).await;
    // "Open" another file that shares two paragraphs.
    let other = join(&[paras[1].clone(), "Something new.".into(), paras[4].clone()]);
    h.engine.load(other, biwrite_core::Mode::Plain);
    settle(&h.engine).await;
    assert_eq!(h.translator.calls(), 6);
    assert_eq!(h.engine.usage().cache_hits, 2);
}

#[tokio::test(start_paused = true)]
async fn translation_identity_preserves_mode_and_protected_bytes() {
    use biwrite_core::Mode;

    let h = harness(EngineSettings::default());
    let source = "Use `a b`, $c d$, and [this](<x y>) today.";
    loaded(&h, source).await;
    h.engine.set_mode(Mode::Markdown, source.into());
    settle(&h.engine).await;
    let mode_calls = h.translator.calls();
    let mut counts = Vec::new();
    for text in [
        "Use `a  b`, $c d$, and [this](<x y>) today.",
        "Use `a  b`, $c  d$, and [this](<x y>) today.",
        "Use `a  b`, $c  d$, and [this](<x  y>) today.",
        "Use   `a  b`, $c  d$, and [this](<x  y>) today.",
    ] {
        h.engine.update(text.into());
        settle(&h.engine).await;
        counts.push(h.translator.calls());
    }
    assert_eq!((mode_calls, counts), (2, vec![3, 4, 5, 5]));
}

/// A plain text's translation, its code reversed, is not taken over by
/// Markdown, also after a pause.
#[tokio::test(start_paused = true)]
async fn a_new_mode_waits_for_its_own_translation_while_paused() {
    use biwrite_core::Mode;

    let h = harness(EngineSettings::default());
    let source = "Run `print` now.\n\nNothing special here.";
    loaded(&h, source).await;
    h.engine.set_auto_translate(false);
    h.engine.set_mode(Mode::Markdown, source.into());
    settle(&h.engine).await;
    assert_eq!(h.translator.calls(), 2, "paused");
    let states = h.engine.snapshot().states;
    assert_eq!(states[0].status, SegmentStatus::Stale);
    h.engine.set_auto_translate(true);
    settle(&h.engine).await;
    assert_eq!(h.translator.calls(), 3, "only the paragraph with code");
    let translation = h.engine.snapshot().states[0].text.clone().unwrap();
    assert!(translation.contains("`print`"), "{translation}");
}

#[tokio::test(start_paused = true)]
async fn skipped_segments_are_never_sent() {
    let h = harness(EngineSettings::default());
    let text = "# Title\n\nBody text.\n\n```\ncode here\n```\n";
    h.engine.load(text.to_owned(), biwrite_core::Mode::Markdown);
    settle(&h.engine).await;
    assert_eq!(h.translator.calls(), 2);
    let snap = h.engine.snapshot();
    assert_eq!(snap.states[2].status, SegmentStatus::Skipped);
    let sources: Vec<String> = h
        .translator
        .requests()
        .into_iter()
        .map(|r| r.source)
        .collect();
    assert_eq!(sources, vec!["Title", "Body text."]);
}

/// Text the editor sent for an earlier document (before a swap or another
/// file) is refused, not applied to the new one.
#[tokio::test(start_paused = true)]
async fn text_for_an_earlier_document_is_refused() {
    let h = harness(EngineSettings::default());
    let english = join(&paragraphs(2));
    let first = h
        .engine
        .load(english.clone(), biwrite_core::Mode::Plain)
        .document;
    settle(&h.engine).await;
    let edited = english.replace("number 1", "number one");
    assert!(h.engine.update_in(first, edited.clone()).is_ok());
    settle(&h.engine).await;

    let swapped = h.engine.swap(edited.clone()).unwrap();
    let second = swapped.snapshot.document;
    assert_ne!(first, second);
    // A save or flush sent before the swap arrives after it.
    assert_eq!(
        h.engine.update_in(first, edited.clone()).unwrap_err(),
        EngineError::Stale
    );
    assert_eq!(
        h.engine
            .set_mode_in(first, biwrite_core::Mode::Markdown, edited)
            .unwrap_err(),
        EngineError::Stale
    );
    assert_eq!(
        h.engine.text(),
        swapped.text,
        "the swapped document is untouched"
    );
    assert_eq!(h.engine.document(), second);
    assert!(h.engine.update_in(second, swapped.text.clone()).is_ok());
    // Loading a file is a new document too.
    let third = h.engine.load(english, biwrite_core::Mode::Plain).document;
    assert!(third > second);
}
