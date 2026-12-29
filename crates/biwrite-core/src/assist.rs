//! The writing assistant's pure logic: which skill documents a task uses,
//! the prompt for a target text, reading the model's answer, a word-level
//! diff of a revision, and finding the paragraph or sentence around a
//! position (a click in the editor or in the PDF preview).
//!
//! The target is sent with its protected spans (math, citations,
//! references) masked as `⟦n⟧`. A revision may drop or repeat one of them
//! when the instruction asks for it, so restoring is lenient and reports
//! what changed instead of failing.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;

use serde::{Deserialize, Serialize};
use similar::{Algorithm, DiffOp, capture_diff_slices};

use crate::glossary::GlossaryEntry;
use crate::lang::{Direction, is_cjk};
use crate::mode::Mode;
use crate::protect::{CLOSE, OPEN, Protector, SpanKind, model_placeholder_at, spans};
use crate::segment::{Segment, SegmentKind, SkipReason, segment};

/// What the assistant is asked to do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Improve the target by the writing rules.
    #[default]
    Polish,
    /// Change the target as the instruction says.
    Edit,
    /// Answer a question about the target or the document.
    Ask,
    /// Write a figure or table (LaTeX or Markdown) to insert at the target.
    Figure,
    /// The author rewrote the paragraph's translation (the instruction):
    /// bring the paragraph in line with it.
    Mirror,
    /// Write new paragraphs as the instruction says, in the manner of the
    /// reference samples, to insert after the target.
    Write,
    /// Make the document compile: fix the errors TeX reports (see
    /// [`crate::repair`], which builds its prompt).
    Fix,
    /// Diagnose and repair the translated (mirror) PDF without altering the
    /// source document (see [`crate::mirror_repair`]).
    FixMirror,
}

impl Action {
    /// Purpose shown in the request log.
    pub fn purpose(self) -> &'static str {
        match self {
            Self::Polish => "polish",
            Self::Edit => "edit",
            Self::Ask => "ask",
            Self::Figure => "figure",
            Self::Mirror => "mirror",
            Self::Write => "write",
            Self::Fix => "fix",
            Self::FixMirror => "fix_mirror",
        }
    }

    /// The answer is new text inserted after the target, not a revision of
    /// it.
    pub fn inserts(self) -> bool {
        matches!(self, Self::Figure | Self::Write)
    }

    /// The skill files the task's system prompt is built from, in order.
    pub fn skill_files(self) -> &'static [&'static str] {
        match self {
            Self::Polish | Self::Edit | Self::Mirror => &["writing-deai.md", "writing-playbook.md"],
            Self::Ask => &[
                "writing-playbook.md",
                "knowledge/paper-anatomy.md",
                "knowledge/storytelling.md",
                "writing-deai.md",
            ],
            Self::Figure => &[
                "figure-style/README.md",
                "knowledge/figure-archetypes.md",
                "figure-style/tables/README.md",
                "figure-style/tables/table_macros.tex",
                "writing-deai.md",
            ],
            Self::Write => &[
                "writing-deai.md",
                "writing-playbook.md",
                "knowledge/paper-anatomy.md",
                "knowledge/storytelling.md",
            ],
            Self::Fix | Self::FixMirror => &[],
        }
    }

    /// [`Self::skill_files`] for a figure that becomes `figure`: a
    /// PowerPoint diagram follows the skill for system and motivation
    /// figures (layout, arrows, type) instead of the one for data figures.
    pub fn skill_files_for(self, figure: FigureFormat) -> &'static [&'static str] {
        match (self, figure) {
            (Self::Figure, FigureFormat::Pptx) => &[
                "paper-figure-pptx/SKILL.md",
                "paper-figure-pptx/references/layout-and-type.md",
                "paper-figure-pptx/references/pptx-native.md",
                "paper-figure-pptx/references/paper-styles.md",
                "knowledge/figure-archetypes.md",
                "writing-deai.md",
            ],
            _ => self.skill_files(),
        }
    }
}

/// What an attached image is for, in a figure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageUse {
    /// A draft of this very figure: redrawn, and corrected against the
    /// author's text.
    #[default]
    Trace,
    /// A figure of another paper: its look alone.
    Style,
}

/// What a figure becomes in a LaTeX document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FigureFormat {
    /// LaTeX source in the document (TikZ, pgfplots, a table).
    #[default]
    Latex,
    /// A PDF of its own drawn with TikZ or pgfplots, included as a file.
    Pdf,
    /// A PowerPoint file of native shapes, included as its PDF.
    Pptx,
}

/// How much of the document goes with the target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// The target only.
    #[default]
    Target,
    /// The target and the paragraphs around it.
    Neighbors,
    /// The whole document.
    Document,
}

/// A skill: its identity, the text of its files, and its icons.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    /// Where it comes from (a repository URL or a folder).
    pub source: String,
    /// Version shown to the user (commit, date).
    pub version: String,
    /// `(path in the skill, content)`.
    pub files: Vec<(String, String)>,
    /// The icons of its icon libraries, for figures drawn for PowerPoint.
    pub icons: Vec<SkillIcon>,
}

/// An icon of a skill's icon library.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillIcon {
    /// How a scene names it.
    pub id: String,
    /// What it stands for (with its tags).
    pub meaning: String,
    /// The library it comes from.
    pub library: String,
    /// The SVG source.
    pub svg: String,
    /// The PNG the library keeps for programs without SVG.
    pub png: Option<Vec<u8>>,
}

/// Most bytes of icon SVG shown to the model as the style to draw in.
const ICON_STYLE_BYTES: usize = 6_000;

impl Skill {
    pub fn file(&self, path: &str) -> Option<&str> {
        self.files
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, c)| c.as_str())
    }
}

/// One assistant request.
#[derive(Clone, Debug, Default)]
pub struct Request<'a> {
    pub action: Action,
    pub mode: Mode,
    /// Which language the author is editing.
    pub direction: Direction,
    /// The text to revise, or the place a figure goes after (may be empty).
    pub target: &'a str,
    /// The edit instruction or the question (empty for polishing).
    pub instruction: &'a str,
    pub before: Option<&'a str>,
    pub after: Option<&'a str>,
    pub document: Option<&'a str>,
    pub doc_note: Option<&'a str>,
    pub glossary: &'a [GlossaryEntry],
    /// Text samples whose style to follow.
    pub references: &'a [String],
    /// The attached reference images, by what each is for.
    pub images: &'a [ImageUse],
    /// Earlier questions and answers in this conversation.
    pub history: &'a [(String, String)],
    /// The packages the document loads (for a figure), when known.
    pub packages: Option<&'a [String]>,
    /// What a figure becomes (LaTeX documents).
    pub figure: FigureFormat,
    /// Openings of the author's own papers: the voice to write in.
    pub voice: &'a [String],
}

