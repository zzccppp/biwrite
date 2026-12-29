//! The whole paper of a project of several files for the translation pane:
//! the files the main file includes, to any depth and in order, around the
//! open document, each paragraph with its translation as known. That is
//! the paragraph a paired file in the other language has for it, else the
//! translation in the cache. Nothing is requested.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use biwrite_core::pair::{align, units};
use biwrite_core::segment::segment_with;
use biwrite_core::utf16::byte_to_utf16;
use biwrite_core::{Direction, LatexEngine, Mode, PreambleIndex};
use biwrite_latex as latex;
use serde::Serialize;

use crate::error::{CommandError, CommandResult};
use crate::latex_commands::{self, Project, canonical, project, relative};
use crate::state::{Doc, Document};

/// Most bytes of the files read for the view.
const BUDGET: usize = 4 << 20;
/// Deepest chain of includes followed.
const DEPTH: usize = 6;

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperView {
    /// The paper before the open document, and after it.
    pub before: Vec<PaperPart>,
    pub after: Vec<PaperPart>,
    /// What the open document includes, by the name its include gives
    /// (without `./` and `.tex`), with what that includes in turn.
    pub inside: Vec<Inside>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Inside {
    pub name: String,
    pub parts: Vec<PaperPart>,
}

/// Paragraphs of one file in a row.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperPart {
    /// Relative to the project folder.
    pub file: String,
    pub blocks: Vec<PaperBlock>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperBlock {
    /// UTF-16 range of the paragraph in its file as saved.
    pub from: usize,
    pub to: usize,
    pub heading: bool,
    pub source: String,
    /// In the language the pane shows; `None` when not known.
    pub translation: Option<String>,
}

enum Item {
    Part(PaperPart),
    Open,
    Inside(Inside),
}

struct Walk<'a> {
    state: &'a Document,
    reader: SourceReader,
    open: PathBuf,
    editor: &'a str,
    /// The language the pane shows is Chinese.
    zh: bool,
    preamble: PreambleIndex,
}

struct SourceReader {
    dir: PathBuf,
    seen: HashSet<PathBuf>,
    budget: usize,
}

/// The include commands of `text` outside comments: where each ends and
/// the name it gives.
fn includes(text: &str) -> Vec<(usize, usize, String)> {
    const COMMANDS: [&str; 3] = ["\\input{", "\\include{", "\\subfile{"];
    let mut out = Vec::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let end = latex::project::uncommented(line).len().min(line.len());
        let mut at = 0;
        while let Some((i, len)) = COMMANDS
            .iter()
            .filter_map(|c| line[at..end].find(c).map(|i| (at + i, c.len())))
            .min_by_key(|(i, _)| *i)
        {
            let Some(close) = line[i + len..end].find('}') else {
                break;
            };
            let name = line[i + len..i + len + close].trim().to_owned();
            out.push((start + i, start + i + len + close + 1, name));
            at = i + len + close + 1;
        }
        start += line.len();
    }
    out
}

/// The name as the view gives it: without `./` and `.tex`.
fn plain_name(name: &str) -> String {
    name.trim()
        .trim_start_matches("./")
        .trim_end_matches(".tex")
        .to_owned()
}

impl SourceReader {
    fn new(dir: PathBuf, root: &Path) -> Self {
        Self {
            dir,
            seen: HashSet::from([root.to_owned()]),
            budget: BUDGET,
        }
    }

    /// The project file `name` names, once.
    fn find(&mut self, name: &str) -> Option<PathBuf> {
        if name.is_empty() || name.contains('\\') || name.contains('#') {
            return None;
        }
        let plain = self.dir.join(name);
        let path = if plain.extension().is_some() && plain.is_file() {
            plain
        } else {
            self.dir.join(format!("{name}.tex"))
        };
        let path = path.canonicalize().ok()?;
        (path.starts_with(&self.dir) && path.is_file() && self.seen.insert(path.clone()))
            .then_some(path)
    }

