//! A LaTeX project: which file is compiled (the root), with which engine,
//! and which `.tex` files belong to it.
//!
//! The root is the file itself when it has `\documentclass` and
//! `\begin{document}`; otherwise a `% !TEX root = main.tex` comment names
//! it, or a main file in the same folder that `\input`s or `\include`s it.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The TeX engine a project compiles with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[default]
    Pdflatex,
    Xelatex,
    Lualatex,
}

impl Engine {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pdflatex => "pdflatex",
            Self::Xelatex => "xelatex",
            Self::Lualatex => "lualatex",
        }
    }

    /// latexmk's option for this engine.
    pub fn latexmk_flag(self) -> &'static str {
        match self {
            Self::Pdflatex => "-pdf",
            Self::Xelatex => "-xelatex",
            Self::Lualatex => "-lualatex",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "pdflatex" | "pdftex" | "latex" => Some(Self::Pdflatex),
            "xelatex" | "xetex" => Some(Self::Xelatex),
            "lualatex" | "luatex" => Some(Self::Lualatex),
            _ => None,
        }
    }
}

/// `% !TEX …` comments in the first lines of a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Magic {
    pub root: Option<String>,
    pub program: Option<Engine>,
}

/// Read `% !TEX root = …` and `% !TEX program = …` (also `TS-program`)
/// from the first 30 lines.
pub fn magic(text: &str) -> Magic {
    let mut out = Magic::default();
    for line in text.lines().take(30) {
        let Some(rest) = line.trim_start().strip_prefix('%') else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest
            .strip_prefix("!TEX")
            .or_else(|| rest.strip_prefix("!tex"))
        else {
            continue;
        };
        let Some((key, value)) = rest.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        if key == "root" && !value.is_empty() {
            out.root = Some(value.to_owned());
        } else if key == "program" || key == "ts-program" {
            out.program = Engine::parse(value);
        }
    }
    out
}

/// `text` without `%` comments (escaped `\%` kept), for scanning commands.
pub fn uncommented(text: &str) -> String {
    text.lines()
        .map(|line| {
            let bytes = line.as_bytes();
            let mut cut = line.len();
            let mut i = 0;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' => i += 2,
                    b'%' => {
                        cut = i;
                        break;
                    }
                    _ => i += 1,
                }
            }
            &line[..cut.min(line.len())]
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The file can be compiled on its own.
pub fn is_main(text: &str) -> bool {
    let t = uncommented(text);
    t.contains("\\documentclass") && t.contains("\\begin{document}")
}

/// The preamble (up to `\begin{document}`).
pub fn preamble(text: &str) -> &str {
    match text.find("\\begin{document}") {
        Some(i) => &text[..i],
        None => text,
    }
}

/// The engine: the magic comment, else the packages the preamble loads.
pub fn engine_for(text: &str) -> Engine {
    if let Some(e) = magic(text).program {
        return e;
    }
    let pre = uncommented(preamble(text));
    let uses = |pkg: &str| {
        pre.contains(&format!("{{{pkg}}}"))
            || pre.contains(&format!(",{pkg}}}"))
            || pre.contains(&format!("{{{pkg},"))
    };
    let ctex_class = ["{ctexart}", "{ctexrep}", "{ctexbook}", "{ctexbeamer}"]
        .iter()
        .any(|c| pre.contains(c));
    if uses("luatexja") || uses("luacode") {
        Engine::Lualatex
    } else if ctex_class
        || [
            "fontspec",
            "xeCJK",
            "ctex",
            "unicode-math",
            "polyglossia",
            "xltxtra",
        ]
        .iter()
        .any(|p| uses(p))
    {
        Engine::Xelatex
    } else {
        Engine::Pdflatex
    }
}

/// The engine of a project: the root's magic comment, else the project's
/// latexmkrc (`$pdf_mode`), else the packages its preamble loads, including
/// preamble files it `\input`s.
pub fn project_engine(root: &Path, text: &str) -> Engine {
    if let Some(e) = magic(text).program {
        return e;
    }
    let dir = root.parent().unwrap_or(Path::new("."));
    for rc in ["latexmkrc", ".latexmkrc"] {
        if let Some(e) = fs::read_to_string(dir.join(rc))
            .ok()
            .and_then(|t| rc_engine(&t))
        {
            return e;
        }
    }
    let mut pre = preamble(text).to_owned();
    for name in inputs(&uncommented(preamble(text))) {
        let path = dir.join(if name.ends_with(".tex") {
            name.clone()
        } else {
            format!("{name}.tex")
        });
        if let Ok(more) = fs::read_to_string(path) {
            pre.push('\n');
            pre.push_str(&more);
        }
    }
    engine_for(&format!("{pre}\n\\begin{{document}}"))
}

/// `$pdf_mode = 5;` in a latexmkrc.
fn rc_engine(rc: &str) -> Option<Engine> {
    let line = uncommented(rc)
        .lines()
        .map(str::trim)
        .rfind(|l| l.starts_with("$pdf_mode"))?
        .to_owned();
    let value = line.split('=').nth(1)?.trim().trim_end_matches(';').trim();
    match value {
        "1" => Some(Engine::Pdflatex),
        "4" => Some(Engine::Lualatex),
        "5" => Some(Engine::Xelatex),
        _ => None,
    }
}

/// Arguments of `\input{..}` and `\include{..}` in `text`.
pub(crate) fn inputs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for cmd in ["\\input{", "\\include{", "\\subfile{"] {
        for (i, _) in text.match_indices(cmd) {
            let arg = &text[i + cmd.len()..];
            if let Some(end) = arg.find('}') {
                out.push(arg[..end].trim().to_owned());
            }
        }
    }
    out
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProjectError {
    #[error(
        "{file} cannot be compiled on its own and no main file was found: add `% !TEX root = main.tex` at its top"
    )]
    NoRoot { file: String },
    #[error("the root file {0} named by `% !TEX root` does not exist")]
    MissingRoot(String),
}