/// The messages for a request, and the protector that restores the answer.
#[derive(Debug)]
pub struct Prompt {
    pub system: String,
    pub user: String,
    pub protector: Protector,
}

fn language(direction: Direction, source: bool) -> &'static str {
    match (direction, source) {
        (Direction::EnZh, true) | (Direction::ZhEn, false) => "English",
        _ => "Chinese (Simplified)",
    }
}

fn markup(mode: Mode) -> &'static str {
    match mode {
        Mode::Latex => "LaTeX source",
        Mode::Markdown => "Markdown",
        Mode::Plain => "plain text",
    }
}

/// How to write sub-figures in a document that loads subfig (as IEEE's sample
/// papers do), which has no `subfigure` environment and keeps subcaption
/// from loading.
pub(crate) fn subfigures(packages: &[String]) -> &'static str {
    if packages.iter().any(|p| p == "subfig") {
        " Sub-figures use \\subfloat of the subfig package loaded here, never the subfigure environment, since subcaption cannot be loaded beside it."
    } else {
        ""
    }
}

pub(crate) fn block(out: &mut String, tag: &str, body: &str) {
    out.push_str(&format!("<{tag}>\n{}\n</{tag}>\n\n", body.trim()));
}

/// The system prompt: the assistant's role and the skill's rules (for a
/// figure, those of the format it becomes).
pub fn system_prompt(
    action: Action,
    figure: FigureFormat,
    direction: Direction,
    skill: &Skill,
) -> String {
    let governs = if action == Action::Figure {
        "the figures and the wording you produce"
    } else {
        "the wording you produce"
    };
    let mut out = format!(
        "You are the writing assistant of BiWrite, an editor in which an author writes an academic paper in {} and reads it in {} beside it. Apply the rules below. They come from the {} skill ({}, {}). They govern {governs}. The author decides what the paper claims, so keep the content.\n\n",
        language(direction, true),
        language(direction, false),
        skill.name,
        skill.source,
        skill.version
    );
    for path in action.skill_files_for(figure) {
        if let Some(text) = skill.file(path).filter(|t| !t.trim().is_empty()) {
            out.push_str(&format!(
                "<skill_file path=\"{path}\">\n{}\n</skill_file>\n\n",
                text.trim()
            ));
        }
    }
    out.trim_end().to_owned()
}

