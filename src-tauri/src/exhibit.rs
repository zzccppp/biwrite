//! A figure or table of the paper shown on its own, beside the text: in a
//! small window that stays above the document's (`view-1`, `view-2`, …), or
//! in the document's window. A picture is shown from its file. A table, a
//! drawing or a figure of several pictures is shown as the PDF has it, cut
//! out around the boxes SyncTeX gives for its lines.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use biwrite_core::utf16::utf16_to_byte;
use biwrite_latex::synctex::PdfBox;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime, State, WebviewUrl, WebviewWindow};
use tauri::{WebviewWindowBuilder, ipc::Response};

use crate::error::{CommandError, CommandResult};
use crate::state::{Doc, Document};
use crate::{figures, files, latex_commands};

const PREFIX: &str = "view-";
/// What a window shows has changed (it asks for it with `exhibit_get`).
const EVENT_CHANGED: &str = "exhibit-changed";
/// What a window of its own showed is back in the document's window.
const EVENT_DOCKED: &str = "exhibit-docked";
const MAX_BYTES: u64 = 100 << 20;
/// Lines of a float looked up in the PDF, at most.
const MAX_LINES: usize = 16;

/// Whether `label` is the window of a figure or table.
pub fn is_viewer(label: &str) -> bool {
    label.starts_with(PREFIX)
}

/// What to show.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Ask {
    /// A picture or PDF of the project, relative to its folder.
    File { file: String },
    /// The figure or table at `from..to` (UTF-16) of a file of the project.
    Float {
        file: String,
        from: usize,
        to: usize,
        title: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub name: String,
    pub mime: &'static str,
    /// The places of a PDF to show, one per page. Empty: the whole file.
    pub boxes: Vec<PdfBox>,
    #[serde(skip)]
    path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Exhibit {
    /// Tells one shown from the next.
    pub id: u64,
    pub title: String,
    pub pinned: bool,
    pub parts: Vec<Part>,
    /// The same figure or table again, whatever it looks like now.
    #[serde(skip)]
    key: String,
}

struct Entry {
    /// The document window it was asked for in.
    owner: String,
    shown: Exhibit,
}

/// What each window shows, by window label.
#[derive(Default)]
pub struct Exhibits(Mutex<Shelf>);

#[derive(Default)]
struct Shelf {
    last: u64,
    windows: HashMap<String, Entry>,
}

impl Exhibits {
    fn shelf(&self) -> std::sync::MutexGuard<'_, Shelf> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn at(&self, label: &str) -> Option<Exhibit> {
        self.shelf().windows.get(label).map(|e| e.shown.clone())
    }

    /// Put `shown` into the window of `owner`'s that shows it already, else
    /// into the one not pinned, else into a new one (`true`).
    fn place(&self, owner: &str, mut shown: Exhibit) -> (String, bool) {
        let mut shelf = self.shelf();
        shelf.last += 1;
        shown.id = shelf.last;
        let mut theirs: Vec<(&String, &Entry)> = shelf
            .windows
            .iter()
            .filter(|(label, e)| is_viewer(label) && e.owner == owner)
            .collect();
        theirs.sort_by_key(|(label, _)| *label);
        let found = theirs
            .iter()
            .find(|(_, e)| e.shown.key == shown.key)
            .or_else(|| theirs.iter().find(|(_, e)| !e.shown.pinned))
            .map(|(label, e)| ((*label).clone(), e.shown.pinned));
        let (label, new) = match found {
            Some((label, pinned)) => {
                shown.pinned = pinned;
                (label, false)
            }
            None => {
                shown.pinned = false;
                let mut n = 1;
                while shelf.windows.contains_key(&format!("{PREFIX}{n}")) {
                    n += 1;
                }
                (format!("{PREFIX}{n}"), true)
            }
        };
        let owner = owner.to_owned();
        shelf.windows.insert(label.clone(), Entry { owner, shown });
        (label, new)
    }

    /// Put `shown` into the document window `label` itself.
    fn dock(&self, label: &str, mut shown: Exhibit) -> Exhibit {
        let mut shelf = self.shelf();
        shelf.last += 1;
        shown.id = shelf.last;
        shown.pinned = false;
        let entry = Entry {
            owner: label.to_owned(),
            shown: shown.clone(),
        };
        shelf.windows.insert(label.to_owned(), entry);
        shown
    }

    fn take(&self, label: &str) -> Option<Entry> {
        self.shelf().windows.remove(label)
    }

    fn windows_of(&self, owner: &str) -> Vec<String> {
        self.shelf()
            .windows
            .iter()
            .filter(|(label, e)| is_viewer(label) && e.owner == owner)
            .map(|(label, _)| label.clone())
            .collect()
    }
}