/// Directories never searched for project files.
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "build",
    "out",
    "dist",
    "history",
    "__pycache__",
];

/// `.tex` files under `dir` (depth ≤ 4, hidden and build folders skipped,
/// at most 300), sorted.
pub fn tex_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect(dir, 0, &mut out);
    out.sort();
    out
}

fn collect(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 || out.len() >= 300 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = e.path();
        if path.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) {
                collect(&path, depth + 1, out);
            }
        } else if name.ends_with(".tex") && out.len() < 300 {
            out.push(path);
        }
    }
}

const FILE_LIMIT: usize = 8_000;
const FOLDER_DEPTH: usize = 8;

/// Match whole words and optional numeric suffixes, including "old2".
fn backup_name(name: &str, directory: bool) -> bool {
    if directory && name.starts_with(['_', '~']) {
        return true;
    }
    name.split(['-', '_', '.', ' ']).any(|word| {
        let word = word.trim_end_matches(|c: char| c.is_ascii_digit());
        let word = word.to_ascii_lowercase();
        matches!(word.as_str(), "backup" | "bak" | "old")
            || directory
                && matches!(
                    word.as_str(),
                    "backups"
                        | "archive"
                        | "archived"
                        | "archives"
                        | "deprecated"
                        | "obsolete"
                        | "draft"
                        | "drafts"
                        | "tmp"
                        | "temp"
                        | "trash"
                        | "unused"
                        | "history"
                )
    })
}

/// A project file in a backup or draft folder, or named as a backup.
pub fn is_backup(rel: &Path) -> bool {
    let mut names: Vec<_> = rel.iter().map(|n| n.to_string_lossy()).collect();
    let file = names.pop();
    names.iter().any(|name| backup_name(name, true)) || file.is_some_and(|f| backup_name(&f, false))
}

fn paper_file(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "tex"
            | "bib"
            | "sty"
            | "cls"
            | "bst"
            | "bbx"
            | "cbx"
            | "pdf"
            | "png"
            | "jpg"
            | "jpeg"
            | "eps"
            | "svg"
    ) && !backup_name(name, false)
}