/// Build the messages for `req` with the skill's rules.
pub fn build(req: &Request<'_>, skill: &Skill) -> Prompt {
    let action = req.action;
    let mut protector = Protector::new(req.mode);
    let masked = if action.inserts() {
        req.target.trim().to_owned()
    } else {
        protector.mask(req.target.trim())
    };
    let src = language(req.direction, true);
    let other = language(req.direction, false);

    let mut user = String::new();
    if let Some(note) = req.doc_note.filter(|n| !n.trim().is_empty()) {
        block(&mut user, "document_note", note);
    }
    if !req.glossary.is_empty() {
        let lines: Vec<String> = req
            .glossary
            .iter()
            .map(|g| match &g.translation {
                Some(t) => format!("{} → {}", g.term, t),
                None => format!("{} → (keep in English)", g.term),
            })
            .collect();
        block(&mut user, "glossary", &lines.join("\n"));
    }
    if let Some(doc) = req.document {
        block(&mut user, "document", doc);
    } else {
        if let Some(before) = req.before {
            block(&mut user, "context_before", before);
        }
        if let Some(after) = req.after {
            block(&mut user, "context_after", after);
        }
    }
    if action == Action::Figure
        && let Some(packages) = req.packages
    {
        block(&mut user, "loaded_packages", &packages.join(", "));
    }
    let icons = action == Action::Figure
        && req.mode == Mode::Latex
        && req.figure == FigureFormat::Pptx
        && !skill.icons.is_empty();
    if icons {
        let list: Vec<String> = skill
            .icons
            .iter()
            .map(|i| format!("{}: {}", i.id, i.meaning))
            .collect();
        block(&mut user, "icons", &list.join("\n"));
        // A few sources (the starter library's first), to draw new ones alike.
        let mut style = String::new();
        let mut shown: Vec<&SkillIcon> = skill
            .icons
            .iter()
            .filter(|i| i.library == "starter")
            .collect();
        shown.extend(skill.icons.iter().filter(|i| i.library != "starter"));
        for icon in shown {
            if style.len() + icon.svg.len() > ICON_STYLE_BYTES {
                break;
            }
            style.push_str(&format!("<!-- {} -->\n{}\n", icon.id, icon.svg.trim()));
        }
        if !style.is_empty() {
            block(&mut user, "icon_style", &style);
        }
    }
    // The author's own voice, for the tasks that write the author's text.
    let voiced = matches!(
        action,
        Action::Polish | Action::Edit | Action::Mirror | Action::Write
    ) && !req.voice.is_empty();
    if voiced {
        for (i, sample) in req.voice.iter().enumerate() {
            user.push_str(&format!(
                "<voice_sample n=\"{}\">\n{}\n</voice_sample>\n\n",
                i + 1,
                sample.trim()
            ));
        }
    }
    for (i, sample) in req.references.iter().enumerate() {
        user.push_str(&format!(
            "<reference_text n=\"{}\">\n{}\n</reference_text>\n\n",
            i + 1,
            sample.trim()
        ));
    }
    if !req.history.is_empty() {
        let turns: Vec<String> = req
            .history
            .iter()
            .map(|(q, a)| format!("Q: {}\nA: {}", q.trim(), a.trim()))
            .collect();
        block(&mut user, "conversation", &turns.join("\n\n"));
    }
    if !masked.is_empty() {
        block(&mut user, "target", &masked);
    }
    if !req.instruction.trim().is_empty() {
        block(&mut user, "instruction", req.instruction);
    }

    let kind = markup(req.mode);
    // Polishing with an instruction revises as it asks.
    let instructed = !req.instruction.trim().is_empty();
    let task = match action {
        Action::Polish if !instructed => format!(
            "Polish the text in <target>, {kind} written in {src}, by the rules. Change only what the rules require. Keep claims, numbers, citations and terms, and keep every part that already follows the rules word for word."
        ),
        Action::Polish | Action::Edit => format!(
            "Revise the text in <target>, {kind} written in {src}, as <instruction> asks, and follow the rules in what you write. Change nothing the instruction does not require."
        ),
        Action::Ask => format!(
            "Answer the question in <instruction> about the text in <target>{}. Answer what is asked, concretely, and quote the text where that helps. Give no rewritten version of the text. Answer in the language of the question.",
            if req.document.is_some() {
                " and the document"
            } else {
                ""
            }
        ),
        Action::Mirror => format!(
            "The author rewrote the {other} version of the text in <target>; the new {other} version is in <instruction>. Revise <target>, {kind} written in {src}, so that it says what the new {other} version says. Keep every part the new version does not change word for word, with its terms, commands, citations and math, and follow the rules in the wording you write."
        ),
        Action::Figure if req.mode == Mode::Latex && req.figure == FigureFormat::Pptx => format!(
            "Draw the figure that <instruction> asks for as a diagram for PowerPoint: boxes with text, arrows between them and framed groups. It goes after the text in <target>. Follow the skill's rules for system and motivation figures in the scene: the layout archetype, the arrows, the type sizes, the colours and the checks. Its parts on scripts, icon files, SVG pictures and merging files do not apply here, since BiWrite writes the file from the scene. {SIZES} Keep it clean: boxes of a row aligned and of equal height, even gaps, few colours used for meaning, and text that fits its box (a line of 8 pt text holds about 2.5 characters per centimetre)."
        ),
        Action::Figure if req.mode == Mode::Latex && req.figure == FigureFormat::Pdf => format!(
            "Draw the figure that <instruction> asks for in TikZ or pgfplots, following the figure rules. It becomes a PDF of its own, built with the standalone class, and is included after the text in <target>. {SIZES}"
        ),
        Action::Figure => match req.mode {
            Mode::Latex if req.packages.is_some() => format!(
                "Write the LaTeX for the figure or table that <instruction> asks for, following the figure and table rules. It is inserted after the text in <target>. Give it a caption and a \\label. Prefer the packages in <loaded_packages>; beyond them use only common ones (tikz, pgfplots, booktabs, graphicx, multirow, xcolor), never \\usepackage, and name any package it needs that is not loaded in the change notes.{} {COLOURS}",
                subfigures(req.packages.unwrap_or_default())
            ),
            Mode::Latex => format!(
                "Write the LaTeX for the figure or table that <instruction> asks for, following the figure and table rules. It is inserted after the text in <target>. Use only common packages (tikz, pgfplots, booktabs, graphicx), give it a caption and a \\label, and make it compile on its own inside the document. {COLOURS}"
            ),
            _ => format!(
                "Write the {kind} table or figure description that <instruction> asks for, following the figure and table rules. It is inserted after the text in <target>."
            ),
        },
        Action::Write => format!(
            "Write new {kind} in {src} as <instruction> asks: the content, how many paragraphs and how long they are. It is inserted after the text in <target>, so it continues from there (<target> may be empty). Follow the rules. Write about the author's subject as the instruction and the context give it, and never invent results, numbers or citations the author did not give: leave a clearly marked placeholder such as [result] instead."
        ),
        // Built by `repair::fix_prompt` / `mirror_repair::fix_prompt` instead.
        Action::Fix | Action::FixMirror => String::new(),
    };
    user.push_str(&task);
    if req.document.is_some() || req.before.is_some() || req.after.is_some() {
        user.push_str(" The document and context blocks are for reference: change only <target>.");
    }
    if !req.glossary.is_empty() {
        user.push_str(" Use the glossary renderings.");
    }
    if voiced {
        user.push_str(" The <voice_sample> blocks are from the author's own papers: write in the voice they show (sentence length and rhythm, how claims are made, the terms), as the rules on matching a voice say. Take their manner, never their content.");
    }
    if !req.references.is_empty() && action == Action::Write {
        user.push_str(" The <reference_text> blocks are papers whose writing to imitate closely: how a paragraph opens and closes, how claims are set up and supported, sentence patterns and length, the level of terms. Take their manner, not their content: never copy their sentences, claims, numbers or citations.");
    } else if !req.references.is_empty() {
        user.push_str(" The <reference_text> blocks show the style to follow (wording, sentence length, structure). Do not copy their content.");
    }
    if icons {
        user.push_str(" Put icons of <icons> in by their id (the \"icon\" of a node, its own box) where one shows data, a model, an operation or a result, in space the layout already has, and label them with text nodes beside them. Leave out icons that show nothing. When no icon of <icons> shows a thing, draw one in \"svgs\" in the style of <icon_style>: the same canvas, stroke width, colours, corners and detail.");
    }
    if !req.images.is_empty() && action == Action::Figure && req.mode == Mode::Latex {
        user.push_str(&image_task(req.images, req.figure));
    } else if !req.images.is_empty() {
        user.push_str(" The attached images are references the author chose: follow their layout and style where the task allows.");
    }
    if masked.contains('⟦') {
        let blocks = if action == Action::Mirror {
            "<revision>"
        } else {
            "<revision> and <translation>"
        };
        user.push_str(&format!(" Each ⟦n⟧ in <target> stands for protected text such as math, a citation or a reference: keep every one in {blocks} unchanged, unless the instruction asks to remove it, and never invent a new one."));
    }
    match req.mode {
        Mode::Latex => user.push_str(
            " The text is LaTeX source: keep its commands, environments and escapes such as \\% as they are.",
        ),
        Mode::Markdown => user.push_str(" The text is Markdown: keep its markup."),
        Mode::Plain => {}
    }
    // A traced draft is checked against the text: the notes name what changed.
    let figure_notes = if traced(req) {
        "at most five short lines in Chinese naming each correction made to the traced draft and its reason, or saying it needed none"
    } else {
        "at most three short lines in Chinese describing the figure"
    };
    let format = match action {
        Action::Mirror => format!(
            "\n\nReply in exactly this form:\n<revision>\nthe revised text in {src}, ready to replace <target>\n</revision>\n<changes_zh>\nat most three short lines in Chinese on what changed\n</changes_zh>\n<changes_en>\nthe same in English\n</changes_en>"
        ),
        Action::Polish | Action::Edit => format!(
            "\n\nReply in exactly this form:\n<revision>\nthe revised text in {src}, ready to replace <target>\n</revision>\n<translation>\na faithful {other} translation of the revised text\n</translation>\n<changes_zh>\nat most three short lines in Chinese on what changed and why\n</changes_zh>\n<changes_en>\nthe same in English\n</changes_en>\nIf nothing should change, return the text unchanged in <revision> and say so in the change notes."
        ),
        Action::Ask => "\n\nReply with the answer in <answer>…</answer>.".to_owned(),
        Action::Figure if req.mode == Mode::Latex && req.figure == FigureFormat::Pptx => format!(
            "\n\nReply in exactly this form:\n<name>\na short file name of letters, digits and dashes\n</name>\n<scene>\n{SCENE_FORMAT}\n</scene>\n<caption>\nthe caption in {src}\n</caption>\n<translation>\nthe caption in {other}\n</translation>\n<changes_zh>\n{figure_notes}\n</changes_zh>\n<changes_en>\nthe same in English\n</changes_en>"
        ),
        Action::Figure if req.mode == Mode::Latex && req.figure == FigureFormat::Pdf => format!(
            "\n\nReply in exactly this form:\n<name>\na short file name of letters, digits and dashes\n</name>\n<revision>\nthe picture alone, from \\begin{{tikzpicture}} to \\end{{tikzpicture}}\n</revision>\n<preamble>\nthe \\usepackage and \\usetikzlibrary lines it needs, one per line\n</preamble>\n<caption>\nthe caption in {src}\n</caption>\n<translation>\nthe caption in {other}\n</translation>\n<changes_zh>\n{figure_notes}\n</changes_zh>\n<changes_en>\nthe same in English\n</changes_en>"
        ),
        Action::Figure => format!(
            "\n\nReply in exactly this form:\n<revision>\nthe source to insert\n</revision>\n<translation>\nthe caption in {other}\n</translation>\n<changes_zh>\n{figure_notes}\n</changes_zh>\n<changes_en>\nthe same in English\n</changes_en>"
        ),
        Action::Write => format!(
            "\n\nReply in exactly this form:\n<revision>\nthe new text in {src}, paragraphs separated by a blank line\n</revision>\n<translation>\na faithful {other} translation, paragraph for paragraph, separated the same way\n</translation>\n<changes_zh>\nat most three short lines in Chinese on what the text says and which features of the references it follows\n</changes_zh>\n<changes_en>\nthe same in English\n</changes_en>"
        ),
        Action::Fix | Action::FixMirror => String::new(),
    };
    user.push_str(&format);
    Prompt {
        system: system_prompt(action, req.figure, req.direction, skill),
        user,
        protector,
    }
}