/// The type of a file that can be shown, by its extension.
fn mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    Some(match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => return None,
    })
}

fn part(path: PathBuf, name: String) -> Option<Part> {
    Some(Part {
        mime: mime(&path)?,
        name,
        boxes: Vec::new(),
        path,
    })
}

/// The pictures `\includegraphics` names in `float`, found as TeX finds them
/// from `dir`. `None`: one of them is missing or of a kind not shown.
fn pictures(dir: &Path, preamble: &str, float: &str) -> Option<Vec<Part>> {
    let folders = crate::image_fetch::folders(dir, preamble);
    figures::pictures(preamble, float)
        .into_iter()
        .map(|name| {
            let name = name?;
            let given = ["", ".pdf", ".png", ".jpg", ".jpeg"];
            let path = folders
                .iter()
                .flat_map(|f| given.iter().map(move |ext| (f, ext)))
                .map(|(f, ext)| f.join(format!("{name}{ext}")))
                .find(|p| p.is_file())?;
            part(path, name)
        })
        .collect()
}

/// Whether TeX typesets something for `line` (without its comment). The
/// other lines have no box of their own: SyncTeX gives a neighbour's.
fn typesets(line: &str) -> bool {
    const QUIET: &[&str] = &[
        "centering",
        "label",
        "vspace",
        "hspace",
        "setlength",
        "addtolength",
        "small",
        "footnotesize",
        "scriptsize",
        "tiny",
        "normalsize",
        "large",
        "toprule",
        "midrule",
        "bottomrule",
        "hline",
        "cmidrule",
        "cline",
        "renewcommand",
        "arraystretch",
        "tabcolsep",
        "captionsetup",
        "par",
        "noindent",
        "definecolor",
        "rowcolors",
        "raggedright",
    ];
    const BLOCKS: &[&str] = &[
        "table",
        "figure",
        "center",
        "small",
        "footnotesize",
        "threeparttable",
        "wraptable",
        "wrapfigure",
        "sidewaystable",
        "sidewaysfigure",
        "adjustbox",
        "minipage",
        "subtable",
        "subfigure",
        "SCfigure",
        "longtable",
    ];
    let mut rest = line.trim_start();
    while let Some(after) = rest.strip_prefix('\\') {
        let len = after
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after.len());
        let (name, mut tail) = after.split_at(len);
        let quiet = match name {
            "begin" | "end" => {
                let block = tail.strip_prefix('{').and_then(|t| t.split('}').next());
                block.is_some_and(|b| BLOCKS.contains(&b.trim_end_matches('*')))
            }
            _ => QUIET.contains(&name),
        };
        if !quiet {
            return true;
        }
        // Its arguments with it.
        tail = tail.trim_start_matches('*');
        while let Some((open, close)) = match tail.chars().next() {
            Some('{') => Some(('{', '}')),
            Some('[') => Some(('[', ']')),
            Some('(') => Some(('(', ')')),
            _ => None,
        } {
            let mut depth = 0;
            let end = tail.char_indices().find_map(|(i, c)| {
                depth += i32::from(c == open) - i32::from(c == close);
                (depth == 0).then_some(i + 1)
            });
            tail = &tail[end.unwrap_or(tail.len())..];
        }
        rest = tail.trim_start();
    }
    !rest.trim().is_empty()
}

/// Offsets (bytes) in `text` of the lines of the float at `from..to` that
/// TeX typesets, [`MAX_LINES`] of them spread over it at most.
fn lines_shown(text: &str, from: usize, to: usize) -> Vec<usize> {
    let mut at = from;
    let mut out = Vec::new();
    for line in text[from..to].split_inclusive('\n') {
        if typesets(figures::code(line).trim()) {
            out.push(at);
        }
        at += line.len();
    }
    if out.len() <= MAX_LINES {
        return out;
    }
    let last = out.len() - 1;
    (0..MAX_LINES)
        .map(|i| out[i * last / (MAX_LINES - 1)])
        .collect()
}

