use super::*;

fn doc_of(text: &str) -> DocumentModel {
    let mut d = DocumentModel::new(1);
    d.apply(text.to_owned(), Mode::Latex);
    d
}

const SAMPLE: &str = "\\documentclass{article}\n\
\\usepackage{amsmath}\n\
\\begin{document}\n\
\\section{Introduction}\n\
We study graph $G$ with \\cite{kipf2017}.\n\n\
The score is $x_1 + x_2$ on Cora.\n\
\\end{document}\n";

#[test]
fn compose_mapped_records_exact_line_ranges_and_flags_structure_rejections() {
    let doc = doc_of(SAMPLE);
    let mapped = compose_mapped("main.tex", &doc, true, |seg| {
        let src = seg.segment.content(doc.text());
        if src == "Introduction" {
            // Unbalanced brace breaks heading structure -> falls back to source.
            Some(Insert::machine("引}言"))
        } else if src.contains("graph") {
            Some(Insert::machine("我们研究图 $G$，见 \\cite{kipf2017}。"))
        } else {
            Some(Insert::machine("Cora 上的分数是 $x_1 + x_2$。"))
        }
    });
    assert_eq!(mapped.slots.len(), 3);
    assert_eq!(mapped.untranslated, 1);
    assert_eq!(mapped.structure_rejected, 1);
    assert!(mapped.slots[0].structure_rejected);
    assert_eq!(mapped.slots[0].slot_id, "main.tex#1");
    assert_eq!(mapped.slots[0].mirror_lines, 4..=4);
    assert_eq!(mapped.slots[1].slot_id, "main.tex#2");
    assert_eq!(mapped.slots[1].mirror_lines, 5..=5);
    assert!(!mapped.slots[1].untranslated);
    assert_eq!(mapped.slots[2].mirror_lines, 7..=7);
    assert!(mapped.slots[1].segment_id.is_some());
}

#[test]
fn classify_errors_separates_translation_preamble_and_inherited() {
    let doc = doc_of(SAMPLE);
    let mapped = compose_mapped("main.tex", &doc, true, |seg| {
        let src = seg.segment.content(doc.text());
        if src.contains("graph") {
            Some(Insert::machine("我们研究图 add_hub $G$，见 \\cite{kipf2017}。"))
        } else {
            Some(Insert::machine("译文。"))
        }
    });
    let mirror_errors = vec![
        TexError {
            line: Some(5),
            file: Some("main.tex".into()),
            file_line: None,
            message: "Missing $ inserted.".into(),
            context: "l.5 我们研究图 add_hub".into(),
        },
        TexError {
            line: Some(3),
            file: Some("main.tex".into()),
            file_line: None,
            message: "Package ctex Error: fontset not found.".into(),
            context: String::new(),
        },
        TexError {
            line: Some(8),
            file: Some("main.tex".into()),
            file_line: None,
            message: "Undefined control sequence.".into(),
            context: "l.8 \\unknowncmd".into(),
        },
    ];
    let baseline_errors = vec![TexError {
        line: Some(8),
        file: Some("main.tex".into()),
        file_line: None,
        message: "Undefined control sequence.".into(),
        context: "l.8 \\unknowncmd".into(),
    }];
    let classified = classify_errors(&mirror_errors, &baseline_errors, &mapped.slots, "main.tex", Some(3));
    assert_eq!(classified[0].origin, ErrorOrigin::TranslationSegment);
    assert_eq!(classified[0].slot_id.as_deref(), Some("main.tex#2"));
    assert_eq!(classified[1].origin, ErrorOrigin::MirrorPreamble);
    assert_eq!(classified[2].origin, ErrorOrigin::InheritedSource);
}

