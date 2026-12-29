#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::compose::{Insert, compose, pair_index};
use crate::document::DocumentModel;
use crate::mode::Mode;
use crate::protect::{Protector, SpanKind, spans_with};
use crate::segment::{Segment, SegmentKind, SkipReason, lines, segment_with};

fn check_cst_invariants(text: &str, preamble: Option<&PreambleIndex>) -> Vec<Segment> {
    let cst = parse_cst(text);
    assert_eq!(
        cst.reconstruct_text(text),
        text,
        "CST reconstruction was not byte-lossless!"
    );

    let segs = segment_latex_cst(text, preamble);
    for pair in segs.windows(2) {
        assert!(
            pair[0].range.end <= pair[1].range.start,
            "overlap: {pair:?}"
        );
    }
    for s in &segs {
        assert!(
            s.range.start <= s.content.start && s.content.end <= s.range.end,
            "content outside range: {s:?}"
        );
        assert!(text.is_char_boundary(s.range.start) && text.is_char_boundary(s.range.end));
        assert!(text.is_char_boundary(s.content.start) && text.is_char_boundary(s.content.end));
    }
    for line in lines(text).filter(|l| !l.is_blank()) {
        assert!(
            segs.iter()
                .any(|s| s.range.start <= line.start && line.end <= s.range.end),
            "non-blank line not covered by any single segment: {:?}",
            line.text
        );
    }
    segs
}

fn describe_cst(text: &str, preamble: Option<&PreambleIndex>) -> Vec<String> {
    check_cst_invariants(text, preamble)
        .iter()
        .map(|s| {
            let (tag, body) = match s.kind {
                SegmentKind::Paragraph => ("P".to_owned(), s.content(text)),
                SegmentKind::Heading { level } => (format!("H{level}"), s.content(text)),
                SegmentKind::Caption => ("CAP".to_owned(), s.content(text)),
                SegmentKind::Skipped { reason } => (format!("-{reason:?}"), s.source(text)),
            };
            format!("{tag}: {}", body.trim_start().replace('\n', "⏎"))
        })
        .collect()
}

#[track_caller]
fn assert_cst_segments(text: &str, preamble: Option<&PreambleIndex>, expected: &[&str]) {
    let got = describe_cst(text, preamble);
    let ok = got.len() == expected.len() && got.iter().zip(expected).all(|(g, e)| g.starts_with(e));
    assert!(ok, "segments differ:\n got: {got:#?}\nwant: {expected:#?}");
}

fn cst_kinds(text: &str, preamble: Option<&PreambleIndex>) -> Vec<SegmentKind> {
    check_cst_invariants(text, preamble)
        .iter()
        .map(|s| s.kind)
        .collect()
}

fn fake_zh(s: &str) -> String {
    let mut p = Protector::with_engine(Mode::Latex, LatexEngine::Cst);
    let masked = p.mask(s);
    // Replace plain ASCII words outside commands/placeholders with Chinese tokens.
    let mut out = String::with_capacity(masked.len() * 2);
    let bytes = masked.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if masked[i..].starts_with(crate::protect::OPEN)
            && let Some((len, _)) = crate::protect::placeholder_at(&masked[i..])
        {
            out.push_str(&masked[i..i + len]);
            i += len;
            continue;
        }
        if bytes[i] == b'\\' {
            if i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphabetic() {
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                out.push_str(&masked[start..i]);
                continue;
            }
            let step = masked[i + 1..].chars().next().map_or(0, char::len_utf8);
            out.push_str(&masked[i..i + 1 + step]);
            i += 1 + step;
            continue;
        }
        if bytes[i].is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let rev: String = masked[start..i].chars().rev().collect();
            out.push_str("中文");
            out.push_str(&rev);
            continue;
        }
        let ch = masked[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    p.restore(&out).unwrap()
}

fn assert_cst_round_trip(text: &str, preamble: Option<PreambleIndex>) {
    let mut en = DocumentModel::with_engine(1, LatexEngine::Cst);
    en.set_preamble(preamble.clone());
    en.apply(text.to_owned(), Mode::Latex);

    let zh = compose(&en, |s| {
        Some(Insert::machine(fake_zh(s.segment.content(en.text()))))
    })
    .expect("EN -> ZH compose failed under CST");

    let mut zh_doc = DocumentModel::with_engine(1000, LatexEngine::Cst);
    zh_doc.set_preamble(preamble);
    zh_doc.apply(zh.text.clone(), Mode::Latex);

    let originals = pair_index(zh.pairs);
    let back = compose(&zh_doc, |s| {
        originals
            .get(s.segment.content(zh_doc.text()))
            .cloned()
            .map(Insert::exact)
    })
    .expect("ZH -> EN compose failed under CST");

    assert_eq!(back.text, text, "CST EN -> ZH -> EN round-trip differed!");
}

const P: SegmentKind = SegmentKind::Paragraph;
const fn skip(reason: SkipReason) -> SegmentKind {
    SegmentKind::Skipped { reason }
}

// ── Layer 1: Lossless Lexer + Fault-Tolerant CST ───────────────────────

#[test]
fn cst_lossless_on_normal_and_pathological_inputs() {
    let deep_open = "{".repeat(250);
    let deep_close = "}".repeat(250);
    let deep = format!("{deep_open}hello{deep_close}");
    let cases = [
        "",
        "   \n\r\n\t ",
        include_str!("../../../../samples/paper.tex"),
        "Unmatched { brace and $dollar and \\[ display",
        "Stray }}} and \\end{unknown} and \\endgroup and \\\\ trailing\\",
        "UTF-8 \\é \\中 数学 $x + y$ \\verb|{$%}| done.",
        "\\begin{verbatim}\n{{{ $$$ % \\end{fake}\n\\end{verbatim}\nAfter.",
        "\\begin{lstlisting}\nprintf(\"%s { [ $ \");\n\\end{lstlisting}\nAfter.",
        "\\begin{tikzpicture}\n% \\end{tikzpicture}\n\\draw (0,0) -- (1,1) node {$x$};\n\\end{tikzpicture}\nAfter.",
        "\\makeatletter\n\\g@addto@macro\\@maketitle{%\n  {\\def\\foo#1{bar\n}\n\\makeatother\nBody.",
        "\\newcommand{\\beq}{\\begin{equation}}\n\\newcommand{\\eeq}{\\end{equation}}\nHello.",
        "Unclosed \\begin{equation}\nx = 1\n\\begin{verbatim}\nno end",
        "a\\r\\nb\\r\\n\\r\\nc",
        &deep,
    ];
    for case in cases {
        let cst = parse_cst(case);
        assert_eq!(cst.reconstruct_text(case), case, "lossy on: {case:?}");
        check_cst_invariants(case, None);
    }
}