/// One box per page around what `lines` (the boxes of each line of a float)
/// were typeset as. Boxes away from the others belong to the text around.
fn regions(lines: &[Vec<PdfBox>]) -> Vec<PdfBox> {
    /// How far apart boxes of one float are, at most (points).
    const GAP: f64 = 28.0;
    struct Group {
        area: [f64; 4],
        lines: Vec<usize>,
    }
    let mut pages: HashMap<u32, Vec<Group>> = HashMap::new();
    for (n, boxes) in lines.iter().enumerate() {
        for b in boxes {
            // `parse_view` adds room for descenders in proportion.
            let height = b.height / 1.3;
            let bottom = b.top + height + (0.3 * height).min(4.0);
            let mut group = Group {
                area: [b.left, b.top, b.left + b.width, bottom],
                lines: vec![n],
            };
            let groups = pages.entry(b.page).or_default();
            // Joining one may bring it near another.
            while let Some(i) = groups.iter().position(|g| {
                let (a, b) = (&g.area, &group.area);
                a[0] - GAP < b[2] && b[0] - GAP < a[2] && a[1] - GAP < b[3] && b[1] - GAP < a[3]
            }) {
                let g = groups.swap_remove(i);
                group.area = [
                    group.area[0].min(g.area[0]),
                    group.area[1].min(g.area[1]),
                    group.area[2].max(g.area[2]),
                    group.area[3].max(g.area[3]),
                ];
                group.lines.extend(g.lines);
            }
            group.lines.sort_unstable();
            group.lines.dedup();
            groups.push(group);
        }
    }
    let size = |g: &Group| {
        let [l, t, r, b] = g.area;
        (g.lines.len(), ((r - l) * (b - t)) as u64)
    };
    let mut best: Vec<(u32, Group)> = pages
        .into_iter()
        .filter_map(|(page, groups)| Some((page, groups.into_iter().max_by_key(size)?)))
        .collect();
    let most = best.iter().map(|(_, g)| g.lines.len()).max().unwrap_or(0);
    // A long table goes on over several pages.
    best.retain(|(_, g)| g.lines.len() == most || g.lines.len() * 5 >= lines.len().max(10));
    best.sort_by_key(|(page, _)| *page);
    best.into_iter()
        .map(|(page, g)| PdfBox {
            page,
            left: g.area[0],
            top: g.area[1],
            width: g.area[2] - g.area[0],
            height: g.area[3] - g.area[1],
        })
        .collect()
}

/// What `ask` shows. `None`: only a build of the PDF has it, and there is
/// none (or it does not have it).
async fn find(
    state: &Document,
    ask: Ask,
    text: String,
    document: u64,
) -> CommandResult<Option<Exhibit>> {
    let project = latex_commands::project(state)?;
    let exhibit = |title: String, key: String, parts: Vec<Part>| Exhibit {
        id: 0,
        title,
        pinned: false,
        parts,
        key,
    };
    let (file, from, to, title) = match ask {
        Ask::File { file } => {
            let path = latex_commands::project_file(&project.dir, &file, false)?;
            let key = path.display().to_string();
            let shown = part(path, file.clone())
                .ok_or_else(|| CommandError::Settings(format!("{file} is not a picture")))?;
            return Ok(Some(exhibit(file, key, vec![shown])));
        }
        Ask::Float {
            file,
            from,
            to,
            title,
        } => (file, from, to, title),
    };
    let path = latex_commands::project_file(&project.dir, &file, true)?;
    let here = path == project.path;
    if here {
        state.sync_text(document, &text)?;
    }
    let text = if here {
        text
    } else {
        files::read_text_file(path.clone()).await?.text().to_owned()
    };
    let from = utf16_to_byte(&text, from);
    let to = utf16_to_byte(&text, to).max(from);
    let preamble = biwrite_latex::project::preamble(&project.root_text);
    let float = figures::code(&text[from..to]);
    // By its place among the floats: several may have the same title.
    let nth: usize = ["\\begin{table", "\\begin{figure"]
        .iter()
        .map(|begin| text[..from].matches(begin).count())
        .sum();
    let key = format!("{}\n{nth}\n{title}", path.display());
    let mixed = ["{tabular", "{tikzpicture}", "{picture}", "\\input"]
        .iter()
        .any(|other| float.contains(other));
    let own = if mixed {
        Vec::new()
    } else {
        pictures(&project.dir, preamble, &float).unwrap_or_default()
    };
    if own.len() == 1 {
        return Ok(Some(exhibit(title, key, own)));
    }
    let offsets = lines_shown(&text, from, to);
    if let Some((pdf, boxes)) = latex_commands::typeset(state, &path, here, &text, &offsets).await?
    {
        let boxes = regions(&boxes);
        if !boxes.is_empty() {
            let name = title.clone();
            let shown = Part {
                name,
                mime: "application/pdf",
                boxes,
                path: pdf,
            };
            return Ok(Some(exhibit(title, key, vec![shown])));
        }
    }
    Ok((!own.is_empty()).then(|| exhibit(title, key, own)))
}