    fn read(&mut self, path: &Path) -> Option<String> {
        use std::io::Read;
        let file = std::fs::File::open(path).ok()?;
        if file.metadata().ok()?.len() > self.budget as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(self.budget as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        self.budget = self.budget.checked_sub(bytes.len())?;
        Some(
            biwrite_core::TextFile::decode(bytes)
                .ok()?
                .text()
                .to_owned(),
        )
    }

    /// `path` and what it includes, in order. `text_of` gives another file
    /// than the open one as it is to be listed.
    fn collect(
        &mut self,
        path: &Path,
        (open, editor): (&Path, &str),
        text_of: &dyn Fn(&Path, String) -> String,
        depth: usize,
        files: &mut Vec<SourceFile>,
    ) {
        let Some(file) = relative(path, &self.dir) else {
            return;
        };
        let text = if path == open {
            editor.to_owned()
        } else if let Some(text) = self.read(path) {
            text_of(path, text)
        } else {
            return;
        };
        let children = if depth > 0 {
            includes(&text)
        } else {
            Vec::new()
        };
        files.push(SourceFile { file, text });
        for (_, _, name) in children {
            if let Some(child) = self.find(&name) {
                self.collect(&child, (open, editor), text_of, depth - 1, files);
            }
        }
    }
}

#[derive(Serialize)]
pub struct SourceFile {
    pub file: String,
    pub(crate) text: String,
}

#[derive(Serialize)]
pub struct ProjectSources {
    pub folder: String,
    pub root: String,
    pub files: Vec<SourceFile>,
}

pub(crate) fn sources(p: &Project, editor: &str) -> ProjectSources {
    sources_as(p, editor, &|_, text| text)
}

fn sources_as(
    p: &Project,
    editor: &str,
    text_of: &dyn Fn(&Path, String) -> String,
) -> ProjectSources {
    let mut files = Vec::new();
    let mut reader = SourceReader::new(p.dir.clone(), &p.root);
    reader.collect(&p.root, (&p.path, editor), text_of, DEPTH, &mut files);
    ProjectSources {
        folder: p.dir.display().to_string(),
        root: relative(&p.root, &p.dir).unwrap_or_default(),
        files,
    }
}

/// The document and its project in the language not edited, for the outline
/// in that language.
#[derive(Serialize)]
pub struct OtherSources {
    /// The open document's file in it (relative to the project folder).
    pub current: String,
    /// Its text.
    pub text: String,
    /// `None` outside a LaTeX project.
    pub project: Option<ProjectSources>,
}

/// As the PDF of that language would be built now. Asks for no translation.
pub(crate) fn other_sources(state: &Document) -> OtherSources {
    let paper = latex_commands::other_paper(state);
    let project = paper.project.as_ref().map(|p| {
        sources_as(p, &paper.text, &|path, text| match paper.toward {
            Some(toward) => latex_commands::part_in(state, path, text, toward),
            None => text,
        })
    });
    OtherSources {
        current: paper
            .project
            .as_ref()
            .and_then(|p| relative(&p.path, &p.dir))
            .unwrap_or_default(),
        text: paper.text,
        project,
    }
}

#[tauri::command]
pub async fn latex_other_sources(state: Doc) -> CommandResult<OtherSources> {
    tokio::task::spawn_blocking(move || other_sources(&state))
        .await
        .map_err(|e| CommandError::Task(e.to_string()))
}

#[tauri::command]
pub async fn latex_sources(state: Doc) -> CommandResult<Option<ProjectSources>> {
    tokio::task::spawn_blocking(move || {
        let p = project(&state).ok()?;
        Some(sources(&p, &state.engine.text()))
    })
    .await
    .map_err(|e| CommandError::Task(e.to_string()))
}

impl Walk<'_> {
    /// The paragraphs of `text` (of `file`) with their translations.
    fn blocks(&self, file: &Path, text: &str) -> Vec<(usize, PaperBlock)> {
        let chinese = crate::pairing::is_chinese(text);
        if chinese != self.zh {
            // Its own file in that language, paragraph for paragraph.
            let paired = crate::pairing::mirror_path(self.state, file)
                .and_then(|m| std::fs::read(m).ok())
                .and_then(|b| biwrite_core::TextFile::decode(b).ok())
                .map(|f| f.text().to_owned())
                .filter(|t| crate::pairing::is_chinese(t) == self.zh);
            if let Some(other) = paired {
                let list = units(text, Mode::Latex);
                let theirs = units(&other, Mode::Latex);
                let translations: HashMap<usize, String> = align(text, &other, Mode::Latex)
                    .pairs
                    .into_iter()
                    .filter_map(|(i, j)| {
                        let unit = theirs.get(j)?;
                        Some((list.get(i)?.segment, other[unit.content.clone()].to_owned()))
                    })
                    .collect();
                return list
                    .iter()
                    .map(|u| {
                        let source = text[u.content.clone()].to_owned();
                        let translation = translations.get(&u.segment).cloned();
                        let r = byte_to_utf16(text, [u.content.start, u.content.end]);
                        (
                            u.range.start,
                            PaperBlock {
                                from: r[0],
                                to: r[1],
                                heading: matches!(
                                    u.kind,
                                    biwrite_core::SegmentKind::Heading { .. }
                                ),
                                source,
                                translation,
                            },
                        )
                    })
                    .collect();
            }
        }

        let segs = segment_with(text, Mode::Latex, LatexEngine::Cst, Some(&self.preamble));
        let translations: HashMap<usize, String> = if chinese == self.zh {
            HashMap::new()
        } else {
            let toward = if self.zh {
                Direction::EnZh
            } else {
                Direction::ZhEn
            };
            self.state
                .engine
                .cached_translations(text, Mode::Latex, toward)
        };
        segs.into_iter()
            .enumerate()
            .filter(|(_, s)| s.kind.is_translatable() && !s.content(text).trim().is_empty())
            .map(|(i, s)| {
                let source = s.content(text).to_owned();
                let translation = if chinese == self.zh {
                    Some(source.clone())
                } else {
                    translations.get(&i).cloned()
                };
                let r = byte_to_utf16(text, [s.content.start, s.content.end]);
                (
                    s.range.start,
                    PaperBlock {
                        from: r[0],
                        to: r[1],
                        heading: matches!(s.kind, biwrite_core::SegmentKind::Heading { .. }),
                        source,
                        translation,
                    },
                )
            })
            .collect()
    }