/// A figure drawn from a draft image the author attached.
fn traced(req: &Request) -> bool {
    req.action == Action::Figure && req.mode == Mode::Latex && req.images.contains(&ImageUse::Trace)
}

/// The attached images numbered `numbers` (from 1) of `n`, as the subject
/// of a sentence, and whether it is plural.
fn images_named(numbers: &[usize], n: usize) -> (String, bool) {
    match numbers {
        _ if n == 1 => ("The attached image".to_owned(), false),
        [one] => (format!("Attached image {one}"), false),
        [rest @ .., last] => {
            let rest: Vec<String> = rest.iter().map(ToString::to_string).collect();
            (
                format!("Attached images {} and {last}", rest.join(", ")),
                true,
            )
        }
        [] => (String::new(), false),
    }
}

/// What a figure takes from the attached images: a draft of this figure is
/// redrawn and corrected against the author's text, a figure of another
/// paper gives its look alone.
fn image_task(images: &[ImageUse], figure: FigureFormat) -> String {
    let numbers = |kind: ImageUse| -> Vec<usize> {
        images
            .iter()
            .enumerate()
            .filter(|(_, u)| **u == kind)
            .map(|(k, _)| k + 1)
            .collect()
    };
    let (drafts, looks) = (numbers(ImageUse::Trace), numbers(ImageUse::Style));
    let mut out = String::new();
    if !drafts.is_empty() {
        let (subject, plural) = images_named(&drafts, images.len());
        let (is, it, a) = if plural {
            ("are", "them", "drafts")
        } else {
            ("is", "it", "a draft")
        };
        let redraw = match figure {
            FigureFormat::Pptx => format!(
                "Redraw {it} as the scene in native shapes with the same layout and proportions, boxes, arrows, colours and icons (from <icons>, or drawn in \"svgs\" where none fits), and write formulas as text with Unicode symbols, subscripts and superscripts (such as λ₁‖D₁z‖²)."
            ),
            FigureFormat::Pdf => format!(
                "Redraw {it} in TikZ, or in pgfplots for a chart, with the same layout and proportions, shapes, arrows, colours and text, and formulas in LaTeX math."
            ),
            FigureFormat::Latex => format!(
                "Redraw {it} in LaTeX (TikZ or pgfplots for a diagram or a chart, a tabular for a table) with the same layout and proportions, shapes, arrows, colours and text, and formulas in LaTeX math."
            ),
        };
        out.push_str(&format!(
            " {subject} {is} {a} of this figure from the author's own paper. {redraw} Keep what the draft shows, its parts and their order, the arrows and the text, and make the changes <instruction> asks for. Check every label, symbol, formula, number and step against the author's text given here, correct what disagrees with it or is wrong in itself (a misspelt word, a wrong index, a missing or extra step), and name each correction in the change notes. Where the text gives a number, use the text's."
        ));
    }
    if !looks.is_empty() {
        let (subject, plural) = images_named(&looks, images.len());
        let (is, it, its) = if plural {
            ("are", "them", "their")
        } else {
            ("is", "it", "its")
        };
        out.push_str(&format!(
            " {subject} {is} from another paper and {is} attached for {its} look alone. Take {its} layout, shapes and corners, colour scheme, line weights, arrow styles, the marks, line styles and legend placement of a chart, type sizes and the use of icons. Draw what <instruction> asks for from the author's text, and take no text, numbers, formulas or content from {it}."
        ));
    }
    if !drafts.is_empty() && !looks.is_empty() {
        out.push_str(" The draft decides what the figure shows and where, and the other images decide how it looks.");
    }
    out
}