/// The answer to `exhibit_show`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Shown {
    /// To show in the window that asked (not in one of its own).
    here: Option<Exhibit>,
    /// The PDF has to be built first.
    needs_pdf: bool,
}

/// Show a figure or table: in a window of its own (`popout`), else in the
/// window that asks.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn exhibit_show(
    app: AppHandle,
    window: WebviewWindow,
    state: Doc,
    exhibits: State<'_, Exhibits>,
    ask: Ask,
    popout: bool,
    text: String,
    document: u64,
) -> CommandResult<Shown> {
    let Some(found) = find(&state, ask, text, document).await? else {
        return Ok(Shown {
            here: None,
            needs_pdf: true,
        });
    };
    let here = if popout {
        open(&app, &exhibits, &window, found)?;
        None
    } else {
        Some(exhibits.dock(window.label(), found))
    };
    Ok(Shown {
        here,
        needs_pdf: false,
    })
}

/// Show `shown` in a window that belongs to `owner`, which keeps the focus.
fn open<R: Runtime>(
    app: &AppHandle<R>,
    exhibits: &Exhibits,
    owner: &WebviewWindow<R>,
    shown: Exhibit,
) -> CommandResult<()> {
    let title = window_title(&shown.title);
    let shape = shown.parts.first().and_then(|p| p.boxes.first()).cloned();
    let (label, new) = exhibits.place(owner.label(), shown);
    if !new && let Some(there) = app.get_webview_window(&label) {
        let _ = there.set_title(&title);
        let _ = there.unminimize();
        let _ = there.show();
        return app
            .emit_to(&label, EVENT_CHANGED, ())
            .map_err(|e| CommandError::Window(e.to_string()));
    }
    let made = build(app, owner, &label, &title, shape.as_ref());
    if made.is_err() {
        exhibits.take(&label);
    }
    made.map_err(|e| CommandError::Window(e.to_string()))
}

fn window_title(title: &str) -> String {
    const MOST: usize = 80;
    if title.chars().count() <= MOST {
        return title.to_owned();
    }
    let mut short: String = title.chars().take(MOST).collect();
    short.push('…');
    short
}

fn build<R: Runtime>(
    app: &AppHandle<R>,
    owner: &WebviewWindow<R>,
    label: &str,
    title: &str,
    shape: Option<&PdfBox>,
) -> tauri::Result<()> {
    const WIDTH: f64 = 760.0;
    const BAR: f64 = 42.0;
    let height = shape.map_or(560.0, |b| {
        (WIDTH * b.height / b.width.max(1.0) + BAR + 24.0).clamp(240.0, 760.0)
    });
    let mut builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App("index.html".into()))
        .title(title)
        .inner_size(WIDTH, height)
        .min_inner_size(280.0, 180.0)
        .focused(false);
    // Over the right half of the document's window, clear of the text.
    if let (Ok(scale), Ok(at), Ok(size)) = (
        owner.scale_factor(),
        owner.outer_position(),
        owner.outer_size(),
    ) {
        let at = at.to_logical::<f64>(scale);
        let size = size.to_logical::<f64>(scale);
        let step = 28.0
            * (app
                .webview_windows()
                .keys()
                .filter(|l| is_viewer(l))
                .count()
                % 6) as f64;
        let x = (at.x + size.width - WIDTH - 24.0 + step).max(at.x);
        builder = builder.position(x, at.y + 110.0 + step);
    }
    // Above the document's window, also while that has the focus.
    if cfg!(any(target_os = "macos", windows)) {
        builder = builder.parent(owner)?;
    }
    builder.build().map(|_| ())
}

/// What the window that asks shows.
#[tauri::command]
pub fn exhibit_get(window: WebviewWindow, exhibits: State<'_, Exhibits>) -> Option<Exhibit> {
    exhibits.at(window.label())
}