#[test]
fn cst_verbatim_and_tikz_never_corrupt_outer_nesting() {
    let text = concat!(
        "{\\small\n",
        "\\begin{lstlisting}\n",
        "if (x) { // unclosed brace and $ and %\n",
        "\\end{lstlisting}\n",
        "}\n",
        "After code."
    );
    let cst = parse_cst(text);
    assert_eq!(cst.reconstruct_text(text), text);
    assert_cst_segments(
        text,
        None,
        &[
            "-Code: {\\small⏎\\begin{lstlisting}",
            "P: After code.",
        ],
    );
}

#[test]
fn cst_makeatletter_block_node() {
    let text = concat!(
        "\\makeatletter\n",
        "\\g@addto@macro\\@maketitle{%\n",
        "  \\vspace{-13pt}%\n",
        "}\n",
        "\\makeatother\n",
        "\\maketitle\n",
        "\\section{Intro}\n",
        "Body."
    );
    let cst = parse_cst(text);
    assert_eq!(cst.reconstruct_text(text), text);
    assert!(
        cst.nodes
            .iter()
            .any(|n| matches!(n.kind, CstNodeKind::MakeatBlock { closed: true, .. }))
    );
    assert_cst_segments(
        text,
        None,
        &["-Markup: \\makeatletter", "H2: Intro", "P: Body."],
    );
}

// ── Layer 2: Preamble Macro Signature Inference ────────────────────────