    /// `file` (its text `text`) as items, with the files it includes in
    /// their place, to `depth` levels.
    fn walk(&mut self, file: &Path, text: &str, depth: usize) -> Vec<Item> {
        let mut items = Vec::new();
        let found: Vec<(usize, usize, String)> = includes(text);
        if *file == self.open {
            items.push(Item::Open);
            for (_, _, name) in found {
                let Some(sub) = (depth > 0).then(|| self.reader.find(&name)).flatten() else {
                    continue;
                };
                let Some(sub_text) = self.reader.read(&sub) else {
                    continue;
                };
                let inner = self.walk(&sub, &sub_text, depth - 1);
                items.push(Item::Inside(Inside {
                    name: plain_name(&name),
                    parts: parts_of(inner),
                }));
            }
            return items;
        }
        let rel = relative(file, &self.reader.dir).unwrap_or_default();
        let mut blocks = self.blocks(file, text).into_iter().peekable();
        let mut run: Vec<PaperBlock> = Vec::new();
        for (at, _, name) in found {
            while let Some((_, block)) = blocks.next_if(|(start, _)| *start < at) {
                run.push(block);
            }
            let Some(sub) = (depth > 0).then(|| self.reader.find(&name)).flatten() else {
                continue;
            };
            let sub_text = if sub == self.open {
                self.editor.to_owned()
            } else {
                let Some(t) = self.reader.read(&sub) else {
                    continue;
                };
                t
            };
            if !run.is_empty() {
                items.push(Item::Part(PaperPart {
                    file: rel.clone(),
                    blocks: std::mem::take(&mut run),
                }));
            }
            items.extend(self.walk(&sub, &sub_text, depth - 1));
        }
        run.extend(blocks.map(|(_, b)| b));
        if !run.is_empty() {
            items.push(Item::Part(PaperPart {
                file: rel,
                blocks: run,
            }));
        }
        items
    }
}

