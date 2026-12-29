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
/// Windows of one document's: past these, the one shown longest ago is used
/// again. Each holds a page of its own in memory.
const MAX_WINDOWS: usize = 8;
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
        /// The figure or table in the language not edited: what `file` is in
        /// that language, as the outline has it (see `latex_other_sources`).
        #[serde(default)]
        other: Option<String>,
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
pub struct Exhibits {
    shelf: Mutex<Shelf>,
    /// Windows open one after the other, each clear of the ones before.
    opening: Mutex<()>,
}

#[derive(Default)]
struct Shelf {
    last: u64,
    windows: HashMap<String, Entry>,
}

impl Exhibits {
    fn shelf(&self) -> std::sync::MutexGuard<'_, Shelf> {
        self.shelf.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn at(&self, label: &str) -> Option<Exhibit> {
        self.shelf().windows.get(label).map(|e| e.shown.clone())
    }

    /// Put `shown` into the window of `owner`'s that shows it already, else
    /// into a new one (`true`).
    fn place(&self, owner: &str, mut shown: Exhibit) -> (String, bool) {
        let mut shelf = self.shelf();
        shelf.last += 1;
        shown.id = shelf.last;
        let theirs: Vec<(&String, &Exhibit)> = shelf
            .windows
            .iter()
            .filter(|(label, e)| is_viewer(label) && e.owner == owner)
            .map(|(label, e)| (label, &e.shown))
            .collect();
        let there = theirs
            .iter()
            .find(|(_, e)| e.key == shown.key)
            .or_else(|| {
                theirs
                    .iter()
                    .min_by_key(|(_, e)| e.id)
                    .filter(|_| theirs.len() >= MAX_WINDOWS)
            })
            .map(|(label, _)| (*label).clone());
        let new = there.is_none();
        let label = there.unwrap_or_else(|| {
            let mut n = 1;
            while shelf.windows.contains_key(&format!("{PREFIX}{n}")) {
                n += 1;
            }
            format!("{PREFIX}{n}")
        });
        let owner = owner.to_owned();
        shelf.windows.insert(label.clone(), Entry { owner, shown });
        (label, new)
    }