/// Which colours a figure in LaTeX may use: a class or style file may
/// define colours with the color package before xcolor is loaded, and TikZ
/// cannot read those.
const COLOURS: &str = "Use colours the preamble defines with \\definecolor, the standard xcolor names, or colours the figure defines itself with \\definecolor, never colours of the document class or its style files, which TikZ may not read.";

/// How large a figure is drawn, for the formats that are files.
const SIZES: &str = "Draw it at its printed size: about 8.5 cm wide for one column of a two-column paper and 17.5 cm when it spans both columns, with text of 7 to 9 pt.";

/// The scene a PowerPoint figure is given as.
const SCENE_FORMAT: &str = r##"{"wide": false,
 "nodes": [{"id": "a", "x": 0, "y": 0, "w": 2.6, "h": 0.8, "text": "Label", "shape": "rect", "fill": "#DCE6F2", "line": "#1F4E79", "dashed": false, "fontSize": 8, "bold": false, "color": "#000000", "align": "center"}],
 "edges": [{"from": "a", "to": "b", "kind": "arrow", "label": "", "dashed": false, "head": "end", "color": "#C00000", "elbow": false}],
 "groups": [{"x": 0, "y": 0, "w": 6, "h": 2, "label": "Stage 1", "fill": "#F4F6F8", "line": "#8C96A0", "dashed": true}]}
JSON in centimetres from the top left. "wide" is true when the figure spans both columns. A shape is one of rect, rounded, ellipse, diamond, parallelogram, cylinder, hexagon, or text (text alone, no frame). An edge of "kind" "arrow" is a native block arrow across the gap between two neighbouring boxes that face each other, all of the same thickness and head; an edge of "kind" "line" is a thin connector, for a long loop or a side flow. Without "kind", a short connection between boxes that face each other is an arrow and any other is a line. For a line, "head" is end, start, both or none, and "elbow" runs it across, down and across between a left and a right side. A line may also join two points: {"points": [[x1, y1], [x2, y2]]}. A node with "icon" (an id of <icons>, or a name in "svgs") is that icon fitted in its box, and its "text", if any, a label under it. "svgs" holds icons you draw: {"svgs": {"name": "<svg viewBox=\"0 0 64 64\" xmlns=\"http://www.w3.org/2000/svg\">…</svg>"}}. Text breaks with \n, and in a diamond, an ellipse or a hexagon only there, since those hold text in their middle half. Groups are drawn behind the nodes, so leave room at their top for the label."##;

/// A figure that is a file: what the model answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FigureAnswer {
    /// The file name it asked for (cleaned when used).
    pub name: String,
    /// The picture (a PDF figure) or the scene's JSON (a PowerPoint one).
    pub body: String,
    /// The lines a PDF figure's own document needs.
    pub preamble: String,
    pub caption: String,
    /// The caption in the other language.
    pub translation: Option<String>,
    pub changes_zh: Vec<String>,
    pub changes_en: Vec<String>,
}

/// Read the answer for a figure that becomes a file of `format`.
pub fn parse_figure(format: FigureFormat, text: &str) -> Result<FigureAnswer, AssistError> {
    let body = match format {
        FigureFormat::Pptx => tag(text, "scene"),
        _ => tag(text, "revision"),
    }
    .filter(|b| !b.trim().is_empty())
    .ok_or(AssistError::NoRevision)?;
    Ok(FigureAnswer {
        name: tag(text, "name").unwrap_or_default().trim().to_owned(),
        body: body.to_owned(),
        preamble: tag(text, "preamble").unwrap_or_default().trim().to_owned(),
        caption: tag(text, "caption").unwrap_or_default().trim().to_owned(),
        translation: tag(text, "translation")
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned),
        changes_zh: lines(tag(text, "changes_zh")),
        changes_en: lines(tag(text, "changes_en")),
    })
}

/// The model's answer, with protected spans restored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    pub revision: Option<String>,
    pub translation: Option<String>,
    pub changes_zh: Vec<String>,
    pub changes_en: Vec<String>,
    pub answer: Option<String>,
    /// Protected texts (math, citations) the revision no longer contains.
    pub removed: Vec<String>,
    /// Protected texts the revision repeats more often than the target.
    pub repeated: Vec<String>,
    /// The translation keeps exactly the revision's protected texts, so it
    /// can stand as the paragraph's translation.
    pub translation_matches: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssistError {
    /// The answer has no `<revision>` block.
    NoRevision,
    /// The answer refers to protected text that was never sent.
    UnknownPlaceholder(Vec<usize>),
    MalformedPlaceholder,
}