/// The parts among `items` (what an include of the open document holds).
fn parts_of(items: Vec<Item>) -> Vec<PaperPart> {
    items
        .into_iter()
        .filter_map(|i| match i {
            Item::Part(p) => Some(p),
            _ => None,
        })
        .collect()
}

/// The whole paper around the open document `text` (see the module), or
/// `None` outside a LaTeX project of several files.
pub(crate) fn paper_view(state: &Document, text: &str) -> Option<PaperView> {
    if state.engine.mode() != Mode::Latex {
        return None;
    }
    let p = project(state).ok()?;
    let preamble = crate::project_translate::project_preamble(&p.dir, &p.root, &p.root_text);
    state.engine.set_preamble(Some(preamble.clone()));
    let zh = state.engine.direction() == Direction::EnZh;
    let root = canonical(&p.root);
    let mut walk = Walk {
        state,
        reader: SourceReader::new(canonical(&p.dir), &root),
        open: canonical(&p.path),
        editor: text,
        zh,
        preamble,
    };
    let root_text = if root == walk.open {
        text.to_owned()
    } else {
        p.root_text.clone()
    };
    let items = walk.walk(&root, &root_text, DEPTH);
    let mut view = PaperView::default();
    let mut passed = false;
    for item in items {
        match item {
            Item::Open => passed = true,
            Item::Inside(i) => view.inside.push(i),
            Item::Part(part) if passed => view.after.push(part),
            Item::Part(part) => view.before.push(part),
        }
    }
    let alone = view.before.is_empty() && view.after.is_empty() && view.inside.is_empty();
    (!alone && passed).then_some(view)
}

/// The whole paper of the open document's project for the translation
/// pane (see the module).
#[tauri::command]
pub async fn latex_paper(state: Doc, text: String) -> CommandResult<Option<PaperView>> {
    Ok(paper_view(&state, &text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn includes_are_found_outside_comments() {
        let text = "a\n\\input{sections/intro}\n% \\input{x}\n\\include{./b.tex} \\subfile{c}\n";
        let names: Vec<String> = includes(text).into_iter().map(|(_, _, n)| n).collect();
        assert_eq!(names, ["sections/intro", "./b.tex", "c"]);
        assert_eq!(plain_name("./b.tex"), "b");
    }

    #[test]
    fn sidebar_sources_follow_live_includes_within_project_and_limits() {
        use std::fs;
        let tmp = std::env::temp_dir().join(format!("biwrite-sources-{}", std::process::id()));
        let dir = tmp.join("paper");
        fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let root = dir.join("main.tex");
        let open = dir.join("part.tex");
        fs::write(
            &root,
            r"\input{part}\input{../outside}\input{link}\input{big}",
        )
        .unwrap();
        fs::write(&open, "saved").unwrap();
        fs::write(tmp.join("outside.tex"), "external").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(tmp.join("outside.tex"), dir.join("link.tex")).unwrap();
        fs::File::create(dir.join("big.tex"))
            .unwrap()
            .set_len(BUDGET as u64)
            .unwrap();
        for n in 0..DEPTH {
            fs::write(
                dir.join(format!("{n}.tex")),
                format!(r"\include{{main}}\input{{{}}}", n + 1),
            )
            .unwrap();
        }
        let mut reader = SourceReader::new(dir, &root);
        let mut files = Vec::new();
        let live = r"\subfile{0}\input{0}";
        reader.collect(&root, (&open, live), &|_, text| text, DEPTH, &mut files);
        assert_eq!(files.len(), DEPTH + 1);
        assert_eq!(files[0].file, "main.tex");
        assert_eq!(files[1].text, live);
        for (n, file) in files[2..].iter().enumerate() {
            assert_eq!(file.file, format!("{n}.tex"));
        }
        fs::remove_dir_all(tmp).unwrap();
    }
}