    /// Put `shown` into the document window `label` itself.
    fn dock(&self, label: &str, mut shown: Exhibit) -> Exhibit {
        let mut shelf = self.shelf();
        shelf.last += 1;
        shown.id = shelf.last;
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
    let exhibit = |title: String, key: String, parts: Vec<Part>| Exhibit {
        id: 0,
        title,
        parts,
        key,
    };
    let (file, from, to, title, other) = match ask {
        Ask::File { file } => {
            let project = latex_commands::project(state)?;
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
            other,
        } => (file, from, to, title, other),
    };
    let other_paper = other.is_some().then(|| latex_commands::other_paper(state));
    let project = match &other_paper {
        Some(paper) => paper.project.clone().ok_or_else(|| {
            CommandError::Settings("Save the document as a .tex file first.".into())
        })?,
        None => latex_commands::project(state)?,
    };
    let path = latex_commands::project_file(&project.dir, &file, true)?;
    let here = path == project.path && other.is_none();
    if here {
        state.sync_text(document, &text)?;
    }
    let lang = other.as_ref().map(|_| latex_commands::other_lang(state));
    let text = match other {
        Some(text) => text,
        None if here => text,
        None => files::read_text_file(path.clone()).await?.text().to_owned(),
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
    let key = format!("{lang:?}\n{}\n{nth}\n{title}", path.display());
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
    let typeset = match &other_paper {
        Some(paper) => latex_commands::typeset_other(state, paper, &path, &text, &offsets).await?,
        None => latex_commands::typeset(state, &path, here, &text, &offsets).await?,
    };
    if let Some((pdf, boxes)) = typeset {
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
    room: Option<Area>,
) -> CommandResult<Shown> {
    let Some(found) = find(&state, ask, text, document).await? else {
        return Ok(Shown {
            here: None,
            needs_pdf: true,
        });
    };
    let here = if popout {
        open(&app, &exhibits, &window, found, room)?;
        None
    } else {
        Some(exhibits.dock(window.label(), found))
    };
    Ok(Shown {
        here,
        needs_pdf: false,
    })
}

/// Show `shown` in a window of its own that belongs to `owner`, which keeps
/// the focus, or in the one that shows it already. `room`: see [`room_of`].
fn open<R: Runtime>(
    app: &AppHandle<R>,
    exhibits: &Exhibits,
    owner: &WebviewWindow<R>,
    shown: Exhibit,
    room: Option<Area>,
) -> CommandResult<()> {
    let _alone = exhibits
        .opening
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let title = window_title(&shown.title);
    let shape = shown
        .parts
        .first()
        .and_then(|p| p.boxes.first())
        .map(|b| b.height / b.width.max(1.0));
    let (label, new) = exhibits.place(owner.label(), shown);
    if !new && let Some(there) = app.get_webview_window(&label) {
        let _ = there.set_title(&title);
        let _ = there.unminimize();
        let _ = there.show();
        // Out from under the others.
        let _ = there.set_focus();
        return app
            .emit_to(&label, EVENT_CHANGED, ())
            .map_err(|e| CommandError::Window(e.to_string()));
    }
    let made = build(app, owner, &label, &title, shape, room);
    if made.is_err() {
        exhibits.take(&label);
    }
    made.map_err(|e| CommandError::Window(e.to_string()))
}

/// A place on the screen in logical points: left, top, width, height.
type Area = [f64; 4];

/// Room for a title bar.
const TITLE: f64 = 32.0;
/// What the borders at the left and right add to a window's width. On
/// Windows they are there to be dragged, and not seen.
const BORDERS: f64 = if cfg!(windows) { 16.0 } else { 0.0 };
/// Space between windows and around them.
const GAP: f64 = 10.0;

/// The size of the window (inside) for something `shape` times as high as
/// wide (`None`: not known), so that four fit into `room`, two by two.
fn window_size(room: Area, shape: Option<f64>) -> (f64, f64) {
    /// The bar over the picture, and the space around the picture.
    const BAR: f64 = 42.0 + 24.0;
    let most = |side: f64, least: f64, most: f64| ((side - 3.0 * GAP) / 2.0).clamp(least, most);
    let width = most(room[2], 360.0, 760.0) - BORDERS;
    let height = (most(room[3], 260.0, 600.0) - TITLE).max(220.0);
    let Some(shape) = shape.filter(|s| *s > 0.0) else {
        return (width, height);
    };
    let wide = ((height - BAR) / shape).clamp(360.0_f64.min(width), width);
    (wide, (wide * shape + BAR).clamp(180.0, height))
}

/// Where a window of `size` goes in `room`: a corner, the right ones first
/// (clear of the text), that is the least covered by the windows at `taken`.
/// With no corner left it goes a little beside the last one.
fn window_place(room: Area, size: (f64, f64), taken: &[Area]) -> (f64, f64) {
    let (width, height) = (size.0 + BORDERS, size.1 + TITLE);
    let [left, top, wide, high] = room;
    let right = (left + wide - width - GAP).max(left);
    let bottom = (top + high - height - GAP).max(top);
    let corners = [
        (right, top + GAP),
        (right, bottom),
        (left + GAP, top + GAP),
        (left + GAP, bottom),
    ];
    let covered = |&(x, y): &(f64, f64)| -> f64 {
        let side =
            |a: f64, len: f64, b: f64, other: f64| ((a + len).min(b + other) - a.max(b)).max(0.0);
        taken
            .iter()
            .map(|t| side(x, width, t[0], t[2]) * side(y, height, t[1], t[3]))
            .sum()
    };
    // Windows at two corners may touch: that is no cover.
    if let Some(free) = corners.iter().find(|c| covered(c) < width * height * 0.05) {
        return *free;
    }
    let step = 28.0 * (taken.len() % 8) as f64;
    ((right - step).max(left), top + GAP + step)
}

/// The room the windows of `owner` go into on the screen: `inside` it (the
/// text and the translation, so that the outline stays in reach), or all of
/// the screen it is on when that is small.
fn room_of<R: Runtime>(owner: &WebviewWindow<R>, inside: Option<Area>) -> Option<Area> {
    let scale = owner.scale_factor().ok()?;
    let area = |x: i32, y: i32, w: u32, h: u32| -> Area {
        [x.into(), y.into(), w.into(), h.into()].map(|n: f64| n / scale)
    };
    let (at, size) = (owner.inner_position().ok()?, owner.inner_size().ok()?);
    let mut room = area(at.x, at.y, size.width, size.height);
    if let Some([left, top, width, height]) = inside {
        room = [room[0] + left, room[1] + top, width, height];
    }
    let Some(monitor) = owner.current_monitor().ok().flatten() else {
        return Some(room);
    };
    let work = monitor.work_area();
    let screen = area(
        work.position.x,
        work.position.y,
        work.size.width,
        work.size.height,
    );
    Some(clip(room, screen).unwrap_or(screen))
}

/// The part of `room` on the screen, if four windows have room there.
fn clip(room: Area, screen: Area) -> Option<Area> {
    let (left, top) = (room[0].max(screen[0]), room[1].max(screen[1]));
    let width = (room[0] + room[2]).min(screen[0] + screen[2]) - left;
    let height = (room[1] + room[3]).min(screen[1] + screen[3]) - top;
    (width >= 860.0 && height >= 600.0).then_some([left, top, width, height])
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
    shape: Option<f64>,
    inside: Option<Area>,
) -> tauri::Result<()> {
    let room = room_of(owner, inside);
    let size = window_size(room.unwrap_or([0.0, 0.0, 1440.0, 860.0]), shape);
    let mut builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App("index.html".into()))
        .title(title)
        .inner_size(size.0, size.1)
        .min_inner_size(280.0, 180.0)
        .focused(false);
    if let Some(room) = room {
        let taken: Vec<Area> = app
            .webview_windows()
            .iter()
            .filter(|(l, w)| is_viewer(l) && w.is_visible().unwrap_or(false))
            .filter_map(|(_, w)| {
                let scale = w.scale_factor().ok()?;
                let (at, size) = (w.outer_position().ok()?, w.outer_size().ok()?);
                Some(
                    [
                        at.x.into(),
                        at.y.into(),
                        size.width.into(),
                        size.height.into(),
                    ]
                    .map(|n: f64| n / scale),
                )
            })
            .collect();
        let (x, y) = window_place(room, size, &taken);
        builder = builder.position(x, y);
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

/// Move what the document's window shows into a window of its own.
#[tauri::command]
pub async fn exhibit_pop(
    app: AppHandle,
    window: WebviewWindow,
    exhibits: State<'_, Exhibits>,
    room: Option<Area>,
) -> CommandResult<()> {
    match exhibits.take(window.label()) {
        Some(entry) => open(&app, &exhibits, &window, entry.shown, room),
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
                other: None,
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
    fn each_has_a_window_of_its_own() {
        let all = Exhibits::default();
        assert_eq!(all.place("main", shown("a")), ("view-1".into(), true));
        assert_eq!(all.place("main", shown("b")), ("view-2".into(), true));
        // Asked for again: where it is.
        assert_eq!(all.place("main", shown("a")), ("view-1".into(), false));
        assert_eq!(all.at("view-2").unwrap().title, "b");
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
        // The first closed: its label is free again.
        all.take("view-1");
        assert_eq!(all.place("main", shown("c")), ("view-1".into(), true));
        // As many as there may be: the one shown longest ago gives way.
        for i in 3..=MAX_WINDOWS {
            assert!(all.place("main", shown(&format!("more {i}"))).1);
        }
        assert_eq!(all.windows_of("main").len(), MAX_WINDOWS);
        assert_eq!(all.place("main", shown("b")), ("view-2".into(), false));
        assert_eq!(all.place("main", shown("new")), ("view-1".into(), false));
        assert_eq!(all.windows_of("main").len(), MAX_WINDOWS);
    }

    #[test]
    fn four_windows_are_seen_at_once() {
        for room in [
            [0.0, 38.0, 1512.0, 905.0],
            [0.0, 25.0, 1280.0, 695.0],
            [-1920.0, 0.0, 1920.0, 1040.0],
            [0.0, 0.0, 1366.0, 728.0],
        ] {
            // A wide table, one in a column, and two pictures.
            let mut taken: Vec<Area> = Vec::new();
            for shape in [Some(0.5), Some(1.35), None, None] {
                let size = window_size(room, shape);
                let (x, y) = window_place(room, size, &taken);
                let area = [x, y, size.0 + BORDERS, size.1 + TITLE];
                assert!(x >= room[0] && x + area[2] <= room[0] + room[2], "{area:?}");
                assert!(y >= room[1] && y + area[3] <= room[1] + room[3], "{area:?}");
                for t in &taken {
                    let apart = x >= t[0] + t[2]
                        || t[0] >= x + area[2]
                        || y >= t[1] + t[3]
                        || t[1] >= y + area[3];
                    assert!(apart, "{area:?} over {t:?} in {room:?}");
                }
                taken.push(area);
            }
            // The first is at the right, clear of the text.
            assert!(taken[0][0] > room[0] + room[2] / 2.0 - 1.0);
            // A fifth lies over the others, inside the room.
            let size = window_size(room, None);
            let (x, y) = window_place(room, size, &taken);
            assert!(x >= room[0] && y >= room[1]);
            // A place given up is used again.
            let second = taken.remove(1);
            let (x, y) = window_place(room, window_size(room, Some(1.35)), &taken);
            assert_eq!((x, y), (second[0], second[1]));
        }
    }

    #[test]
    fn a_small_window_leaves_its_viewers_the_screen() {
        let screen = [0.0, 25.0, 1512.0, 900.0];
        // The text beside the sidebar, below the toolbar.
        let text = [240.0, 105.0, 1272.0, 790.0];
        assert_eq!(clip(text, screen), Some(text));
        // Partly off the screen: what is on it.
        assert_eq!(
            clip([400.0, 105.0, 1272.0, 790.0], screen),
            Some([400.0, 105.0, 1112.0, 790.0])
        );
        assert_eq!(clip([240.0, 105.0, 700.0, 790.0], screen), None);
        assert_eq!(clip([240.0, 500.0, 1272.0, 790.0], screen), None);
    }

    #[test]
    fn a_window_has_the_shape_of_what_it_shows() {
        let room = [0.0, 0.0, 1512.0, 900.0];
        let (w, h) = window_size(room, Some(0.25));
        assert!((w * 0.25 + 66.0 - h).abs() < 1.0, "{w} {h}");
        // High and narrow: narrower rather than cut off.
        let (w, h) = window_size(room, Some(1.35));
        assert!(w < 740.0 && w * 1.35 + 66.0 >= h - 1.0, "{w} {h}");
        // A long table of a page: still a window to read in.
        assert_eq!(window_size(room, Some(9.0)).0, 360.0);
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
                other: None,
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
                    other: None,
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

    /// What the outline in the other language asks for: the environment
    /// `start` begins in `file` of it.
    fn ask_other(sources: &crate::paper_view::OtherSources, file: &str, start: &str) -> Ask {
        let text = sources
            .project
            .iter()
            .flat_map(|p| &p.files)
            .find(|f| f.file == file)
            .map_or(&sources.text, |f| &f.text)
            .clone();
        let from = text
            .find(start)
            .unwrap_or_else(|| panic!("{start} in {text}"));
        let end = if start.contains("table") {
            "\\end{table}"
        } else {
            "\\end{figure}"
        };
        let to = from + text[from..].find(end).unwrap() + end.len();
        let units = |at: usize| text[..at].encode_utf16().count();
        Ask::Float {
            file: file.into(),
            from: units(from),
            to: units(to),
            title: "T".into(),
            other: Some(text),
        }
    }

    fn main_file(chinese: bool, body: &str) -> String {
        let (class, words) = if chinese {
            (
                "\\documentclass[fontset=fandol]{ctexart}",
                "这是论文的中文版本，正文用中文写成。",
            )
        } else {
            (
                "\\documentclass{article}",
                "This is the English version of the paper.",
            )
        };
        format!(
            "{class}\n\\usepackage{{booktabs,graphicx}}\n\\begin{{document}}\n{words}\n\n{body}\n\\end{{document}}\n"
        )
    }

    fn picture(name: &str, caption: &str) -> String {
        format!(
            "\\begin{{figure}}\n\\includegraphics{{figs/{name}}}\n\\caption{{{caption}}}\n\\end{{figure}}\n"
        )
    }

    /// The Chinese paper's figure is the picture its own text names, for a
    /// paired file, a part of a paper with a Chinese main file, and a part
    /// without one.
    #[tokio::test]
    async fn the_other_language_shows_its_own_picture() {
        let (dir, state) = paper("other");
        std::fs::write(dir.join("figs/plot-zh.png"), b"\x89PNG").unwrap();
        let en = picture("plot", "The plot.");
        let zh = picture("plot-zh", "结果图，由作者绘制。");
        let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        let shown = async |start: &str, file: &str| {
            let sources = crate::paper_view::other_sources(&state);
            let ask = ask_other(&sources, file, start);
            let document = state.engine.document();
            let text = state.engine.text();
            let found = find(&state, ask, text, document).await.unwrap().unwrap();
            (sources.current, found)
        };

        write("main.tex", &main_file(false, &en));
        write("main_zh.tex", &main_file(true, &zh));
        crate::commands::open_path(&state, dir.join("main.tex"))
            .await
            .unwrap();
        crate::pair_tests::settle(&state).await;
        let (current, other) = shown("\\begin{figure}", "main_zh.tex").await;
        assert_eq!(current, "main_zh.tex");
        assert_eq!(other.parts[0].path, dir.join("figs/plot-zh.png"));
        // The English one is another figure: both can be open.
        let text = state.engine.text();
        let from = text.find("\\begin{figure}").unwrap();
        let ask = Ask::Float {
            file: "main.tex".into(),
            from,
            to: from + en.trim_end().len(),
            title: "T".into(),
            other: None,
        };
        let own = find(&state, ask, text, state.engine.document())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(own.parts[0].path, dir.join("figs/plot.png"));
        assert_ne!(own.key, other.key);
        // The Chinese file open: the English one is the other.
        crate::commands::open_path(&state, dir.join("main_zh.tex"))
            .await
            .unwrap();
        crate::pair_tests::settle(&state).await;
        let (current, other) = shown("\\begin{figure}", "main.tex").await;
        assert_eq!(current, "main.tex");
        assert_eq!(other.parts[0].path, dir.join("figs/plot.png"));

        // Parts, with a main file in each language.
        write(
            "part.tex",
            &format!("The English part of the paper.\n\n{en}"),
        );
        write("part_zh.tex", &format!("论文这一部分的中文版本。\n\n{zh}"));
        write("main.tex", &main_file(false, "\\input{part}"));
        write("main_zh.tex", &main_file(true, "\\input{part_zh}"));
        crate::commands::open_path(&state, dir.join("part.tex"))
            .await
            .unwrap();
        crate::pair_tests::settle(&state).await;
        let (current, other) = shown("\\begin{figure}", "part_zh.tex").await;
        assert_eq!(current, "part_zh.tex");
        assert_eq!(other.parts[0].path, dir.join("figs/plot-zh.png"));
        let files = crate::paper_view::other_sources(&state).project.unwrap();
        assert_eq!(files.root, "main_zh.tex");
        assert!(files.files.iter().any(|f| f.file == "part_zh.tex"));

        // No main file in Chinese: the part's Chinese in the paper there is.
        std::fs::remove_file(dir.join("main_zh.tex")).unwrap();
        crate::commands::open_path(&state, dir.join("part.tex"))
            .await
            .unwrap();
        crate::pair_tests::settle(&state).await;
        let (current, other) = shown("\\begin{figure}", "part.tex").await;
        assert_eq!(current, "part.tex");
        assert_eq!(other.parts[0].path, dir.join("figs/plot-zh.png"));
        // The main file open: the part is still the author's Chinese one.
        crate::commands::open_path(&state, dir.join("main.tex"))
            .await
            .unwrap();
        crate::pair_tests::settle(&state).await;
        let (_, other) = shown("\\begin{figure}", "part.tex").await;
        assert_eq!(other.parts[0].path, dir.join("figs/plot-zh.png"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Outside a project there is a text to outline, and no figure to show.
    #[tokio::test]
    async fn a_note_has_an_outline_in_the_other_language_too() {
        let (dir, state) = paper("note");
        let path = dir.join("note.md");
        std::fs::write(&path, "# A heading\n\nA paragraph of the note.\n").unwrap();
        crate::commands::open_path(&state, path).await.unwrap();
        crate::pair_tests::settle(&state).await;
        let sources = crate::paper_view::other_sources(&state);
        assert!(sources.project.is_none());
        assert!(sources.text.starts_with("# "), "{}", sources.text);
        assert_ne!(sources.text, state.engine.text(), "translated");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Really built: the table of the Chinese PDF, from a paired file, from
    /// the translation, of a part, and with a main file of its own.
    #[tokio::test]
    #[ignore = "needs a TeX distribution"]
    async fn a_table_is_found_in_the_other_pdf() {
        let (dir, state) = paper("other-tex");
        let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        let table_zh = TABLE.replace("Results.", "各方法的结果。");
        let filler = "Lorem ipsum dolor sit amet, consectetur adipiscing elit.\n\n".repeat(6);
        let filler_zh = "这一段用来占据版面，使表格不在第一行。\n\n".repeat(6);
        let check = async |file: &str, case: &str| {
            let sources = crate::paper_view::other_sources(&state);
            let ask = ask_other(&sources, file, "\\begin{table}");
            let document = state.engine.document();
            let found = find(&state, ask, state.engine.text(), document)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{case}: not in the PDF"));
            let zh = latex_commands::pdf_of(&state, latex_commands::Lang::Zh).unwrap();
            assert_eq!(found.parts[0].path, zh, "{case}");
            let boxes = &found.parts[0].boxes;
            assert_eq!(boxes.len(), 1, "{case}: {boxes:?}");
            assert!(
                (40.0..130.0).contains(&boxes[0].height),
                "{case}: {boxes:?}"
            );
        };
        let open = async |name: &str| {
            crate::commands::open_path(&state, dir.join(name))
                .await
                .unwrap();
            crate::pair_tests::settle(&state).await;
            crate::pdf_click_tests::build(&state, latex_commands::Lang::Zh).await;
        };

        // From the translation, the table in the open file and in a part.
        write(
            "part.tex",
            &format!("The English part of the paper.\n\n{TABLE}"),
        );
        write(
            "main.tex",
            &main_file(false, &format!("{filler}{TABLE}\n\\input{{part}}")),
        );
        open("part.tex").await;
        check("part.tex", "a part, translated").await;
        check("main.tex", "the main file around it").await;
        open("main.tex").await;
        check("main.tex", "the main file, translated").await;
        check("part.tex", "its part, from the cache").await;
        // The part has a Chinese file of its own.
        write(
            "part_zh.tex",
            &format!("论文这一部分的中文版本。\n\n{table_zh}"),
        );
        open("main.tex").await;
        check("part.tex", "its part's own Chinese file").await;

        // A paired main file, also with an edit not saved.
        write(
            "main_zh.tex",
            &main_file(true, &format!("{filler_zh}{table_zh}\n\\input{{part_zh}}")),
        );
        open("main.tex").await;
        check("main_zh.tex", "a paired file").await;
        check("part_zh.tex", "a part of the paired file").await;
        // The part open, its main file in Chinese as saved.
        open("part.tex").await;
        check("part_zh.tex", "a paired part").await;
        check("main_zh.tex", "the Chinese main file").await;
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
        open(&handle, &all, &main, shown("a"), None).unwrap();
        open(&handle, &all, &main, shown("a"), None).unwrap();
        assert_eq!(views(), ["view-1"]);
        open(&handle, &all, &main, shown("c"), None).unwrap();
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