#[test]
fn preamble_inference_extracts_all_roles_and_merges() {
    let main_tex = r#"
\documentclass{article}
\newcommand{\smalleq}{\small\setlength{\abovedisplayskip}{3pt}}
\newcommand{\memoryTableStyle}{%
  \definecolor{scoreblue}{RGB}{232,240,249}%
  \setlength{\tabcolsep}{3pt}%
  \renewcommand{\arraystretch}{1.14}\scriptsize}
\newcommand{\revised}[1]{\textcolor{black}{#1}}
\newcommand{\todo}[1]{\textcolor{red}{\textbf{#1}}}
\newcommand{\colorednote}[2]{\textcolor{#1}{#2}}
\newcommand{\G}{\mathcal{G}}
\newcommand{\E}{\ensuremath{\mathbb{E}}}
\DeclareMathOperator*{\argmin}{arg\,min}
\newcommand{\appendixnumbering}[1]{%
  \counterwithin*{#1}{section}%
  \expandafter\renewcommand\csname the#1\endcsname{\thesection.\arabic{#1}}%
}
\newcommand{\fimage}[2]{\includegraphics[width=#1]{fig/#2.jpg}}
\newenvironment{myeq}{\begin{equation}}{\end{equation}}
\newenvironment{mytab}{\begin{tabular}{cc}}{\end{tabular}}
\newenvironment{myfig}{\begin{figure}[t]}{\end{figure}}
\newenvironment{callout}{\begin{quote}\itshape}{\end{quote}}
\newtheorem{lemma}{Lemma}
\newsiamthm{theorem}{Theorem}
\newsiamremark{remark}{Remark}
\declaretheorem[style=plain]{proposition}
"#;
    let mut idx = PreambleIndex::from_latex(main_tex);
    assert_eq!(idx.macro_role("smalleq"), Some(MacroRole::LayoutDeclaration));
    assert_eq!(
        idx.macro_role("memoryTableStyle"),
        Some(MacroRole::LayoutDeclaration)
    );
    assert_eq!(
        idx.macro_role("revised"),
        Some(MacroRole::TransparentWrapper { text_arg_index: 0 })
    );
    assert_eq!(
        idx.macro_role("todo"),
        Some(MacroRole::TransparentWrapper { text_arg_index: 0 })
    );
    assert_eq!(
        idx.macro_role("colorednote"),
        Some(MacroRole::TransparentWrapper { text_arg_index: 1 })
    );
    assert_eq!(idx.macro_role("G"), Some(MacroRole::Math));
    assert_eq!(idx.macro_role("E"), Some(MacroRole::Math));
    assert_eq!(idx.macro_role("argmin"), Some(MacroRole::Math));
    assert_eq!(
        idx.macro_role("appendixnumbering"),
        Some(MacroRole::OpaqueMarkup)
    );
    assert_eq!(idx.macro_role("fimage"), Some(MacroRole::OpaqueMarkup));

    assert_eq!(idx.env_role("myeq"), Some(EnvRole::Skip(SkipReason::Math)));
    assert_eq!(
        idx.env_role("mytab"),
        Some(EnvRole::Skip(SkipReason::Table))
    );
    assert_eq!(idx.env_role("myfig"), Some(EnvRole::Float));
    assert_eq!(idx.env_role("callout"), Some(EnvRole::Transparent));
    assert_eq!(idx.env_role("lemma"), Some(EnvRole::Transparent));
    assert_eq!(idx.env_role("theorem"), Some(EnvRole::Transparent));
    assert_eq!(idx.env_role("remark"), Some(EnvRole::Transparent));
    assert_eq!(idx.env_role("proposition"), Some(EnvRole::Transparent));

    assert!(idx.macro_count() >= 10);
    assert_eq!(idx.env_count(), 8);

    // Merge a second macro file (simulating `\input{macros.tex}`).
    let extra = PreambleIndex::from_latex(
        r"\NewDocumentCommand{\hl}{m}{\colorbox{yellow}{#1}}
          \def\myop{\operatorname{Tr}}",
    );
    let before_count = idx.macro_count();
    idx.merge(&extra);
    assert_eq!(idx.macro_count(), before_count + 2);
    assert_eq!(
        idx.macro_role("hl"),
        Some(MacroRole::TransparentWrapper { text_arg_index: 0 })
    );
    assert_eq!(idx.macro_role("myop"), Some(MacroRole::Math));
}

// ── Layer 3: Segmentation (Standard + Complex Tables/Floats + Containers) ──

#[test]
fn cst_sample_paper_matches_and_round_trips() {
    let text = include_str!("../../../../samples/paper.tex");
    let expected = [
        r"-Preamble: \documentclass[11pt]{article}⏎\",
        r"-Markup: \maketitle",
        r"-Markup: \begin{abstract}",
        r"P: Large language models can lear",
        r"-Markup: \end{abstract}",
        r"H2: Introduction",
        r"P: Graph neural networks (GNNs) a",
        r"P: In contrast, large language mo",
        r"P: We answer this question affirm",
        r"H2: Related Work",
        r"P: \paragraph{Prompting for graph",
        r"P: \paragraph{Meta-learning.} Few",
        r"H2: Method",
        r"P: Let $X \in \mathbb{R}^{n \time",
        r"-Math: \begin{equation}⏎  h_v^{(\e",
        r"P: where $\mathcal{N}(v)$ is the ",
        r"P: Given $k$ labelled examples pe",
        r"-Float: \begin{figure}[t]⏎  \cente",
        r"CAP: Construction of the prompt gr",
        r"-Float: \label{fig:prompt}⏎\end{fig",
        r"H3: Training Objective",
        r"P: We pretrain the model with a c",
        r"-Math: \begin{align}⏎  \mathcal{L}",
        r"P: The temperature $\tau$ is fixe",
        r"H2: Experiments",
        r"P: We evaluate on Cora, CiteSeer,",
        r"-Float: \begin{table}[t]⏎  \center",
        r"CAP: Few-shot node classification ",
        r"-Float: \begin{tabular}{lcccc}⏎   ",
        r"P: Table~\ref{tab:main} shows tha",
        r"-Comment: % TODO: add ablation on the",
        r"H2: Conclusion",
        r"P: We showed that graph neural ne",
        r"-Markup: \bibliographystyle{plainna",
        r"-Markup: \end{document}",
    ];
    assert_cst_segments(text, None, &expected);
    assert_cst_round_trip(text, None);
}

#[test]
fn cst_complex_tables_and_wrapped_floats() {
    for env in [
        "tabular",
        "tabular*",
        "tabularx",
        "tabulary",
        "longtable",
        "supertabular",
        "xtabular",
        "array",
        "blkarray",
        "nicematrix",
        "NiceTabular",
        "talltblr",
        "longtblr",
        "tblr",
    ] {
        let text = format!("Before.\n\\begin{{{env}}}{{cc}}\na & b \\\\\n\\end{{{env}}}\nAfter.");
        assert_eq!(
            cst_kinds(&text, None),
            [P, skip(SkipReason::Table), P],
            "table env {env}"
        );
    }

    // Wrapped longtable with \small\renewcommand\captionsetup (real arXiv 2612.39758 pattern!).
    let wrapped_longtable = concat!(
        "Intro.\n",
        "{\\small\\renewcommand{\\arraystretch}{1.15}\\captionsetup{font=normalsize}\n",
        "\\begin{longtable}{lp{0.68\\textwidth}}\n",
        "\\caption{Notation.}\\\\\n",
        "$x$ & value \\\\\n",
        "\\end{longtable}\n",
        "}\n",
        "Outro."
    );
    assert_eq!(
        cst_kinds(wrapped_longtable, None),
        [P, skip(SkipReason::Table), P]
    );
    assert_cst_round_trip(wrapped_longtable, None);

    // \resizebox around tabular.
    let resize = "Intro.\n\\resizebox{\\linewidth}{!}{\\begin{tabular}{cc}\n a & b \\\\\n\\end{tabular}}\nOutro.";
    assert_eq!(cst_kinds(resize, None), [P, skip(SkipReason::Table), P]);

    // threeparttable as Float extracting caption.
    let tpt = concat!(
        "\\begin{threeparttable}\n",
        "\\caption{Ablation study.}\n",
        "\\begin{tabular}{cc} a & b \\end{tabular}\n",
        "\\end{threeparttable}"
    );
    assert_cst_segments(
        tpt,
        None,
        &[
            "-Float: \\begin{threeparttable}",
            "CAP: Ablation study.",
            "-Float: \\begin{tabular}{cc}",
        ],
    );
}

#[test]
fn cst_standalone_captionof_multiline_with_comment() {
    let text = concat!(
        "\\begin{minipage}[t]{0.54\\textwidth}\n",
        "  \\centering\n",
        "  \\includegraphics[width=0.8\\linewidth]{fig.pdf}\n",
        "  \\captionof{figure}{\\small Per-expert view.\n",
        "  Second line of caption.\n",
        "  % commented note inside caption\n",
        "  }\n",
        "  \\label{fig:x}\n",
        "\\end{minipage}"
    );
    let segs = check_cst_invariants(text, None);
    let cap = segs
        .iter()
        .find(|s| s.kind == SegmentKind::Caption)
        .expect("should emit Caption for standalone \\captionof");
    let content = cap.content(text);
    assert!(content.starts_with("\\small Per-expert view."));
    assert!(!content.contains('}'));
    assert!(!content.ends_with('\n'));
    assert_cst_round_trip(text, None);
}

#[test]
fn cst_transparent_wrapper_macro_multiblock_no_brace_leaks() {
    let preamble = PreambleIndex::from_latex(r"\newcommand{\revised}[1]{\textcolor{black}{#1}}");
    let text = concat!(
        "Before.\n",
        "\\revised{The power-law form emerges naturally:\n",
        "\\begin{equation}\n",
        "  q^* = \\arg\\max H(q)\n",
        "\\end{equation}\n",
        "where $q^*$ is the normalized share.\n",
        "}\n",
        "\n",
        "\\revised{\n",
        "Finally, DESA converts budgets back:\n",
        "\\begin{equation}\n",
        "  s_a = \\rho_i s_a\n",
        "\\end{equation}\n",
        "This rescaling preserves structure.}\n",
        "\n",
        "After."
    );
    // Test BOTH with PreambleIndex AND structurally without PreambleIndex!
    for p in [Some(&preamble), None] {
        let segs = check_cst_invariants(text, p);
        let para_contents: Vec<&str> = segs
            .iter()
            .filter(|s| s.kind == SegmentKind::Paragraph)
            .map(|s| s.content(text))
            .collect();
        assert_eq!(
            para_contents,
            vec![
                "Before.",
                "The power-law form emerges naturally:",
                "where $q^*$ is the normalized share.",
                "Finally, DESA converts budgets back:",
                "This rescaling preserves structure.",
                "After.",
            ]
        );
        // Zero unbalanced braces in any translatable content!
        for c in para_contents {
            assert!(!c.contains("\\revised{"), "leaked wrapper opener: {c}");
            assert!(!c.ends_with('}'), "leaked wrapper closer: {c}");
        }
    }
    assert_cst_round_trip(text, Some(preamble));
    assert_cst_round_trip(text, None);
}

#[test]
fn cst_fcolorbox_minipage_callout_and_pure_graphics_group() {
    // Callout box WITH prose (real arXiv 2612.39766 pattern).
    let callout = concat!(
        "\\noindent\\fcolorbox{blue!55!black}{RefStripe}{\\begin{minipage}{\\linewidth}\n",
        "\\textbf{Fandango: booking check}\\hfill Grok~4.6\\par\n",
        "\\smallskip\n",
        "\\textit{Reference behavior.} Book three seats.\n",
        "\\end{minipage}}\n",
        "Next paragraph."
    );
    assert_cst_segments(
        callout,
        None,
        &[
            "-Markup: \\noindent\\fcolorbox",
            "P: \\textbf{Fandango: booking check}",
            "-Markup: \\smallskip",
            "P: \\textit{Reference behavior.} Book three seats.",
            "-Markup: \\end{minipage}}",
            "P: Next paragraph.",
        ],
    );
    assert_cst_round_trip(callout, None);

    // Pure graphics/sbox/ifdim group WITHOUT prose (real arXiv 2612.39769 teaser.tex pattern).
    let teaser = concat!(
        "\\begin{center}\n",
        "\\newsavebox{\\figonebox}\\newlength{\\figonew}%\n",
        "\\newcommand{\\figonesep}{{\\color[gray]{0.6}\\vbox to 5.6cm{\\hrule}}}%\n",
        "\\includegraphics[width=\\textwidth]{legend.pdf}\\\\[2pt]\n",
        "{%\n",
        "  \\sbox{\\figonebox}{\\includegraphics[height=3cm]{a.pdf}}%\n",
        "  \\setlength{\\figonew}{\\wd\\figonebox}\\ifdim\\figonew<5.2cm\\setlength{\\figonew}{5.2cm}\\fi\n",
        "  \\begin{minipage}[b]{\\figonew}\\centering\n",
        "  \\includegraphics[width=5.2cm]{b.pdf}\\\\[3pt]\n",
        "  \\usebox{\\figonebox}\\\\[2pt]\n",
        "  \\end{minipage}}\\hfill\\figonesep\\hfill\n",
        "\\captionof{figure}{\\textbf{Teaser caption.} Description.}\n",
        "\\label{fig:teaser}\n",
        "\\end{center}"
    );
    let segs = check_cst_invariants(teaser, None);
    let translatable: Vec<(SegmentKind, &str)> = segs
        .iter()
        .filter(|s| s.kind.is_translatable())
        .map(|s| (s.kind, s.content(teaser)))
        .collect();
    assert_eq!(
        translatable,
        vec![(
            SegmentKind::Caption,
            "\\textbf{Teaser caption.} Description."
        )]
    );
    assert_cst_round_trip(teaser, None);
}

#[test]
fn cst_inline_end_env_and_trailing_prose_after_math() {
    // Inline `\end{abstract}` at end of paragraph (real arXiv 2612.39656 pattern).
    let abs = "\\begin{abstract}\nRidge classifiers work well.\\end{abstract}\n\\section{Intro}";
    assert_cst_segments(
        abs,
        None,
        &[
            "-Markup: \\begin{abstract}",
            "P: Ridge classifiers work well.",
            "H2: Intro",
        ],
    );
    assert_cst_round_trip(abs, None);

    // Trailing prose on `\end{equation}` and `\]` lines (real arXiv 2612.39741 pattern).
    let eq_trail = concat!(
        "We define:\n",
        "\\begin{equation}\n",
        "  u_i = e_i^{1-\\beta}\n",
        "\\end{equation} where $u$ is the reference vector.\n",
        "\\[\n",
        "  L(q) = H(q)\n",
        "\\] the stationarity condition yields:"
    );
    assert_cst_segments(
        eq_trail,
        None,
        &[
            "P: We define:",
            "-Math: \\begin{equation}",
            "P: where $u$ is the reference vector.",
            "-Math: \\[",
            "P: the stationarity condition yields:",
        ],
    );
    assert_cst_round_trip(eq_trail, None);
}

#[test]
fn cst_multiline_heading_and_run_in_paragraph() {
    let text = concat!(
        "\\section[Short]{A Very Long\n",
        "  Section Title}\\label{sec:long}\n",
        "\\paragraph{Setup.} We train for 10 epochs.\n",
        "\\subsection{Next}\n",
        "Body."
    );
    assert_cst_segments(
        text,
        None,
        &[
            "H2: A Very Long⏎  Section Title",
            "P: \\paragraph{Setup.} We train for 10 epochs.",
            "H3: Next",
            "P: Body.",
        ],
    );
    assert_cst_round_trip(text, None);
}

#[test]
fn cst_body_macrodef_and_pure_markup_groups() {
    let text = concat!(
        "\\newcommand{\\appendixnumbering}[1]{%\n",
        "  \\counterwithin*{#1}{section}%\n",
        "}\n",
        "\\appendixnumbering{equation}\n",
        "\\appendixnumbering{table}\n",
        "\n",
        "{\\raggedright\n",
        "\\addtolength{\\bibsep}{1.35pt}\n",
        "\\bibliography{refs}\n",
        "\\bibliographystyle{plain}\n",
        "}\n",
        "\n",
        "Real prose."
    );
    assert_cst_segments(
        text,
        None,
        &[
            "-Markup: \\newcommand{\\appendixnumbering}",
            "-Markup: {\\raggedright",
            "P: Real prose.",
        ],
    );
    assert_cst_round_trip(text, None);
}

// ── Layer 3: Protector `spans_latex_cst` ───────────────────────────────

#[test]
fn cst_spans_match_standard_latex_protection_and_extensions() {
    fn protect(s: &str) -> Vec<&str> {
        spans_with(s, Mode::Latex, LatexEngine::Cst, None)
            .into_iter()
            .map(|sp| &s[sp.range])
            .collect()
    }
    let mask = |s: &str| -> String {
        Protector::with_engine(Mode::Latex, LatexEngine::Cst).mask(s)
    };

    assert_eq!(
        mask(r"Let $x$ and \(y\) and $$z$$ and \[w\] hold."),
        "Let ⟦0⟧ and ⟦1⟧ and ⟦2⟧ and ⟦3⟧ hold."
    );
    assert_eq!(mask(r"costs \$5 and 100\% sure"), r"costs \$5 and 100\% sure");
    assert_eq!(mask(r"a\\$x$"), r"a\\⟦0⟧");
    assert_eq!(mask(r"a\\[2pt] b\]"), r"a\\[2pt] b\]");
    assert_eq!(protect(r"$a\$b$ c"), [r"$a\$b$"]);
    assert_eq!(mask("only $5 here"), "only $5 here");
    assert_eq!(mask("a $x\n\ny$"), "a $x\n\ny$");
    assert_eq!(mask("a $x\ny$ b"), "a ⟦0⟧ b");
    assert_eq!(
        protect(r"\cite[{a]b}]{k{1}} \crefrange{a}{b} \nolinkurl{/api/x}"),
        [r"\cite[{a]b}]{k{1}}", r"\crefrange{a}{b}", r"\nolinkurl{/api/x}"]
    );
    assert_eq!(
        mask(r"Code at \url{https://x.org/a%20b} and \href{https://y.org}{see $x$}."),
        "Code at ⟦0⟧ and ⟦1⟧{see ⟦2⟧}."
    );
    assert_eq!(
        mask("First line. % note\nSecond \\verb|$x$| and ⟦3⟧."),
        "First line. ⟦0⟧\nSecond ⟦1⟧ and ⟦2⟧."
    );
    // Nested math inside `\text{...}` stays ONE balanced math span!
    assert_eq!(
        protect(r"We know $\text{if $x > 0$}$ holds."),
        [r"$\text{if $x > 0$}$"]
    );
    // Literal `%` inside `$p=5%$` still closes cleanly (compose safety).
    assert_eq!(
        protect(r"at $p=5%$ now, 5% up."),
        ["$p=5%$", "% up."]
    );
    // Inline math environment protected; unclosed math env stays text.
    let inline_eq = "We allocate \\begin{equation} x = 1 \\end{equation} here.";
    assert_eq!(mask(inline_eq), "We allocate ⟦0⟧ here.");
    assert_eq!(
        mask("Before \\begin{equation} x = 1"),
        "Before \\begin{equation} x = 1"
    );
    // Custom math env from PreambleIndex is protected by Protector::with_preamble!
    let idx = PreambleIndex::from_latex(r"\newenvironment{myeq}{\begin{equation}}{\end{equation}}");
    let mut p = Protector::with_engine(Mode::Latex, LatexEngine::Cst).with_preamble(idx);
    assert_eq!(
        p.mask("Inline \\begin{myeq} a = b \\end{myeq} works."),
        "Inline ⟦0⟧ works."
    );
    // Raw tikzpicture / verbatim containing `%` round-trips identically through Protector.
    let tikz = "Before \\begin{tikzpicture}\n\\draw (0,0); %\n\\end{tikzpicture} after.";
    let mut p2 = Protector::with_engine(Mode::Latex, LatexEngine::Cst);
    let m2 = p2.mask(tikz);
    assert_eq!(p2.restore(&m2).unwrap(), tikz);
}

#[test]
fn cst_twocolumn_midline_float_and_multi_arg_wrapper() {
    // \twocolumn[{...}] with tikzpicture & blank lines.
    let twocol = concat!(
        "\\twocolumn[\n",
        "\\icmlsetsymbol{equal}{*}\n",
        "\n",
        "\\begin{tikzpicture}\n",
        "\\draw (0,0) -- (1,1);%\n",
        "\\end{tikzpicture}\n",
        "]\n",
        "Body prose."
    );
    let segs = check_cst_invariants(twocol, None);
    let trans: Vec<&str> = segs
        .iter()
        .filter(|s| s.kind.is_translatable())
        .map(|s| s.content(twocol))
        .collect();
    assert_eq!(trans, vec!["Body prose."]);
    assert_cst_round_trip(twocol, None);

    // Mid-line `\begin{figure*}` after prose splits cleanly and extracts caption.
    let midline_fig = concat!(
        "We evaluate on two datasets. \\begin{figure*}[t]\n",
        "  \\centering\n",
        "  \\includegraphics{a.pdf}\n",
        "  \\caption{Qualitative results.}\n",
        "\\end{figure*}\n",
        "Next section."
    );
    assert_cst_segments(
        midline_fig,
        None,
        &[
            "P: We evaluate on two datasets.",
            "-Float: \\centering",
            "CAP: Qualitative results.",
            "-Float: \\end{figure*}",
            "P: Next section.",
        ],
    );
    assert_cst_round_trip(midline_fig, None);

    // Multi-arg wrapper where `#3` appears before `#1` and `#2` in definition body.
    let multi_arg = concat!(
        "\\newcommand{\\examplebox}[3]{%\n",
        "  \\begin{figure*}[t]\\fbox{\\begin{minipage}{\\linewidth}#3\\end{minipage}}\\caption{#1}\\label{#2}\\end{figure*}\n",
        "}\n",
        "\\examplebox{Title}{fig:ex}{\n",
        "First paragraph.\n",
        "\n",
        "Second paragraph.\n",
        "}\n"
    );
    let idx = PreambleIndex::from_latex(multi_arg);
    assert_eq!(
        idx.macro_role("examplebox"),
        Some(MacroRole::TransparentWrapper { text_arg_index: 2 })
    );
    let segs = check_cst_invariants(multi_arg, Some(&idx));
    let paras: Vec<&str> = segs
        .iter()
        .filter(|s| s.kind == SegmentKind::Paragraph)
        .map(|s| s.content(multi_arg))
        .collect();
    assert_eq!(paras, vec!["First paragraph.", "Second paragraph."]);
    assert_cst_round_trip(multi_arg, Some(idx));

    // `\BeforeBeginEnvironment` with unbalanced `\begingroup` + `\setcitestyle{numbers,sort&compress}`.
    let hooks = concat!(
        "\\setcitestyle{numbers,sort&compress}\n",
        "\\BeforeBeginEnvironment{prop}{\\begingroup\n",
        "  \\setlength{\\topsep}{2pt}}\n",
        "\\AfterEndEnvironment{prop}{\\endgroup}\n",
        "Hello."
    );
    assert_cst_segments(hooks, None, &["-Markup: \\setcitestyle", "P: Hello."]);
    assert_cst_round_trip(hooks, None);
}

#[test]
fn cst_tcolorbox_mdframed_listings_and_verbatim_defs() {
    // Fix 1a: `\newtcolorbox` inside `\begingroup` (real arXiv 2612.40708 pattern).
    let tcb = concat!(
        "\\begingroup\n",
        "\\newtcolorbox{FoFAppendixPanel}[1]{%\n",
        "  enhanced,breakable,sharp corners,\n",
        "  colback=white,colframe=black!35,\n",
        "  title={#1}\n",
        "}\n",
        "\\newtcolorbox[auto counter]{CodeBox}[1]{listing only, colback=gray!5}\n",
        "\\newmdenv[linecolor=blue]{notebox}\n",
        "\\tcbset{colback=white}\n",
        "\\tcbuselibrary{breakable}\n",
        "\\mdfdefinestyle{mystyle}{linecolor=red}\n",
        "\\lstdefinestyle{promptinner}{basicstyle=\\ttfamily}\n",
        "\\lstset{breaklines=true}\n",
        "\\newtcblisting{promptbox}{%\n",
        "  breakable, listing only, listing style=promptinner,\n",
        "  colback=gray!8\n",
        "}\n",
        "\\lstnewenvironment{pycode}[1][]{\\lstset{language=Python,#1}}{}\n",
        "\\DefineVerbatimEnvironment{myverb}{Verbatim}{fontsize=\\small}\n",
        "\\subsection{Initial Agent Prompts}\n",
        "Real prose here.\n",
        "\\begin{promptbox}\n",
        "## Example & topics (raw code)\n",
        "\\end{promptbox}\n",
        "\\begin{CodeBox}{x}\n",
        "a & b\n",
        "\\end{CodeBox}\n",
        "\\begin{myverb}\n",
        "verbatim & text\n",
        "\\end{myverb}\n",
        "\\begin{FoFAppendixPanel}{Panel Title}\n",
        "Panel prose.\n",
        "\\end{FoFAppendixPanel}\n",
        "\\endgroup\n"
    );
    let idx = PreambleIndex::from_latex(tcb);
    assert_eq!(idx.env_role("FoFAppendixPanel"), Some(EnvRole::Transparent));
    assert_eq!(idx.env_role("notebox"), Some(EnvRole::Transparent));
    assert_eq!(
        idx.env_role("CodeBox"),
        Some(EnvRole::Skip(SkipReason::Code))
    );
    assert_eq!(
        idx.env_role("promptbox"),
        Some(EnvRole::Skip(SkipReason::Code))
    );
    assert_eq!(
        idx.env_role("pycode"),
        Some(EnvRole::Skip(SkipReason::Code))
    );
    assert_eq!(
        idx.env_role("myverb"),
        Some(EnvRole::Skip(SkipReason::Code))
    );

    let segs = check_cst_invariants(tcb, Some(&idx));
    let trans: Vec<(SegmentKind, &str)> = segs
        .iter()
        .filter(|s| s.kind.is_translatable())
        .map(|s| (s.kind, s.content(tcb)))
        .collect();
    // `colback=white` and all custom listing/verbatim bodies must NOT appear in translatable prose!
    assert_eq!(
        trans,
        vec![
            (SegmentKind::Heading { level: 3 }, "Initial Agent Prompts"),
            (SegmentKind::Paragraph, "Real prose here."),
            (SegmentKind::Paragraph, "{Panel Title}\nPanel prose."),
        ]
    );
    assert_cst_round_trip(tcb, Some(idx));
}

#[test]
fn cst_prefix_chain_csname_defs_and_let() {
    // Fix 2: `\expandafter\gdef\csname...\endcsname{...}` + `\protected\gdef` + `\let`
    // (real arXiv 2612.40204 `clock_table.tex` pattern).
    let text = concat!(
        "\\definecolor{ink}{HTML}{1F1F1E}\n",
        "\\ifdefined\\condh\\else\\newlength{\\condh}\\fi\n",
        "\\let\\WriteBookmarks\\relax\n",
        "\\protected\\gdef\\condicon#1{\\settoheight{\\condh}{\\faSquare}\\csname condicon-#1\\endcsname}\n",
        "\\expandafter\\gdef\\csname condicon-stairs\\endcsname{\\tikz[baseline=0pt]\\fill (0,0) -- (1,0) -- cycle;}\n",
        "\\begin{tikzpicture}\n",
        "\\draw (0,0) -- (1,1);\n",
        "\\end{tikzpicture}\\endinput\n"
    );
    let segs = check_cst_invariants(text, None);
    assert!(
        segs.iter().all(|s| !s.kind.is_translatable()),
        "Expected zero translatable prose in pure TikZ macro/picture file, got: {segs:#?}"
    );
}

#[test]
fn cst_whitespace_before_args_and_body_metadata_and_vbox_and_icmltitle() {
    // Fix 3: Elsevier `cas-dc` `\title [mode = title]{...}` + `\author[1]{...}[orcid=...]` + `\affiliation`.
    let elsevier = concat!(
        "\\begin{document}\n",
        "\\let\\WriteBookmarks\\relax\n",
        "\\title [mode = title]{TailNLG: A Multilingual Benchmark}\n",
        "\\author[1]{Lia Draetta}[orcid=0009-0004-6479-5882]\n",
        "\\cormark[1]\n",
        "\\ead{lia@example.edu}\n",
        "\\affiliation[1]{organization={University of Turin},\n",
        "  city={Turin},\n",
        "  country={Italy}}\n",
        "\\section [Short]{Introduction}\n",
        "Body text.\n",
        "\\end{document}"
    );
    assert_cst_segments(
        elsevier,
        None,
        &[
            "-Preamble: \\begin{document}",
            "-Markup: \\let\\WriteBookmarks\\relax",
            "H1: TailNLG: A Multilingual Benchmark",
            "-Markup: \\author[1]{Lia Draetta}[orcid=0009-0004-6479-5882]",
            "H2: Introduction",
            "P: Body text.",
            "-Markup: \\end{document}",
        ],
    );
    assert_cst_round_trip(elsevier, None);

    // Fix 4a: multi-line IEEE `\author{\n ... \thanks{...}\n}` in body is skipped cleanly.
    let ieee_author = concat!(
        "\\begin{document}\n",
        "\\title{My Paper Title}\n",
        "\\author{\n",
        "Alice Smith,\n",
        "Bob Jones\n",
        "\\thanks{Supported by Grant 123.\n",
        "}\n",
        "}\n",
        "Real body.\n",
        "\\end{document}"
    );
    assert_cst_segments(
        ieee_author,
        None,
        &[
            "-Preamble: \\begin{document}",
            "H1: My Paper Title",
            "-Markup: \\author{",
            "P: Real body.",
            "-Markup: \\end{document}",
        ],
    );
    assert_cst_round_trip(ieee_author, None);

    // Fix 4b: `\twocolumn[%\n \vbox to \titlebox{% ... }%\n]` leaves zero dangling `}%`.
    let vbox = concat!(
        "\\twocolumn[%\n",
        "  \\vbox to \\titlebox{%\n",
        "    \\hsize\\textwidth\n",
        "    \\linewidth\\hsize\n",
        "    \\vskip 0.625in minus 0.125in\n",
        "    \\centering\n",
        "    {\\LARGE\\bf SplatWorlds Title\\par}%\n",
        "    \\vskip 0.1in plus 0.5fil minus 0.05in\n",
        "  }%\n",
        "]\n",
        "\\section{Method}\n",
        "Text."
    );
    let segs = check_cst_invariants(vbox, None);
    for s in &segs {
        if s.kind.is_translatable() {
            let c = s.content(vbox);
            assert!(!c.contains("\\vbox"), "leaked \\vbox: {c}");
            assert!(!c.lines().any(|l| l.trim() == "}%"), "dangling closer: {c}");
        }
    }
    assert_cst_round_trip(vbox, None);

    // Fix 4c: `\icmltitle{\texorpdfstring{...\begin{tabular}...\end{tabular}}{...}}` never leaks tabular.
    let icml = concat!(
        "\\twocolumn[\n",
        "\\icmltitle{\\texorpdfstring{\\raisebox{0pt}{\\includegraphics{a.pdf}}\\begin{tabular}{c}Line 1\\\\\n",
        "Line 2\\end{tabular}}{Line 1: Line 2}}\n",
        "\\icmlsetsymbol{equal}{*}\n",
        "]\n",
        "Main text."
    );
    let segs = check_cst_invariants(icml, None);
    let trans: Vec<&str> = segs
        .iter()
        .filter(|s| s.kind.is_translatable())
        .map(|s| s.content(icml))
        .collect();
    assert_eq!(trans, vec!["Main text."]);
    assert_cst_round_trip(icml, None);
}

#[test]
fn cst_unclosed_brace_recovery_and_preamble_free_wrapped_math() {
    // Half-typed unclosed `{` never swallows subsequent paragraphs across blank lines.
    let half_typed = "First \\textbf{unclosed\n\nSecond paragraph.\n\nThird \\emph{closed}.";
    assert_cst_segments(
        half_typed,
        None,
        &[
            "P: First \\textbf{unclosed",
            "P: Second paragraph.",
            "P: Third \\emph{closed}.",
        ],
    );

    // Pathological 300 unclosed `{` followed by one closed `{ok}` stays O(N) & 100% lossless.
    let many_unclosed = format!("{}{{ok}}\n\nAfter.", "{".repeat(300));
    let segs = check_cst_invariants(&many_unclosed, None);
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[1].content(&many_unclosed), "After.");

    // Unknown bare 0-arg declaration (`\smalleq`) without preamble is absorbed
    // into the wrapped math/table/float segment cleanly.
    let no_preamble_wrap = concat!(
        "Before\n",
        "{\\smalleq\\begin{equation}\n",
        "  x = 1\n",
        "\\end{equation}}%\n",
        "Middle\n",
        "{\\tighteq\n",
        "\\setlength{\\abovedisplayskip}{3pt}\n",
        "\\begin{align*}\n",
        "  a &= b\n",
        "\\end{align*}\n",
        "}%\n",
        "After."
    );
    assert_eq!(
        cst_kinds(no_preamble_wrap, None),
        [P, skip(SkipReason::Math), P, skip(SkipReason::Math), P]
    );
    assert_cst_round_trip(no_preamble_wrap, None);
}

#[test]
fn segment_with_and_document_model_engine_dispatch() {
    let text = "\\revised{\nPara one.\n\nPara two.\n}";
    let legacy = segment_with(text, Mode::Latex, LatexEngine::Legacy, None);
    let cst = segment_with(text, Mode::Latex, LatexEngine::Cst, None);
    assert_ne!(legacy, cst);

    let mut doc = DocumentModel::with_engine(1, LatexEngine::Cst);
    assert_eq!(doc.latex_engine(), LatexEngine::Cst);
    assert!(doc.preamble().is_none());
    let pre = PreambleIndex::from_latex(r"\newcommand{\revised}[1]{\textcolor{blue}{#1}}");
    doc.set_preamble(Some(pre.clone()));
    assert_eq!(doc.preamble(), Some(&pre));
    doc.apply(text.to_owned(), Mode::Latex);
    assert_eq!(doc.segments().len(), cst.len());
}

// ── Optional Local arXiv Corpus Verification (run with `-- --ignored --nocapture`) ──

#[test]
#[ignore = "needs local arXiv corpus in temp/arxiv-corpus"]
fn arxiv_corpus_cst_ab_check() {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("temp")
        .join("arxiv-corpus")
        .join("papers");

    fn collect_tex(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            if p.is_dir() {
                collect_tex(&p, out);
            } else if p
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("tex"))
            {
                out.push(p);
            }
        }
    }

    fn detect_leaks(raw: &str, preamble: Option<&PreambleIndex>) -> Vec<(&'static str, String)> {
        const SKIP_OR_FLOAT: &[&str] = &[
            "equation", "align", "alignat", "xalignat", "xxalignat", "gather", "multline",
            "flalign", "eqnarray", "displaymath", "math", "subequations", "empheq",
            "IEEEeqnarray", "dmath", "dgroup", "dseries", "darray", "numcases", "subnumcases",
            "cases", "dcases", "rcases", "drcases", "aligned", "alignedat", "gathered", "split",
            "matrix", "pmatrix", "bmatrix", "Bmatrix", "vmatrix", "Vmatrix", "smallmatrix",
            "psmallmatrix", "bsmallmatrix", "tabular", "tabularx", "tabulary", "longtable",
            "array", "algorithm", "algorithmic", "algorithm2e", "verbatim", "Verbatim",
            "lstlisting", "minted", "comment", "tikzpicture", "thebibliography", "figure", "table",
            "wrapfigure", "wraptable", "sidewaysfigure", "sidewaystable", "subfigure", "subtable",
        ];
        let mut stripped = String::with_capacity(raw.len());
        let mut pos = 0;
        for sp in spans_with(raw, Mode::Latex, LatexEngine::Cst, preamble) {
            if matches!(
                sp.kind,
                SpanKind::Math | SpanKind::Code | SpanKind::Command | SpanKind::Comment
            ) {
                stripped.push_str(&raw[pos..sp.range.start]);
                stripped.push(' ');
                pos = sp.range.end;
            }
        }
        stripped.push_str(&raw[pos..]);

        let mut found = Vec::new();
        for marker in ["\\begin{", "\\end{"] {
            let mut rest = stripped.as_str();
            while let Some(at) = rest.find(marker) {
                let after = &rest[at + marker.len()..];
                if let Some(close) = after.find('}') {
                    let env_raw = after[..close].trim();
                    let env_base = env_raw.trim_end_matches('*');
                    if SKIP_OR_FLOAT.contains(&env_base) {
                        found.push(("bare_skip_env", format!("{marker}{env_raw}}}")));
                        break;
                    }
                    rest = &after[close + 1..];
                } else {
                    break;
                }
            }
        }
        {
            let mut depth = 0isize;
            let mut min_depth = 0isize;
            let mut chars = stripped.chars();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => {
                        let _ = chars.next();
                    }
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        min_depth = min_depth.min(depth);
                    }
                    _ => {}
                }
            }
            if min_depth < 0 || depth != 0 {
                found.push((
                    "unbalanced_braces",
                    format!("final_depth={depth}, min_depth={min_depth}"),
                ));
            }
        }
        {
            let mut chars = stripped.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    let _ = chars.next();
                } else if c == '&' {
                    found.push(("bare_ampersand", "unescaped '&'".into()));
                    break;
                }
            }
        }
        for line in raw.lines() {
            let t = line.trim();
            if matches!(t, "}" | "}%" | "\\endgroup" | "\\endgroup%")
                || (t.contains("\\end{") && t.contains("}}"))
            {
                found.push(("dangling_wrapper", format!("line `{t}`")));
                break;
            }
        }
        found
    }

    let mut paper_dirs: Vec<PathBuf> = fs::read_dir(&root)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    paper_dirs.sort();

    let mut total_files = 0usize;
    let mut total_segs = 0usize;
    let mut total_trans = 0usize;
    let mut leaks: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut leak_details = Vec::new();
    let mut roundtrip_failures = Vec::new();

    for paper_dir in &paper_dirs {
        let paper_id = paper_dir.file_name().unwrap().to_string_lossy().into_owned();
        let mut tex_files = Vec::new();
        collect_tex(paper_dir, &mut tex_files);

        // Build merged project PreambleIndex across all `.tex` files in the paper.
        let mut project_preamble = PreambleIndex::default();
        let mut decoded = Vec::new();
        for tf_path in &tex_files {
            if let Ok(bytes) = fs::read(tf_path)
                && let Ok(tf) = crate::TextFile::decode(bytes)
            {
                project_preamble.merge(&PreambleIndex::from_latex(tf.text()));
                decoded.push((tf_path.clone(), tf));
            }
        }

        for (tf_path, tf) in &decoded {
            total_files += 1;
            let text = tf.text();
            let rel = tf_path
                .strip_prefix(paper_dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");

            // 1. Lossless CST + Hard invariants.
            let segs = check_cst_invariants(text, Some(&project_preamble));
            total_segs += segs.len();

            // 2. Leak detection + Protector identity.
            for s in &segs {
                if !s.kind.is_translatable() {
                    continue;
                }
                total_trans += 1;
                let orig = s.content(text);
                if orig.trim().is_empty() {
                    continue;
                }
                for (cat, detail) in detect_leaks(orig, Some(&project_preamble)) {
                    *leaks.entry(cat).or_insert(0) += 1;
                    let line_no = text[..s.content.start].bytes().filter(|&b| b == b'\n').count() + 1;
                    let preview: String = orig.replace('\n', " ⏎ ").chars().take(80).collect();
                    leak_details.push(format!("{paper_id}/{rel}:{line_no} [{cat}] {detail} | {preview}"));
                }
                let mut p = Protector::with_engine(Mode::Latex, LatexEngine::Cst)
                    .with_preamble(project_preamble.clone());
                let masked = p.mask(orig);
                let restored = p.restore(&masked).unwrap();
                assert_eq!(restored, orig, "Protector identity failed on {paper_id}/{rel}");
            }

            // 3. Synthetic EN -> ZH -> EN compose round-trip on the whole file!
            let mut en = DocumentModel::with_engine(1, LatexEngine::Cst);
            en.set_preamble(Some(project_preamble.clone()));
            en.apply(text.to_owned(), Mode::Latex);
            match compose(&en, |seg| {
                Some(Insert::machine(fake_zh(seg.segment.content(en.text()))))
            }) {
                Ok(zh) => {
                    let mut zh_doc = DocumentModel::with_engine(1000, LatexEngine::Cst);
                    zh_doc.set_preamble(Some(project_preamble.clone()));
                    zh_doc.apply(zh.text.clone(), Mode::Latex);
                    let originals = pair_index(zh.pairs);
                    match compose(&zh_doc, |seg| {
                        originals
                            .get(seg.segment.content(zh_doc.text()))
                            .cloned()
                            .map(Insert::exact)
                    }) {
                        Ok(back) if back.text == text => {}
                        Ok(_) => roundtrip_failures.push(format!("{paper_id}/{rel}: mismatch")),
                        Err(e) => roundtrip_failures.push(format!("{paper_id}/{rel}: back err {e}")),
                    }
                }
                Err(e) => roundtrip_failures.push(format!("{paper_id}/{rel}: zh err {e}")),
            }
        }
    }

    let total_leaks: usize = leaks.values().sum();
    eprintln!(
        "\n=== CST arXiv Corpus Check ===\n\
         Files: {total_files} | Segments: {total_segs} ({total_trans} translatable)\n\
         Round-trip failures: {}\n\
         Total leaks: {total_leaks} ({leaks:?})",
        roundtrip_failures.len()
    );
    for d in &leak_details {
        eprintln!("  LEAK: {d}");
    }
    for r in &roundtrip_failures {
        eprintln!("  RT_FAIL: {r}");
    }
    assert!(
        roundtrip_failures.is_empty(),
        "Round-trip failures: {roundtrip_failures:#?}"
    );
}

/// A display formula not closed yet (being typed) leaves the formulas of
/// the paragraphs after it formulas.
#[test]
fn an_unclosed_display_formula_ends_with_its_paragraph() {
    for (open, close) in [("$$", "$$"), ("\\[", "\\]")] {
        let text = format!(
            "Before {open} x + y\n\nNext we have {open} a = b {close} here.\n\nLast {open} c = d {close} too.\n"
        );
        let spans = spans_latex_cst(&text, None);
        for formula in ["a = b", "c = d"] {
            let at = text.find(formula).unwrap();
            assert!(
                spans
                    .iter()
                    .any(|s| s.range.start <= at && at + formula.len() <= s.range.end),
                "{open}: {formula} is not protected: {spans:?}"
            );
        }
    }
}

/// Unclosed brackets inside each other are read in linear time.
#[test]
fn nested_unclosed_brackets_stay_fast() {
    let text = "\\twocolumn[ a\n\n".repeat(26) + "End.\n";
    let start = std::time::Instant::now();
    let cst = parse_cst(&text);
    assert_eq!(cst.reconstruct_text(&text), text);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "took {:?}",
        start.elapsed()
    );
}