/// Relative paths for the sidebar. Reserve space for the verified open file,
/// root and included sources first. This keeps those files visible without
/// descending into otherwise excluded directories.
pub fn source_files(
    dir: &Path,
    main: &Path,
    required: &[PathBuf],
    paper_only: bool,
    hidden: &HashSet<PathBuf>,
) -> (Vec<PathBuf>, bool) {
    use crate::templates::{SKIP_DIRS, SKIP_EXTENSIONS};

    let output = main.with_extension("pdf");
    let mut files = Vec::new();
    let mut reserved = HashSet::new();
    for file in required {
        if reserved.insert(file.as_path()) {
            if files.len() == FILE_LIMIT {
                return (files, true);
            }
            files.push(file.clone());
        }
    }
    let mut truncated = false;
    let mut queue = VecDeque::from([(PathBuf::new(), 0)]);
    while let Some((rel, depth)) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(dir.join(&rel)) else {
            continue;
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());
        let mut compiled = HashSet::new();
        if paper_only && depth == 0 {
            for entry in &entries {
                let path = PathBuf::from(entry.file_name());
                if path
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("tex"))
                    && entry.file_type().is_ok_and(|kind| kind.is_file())
                {
                    compiled.insert(path.with_extension("pdf"));
                }
            }
        }
        for entry in entries {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = rel.join(name);
            if kind.is_dir() {
                if SKIP_DIRS.contains(&name)
                    || paper_only && (hidden.contains(&path) || backup_name(name, true))
                {
                    continue;
                }
                if depth == FOLDER_DEPTH {
                    truncated = true;
                } else {
                    queue.push_back((path, depth + 1));
                }
                continue;
            }
            if !kind.is_file()
                || reserved.contains(path.as_path())
                || paper_only && !paper_file(name)
            {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if SKIP_EXTENSIONS
                .iter()
                .any(|&ext| lower.strip_suffix(ext).is_some_and(|s| s.ends_with('.')))
                || lower.ends_with("-blx.bib")
                || depth == 0 && lower.ends_with(".pdf") && {
                    let pdf = path.with_extension("pdf");
                    pdf == output || compiled.contains(&pdf)
                }
            {
                continue;
            }
            if files.len() == FILE_LIMIT {
                return (files, true);
            }
            files.push(path);
        }
    }
    (files, truncated)
}

/// Sort main files (relative paths with their sizes) so that the one that
/// looks most like the paper comes first: the least deep, by preference
/// `main.tex`, `paper.tex`, `<folder>.tex`, then the largest. Documentation,
/// checklists, replies and backups go last. In a package with a template per
/// year (`iclr2026/…`, `iclr2027/…`) the latest year goes first.
pub(crate) fn order_mains(mains: &mut [(PathBuf, u64)], folder: &str) {
    let folder = format!("{folder}.tex").to_lowercase();
    let rank = |p: &Path| {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        match name.as_str() {
            "main.tex" => 0,
            "paper.tex" => 1,
            n if n == folder => 2,
            _ => 3,
        }
    };
    let key = |p: &Path| (beside_the_paper(p), p.components().count(), rank(p));
    mains.sort_by(|a, b| {
        key(&a.0)
            .cmp(&key(&b.0))
            .then(b.1.cmp(&a.1))
            .then(a.0.cmp(&b.0))
    });
    if let Some(year) = mains.first().and_then(|m| year_in(&m.0)) {
        let latest = mains
            .iter()
            .enumerate()
            .filter(|(_, m)| !beside_the_paper(&m.0))
            .filter_map(|(i, m)| Some((year_in(&m.0)?, std::cmp::Reverse(i))))
            .max();
        if let Some((y, std::cmp::Reverse(i))) = latest
            && y > year
        {
            mains[..=i].rotate_right(1);
        }
    }
}

/// A document that comes with a paper or a template but is not the paper.
fn beside_the_paper(path: &Path) -> bool {
    let name = path
        .file_stem()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let joined: String = name.chars().filter(|c| c.is_alphanumeric()).collect();
    ["howto", "checklist", "backup", "copyright", "testflow"]
        .iter()
        .any(|part| joined.contains(part))
        || name.ends_with("doc")
        || name.split(|c: char| !c.is_alphanumeric()).any(|word| {
            word.starts_with("supplement")
                || matches!(
                    word,
                    "supp"
                        | "cover"
                        | "letter"
                        | "rebuttal"
                        | "response"
                        | "guide"
                        | "manual"
                        | "instructions"
                        | "readme"
                        | "docs"
                        | "old"
                        | "bak"
                )
        })
}

/// The latest year (2000 to 2099) in the names of `path`.
fn year_in(path: &Path) -> Option<u32> {
    let text = path.to_string_lossy();
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|d| d.len() == 4 && d.starts_with("20"))
        .filter_map(|d| d.parse().ok())
        .max()
}