/// The file behind part `part` of the exhibit `id` the window shows.
#[tauri::command]
pub async fn exhibit_data(
    window: WebviewWindow,
    exhibits: State<'_, Exhibits>,
    id: u64,
    part: usize,
) -> CommandResult<Response> {
    let path = file_of(&exhibits, window.label(), id, part)?;
    Ok(Response::new(
        files::read_small_file(path, MAX_BYTES).await?,
    ))
}

fn file_of(exhibits: &Exhibits, label: &str, id: u64, part: usize) -> CommandResult<PathBuf> {
    exhibits
        .at(label)
        .filter(|e| e.id == id)
        .and_then(|e| e.parts.get(part).map(|p| p.path.clone()))
        .ok_or_else(|| CommandError::Settings("This is no longer shown.".into()))
}

#[tauri::command]
pub fn exhibit_reveal(
    window: WebviewWindow,
    exhibits: State<'_, Exhibits>,
    id: u64,
    part: usize,
) -> CommandResult<()> {
    files::reveal_file(&file_of(&exhibits, window.label(), id, part)?)
}

/// Keep what the window shows: the next one opens in another window.
#[tauri::command]
pub fn exhibit_pin(window: WebviewWindow, exhibits: State<'_, Exhibits>, on: bool) {
    if let Some(entry) = exhibits.shelf().windows.get_mut(window.label()) {
        entry.shown.pinned = on;
    }
}

/// Move what the document's window shows into a window of its own.
#[tauri::command]
pub async fn exhibit_pop(
    app: AppHandle,
    window: WebviewWindow,
    exhibits: State<'_, Exhibits>,
) -> CommandResult<()> {
    match exhibits.take(window.label()) {
        Some(entry) => open(&app, &exhibits, &window, entry.shown),
        None => Ok(()),
    }
}

/// Move what a window of its own shows back into the document's window.
#[tauri::command]
pub async fn exhibit_dock(
    app: AppHandle,
    window: WebviewWindow,
    exhibits: State<'_, Exhibits>,
) -> CommandResult<()> {
    dock(&app, &exhibits, &window).map_err(|e| CommandError::Window(e.to_string()))
}

fn dock<R: Runtime>(
    app: &AppHandle<R>,
    exhibits: &Exhibits,
    window: &WebviewWindow<R>,
) -> tauri::Result<()> {
    if is_viewer(window.label())
        && let Some(entry) = exhibits.take(window.label())
    {
        exhibits.dock(&entry.owner, entry.shown);
        app.emit_to(&entry.owner, EVENT_DOCKED, ())?;
    }
    window.destroy()
}

/// Close the window of the exhibit that asks, or forget what the document's
/// window shows.
#[tauri::command]
pub async fn exhibit_close(
    window: WebviewWindow,
    exhibits: State<'_, Exhibits>,
) -> CommandResult<()> {
    exhibits.take(window.label());
    if is_viewer(window.label()) {
        window
            .destroy()
            .map_err(|e| CommandError::Window(e.to_string()))?;
    }
    Ok(())
}

/// Window `label` is gone: nothing is kept for it, and the windows that
/// belong to it go too.
pub fn closed<R: Runtime>(app: &AppHandle<R>, label: &str) {
    let Some(exhibits) = app.try_state::<Exhibits>() else {
        return;
    };
    exhibits.take(label);
    close_windows_of(app, label);
}