impl fmt::Display for AssistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRevision => f.write_str("the model did not return a revision"),
            Self::MalformedPlaceholder => f.write_str("the model returned a malformed placeholder"),
            Self::UnknownPlaceholder(n) => write!(
                f,
                "the model referred to protected text that does not exist ({})",
                n.iter()
                    .map(|n| format!("⟦{n}⟧"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

impl std::error::Error for AssistError {}

/// The blocks an answer is made of.
const BLOCKS: [&str; 9] = [
    "revision",
    "translation",
    "changes_zh",
    "changes_en",
    "answer",
    "preamble",
    "scene",
    "caption",
    "name",
];

/// Content of the first `<name>…</name>` block, trimmed and without a
/// surrounding code fence.
pub fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    find_block(text, name).map(|(_, content)| strip_fence(text[content].trim()))
}

/// The first `<name>…</name>` block: its whole span and its content. Its
/// opening tag is taken at the start of a line if there is one there, else
/// mid-line only with its closing tag after it (a tag merely mentioned in
/// the text isn't one). It ends at its closing tag,
/// or before a repeated opening tag, or (unclosed) where the next block
/// opens on a line of its own, or at the end: a forgotten `</revision>`
/// doesn't pull the translation into it.
fn find_block(text: &str, name: &str) -> Option<(Range<usize>, Range<usize>)> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let at_line_start = text.match_indices(&open).map(|(at, _)| at).find(|&at| {
        text[..at]
            .rsplit('\n')
            .next()
            .is_some_and(|l| l.trim().is_empty())
    });
    // Mid-line, only a block that is closed: a mere mention isn't one.
    let at =
        at_line_start.or_else(|| text.find(&open).filter(|&at| text[at..].contains(&close)))?;
    let start = at + open.len();
    let rest = &text[start..];
    let again = rest.find(&format!("\n{open}"));
    match rest.find(&close) {
        Some(e) if again.is_none_or(|a| e < a) => {
            Some((at..start + e + close.len(), start..start + e))
        }
        _ => {
            let end = BLOCKS
                .iter()
                .filter_map(|b| rest.find(&format!("\n<{b}>")))
                .min()
                .map_or(text.len(), |e| start + e);
            Some((at..end, start..end))
        }
    }
}

pub(crate) fn strip_fence(t: &str) -> &str {
    let Some(rest) = t.strip_prefix("```") else {
        return t;
    };
    let Some(nl) = rest.find('\n') else {
        return t;
    };
    match rest[nl + 1..].trim_end().strip_suffix("```") {
        Some(inner) => inner.trim(),
        None => t,
    }
}

pub(crate) fn lines(text: Option<&str>) -> Vec<String> {
    text.map(|t| {
        t.lines()
            .map(|l| {
                l.trim()
                    .trim_start_matches(['-', '*', '•'])
                    .trim()
                    .to_owned()
            })
            .filter(|l| !l.is_empty())
            .collect()
    })
    .unwrap_or_default()
}

/// The lines of the `<name>` block of a reply (change notes), without list
/// marks.
pub fn note_lines(reply: &str, name: &str) -> Vec<String> {
    lines(tag(reply, name))
}

/// How often each placeholder number occurs in `text`.
fn placeholder_counts(text: &str, target: &str) -> Option<BTreeMap<usize, usize>> {
    let mut counts = BTreeMap::new();
    let mut open = target.matches(OPEN).count();
    let mut close = target.matches(CLOSE).count();
    let mut rest = text;
    while let Some(pos) = rest.find([OPEN, CLOSE]) {
        let tail = &rest[pos..];
        match model_placeholder_at(tail) {
            Some((len, n)) => {
                *counts.entry(n).or_insert(0) += 1;
                rest = &tail[len..];
            }
            None => {
                let bracket = tail.chars().next()?;
                let remaining = if bracket == OPEN {
                    &mut open
                } else {
                    &mut close
                };
                *remaining = remaining.checked_sub(1)?;
                rest = &tail[bracket.len_utf8()..];
            }
        }
    }
    Some(counts)
}

/// Read the model's answer for `action`.
pub fn parse(action: Action, text: &str, protector: &Protector) -> Result<Answer, AssistError> {
    parse_for(action, text, protector, "")
}

/// [`parse`] for the answer about `target`: a target that is a fenced code
/// block keeps the fence its revision comes in.
pub fn parse_for(
    action: Action,
    text: &str,
    protector: &Protector,
    target: &str,
) -> Result<Answer, AssistError> {
    let fenced = target.trim_start().starts_with("```");
    let revision = find_block(text, "revision");
    let revision_raw = revision.as_ref().map(|(_, content)| {
        let r = text[content.clone()].trim();
        if fenced { r } else { strip_fence(r) }
    });
    // The other blocks are looked for outside the revision, which may well
    // mention their tags.
    let others = match &revision {
        Some((whole, _)) => format!("{}{}", &text[..whole.start], &text[whole.end..]),
        None => text.to_owned(),
    };
    let translation_raw = tag(&others, "translation");
    if action != Action::Ask && revision_raw.is_none() {
        return Err(AssistError::NoRevision);
    }
    let mut answer = Answer {
        changes_zh: lines(tag(&others, "changes_zh")),
        changes_en: lines(tag(&others, "changes_en")),
        ..Answer::default()
    };
    if action == Action::Ask {
        let free = tag(&others, "answer").map(str::to_owned).or_else(|| {
            // No tags at all: the whole reply is the answer.
            (!text.contains("<revision>")).then(|| text.trim().to_owned())
        });
        // A question gets its answer only, whatever else the reply holds.
        return Ok(Answer {
            answer: free.filter(|a| !a.is_empty()),
            ..Answer::default()
        });
    }
    let Some(revision) = revision_raw.filter(|r| !r.is_empty()) else {
        return Ok(answer);
    };
    if action.inserts() {
        answer.revision = Some(revision.to_owned());
        answer.translation = translation_raw.map(str::to_owned);
        answer.translation_matches = false;
        return Ok(answer);
    }
    let (restored, report) = protector
        .restore_lenient(revision)
        .map_err(|e| AssistError::UnknownPlaceholder(e.unknown))?;
    let revision_counts =
        placeholder_counts(revision, target).ok_or(AssistError::MalformedPlaceholder)?;
    answer.revision = Some(restored);
    answer.removed = report.missing;
    answer.repeated = report.added;
    if let Some(translation) = translation_raw.filter(|t| !t.is_empty()) {
        if let Some(counts) = placeholder_counts(translation, target)
            && let Ok((t, _)) = protector.restore_lenient(translation)
        {
            answer.translation = Some(t);
            answer.translation_matches = counts == revision_counts;
        }
    }
    Ok(answer)
}

/// The text shown while an answer streams in: the open or last block's
/// content with the tags removed.
pub fn streaming_preview(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let tail = &rest[lt..];
        let is_tag = [
            "revision",
            "translation",
            "changes_zh",
            "changes_en",
            "answer",
            "preamble",
            "edit",
            "find",
            "replace",
            "scene",
            "caption",
            "name",
        ]
        .iter()
        .any(|name| {
            tail.starts_with(&format!("<{name}>")) || tail.starts_with(&format!("</{name}>"))
        });
        match tail.find('>') {
            Some(gt) if is_tag => {
                out.push('\n');
                rest = &tail[gt + 1..];
            }
            None if tail.len() < 16 => return out.trim().to_owned(), // tag still arriving
            _ => {
                out.push('<');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// A piece of a word-level diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffPart {
    /// `equal`, `insert` or `delete`.
    pub kind: &'static str,
    pub text: String,
}

/// Words, whitespace runs, single CJK characters and single punctuation
/// marks, so a diff reads naturally in both languages.
fn diff_tokens(text: &str) -> Vec<&str> {
    let class = |c: char| {
        if c.is_whitespace() {
            0
        } else if c.is_alphanumeric() && !is_cjk(c) || c == '_' || c == '\\' {
            1
        } else {
            2
        }
    };
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let k = class(c);
        let mut end = i + c.len_utf8();
        if k != 2 {
            while let Some(&(j, d)) = chars.peek() {
                if class(d) != k {
                    break;
                }
                end = j + d.len_utf8();
                chars.next();
            }
        }
        out.push(&text[i..end]);
    }
    out
}

/// Word-level diff from `old` to `new`.
pub fn diff(old: &str, new: &str) -> Vec<DiffPart> {
    let a = diff_tokens(old);
    let b = diff_tokens(new);
    let mut out: Vec<DiffPart> = Vec::new();
    let mut push = |kind: &'static str, text: String| {
        if text.is_empty() {
            return;
        }
        match out.last_mut() {
            Some(last) if last.kind == kind => last.text.push_str(&text),
            _ => out.push(DiffPart { kind, text }),
        }
    };
    for op in capture_diff_slices(Algorithm::Patience, &a, &b) {
        match op {
            DiffOp::Equal { old_index, len, .. } => {
                push("equal", a[old_index..old_index + len].concat());
            }
            DiffOp::Delete {
                old_index, old_len, ..
            } => push("delete", a[old_index..old_index + old_len].concat()),
            DiffOp::Insert {
                new_index, new_len, ..
            } => push("insert", b[new_index..new_index + new_len].concat()),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                push("delete", a[old_index..old_index + old_len].concat());
                push("insert", b[new_index..new_index + new_len].concat());
            }
        }
    }
    out
}

