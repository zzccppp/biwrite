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

fn reference_inclusive_lines(text: &str, range: std::ops::Range<usize>) -> RangeInclusive<usize> {
    let r = repair::lines_of(text, &range);
    r.start..=r.end.saturating_sub(1).max(r.start)
}

#[test]
fn compose_mapped_incremental_line_ranges_match_reference_lines_of() {
    let text = concat!(
        "\\documentclass{article}\n",
        "\\begin{document}\n",
        "\\section{First Section}\n",
        "Line one of para 1.\n",
        "Line two of para 1.\n\n",
        "\\begin{equation}\n",
        "x = y + z\n",
        "\\end{equation}\n\n",
        "Single line para 2.\n\n",
        "Line A of para 3.\n",
        "Line B of para 3.\n",
        "Line C of para 3.\n",
        "\\end{document}\n",
    );
    let doc = doc_of(text);
    let mapped = compose_mapped("main.tex", &doc, true, |seg| {
        let src = seg.segment.content(doc.text());
        if src == "First Section" {
            Some(Insert::machine("第一节"))
        } else if src.contains("para 1") {
            // Shrink 2 source lines to 1 mirror line.
            Some(Insert::machine("第一段译文。"))
        } else if src.contains("para 2") {
            // Expand 1 source line to 3 mirror lines.
            Some(Insert::machine("第二段第一行。\n第二段第二行。\n第二段第三行。"))
        } else {
            // Leave para 3 untranslated.
            None
        }
    });

    assert_eq!(mapped.slots.len(), 4);

    // Reconstruct exact byte offsets in `mapped.text` and `text` to assert
    // 100% identity with `repair::lines_of`.
    let mut mirror_cursor = 0usize;
    let mut seg_iter = doc
        .segments()
        .iter()
        .filter(|s| s.segment.kind.is_translatable() && !s.segment.content(doc.text()).trim().is_empty());

    for slot in &mapped.slots {
        let seg = seg_iter.next().unwrap();
        let expected_src = reference_inclusive_lines(doc.text(), seg.segment.content.clone());
        assert_eq!(
            slot.source_lines, expected_src,
            "source_lines mismatch for {}",
            slot.slot_id
        );

        let found_at = mapped.text[mirror_cursor..]
            .find(&slot.translation)
            .expect("slot translation must appear in composed mirror");
        let start = mirror_cursor + found_at;
        let end = start + slot.translation.len();
        mirror_cursor = end;
        let expected_mir = reference_inclusive_lines(&mapped.text, start..end);
        assert_eq!(
            slot.mirror_lines, expected_mir,
            "mirror_lines mismatch for {}",
            slot.slot_id
        );
    }
}

fn make_slot(
    file: &str,
    ordinal: usize,
    line: usize,
    original: &str,
    translation: &str,
    untranslated: bool,
) -> MirrorSlot {
    MirrorSlot {
        slot_id: format!("{file}#{ordinal}"),
        file: file.to_owned(),
        ordinal,
        segment_id: Some(ordinal as u64),
        source_hash: format!("hash{ordinal}"),
        kind: SegmentKind::Paragraph,
        mirror_lines: line..=line,
        source_lines: line..=line,
        original: original.to_owned(),
        translation: translation.to_owned(),
        untranslated,
        structure_rejected: false,
    }
}