/// Close the windows that belong to `owner` (closed, or hidden in the tray).
pub fn close_windows_of<R: Runtime>(app: &AppHandle<R>, owner: &str) {
    let Some(exhibits) = app.try_state::<Exhibits>() else {
        return;
    };
    for label in exhibits.windows_of(owner) {
        exhibits.take(&label);
        if let Some(window) = app.get_webview_window(&label)
            && let Err(e) = window.destroy()
        {
            log::warn!("could not close {label}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "\\begin{table}[t]\n\\centering\\small\n% a note\n\\begin{tabular}{lc}\n\\toprule\nA & B \\\\\n\\cmidrule(lr){1-2}\n1 & 2 \\\\\n\\bottomrule\n\\end{tabular}\n\\caption{Results.}\\label{tab:r}\n\\end{table}\n";

    fn at(page: u32, left: f64, top: f64, width: f64, height: f64) -> PdfBox {
        PdfBox {
            page,
            left,
            top,
            width,
            height: height * 1.3,
        }
    }

    fn shown(key: &str) -> Exhibit {
        Exhibit {
            id: 0,
            title: key.into(),
            pinned: false,
            parts: Vec::new(),
            key: key.into(),
        }
    }

    #[test]
    fn only_lines_with_output_are_looked_up() {
        let lines: Vec<&str> = lines_shown(TABLE, 0, TABLE.len())
            .into_iter()
            .map(|at| TABLE[at..].lines().next().unwrap())
            .collect();
        assert_eq!(
            lines,
            [
                "\\begin{tabular}{lc}",
                "A & B \\\\",
                "1 & 2 \\\\",
                "\\end{tabular}",
                "\\caption{Results.}\\label{tab:r}",
            ]
        );
        // A long one is sampled, its first and last lines with it.
        let long = format!("{}end\n", "a & b \\\\\n".repeat(400));
        let some = lines_shown(&long, 0, long.len());
        assert_eq!(some.len(), MAX_LINES);
        assert_eq!((some[0], &long[some[MAX_LINES - 1]..]), (0, "end\n"));
        assert!(lines_shown("", 0, 0).is_empty());
        assert!(!typesets("\\label{unclosed"));
    }

    /// A picture alone is shown from its file. One beside a table, or a
    /// float without pictures, is shown as the PDF has it.
    #[tokio::test]
    async fn a_picture_alone_needs_no_pdf() {
        let picture = "\\begin{figure}\n\\includegraphics{fig/a}\n\\caption{A.}\n\\end{figure}\n";
        let beside = picture.replace("\\caption", "\\begin{tabular}{c}1\\end{tabular}\\caption");
        let two = picture.replace("{fig/a}", "{fig/a}\\includegraphics{fig/b}");
        let (dir, state) = paper("alone");
        std::fs::create_dir_all(dir.join("fig")).unwrap();
        for name in ["a.png", "b.jpg"] {
            std::fs::write(dir.join("fig").join(name), "x").unwrap();
        }
        let text = format!(
            "\\documentclass{{article}}\n\\begin{{document}}\n{picture}{picture}{beside}{two}{TABLE}\\end{{document}}\n"
        );
        let path = dir.join("main.tex");
        std::fs::write(&path, &text).unwrap();
        crate::commands::open_path(&state, path).await.unwrap();
        let document = state.engine.document();
        let mut found = Vec::new();
        let first = text.find(picture).unwrap();
        for (from, float) in [
            (first, picture),
            (first + picture.len(), picture),
            (text.find(&beside).unwrap(), beside.as_str()),
            (text.find(&two).unwrap(), two.as_str()),
            (text.find(TABLE).unwrap(), TABLE),
        ] {
            let ask = Ask::Float {
                file: "main.tex".into(),
                from,
                to: from + float.len(),
                title: "Figure".into(),
            };
            found.push(find(&state, ask, text.clone(), document).await.unwrap());
        }
        let names = |e: &Option<Exhibit>| {
            e.as_ref()
                .map(|e| e.parts.iter().map(|p| p.name.clone()).collect::<Vec<_>>())
        };
        assert_eq!(names(&found[0]), Some(vec!["fig/a".into()]));
        assert_eq!(names(&found[2]), None);
        assert_eq!(names(&found[3]), Some(vec!["fig/a".into(), "fig/b".into()]));
        assert_eq!(names(&found[4]), None);
        // Two of the same title are two.
        let keys: Vec<&str> = found.iter().flatten().map(|e| e.key.as_str()).collect();
        assert_ne!(keys[0], keys[1]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Boxes as SyncTeX gave them for a table at the top of the right
    /// column: a line without output of its own gives the text around.
    #[test]
    fn a_table_is_cut_out_without_the_text_around_it() {
        let rows = [
            vec![at(1, 378.0, 128.0, 93.0, 12.0)],
            vec![
                at(1, 311.0, 278.0, 229.0, 9.0),
                at(1, 311.0, 361.0, 229.0, 9.0),
            ],
            vec![
                at(1, 378.0, 157.0, 93.0, 12.0),
                at(1, 378.0, 125.0, 93.0, 59.0),
            ],
            vec![
                at(1, 311.0, 125.0, 229.0, 59.0),
                at(1, 311.0, 195.0, 229.0, 7.0),
            ],
            vec![at(2, 72.0, 400.0, 229.0, 9.0)],
        ];
        let found = regions(&rows);
        assert_eq!(found.len(), 1, "{found:?}");
        let b = &found[0];
        assert_eq!((b.page, b.left, b.top, b.width), (1, 311.0, 125.0, 229.0));
        assert!((77.0..84.0).contains(&b.height), "{}", b.height);
        assert!(regions(&[]).is_empty());
        assert!(regions(&[Vec::new()]).is_empty());
    }

    #[test]
    fn a_table_over_two_pages_gives_both() {
        let rows: Vec<_> = (0..12)
            .map(|n| {
                vec![at(
                    3 + n / 8,
                    72.0,
                    80.0 + 12.0 * f64::from(n % 8),
                    300.0,
                    9.0,
                )]
            })
            .collect();
        let pages: Vec<u32> = regions(&rows).iter().map(|b| b.page).collect();
        assert_eq!(pages, [3, 4]);
    }

    #[test]
    fn one_window_is_used_again_unless_it_is_pinned() {
        let all = Exhibits::default();
        assert_eq!(all.place("main", shown("a")), ("view-1".into(), true));
        assert_eq!(all.place("main", shown("b")), ("view-1".into(), false));
        assert_eq!(all.at("view-1").unwrap().title, "b");
        all.shelf().windows.get_mut("view-1").unwrap().shown.pinned = true;
        assert_eq!(all.place("main", shown("c")), ("view-2".into(), true));
        assert_eq!(all.place("main", shown("d")), ("view-2".into(), false));
        // Shown in a pinned window already: there, and it stays pinned.
        assert_eq!(all.place("main", shown("b")), ("view-1".into(), false));
        assert!(all.at("view-1").unwrap().pinned);
        // Another document's window has its own.
        assert_eq!(all.place("doc-2", shown("a")), ("view-3".into(), true));
        let ids: std::collections::HashSet<u64> = ["view-1", "view-2", "view-3"]
            .iter()
            .map(|l| all.at(l).unwrap().id)
            .collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(all.windows_of("doc-2"), ["view-3"]);
        // Shown in the document's own window, it takes none of them.
        all.dock("main", shown("a"));
        assert_eq!(all.windows_of("main").len(), 2);
        assert_eq!(all.place("main", shown("e")), ("view-2".into(), false));
    }

    fn paper(name: &str) -> (PathBuf, crate::state::Doc) {
        let dir =
            std::env::temp_dir().join(format!("biwrite-exhibit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("figs")).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        std::fs::write(dir.join("figs/plot.png"), b"\x89PNG").unwrap();
        std::fs::write(dir.join("figs/scheme.pdf"), b"%PDF-1.5").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let state = crate::pair_tests::app_state(&dir);
        (dir, state)
    }

    #[tokio::test]
    async fn a_picture_is_found_as_tex_finds_it() {
        let (dir, state) = paper("find");
        let one = "\\begin{figure}\n\\includegraphics[width=3cm]{plot}\n\\caption{中 plot}\n\\end{figure}\n";
        let two = "\\begin{figure}\n\\includegraphics{\\figs/plot.png}\\includegraphics{figs/scheme}\n\\end{figure}\n";
        let text = format!(
            "\\documentclass{{article}}\n\\graphicspath{{{{figs/}}}}\n\\newcommand{{\\figs}}{{figs}}\n\\begin{{document}}\n中文。\n{one}{two}{TABLE}\\end{{document}}\n"
        );
        let path = dir.join("main.tex");
        std::fs::write(&path, &text).unwrap();
        crate::commands::open_path(&state, path).await.unwrap();
        let document = state.engine.document();
        let ask = |part: &str| {
            let from = text.find(part).unwrap();
            let units = |at: usize| text[..at].encode_utf16().count();
            Ask::Float {
                file: "main.tex".into(),
                from: units(from),
                to: units(from + part.len()),
                title: "T".into(),
            }
        };
        let get = |ask| find(&state, ask, text.clone(), document);
        let found = get(ask(one)).await.unwrap().unwrap();
        assert_eq!(found.parts.len(), 1);
        assert_eq!(found.parts[0].path, dir.join("figs/plot.png"));
        assert_eq!(found.parts[0].mime, "image/png");
        // Several pictures without a PDF of the paper: each of them.
        let found = get(ask(two)).await.unwrap().unwrap();
        let names: Vec<_> = found.parts.iter().map(|p| p.path.clone()).collect();
        assert_eq!(
            names,
            [dir.join("figs/plot.png"), dir.join("figs/scheme.pdf")]
        );
        assert!(get(ask(TABLE)).await.unwrap().is_none(), "needs the PDF");
        let file = |f: &str| Ask::File { file: f.into() };
        assert!(get(file("figs/scheme.pdf")).await.unwrap().is_some());
        for bad in ["notes.txt", "../x.png", "figs/none.png", "main.tex"] {
            assert!(get(file(bad)).await.is_err(), "{bad}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Really built: a table, a drawing and a table of its own file are cut
    /// out where the PDF has them, also after an edit above them.
    #[tokio::test]
    #[ignore = "needs a TeX distribution"]
    async fn a_table_is_found_in_the_pdf() {
        let (dir, state) = paper("tex");
        let filler = "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua.\n\n".repeat(12);
        let drawing = "\\begin{figure}[t]\n\\centering\n\\setlength{\\unitlength}{1mm}\n\\begin{picture}(40,20)\n\\put(0,0){\\framebox(40,20){Box}}\n\\end{picture}\n\\caption{A drawing.}\n\\end{figure}\n";
        let part = TABLE.replace("Results.", "From its own file.");
        std::fs::write(dir.join("part.tex"), &part).unwrap();
        let text = format!(
            "\\documentclass[twocolumn]{{article}}\n\\usepackage{{booktabs}}\n\\begin{{document}}\n{filler}{TABLE}\n{filler}{drawing}\n{filler}\\input{{part}}\n\n{filler}\\end{{document}}\n"
        );
        let path = dir.join("main.tex");
        std::fs::write(&path, &text).unwrap();
        crate::commands::open_path(&state, path).await.unwrap();
        let document = state.engine.document();
        crate::pdf_click_tests::build(&state, latex_commands::Lang::En).await;
        let edited = text.replacen("Lorem", "One line more.\n\nLorem", 1);
        for text in [&text, &edited] {
            for (file, body, float) in [
                ("main.tex", text.as_str(), TABLE),
                ("main.tex", text.as_str(), drawing),
                ("part.tex", part.as_str(), part.as_str()),
            ] {
                let from = body.find(float).unwrap();
                let ask = Ask::Float {
                    file: file.into(),
                    from,
                    to: from + float.len(),
                    title: "T".into(),
                };
                let found = find(&state, ask, text.clone(), document)
                    .await
                    .unwrap()
                    .expect("in the PDF");
                let boxes = &found.parts[0].boxes;
                assert_eq!(boxes.len(), 1, "{file}: {boxes:?}");
                let b = &boxes[0];
                // One column wide, and no taller than the float with its caption.
                assert!((200.0..260.0).contains(&b.width), "{file}: {b:?}");
                assert!((40.0..110.0).contains(&b.height), "{file}: {b:?}");
                assert!(b.top < 200.0, "at the top of its column, {file}: {b:?}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn window(
        app: &tauri::App<tauri::test::MockRuntime>,
        label: &str,
    ) -> WebviewWindow<tauri::test::MockRuntime> {
        WebviewWindowBuilder::new(app, label, WebviewUrl::default())
            .build()
            .unwrap()
    }

    /// The windows themselves: opened, used again, docked, and closed with
    /// the document's. (The stand-in runtime knows no parent windows.)
    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn windows_come_and_go_with_the_document() {
        let app = tauri::test::mock_app();
        app.manage(Exhibits::default());
        let handle = app.handle().clone();
        let all = handle.state::<Exhibits>();
        let main = window(&app, "main");
        let views = || {
            let mut labels: Vec<String> = handle
                .webview_windows()
                .into_keys()
                .filter(|l| is_viewer(l))
                .collect();
            labels.sort();
            labels
        };
        open(&handle, &all, &main, shown("a")).unwrap();
        open(&handle, &all, &main, shown("b")).unwrap();
        assert_eq!(views(), ["view-1"]);
        all.shelf().windows.get_mut("view-1").unwrap().shown.pinned = true;
        open(&handle, &all, &main, shown("c")).unwrap();
        assert_eq!(views(), ["view-1", "view-2"]);
        let second = handle.get_webview_window("view-2").unwrap();
        dock(&handle, &all, &second).unwrap();
        assert_eq!(all.at("main").unwrap().title, "c");
        assert!(all.at("view-2").is_none());
        close_windows_of(&handle, "main");
        assert!(all.windows_of("main").is_empty());
        assert_eq!(all.at("main").unwrap().title, "c");
    }

    #[test]
    fn a_long_title_is_cut_between_characters() {
        assert_eq!(window_title("图 1"), "图 1");
        assert_eq!(window_title(&"图".repeat(200)).chars().count(), 81);
    }
}