/// The main file of a folder: the compilable `.tex` directly in it that
/// [`order_mains`] puts first.
pub fn find_main(dir: &Path) -> Option<PathBuf> {
    let folder = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut mains: Vec<(PathBuf, u64)> = fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "tex") && p.is_file())
        .filter_map(|p| {
            let text = fs::read_to_string(&p).ok()?;
            let name = p.file_name().map(PathBuf::from)?;
            is_main(&text).then_some((name, text.len() as u64))
        })
        .collect();
    order_mains(&mut mains, &folder);
    mains.into_iter().next().map(|(name, _)| dir.join(name))
}

/// `/a/./b/../c.tex` → `/a/c.tex`, without touching the file system.
pub fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The file to compile for `file` (whose current text is `text`).
pub fn root_for(file: &Path, text: &str) -> Result<PathBuf, ProjectError> {
    let dir = file.parent().unwrap_or(Path::new("."));
    if let Some(root) = magic(text).root {
        let path = clean(&dir.join(&root));
        return if path.is_file() {
            Ok(path)
        } else {
            Err(ProjectError::MissingRoot(root))
        };
    }
    if is_main(text) {
        return Ok(file.to_path_buf());
    }
    // A main file in this folder or up to three above it that pulls this
    // one in, directly or through the files it inputs.
    for d in dir.ancestors().take(4) {
        let Ok(entries) = fs::read_dir(d) else {
            continue;
        };
        let mut mains: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p != file && p.extension().is_some_and(|x| x == "tex"))
            .collect();
        mains.sort();
        for p in mains {
            let Ok(main) = fs::read_to_string(&p) else {
                continue;
            };
            if is_main(&main) && reaches(&p, &main, file) {
                return Ok(p);
            }
        }
    }
    Err(ProjectError::NoRoot {
        file: file.display().to_string(),
    })
}