#[test]
fn relevant_slots_locates_unclosed_brace_on_eof_runaway_error() {
    // Culprit is at line 10; 20 clean paragraphs follow down to EOF (line 210),
    // far outside the ±15-line window and exceeding MAX_SLOTS near EOF.
    let mut slots = vec![
        make_slot("main.tex", 1, 5, "Intro.", "引言。", false),
        make_slot(
            "main.tex",
            2,
            10,
            "We highlight \\textbf{important} results.",
            "我们强调 \\textbf{未闭合花括号故障",
            false,
        ),
    ];
    for idx in 3..=25 {
        slots.push(make_slot(
            "main.tex",
            idx,
            190 + idx,
            "Clean paragraph.",
            "正常段落。",
            false,
        ));
    }

    // Case 1: `line: None` (typical `File ended while scanning use of \textbf .`)
    let eof_none = vec![ClassifiedError {
        error: TexError {
            line: None,
            file: Some("main.tex".into()),
            file_line: None,
            message: "File ended while scanning use of \\textbf .".into(),
            context: "<inserted text> \n                \\par ".into(),
        },
        origin: ErrorOrigin::MirrorOther,
        slot_id: None,
    }];
    let picked = relevant_slots(&slots, &eof_none, "main.tex");
    assert_eq!(picked.len(), 1);
    assert_eq!(picked[0].slot_id, "main.tex#2");

    // Case 2: Error reported at EOF line 220 with 20 innocent slots nearby
    // (must still include `main.tex#2` before nearby slots fill MAX_SLOTS).
    let eof_line = vec![ClassifiedError {
        error: TexError {
            line: Some(220),
            file: Some("main.tex".into()),
            file_line: None,
            message: "Emergency stop.".into(),
            context: "File ended while scanning use of \\textbf .".into(),
        },
        origin: ErrorOrigin::MirrorOther,
        slot_id: None,
    }];
    let picked2 = relevant_slots(&slots, &eof_line, "main.tex");
    assert!(picked2.len() <= MAX_SLOTS);
    assert!(
        picked2.iter().any(|s| s.slot_id == "main.tex#2"),
        "expected culprit main.tex#2 in {picked2:?}"
    );
    // Document order is preserved (`main.tex#2` comes first).
    assert_eq!(picked2[0].slot_id, "main.tex#2");
}

#[test]
fn relevant_slots_brace_scan_respects_escapes_protected_spans_and_origin() {
    let slots = vec![
        // Escaped braces `\{`, `\}`, protected math, `\verb`, `%` comment, and `\cite` are balanced.
        make_slot(
            "main.tex",
            1,
            10,
            "Set $\\{a, b\\}$ with \\verb|{| and \\cite{k}.",
            "集合 \\{非组\\} 与 $f(x) = \\{a$ 及 \\verb|{unclosed| 和 \\cite{k}。 % 注释里的 {",
            false,
        ),
        // Untranslated slot with unbalanced brace is ignored.
        make_slot(
            "main.tex",
            2,
            20,
            "{\\color{blue} Untranslated raw group.",
            "{\\color{blue} Untranslated raw group.",
            true,
        ),
        // Translated slot that preserved the exact same cross-paragraph brace as source.
        make_slot(
            "main.tex",
            3,
            30,
            "{\\color{blue} First highlighted paragraph.",
            "{\\color{blue} 第一段高亮译文。",
            false,
        ),
        // Translated slot in an included file that introduced an extra `}` (or reversed `} {`).
        make_slot(
            "sections/method.tex",
            1,
            40,
            "Method description.",
            "方法描述}多了一个右括号{。",
            false,
        ),
    ];

    let err = vec![ClassifiedError {
        error: TexError {
            line: None,
            file: Some("main.tex".into()),
            file_line: None,
            message: "Too many }'s.".into(),
            context: String::new(),
        },
        origin: ErrorOrigin::MirrorOther,
        slot_id: None,
    }];

    let picked = relevant_slots(&slots, &err, "main.tex");
    let ids: Vec<&str> = picked.iter().map(|s| s.slot_id.as_str()).collect();
    assert_eq!(ids, vec!["sections/method.tex#1"]);

    // Non-runaway error with `line: None` should NOT trigger brace scanning.
    let unrelated = vec![ClassifiedError {
        error: TexError {
            line: None,
            file: Some("main.tex".into()),
            file_line: None,
            message: "No PDF was produced.".into(),
            context: String::new(),
        },
        origin: ErrorOrigin::MirrorOther,
        slot_id: None,
    }];
    assert!(relevant_slots(&slots, &unrelated, "main.tex").is_empty());
}