/// Floating environments: new text never goes inside one.
const FLOATS: &[&str] = &[
    "figure",
    "figure*",
    "table",
    "table*",
    "wrapfigure",
    "wraptable",
    "sidewaysfigure",
    "sidewaystable",
    "algorithm",
    "algorithm*",
];

/// Where new text written at `pos` goes (a figure, new paragraphs): after
/// the whole segment around `pos`, never inside it, so not between a
/// heading's title and its closing brace or into a math block; after the
/// whole float when `pos` is in a figure or table (its caption or other
/// lines); `pos` itself between segments. `None` from `\end{document}` on,
/// where nothing is typeset.
pub fn insertion_point(text: &str, mode: Mode, pos: usize) -> Option<usize> {
    let segments = segment(text, mode);
    let markup = SegmentKind::Skipped {
        reason: SkipReason::Markup,
    };
    let end_of_document = segments
        .iter()
        .find(|s| {
            s.kind == markup
                && text[s.range.clone()]
                    .trim_start()
                    .starts_with("\\end{document}")
        })
        .map(|s| s.range.start);
    if end_of_document.is_some_and(|at| pos >= at) {
        return None;
    }
    let Some(i) = segments
        .iter()
        .position(|s| s.range.start <= pos && pos <= s.range.end)
    else {
        return Some(pos);
    };
    let here = segments[i].range.end;
    let inside =
        |s: &Segment| !matches!(s.kind, SegmentKind::Paragraph | SegmentKind::Heading { .. });
    let opens =
        |s: &Segment, env: &str| text[s.range.clone()].contains(&format!("\\begin{{{env}}}"));
    let closes =
        |s: &Segment, env: &str| text[s.range.clone()].contains(&format!("\\end{{{env}}}"));
    if !matches!(
        segments[i].kind,
        SegmentKind::Caption
            | SegmentKind::Skipped {
                reason: SkipReason::Float | SkipReason::Table
            }
    ) {
        return Some(here);
    }
    // The float around `pos`: its opening line, looking back (past a closed
    // float means `pos` is in none).
    let mut env = None;
    for (j, s) in segments[..=i].iter().enumerate().rev() {
        if !inside(s) {
            break;
        }
        if let Some(name) = FLOATS.iter().find(|f| closes(s, f)) {
            if j < i {
                break;
            }
            if !opens(s, name) {
                return Some(here);
            }
        }
        if let Some(name) = FLOATS.iter().find(|f| opens(s, f)) {
            env = Some(*name);
            break;
        }
    }
    let Some(env) = env else {
        return Some(here);
    };
    // Its closing line.
    Some(
        segments[i..]
            .iter()
            .take_while(|s| inside(s))
            .find(|s| closes(s, env))
            .map_or(here, |s| s.range.end),
    )
}

/// Byte range of the translatable content (paragraph, heading title,
/// caption) containing `pos`, if any.
pub fn paragraph_at(text: &str, mode: Mode, pos: usize) -> Option<Range<usize>> {
    segment(text, mode)
        .into_iter()
        .filter(|s| s.kind.is_translatable() && !s.content(text).trim().is_empty())
        .find(|s| s.range.start <= pos && pos <= s.range.end)
        .map(|s| s.content)
}

/// The content of up to `n` translatable segments before and after
/// `range`, joined by blank lines.
pub fn neighbors(
    text: &str,
    mode: Mode,
    range: &Range<usize>,
    n: usize,
) -> (Option<String>, Option<String>) {
    let segs: Vec<_> = segment(text, mode)
        .into_iter()
        .filter(|s| s.kind.is_translatable() && !s.content(text).trim().is_empty())
        .collect();
    let before: Vec<&str> = segs
        .iter()
        .filter(|s| s.content.end <= range.start)
        .rev()
        .take(n)
        .map(|s| s.content(text))
        .collect();
    let after: Vec<&str> = segs
        .iter()
        .filter(|s| s.content.start >= range.end)
        .take(n)
        .map(|s| s.content(text))
        .collect();
    let join = |v: Vec<&str>| (!v.is_empty()).then(|| v.join("\n\n"));
    let mut before = before;
    before.reverse();
    (join(before), join(after))
}

/// Abbreviations after which a period does not end a sentence. The
/// translation pane splits by the same lists (`src/lib/sentences.ts`; a test
/// there compares them).
const ABBREVIATIONS: &[&str] = &[
    "e.g.", "i.e.", "et al.", "etc.", "vs.", "cf.", "approx.", "resp.", "Fig.", "Figs.", "Eq.",
    "Eqs.", "Eqn.", "Eqns.", "Sec.", "Secs.", "Sect.", "Tab.", "Thm.", "Thms.", "Lem.", "Def.",
    "Defn.", "Prop.", "Cor.", "Conj.", "Rem.", "Alg.", "App.", "Ch.", "Chap.", "Ex.", "Ref.",
    "Refs.", "No.", "Nos.", "Vol.", "pp.", "Dr.", "Prof.", "Mr.", "Mrs.", "Ms.",
];