/// The main file at `main` (text `text`) inputs `file`, directly or
/// through the files it inputs. Paths in every included file are relative
/// to the main file's folder, as TeX reads them.
pub fn reaches(main: &Path, text: &str, file: &Path) -> bool {
    let dir = main.parent().unwrap_or(Path::new("."));
    let target = clean(file);
    let mut seen: Vec<PathBuf> = vec![clean(main)];
    let mut queue: Vec<(String, usize)> = vec![(uncommented(text), 0)];
    while let Some((body, depth)) = queue.pop() {
        for name in inputs(&body) {
            let name = if name.ends_with(".tex") {
                name
            } else {
                format!("{name}.tex")
            };
            let path = clean(&dir.join(name));
            if path == target {
                return true;
            }
            if depth < 5 && seen.len() < 200 && !seen.contains(&path) {
                seen.push(path.clone());
                if let Ok(more) = fs::read_to_string(&path) {
                    queue.push((uncommented(&more), depth + 1));
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_folders_with_the_same_file_names_get_their_own_main() {
        let dir = temp("siblings");
        fs::create_dir_all(dir.join("sections_en")).unwrap();
        fs::create_dir_all(dir.join("sections_zh")).unwrap();
        let main = |sub: &str| {
            format!(
                "\\documentclass{{article}}\n\\begin{{document}}\n\\input{{{sub}/intro}}\n\\end{{document}}\n"
            )
        };
        fs::write(dir.join("paper.tex"), main("sections_en")).unwrap();
        fs::write(dir.join("paper_zh.tex"), main("sections_zh")).unwrap();
        let en = dir.join("sections_en/intro.tex");
        let zh = dir.join("sections_zh/intro.tex");
        fs::write(&en, "Text.").unwrap();
        fs::write(&zh, "文字。").unwrap();
        assert_eq!(root_for(&en, "Text.").unwrap(), dir.join("paper.tex"));
        assert_eq!(root_for(&zh, "文字。").unwrap(), dir.join("paper_zh.tex"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn files_input_by_inputs_find_their_main() {
        let dir = temp("nested");
        fs::create_dir_all(dir.join("sections_zh")).unwrap();
        fs::create_dir_all(dir.join("tables")).unwrap();
        fs::write(
            dir.join("paper_zh.tex"),
            "\\documentclass{article}\n\\begin{document}\n\\input{sections_zh/05_experiments}\n\\end{document}\n",
        )
        .unwrap();
        fs::write(
            dir.join("sections_zh/05_experiments.tex"),
            "实验。\n\\input{tables/table0_zh}\n",
        )
        .unwrap();
        let table = dir.join("tables/table0_zh.tex");
        fs::write(&table, "\\begin{table}\\end{table}").unwrap();
        assert_eq!(
            root_for(&table, "\\begin{table}\\end{table}").unwrap(),
            dir.join("paper_zh.tex")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_likeliest_main_file_goes_first() {
        let first = |folder: &str, files: &[(&str, u64)]| {
            let mut mains: Vec<(PathBuf, u64)> =
                files.iter().map(|(f, n)| (PathBuf::from(f), *n)).collect();
            order_mains(&mut mains, folder);
            mains.remove(0).0.to_string_lossy().into_owned()
        };
        // IEEE's package for the Computer Society.
        assert_eq!(
            first(
                "Computer_Society_LaTeX_template",
                &[
                    ("New_IEEEtran_how-to.tex", 33791),
                    ("bare_jrnl_new_sample4.tex", 25709)
                ]
            ),
            "bare_jrnl_new_sample4.tex"
        );
        // One template per year.
        assert_eq!(
            first(
                "Master-Template",
                &[
                    ("iclr2019_conference.tex", 15353),
                    ("iclr2026/iclr2026_conference.tex", 15502),
                    ("iclr2027/iclr2027_conference.tex", 18335)
                ]
            ),
            "iclr2027/iclr2027_conference.tex"
        );
        // A paper is not taken for its backup, and a year in the name of
        // another file does not beat `main.tex`.
        assert_eq!(
            first(
                "p",
                &[("old/main.tex", 9), ("main.tex", 1), ("tkde2027.tex", 9)]
            ),
            "main.tex"
        );
        assert_eq!(
            first("p", &[("x_backup_2027.tex", 9), ("x_2026.tex", 1)]),
            "x_2026.tex"
        );
        assert_eq!(first("p", &[("P.tex", 1), ("other.tex", 9)]), "P.tex");
        // Words of a topic are not documentation.
        for name in ["data_discovery.tex", "guided_diffusion.tex", "support.tex"] {
            assert_eq!(first("p", &[(name, 9), ("draft.tex", 1)]), name);
        }
        for name in [
            "elsdoc.tex",
            "rebuttal.tex",
            "supplementary.tex",
            "cover-letter.tex",
        ] {
            assert_eq!(first("p", &[(name, 9), ("draft.tex", 1)]), "draft.tex");
        }
    }

    #[test]
    fn latexmkrc_and_preamble_files_choose_the_engine() {
        let dir = temp("engine");
        let root = dir.join("paper.tex");
        let text = "\\documentclass{article}\n\\input{preamble_shared.tex}\n\\begin{document}\nx\n\\end{document}\n";
        assert_eq!(project_engine(&root, text), Engine::Pdflatex);
        fs::write(dir.join("preamble_shared.tex"), "\\usepackage{fontspec}\n").unwrap();
        assert_eq!(project_engine(&root, text), Engine::Xelatex);
        fs::remove_file(dir.join("preamble_shared.tex")).unwrap();
        fs::write(dir.join("latexmkrc"), "# xelatex\n$pdf_mode = 4;\n").unwrap();
        assert_eq!(project_engine(&root, text), Engine::Lualatex);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn paths_are_cleaned() {
        assert_eq!(
            clean(Path::new("/a/./b/../c.tex")),
            PathBuf::from("/a/c.tex")
        );
    }

    #[test]
    fn magic_comments() {
        let m = magic("% !TEX root = ../main.tex\n%!TEX program=xelatex\n\\section{A}");
        assert_eq!(m.root.as_deref(), Some("../main.tex"));
        assert_eq!(m.program, Some(Engine::Xelatex));
        assert_eq!(
            magic("% !TEX TS-program = lualatex").program,
            Some(Engine::Lualatex)
        );
        assert_eq!(magic("\\section{No magic}"), Magic::default());
    }

    #[test]
    fn engines_follow_the_packages() {
        let doc = |pre: &str| {
            format!("\\documentclass{{article}}\n{pre}\n\\begin{{document}}x\\end{{document}}")
        };
        assert_eq!(engine_for(&doc("\\usepackage{amsmath}")), Engine::Pdflatex);
        assert_eq!(
            engine_for(&doc("\\usepackage[UTF8]{ctex}")),
            Engine::Xelatex
        );
        assert_eq!(
            engine_for(&doc("\\usepackage{amsmath,fontspec}")),
            Engine::Xelatex
        );
        assert_eq!(
            engine_for(&doc("% \\usepackage{fontspec}")),
            Engine::Pdflatex
        );
        assert_eq!(engine_for(&doc("\\usepackage{luatexja}")), Engine::Lualatex);
        assert_eq!(
            engine_for("% !TEX program = lualatex\n\\documentclass{article}"),
            Engine::Lualatex
        );
    }

    #[test]
    fn main_files_need_both_markers_outside_comments() {
        assert!(is_main(
            "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}"
        ));
        assert!(!is_main("\\section{Intro}\nText."));
        assert!(!is_main("% \\documentclass{article}\n\\begin{document}"));
        assert!(is_main("50\\% \\documentclass{a}\\begin{document}"));
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("biwrite-proj-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sections")).unwrap();
        dir
    }

    #[test]
    fn paper_only_matches_backup_words_and_file_types() {
        for name in [
            "_notes",
            "~extra",
            "paper-backup",
            "Backups",
            "BAK",
            "OLD2",
            "x.archive",
            "archived",
            "archives",
            "deprecated",
            "obsolete",
            "v_draft",
            "drafts",
            "tmp",
            "a temp",
            "trash",
            "unused",
            "history123",
        ] {
            assert!(backup_name(name, true), "{name}");
        }
        for name in [
            "threshold",
            "template",
            "bold",
            "tempest",
            "v1",
            "oldest",
            "notes",
        ] {
            assert!(!backup_name(name, true), "{name}");
        }
        for name in [
            "chapter-Backup.tex",
            "old123.tex",
            "a.BAK.tex",
            "notes.md",
            "code.py",
            "file",
        ] {
            assert!(!paper_file(name), "{name}");
        }
        for name in [
            "draft.tex",
            "_chapter.tex",
            "temp.tex",
            "archived.tex",
            "threshold.tex",
            "template.tex",
        ] {
            assert!(paper_file(name), "{name}");
        }
        for ext in [
            "tex", "bib", "sty", "cls", "bst", "bbx", "cbx", "PDF", "png", "jpg", "jpeg", "eps",
            "svg",
        ] {
            assert!(paper_file(&format!("file.{ext}")));
        }
    }

    #[test]
    fn sidebar_skips_build_output_and_only_top_level_compiled_pdfs() {
        let dir = temp("source");
        for name in [
            "main.tex",
            "main.pdf",
            "other.TEX",
            "other.PDF",
            "fig.pdf",
            "sections/main.tex",
            "sections/main.pdf",
            "notes.md",
            ".hidden.tex",
            ".cache/data.tex",
            "build/main.tex",
            "__MACOSX/part.tex",
            "main.run.xml",
            "main.aux",
            "main.synctex.gz",
            "main-blx.bib",
        ] {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        let list = |paper_only| {
            let (files, truncated) = source_files(
                &dir,
                Path::new("main.tex"),
                &[],
                paper_only,
                &HashSet::new(),
            );
            assert!(!truncated);
            files
        };
        let mut expected = vec![
            "fig.pdf",
            "main.tex",
            "other.TEX",
            "sections/main.pdf",
            "sections/main.tex",
        ];
        assert_eq!(
            list(true),
            expected.iter().map(PathBuf::from).collect::<Vec<_>>()
        );
        expected.insert(2, "notes.md");
        expected.insert(3, "other.PDF");
        assert_eq!(
            list(false),
            expected.iter().map(PathBuf::from).collect::<Vec<_>>()
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sidebar_keeps_required_files_in_hidden_directories() {
        let dir = temp("required");
        let main = Path::new("old.tex");
        let required = [
            "_backup/open.tex",
            "old.tex",
            "drafts/old2.tex",
            "sections/a.tex",
        ]
        .map(PathBuf::from);
        for path in &required {
            fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
            fs::write(dir.join(path), "").unwrap();
        }
        for name in [
            "_backup/other.tex",
            "drafts/extra.tex",
            "sections/b.tex",
            "old2.tex",
        ] {
            fs::write(dir.join(name), "").unwrap();
        }
        let hidden = HashSet::from([PathBuf::from("sections"), PathBuf::from("_backup")]);
        let (files, truncated) = source_files(&dir, main, &required, true, &hidden);
        assert_eq!(files, required);
        assert!(!truncated);
        let (files, _) = source_files(&dir, main, &required, false, &hidden);
        assert_eq!(files.len(), 8);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sidebar_traverses_by_level_up_to_eight_directories() {
        let dir = temp("depth");
        let mut rel = PathBuf::new();
        for _ in 0..9 {
            rel.push("level");
            fs::create_dir(dir.join(&rel)).unwrap();
            fs::write(dir.join(&rel).join("part.tex"), "").unwrap();
        }
        fs::write(dir.join("sections/end.tex"), "").unwrap();
        fs::write(dir.join("main.tex"), "").unwrap();
        let (files, truncated) =
            source_files(&dir, Path::new("main.tex"), &[], false, &HashSet::new());
        assert!(truncated);
        assert_eq!(files.len(), 10);
        assert_eq!(files[0], Path::new("main.tex"));
        assert_eq!(files[2], Path::new("sections/end.tex"));
        assert_eq!(
            files.last().unwrap(),
            &rel.parent().unwrap().join("part.tex")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn sidebar_ignores_directory_symlinks() {
        let dir = temp("links");
        fs::write(dir.join("sections/entry.tex"), "").unwrap();
        std::os::unix::fs::symlink(dir.join("sections"), dir.join("link")).unwrap();
        std::os::unix::fs::symlink(&dir, dir.join("sections/loop")).unwrap();
        let (files, truncated) =
            source_files(&dir, Path::new("main.tex"), &[], false, &HashSet::new());
        assert!(!truncated);
        assert_eq!(files, [PathBuf::from("sections/entry.tex")]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sidebar_limits_only_listed_files_and_preserves_shallow_files() {
        let dir = temp("limit");
        fs::create_dir_all(dir.join("a/b")).unwrap();
        let main = Path::new("main.tex");
        fs::write(dir.join(main), "").unwrap();
        fs::write(dir.join("sections/body.tex"), "").unwrap();
        fs::write(dir.join("extra.py"), "").unwrap();
        for i in 0..FILE_LIMIT - 2 {
            fs::write(dir.join(format!("a/b/{i}.tex")), "").unwrap();
        }
        let hidden = HashSet::new();
        let (files, truncated) = source_files(&dir, main, &[], true, &hidden);
        assert_eq!(files.len(), 8_000);
        assert!(!truncated);
        fs::write(dir.join("a/b/extra.tex"), "").unwrap();
        let (files, truncated) = source_files(&dir, main, &[], true, &hidden);
        assert_eq!(files.len(), 8_000);
        assert!(truncated);
        assert_eq!(files[0], main);
        assert_eq!(files[1], Path::new("sections/body.tex"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn roots_and_projects() {
        let dir = temp("roots");
        let main = "\\documentclass{article}\n\\begin{document}\n\\input{sections/intro}\n\\end{document}\n";
        fs::write(dir.join("paper.tex"), main).unwrap();
        fs::write(
            dir.join("notes.tex"),
            "\\documentclass{article}\\begin{document}x\\end{document}",
        )
        .unwrap();
        let intro = dir.join("sections/intro.tex");
        fs::write(&intro, "\\section{Intro}\nText.").unwrap();
        // A section finds the main file that inputs it.
        assert_eq!(
            root_for(&intro, "\\section{Intro}").unwrap(),
            dir.join("paper.tex")
        );
        // A magic comment wins.
        assert_eq!(
            root_for(&intro, "% !TEX root = ../notes.tex\n\\section{Intro}").unwrap(),
            dir.join("notes.tex")
        );
        assert!(matches!(
            root_for(&intro, "% !TEX root = ../gone.tex\n"),
            Err(ProjectError::MissingRoot(_))
        ));
        let lone = dir.join("sections/lone.tex");
        assert!(matches!(
            root_for(&lone, "Text."),
            Err(ProjectError::NoRoot { .. })
        ));
        // The folder's main file: paper.tex ranks above notes.tex.
        assert_eq!(find_main(&dir).unwrap(), dir.join("paper.tex"));
        let files = tex_files(&dir);
        assert_eq!(files.len(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }
}