#[test]
fn guardrails_catch_dropped_math_truncation_reversion_and_structure() {
    let doc = doc_of(SAMPLE);
    let mapped = compose_mapped("main.tex", &doc, true, |seg| {
        let src = seg.segment.content(doc.text());
        if src.contains("graph") {
            Some(Insert::machine("我们在本文的实验设置中深入研究了大规模图 $G$ 的性质，并参考了 \\cite{kipf2017} 的经典工作。"))
        } else {
            Some(Insert::machine("引言"))
        }
    });
    let slot = &mapped.slots[1];

    // Clean fix (fixes syntax while preserving math, citation, and length).
    let ok = validate_segment_fix(
        slot,
        &doc,
        Direction::EnZh,
        "我们在本文的实验设置中深入研究了大规模图 $G$ 的性质，并参考了 \\cite{kipf2017} 的工作。",
    );
    assert!(ok.is_empty(), "{ok:?}");

    // Dropped math and citation.
    let dropped = validate_segment_fix(
        slot,
        &doc,
        Direction::EnZh,
        "我们在本文的实验设置中深入研究了大规模图的性质，并参考了经典工作。",
    );
    assert!(
        dropped
            .iter()
            .any(|w| w.code == GuardrailCode::ProtectedSpanChanged && w.blocking),
        "{dropped:?}"
    );

    // Severe truncation.
    let truncated = validate_segment_fix(slot, &doc, Direction::EnZh, "图 $G$ \\cite{kipf2017}。");
    assert!(
        truncated
            .iter()
            .any(|w| w.code == GuardrailCode::ContentTruncated && w.blocking),
        "{truncated:?}"
    );

    // Reverted back to English source.
    let reverted = validate_segment_fix(slot, &doc, Direction::EnZh, &slot.original);
    assert!(
        reverted
            .iter()
            .any(|w| w.code == GuardrailCode::RevertedToSource && w.blocking),
        "{reverted:?}"
    );

    // Structure-breaking heading brace.
    let heading_slot = &mapped.slots[0];
    let bad_heading = validate_segment_fix(heading_slot, &doc, Direction::EnZh, "引}言");
    assert!(
        bad_heading
            .iter()
            .any(|w| w.code == GuardrailCode::StructureBroken && w.blocking),
        "{bad_heading:?}"
    );

    // Unsafe preamble command.
    let unsafe_pre = validate_preamble_compat("\\write18{rm -rf /}");
    assert!(
        unsafe_pre
            .iter()
            .any(|w| w.code == GuardrailCode::UnsafePreamble && w.blocking),
        "{unsafe_pre:?}"
    );
}

#[test]
fn parse_reply_extracts_diagnosis_segment_fixes_and_preamble_compat() {
    let raw = r#"
<diagnosis_zh>
- 第 2 段译文中 `add_hub` 的下划线未转义，导致 XeLaTeX 报 Missing $ inserted。
</diagnosis_zh>
<diagnosis_en>
- Unescaped underscore in `add_hub` in segment 2 caused Missing $ inserted.
</diagnosis_en>
<segment_fix id="main.tex#2">
<reason_zh>转义下划线为 `\_`。</reason_zh>
<reason_en>Escape underscore as `\_`.</reason_en>
<translation>
我们研究图 \texttt{add\_hub} $G$，见 \cite{kipf2017}。
</translation>
</segment_fix>
<preamble_compat>
\xeCJKsetup{CJKecglue={}}
</preamble_compat>
<preamble_reason_zh>调整中英文间距兼容。</preamble_reason_zh>
<preamble_reason_en>Adjust CJK-Latin spacing compatibility.</preamble_reason_en>
"#;
    let parsed = parse_reply(raw);
    assert_eq!(parsed.diagnosis_zh.len(), 1);
    assert_eq!(parsed.diagnosis_en.len(), 1);
    assert_eq!(parsed.segment_fixes.len(), 1);
    assert_eq!(parsed.segment_fixes[0].slot_id, "main.tex#2");
    assert!(parsed.segment_fixes[0].translation.contains(r"add\_hub"));
    assert_eq!(
        parsed.preamble_compat.as_deref(),
        Some(r"\xeCJKsetup{CJKecglue={}}")
    );
    assert_eq!(parsed.preamble_reason_zh, "调整中英文间距兼容。");
}

#[test]
fn fix_prompt_includes_environment_errors_and_readonly_originals() {
    let doc = doc_of(SAMPLE);
    let mapped = compose_mapped("main.tex", &doc, true, |_| Some(Insert::machine("译文_未转义")));
    let slot_refs: Vec<&MirrorSlot> = mapped.slots.iter().collect();
    let ce = vec![ClassifiedError {
        error: TexError {
            line: Some(5),
            file: Some("main.tex".into()),
            file_line: None,
            message: "Missing $ inserted.".into(),
            context: "l.5 译文_未转义".into(),
        },
        origin: ErrorOrigin::TranslationSegment,
        slot_id: Some("main.tex#2".into()),
    }];
    let (sys, user) = fix_prompt(&MirrorFixRequest {
        direction: Direction::EnZh,
        engine: "xelatex",
        cjk_injected: true,
        packages: Some(&["amsmath".into()]),
        baseline_errors_count: Some(0),
        root_file: "main.tex",
        root_preamble: &numbered_preamble(SAMPLE),
        current_compat_preamble: "",
        file_excerpts: &[("main.tex".into(), numbered_excerpt(&mapped.text, &[5]))],
        slots: &slot_refs,
        actionable_errors: &ce,
        inherited_errors: &[],
        translation_issues: &[],
        instruction: "",
        prior_feedback: &[],
    });
    assert!(sys.contains("READ-ONLY"));
    assert!(user.contains("<build_environment>"));
    assert!(user.contains("<segment id=\"main.tex#2\""));
    assert!(user.contains("<original>"));
    assert!(user.contains("Missing $ inserted."));
    assert!(user.contains("unescaped underscore"));
}