/// Abbreviations that end a sentence after all when a capital follows:
/// `… by Smith et al. We …`.
const ENDING: &[&str] = &["et al.", "etc."];

/// Closing quotes and brackets that stay with the sentence they close (in
/// the source also the brace of a command around it, `\textbf{… .}`).
const CLOSERS: &[char] = &[
    '"', '\'', ')', ']', '}', '”', '’', '）', '」', '』', '》', '〉', '】',
];

/// Byte range of the sentence containing `pos` inside its paragraph. A
/// sentence ends at `.`, `!` or `?` followed by whitespace (not after a
/// common abbreviation), or at `。`, `！`, `？`, together with the marks and
/// closing quotes or brackets right after it. Protected spans (math,
/// citations, comments) never split a sentence, and comments around one are
/// not part of it. Outside any paragraph, `None`.
pub fn sentence_at(text: &str, mode: Mode, pos: usize) -> Option<Range<usize>> {
    let para = paragraph_at(text, mode, pos)?;
    let body = &text[para.clone()];
    let ends = sentence_ends(body, mode);
    let comments = comments(body, mode);
    let rel = pos.saturating_sub(para.start).min(body.len());
    let mut start = 0;
    for end in ends.iter().copied().chain(std::iter::once(body.len())) {
        if rel < end || end == body.len() {
            // Only comments there: the comment, as it is.
            let r = trimmed(body, start..end, &[]).unwrap_or(start..end);
            let r = trimmed(body, r.clone(), &comments).unwrap_or(r);
            return Some(para.start + r.start..para.start + r.end);
        }
        start = end;
    }
    None
}

/// The paragraph containing `pos` and the byte ranges of its sentences, in
/// order, where [`sentence_at`] ends them. Stretches of blank text or
/// comments are not sentences. Outside any paragraph, `None`.
pub fn sentences_at(
    text: &str,
    mode: Mode,
    pos: usize,
) -> Option<(Range<usize>, Vec<Range<usize>>)> {
    let para = paragraph_at(text, mode, pos)?;
    let body = &text[para.clone()];
    let comments = comments(body, mode);
    let mut sentences = Vec::new();
    let mut start = 0;
    for end in sentence_ends(body, mode)
        .into_iter()
        .chain(std::iter::once(body.len()))
    {
        if let Some(r) = trimmed(body, start..end, &comments) {
            sentences.push(para.start + r.start..para.start + r.end);
        }
        start = end;
    }
    Some((para, sentences))
}

/// The `%` comments of `body`.
fn comments(body: &str, mode: Mode) -> Vec<Range<usize>> {
    spans(body, mode)
        .into_iter()
        .filter(|s| s.kind == SpanKind::Comment)
        .map(|s| s.range)
        .collect()
}

/// `range` of `body` without the blank text and `comments` around it, or
/// `None` when nothing else is left.
fn trimmed(body: &str, range: Range<usize>, comments: &[Range<usize>]) -> Option<Range<usize>> {
    let (mut start, mut end) = (range.start, range.end);
    loop {
        let at = start;
        start = end - body[start..end].trim_start().len();
        if let Some(c) = comments.iter().find(|c| c.start == start && c.end <= end) {
            start = c.end;
        }
        if start == at {
            break;
        }
    }
    loop {
        let at = end;
        end = start + body[start..end].trim_end().len();
        if let Some(c) = comments.iter().find(|c| c.end == end && c.start >= start) {
            end = c.start;
        }
        if end == at {
            break;
        }
    }
    (start < end).then_some(start..end)
}

/// Where the sentences of paragraph `body` end (byte offsets after their
/// closing marks).
fn sentence_ends(body: &str, mode: Mode) -> Vec<usize> {
    let shielded: Vec<Range<usize>> = spans(body, mode).into_iter().map(|s| s.range).collect();
    let inside = |i: usize| shielded.iter().any(|r| r.start <= i && i < r.end);
    let full_stop = |c: char| matches!(c, '。' | '！' | '？');
    let mark = |c: char| full_stop(c) || matches!(c, '.' | '!' | '?');
    let mut ends = Vec::new();
    let chars: Vec<(usize, char)> = body.char_indices().collect();
    let mut k = 0;
    while k < chars.len() {
        let (i, c) = chars[k];
        k += 1;
        if !mark(c) || inside(i) {
            continue;
        }
        // Marks and closing quotes or brackets right after it are its own.
        while chars
            .get(k)
            .is_some_and(|&(j, n)| (mark(n) || CLOSERS.contains(&n)) && !inside(j))
        {
            k += 1;
        }
        let rest = &chars[k..];
        // A no-break space (`~` in the translation pane) keeps it going.
        let break_after = rest
            .first()
            .is_none_or(|&(_, n)| n.is_whitespace() && n != '\u{a0}');
        if full_stop(c) || (break_after && !(c == '.' && goes_on(&body[..i + c.len_utf8()], rest)))
        {
            ends.push(rest.first().map_or(body.len(), |&(j, _)| j));
        }
    }
    ends
}

/// Whether the period ending `before` ends an abbreviation the sentence goes
/// on after (`rest`: what follows its closing marks).
fn goes_on(before: &str, rest: &[(usize, char)]) -> bool {
    // `et~al.` is `et al.` with a no-break space.
    let before = before.replace(['~', '\u{a0}'], " ");
    let before = before.as_str();
    let word = |a: &&str| {
        before
            .strip_suffix(*a)
            .is_some_and(|head| !head.ends_with(|c: char| c.is_ascii_alphabetic()))
    };
    if ENDING.iter().any(word) {
        let next = rest.iter().map(|&(_, c)| c).find(|c| !c.is_whitespace());
        return !next.is_some_and(char::is_uppercase);
    }
    ABBREVIATIONS.iter().any(word) || dotted(before)
}

/// `before` ends in two or more single letters each followed by a period:
/// `i.i.d.`, `w.r.t.`, `s.t.`.
fn dotted(before: &str) -> bool {
    let b = before.as_bytes();
    let mut n = b.len();
    let mut letters = 0;
    while n >= 2 && b[n - 1] == b'.' && b[n - 2].is_ascii_alphabetic() {
        letters += 1;
        n -= 2;
    }
    letters >= 2 && (n == 0 || !b[n - 1].is_ascii_alphabetic())
}

#[cfg(test)]
#[path = "assist_tests.rs"]
mod tests;
