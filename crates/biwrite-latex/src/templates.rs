//! Paper templates: folders with a `template.json` manifest. Built-in ones
//! ship with the app (read-only), imported ones live in the app's data
//! folder. A new paper is a copy of a template in a folder the user names.

use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::archive::{self, Unpacked};
use crate::project::{Engine, is_main, order_mains, project_engine, uncommented};

pub const MANIFEST: &str = "template.json";

/// Most files and bytes copied from one template or project.
const MAX_FILES: usize = 600;
const MAX_BYTES: u64 = 80 * 1024 * 1024;

/// Most files looked at to find the main files of a folder. A publisher's
/// package can hold many more files than the one template taken from it.
const MAX_LOOKED_AT: usize = 6000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The file to compile, relative to the template folder.
    pub main: String,
    #[serde(default)]
    pub engine: Option<Engine>,
    /// Where the template files come from (a URL).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    /// The folder name.
    pub id: String,
    pub builtin: bool,
    #[serde(flatten)]
    pub manifest: Manifest,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error("no template named {0}")]
    Unknown(String),
    #[error("built-in templates cannot be removed")]
    Builtin,
    #[error("{0} has no main .tex file (one with \\documentclass and \\begin{{document}})")]
    NoMain(String),
    #[error("{0} already exists and is not empty: choose a new folder name")]
    NotEmpty(String),
    #[error("too large: more than {MAX_FILES} files or {} MB", MAX_BYTES / 1024 / 1024)]
    TooLarge,
    #[error("the archive cannot be read: {0}")]
    Archive(String),
    #[error("{0} is not UTF-8 text")]
    NotUtf8(String),
    #[error("{path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
}

impl TemplateError {
    /// A short name of the kind of error, for the interface to say it in
    /// its own language.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unknown(_) => "unknown",
            Self::Builtin => "builtin",
            Self::NoMain(_) => "noMain",
            Self::NotEmpty(_) => "notEmpty",
            Self::TooLarge => "tooLarge",
            Self::Archive(_) => "archive",
            Self::NotUtf8(_) => "notUtf8",
            Self::Io { .. } => "io",
        }
    }
}

pub(crate) fn io(path: &Path) -> impl FnOnce(std::io::Error) -> TemplateError + '_ {
    move |source| TemplateError::Io {
        path: path.display().to_string(),
        source,
    }
}

/// Build output and editor files that never belong in a template.
pub(crate) const SKIP_EXTENSIONS: &[&str] = &[
    "aux",
    "log",
    "out",
    "toc",
    "lof",
    "lot",
    "fls",
    "fdb_latexmk",
    "synctex",
    "gz",
    "blg",
    "bbl",
    "bcf",
    "nav",
    "snm",
    "vrb",
    "xdv",
    "dvi",
    "idx",
    "ilg",
    "ind",
    "glo",
    "gls",
    "glg",
    "acn",
    "acr",
    "alg",
    "ist",
    "brf",
    "thm",
    "loa",
    "lol",
    "run.xml",
    "biwrite-tmp",
    "zip",
];
pub(crate) const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "build",
    "out",
    "dist",
    "history",
    "__pycache__",
    "__MACOSX",
];

/// Source files of a project folder (relative paths), leaving out hidden
/// files, build output and the compiled PDF of `main`.
pub fn project_files(dir: &Path, main: Option<&Path>) -> Result<Vec<PathBuf>, TemplateError> {
    let output = main.map(|m| {
        m.strip_prefix(dir)
            .map_or_else(
                |_| PathBuf::from(m.file_name().unwrap_or_default()),
                Path::to_path_buf,
            )
            .with_extension("pdf")
    });
    let mut out = Vec::new();
    let mut left = (MAX_FILES, MAX_BYTES);
    walk(
        dir,
        Path::new(""),
        0,
        output.as_deref(),
        &mut out,
        &mut left,
    )?;
    out.sort();
    Ok(out)
}

/// The files of a template rooted at `main` in `dir`. These are its
/// [`project_files`], the `.bbl` of a paper that comes without its `.bib`
/// (as arXiv sources do), and the `.latexmkrc` its build needs.
fn template_files(dir: &Path, main: &Path) -> Result<Vec<PathBuf>, TemplateError> {
    let mut files = project_files(dir, Some(main))?;
    let bbl = main.with_extension("bbl");
    if !files.iter().any(|f| has_extension(f, "bib"))
        && bbl.is_file()
        && let Ok(rel) = bbl.strip_prefix(dir)
    {
        files.push(rel.to_path_buf());
    }
    let rc = main.with_file_name(".latexmkrc");
    if rc.is_file()
        && let Ok(rel) = rc.strip_prefix(dir)
    {
        files.push(rel.to_path_buf());
    }
    Ok(files)
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|x| x.eq_ignore_ascii_case(extension))
}

/// `left` is how many files and bytes may still be added.
fn walk(
    root: &Path,
    rel: &Path,
    depth: usize,
    output: Option<&Path>,
    out: &mut Vec<PathBuf>,
    left: &mut (usize, u64),
) -> Result<(), TemplateError> {
    if depth > 8 {
        return Ok(());
    }
    let dir = root.join(rel);
    let mut entries: Vec<_> = fs::read_dir(&dir)
        .map_err(io(&dir))?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == MANIFEST {
            continue;
        }
        let path = rel.join(&name);
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) {
                walk(root, &path, depth + 1, output, out, left)?;
            }
            continue;
        }
        if !kind.is_file()
            || SKIP_EXTENSIONS
                .iter()
                .any(|x| name.ends_with(&format!(".{x}")))
            || name.ends_with("-blx.bib")
            || output == Some(path.as_path())
        {
            continue;
        }
        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
        if left.0 == 0 || left.1 < size {
            return Err(TemplateError::TooLarge);
        }
        *left = (left.0 - 1, left.1 - size);
        out.push(path);
    }
    Ok(())
}

fn read_manifest(dir: &Path) -> Option<Manifest> {
    let text = fs::read_to_string(dir.join(MANIFEST)).ok()?;
    let m: Manifest = serde_json::from_str(&text).ok()?;
    (!m.name.trim().is_empty() && safe_relative(Path::new(&m.main))).then_some(m)
}

fn describe(dir: &Path, builtin: bool) -> Option<Template> {
    let manifest = read_manifest(dir)?;
    let files = copied_files(dir, &manifest).ok()?;
    let bytes = files
        .iter()
        .filter_map(|f| fs::metadata(dir.join(f)).ok())
        .map(|m| m.len())
        .sum();
    Some(Template {
        id: dir.file_name()?.to_string_lossy().into_owned(),
        builtin,
        manifest,
        files: files.len(),
        bytes,
    })
}

/// What a new paper gets from the template in `dir`.
fn copied_files(dir: &Path, manifest: &Manifest) -> Result<Vec<PathBuf>, TemplateError> {
    template_files(dir, &dir.join(&manifest.main))
}

/// Built-in templates first (in folder order), then the user's by name.
pub fn list(builtin: &Path, user: &Path) -> Vec<Template> {
    let mut out = Vec::new();
    for (root, is_builtin) in [(builtin, true), (user, false)] {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let mut found: Vec<Template> = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir() && !e.file_name().to_string_lossy().starts_with('.'))
            .filter_map(|e| describe(&e.path(), is_builtin))
            .collect();
        if is_builtin {
            found.sort_by(|a, b| a.id.cmp(&b.id));
        } else {
            found.sort_by_key(|t| t.manifest.name.to_lowercase());
        }
        out.extend(found);
    }
    out
}

/// The template folder for `id`.
pub fn find(builtin: &Path, user: &Path, id: &str) -> Result<(PathBuf, Template), TemplateError> {
    if !safe_id(id) {
        return Err(TemplateError::Unknown(id.to_owned()));
    }
    for (root, is_builtin) in [(builtin, true), (user, false)] {
        let dir = root.join(id);
        if let Some(t) = describe(&dir, is_builtin) {
            return Ok((dir, t));
        }
    }
    Err(TemplateError::Unknown(id.to_owned()))
}

/// Copy a template into `dest` (created; it must not hold files yet).
/// Returns the main file to open.
pub fn instantiate(template: &Path, dest: &Path) -> Result<PathBuf, TemplateError> {
    let manifest = read_manifest(template)
        .ok_or_else(|| TemplateError::Unknown(template.display().to_string()))?;
    if fs::read_dir(dest).is_ok_and(|mut d| d.next().is_some()) {
        return Err(TemplateError::NotEmpty(dest.display().to_string()));
    }
    copy_files(template, &copied_files(template, &manifest)?, dest)?;
    Ok(dest.join(manifest.main))
}

fn copy_files(from: &Path, files: &[PathBuf], to: &Path) -> Result<(), TemplateError> {
    for rel in files {
        let to = to.join(rel);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(io(parent))?;
        }
        fs::copy(from.join(rel), &to).map_err(io(&to))?;
    }
    Ok(())
}

/// A folder, or an unpacked archive, about to become a template. The author
/// sees its suggested name and its main files, then [`Draft::import`]s it.
#[derive(Debug)]
pub struct Draft {
    /// The name suggested for the template.
    pub name: String,
    /// The files that compile on their own, relative to the folder with `/`
    /// separators, the one that looks most like the paper first.
    pub mains: Vec<String>,
    root: PathBuf,
    /// The description of a template exported by BiWrite.
    manifest: Option<Manifest>,
    /// Where an archive was unpacked, removed with the draft.
    _unpacked: Option<Unpacked>,
}

impl Draft {
    pub fn from_folder(src: &Path) -> Result<Self, TemplateError> {
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self::new(src.to_path_buf(), &name, &name, None)
    }

    /// Unpack `archive` (a template exported by BiWrite, a publisher's
    /// package, or any LaTeX project) under `temp`.
    pub fn from_archive(archive: &Path, temp: &Path) -> Result<Self, TemplateError> {
        let file = archive
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let unpacked = archive::unpack(archive, temp)?;
        // Single folders around the project.
        let mut root = unpacked.dir().to_path_buf();
        for _ in 0..4 {
            match only_folder(&root) {
                Some(inner) if !root.join(MANIFEST).is_file() => root = inner,
                _ => break,
            }
        }
        Self::new(root, archive::stem(&file), &file, Some(unpacked))
    }

    /// `label` names what was picked in an error.
    fn new(
        root: PathBuf,
        name: &str,
        label: &str,
        unpacked: Option<Unpacked>,
    ) -> Result<Self, TemplateError> {
        let manifest = read_manifest(&root).filter(|m| root.join(&m.main).is_file());
        let mut mains = mains(&root)?;
        if let Some(m) = &manifest {
            mains.retain(|x| *x != m.main);
            mains.insert(0, m.main.clone());
        }
        if mains.is_empty() {
            return Err(TemplateError::NoMain(label.to_owned()));
        }
        let name = match &manifest {
            Some(m) => m.name.clone(),
            None => name.replace('_', " ").trim().to_owned(),
        };
        Ok(Self {
            name: if name.is_empty() {
                "Template".into()
            } else {
                name
            },
            mains,
            root,
            manifest,
            _unpacked: unpacked,
        })
    }

    /// Copy the template of the main file `main` into the user's templates
    /// as `name`.
    pub fn import(&self, main: &str, name: &str, user: &Path) -> Result<Template, TemplateError> {
        if !self.mains.iter().any(|m| m == main) {
            return Err(TemplateError::Unknown(main.to_owned()));
        }
        let path = self.root.join(main);
        let text = String::from_utf8(fs::read(&path).map_err(io(&path))?)
            .map_err(|_| TemplateError::NotUtf8(main.to_owned()))?;
        let root = self.root_of(Path::new(main));
        let files = template_files(&root, &path)?;
        let name = match name.trim() {
            "" => self.name.as_str(),
            name => name,
        };
        let described = self.manifest.as_ref().filter(|m| m.main == main);
        let manifest = Manifest {
            name: name.to_owned(),
            description: described.map(|m| m.description.clone()).unwrap_or_default(),
            main: relative(&path, &root),
            engine: described
                .and_then(|m| m.engine)
                .or_else(|| Some(project_engine(&path, &text))),
            source: described.and_then(|m| m.source.clone()),
        };
        let dest = unique_dir(user, &slug(name))?;
        let result = copy_files(&root, &files, &dest)
            .and_then(|()| write_manifest(&dest, &manifest))
            .and_then(|()| {
                describe(&dest, false).ok_or_else(|| TemplateError::NoMain(name.to_owned()))
            });
        if result.is_err() {
            let _ = fs::remove_dir_all(&dest);
        }
        result
    }

    /// The folder to copy for the main file `main`. A main file in a folder
    /// of its own is a template of its own (one of several in a publisher's
    /// package), unless that folder names files outside it.
    fn root_of(&self, main: &Path) -> PathBuf {
        let Some(dir) = main.parent().filter(|d| !d.as_os_str().is_empty()) else {
            return self.root.clone();
        };
        let own = self.root.join(dir);
        let outside = fs::read_dir(&own)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| has_extension(p, "tex"))
            .any(|p| {
                let text = fs::read(&p).unwrap_or_default();
                uncommented(&String::from_utf8_lossy(&text)).contains("../")
            });
        if self.manifest.is_some() || outside {
            self.root.clone()
        } else {
            own
        }
    }
}

/// The folder in `dir`, when that is all there is.
fn only_folder(dir: &Path) -> Option<PathBuf> {
    let mut entries = fs::read_dir(dir).ok()?.filter_map(Result::ok).filter(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        !name.starts_with('.') && name != "__MACOSX"
    });
    let first = entries.next()?;
    (entries.next().is_none() && first.file_type().is_ok_and(|t| t.is_dir())).then(|| first.path())
}

/// The `.tex` files in and below `dir` that compile on their own, the one
/// that looks most like the paper first.
fn mains(dir: &Path) -> Result<Vec<String>, TemplateError> {
    let mut files = Vec::new();
    let mut left = (MAX_LOOKED_AT, u64::MAX);
    walk(dir, Path::new(""), 0, None, &mut files, &mut left)?;
    let mut found: Vec<(PathBuf, u64)> = files
        .into_iter()
        .filter(|f| has_extension(f, "tex"))
        .filter_map(|f| {
            let bytes = fs::read(dir.join(&f)).ok()?;
            is_main(&String::from_utf8_lossy(&bytes)).then_some((f, bytes.len() as u64))
        })
        .collect();
    let folder = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    order_mains(&mut found, &folder);
    Ok(found
        .iter()
        .map(|(f, _)| relative(f, Path::new("")))
        .collect())
}

/// Copy a project folder into the user's templates. `name` defaults to the
/// folder's name.
pub fn import_folder(
    src: &Path,
    user: &Path,
    name: Option<&str>,
) -> Result<Template, TemplateError> {
    let draft = Draft::from_folder(src)?;
    draft.import(&draft.mains[0], name.unwrap_or(&draft.name), user)
}

/// Import an archive with its suggested name and its likeliest main file.
pub fn import_archive(archive: &Path, user: &Path) -> Result<Template, TemplateError> {
    let draft = Draft::from_archive(archive, &std::env::temp_dir())?;
    draft.import(&draft.mains[0], &draft.name, user)
}

/// Zip a project folder as a template (with a manifest naming `main`).
/// Returns the number of files written.
pub fn export_zip(dir: &Path, main: &Path, dest: &Path) -> Result<usize, TemplateError> {
    let files = template_files(dir, main)?;
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "paper".into());
    let manifest = Manifest {
        name: name.clone(),
        description: String::new(),
        main: relative(main, dir),
        engine: Some(project_engine(
            main,
            &fs::read_to_string(main).unwrap_or_default(),
        )),
        source: None,
    };
    let tmp = dest.with_extension("zip.biwrite-tmp");
    let result = (|| {
        let file = fs::File::create(&tmp).map_err(io(&tmp))?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let prefix = slug(&name);
        let zip_err = |e: zip::result::ZipError| TemplateError::Archive(e.to_string());
        zip.start_file(format!("{prefix}/{MANIFEST}"), options)
            .map_err(zip_err)?;
        let json = serde_json::to_vec_pretty(&manifest).unwrap_or_default();
        zip.write_all(&json).map_err(io(dest))?;
        for rel in &files {
            let unix: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            zip.start_file(format!("{prefix}/{}", unix.join("/")), options)
                .map_err(zip_err)?;
            let bytes = fs::read(dir.join(rel)).map_err(io(&dir.join(rel)))?;
            zip.write_all(&bytes).map_err(io(dest))?;
        }
        zip.finish().map_err(zip_err)?;
        fs::rename(&tmp, dest).map_err(io(dest))?;
        Ok(files.len())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Remove an imported template.
pub fn delete(builtin: &Path, user: &Path, id: &str) -> Result<(), TemplateError> {
    let (dir, t) = find(builtin, user, id)?;
    if t.builtin {
        return Err(TemplateError::Builtin);
    }
    fs::remove_dir_all(&dir).map_err(io(&dir))
}

fn write_manifest(dir: &Path, m: &Manifest) -> Result<(), TemplateError> {
    let path = dir.join(MANIFEST);
    let json = serde_json::to_vec_pretty(m).unwrap_or_default();
    fs::write(&path, json).map_err(io(&path))
}

/// `main` relative to `dir`, with `/` separators.
fn relative(main: &Path, dir: &Path) -> String {
    let rel = main.strip_prefix(dir).unwrap_or(main);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|c| matches!(c, Component::Normal(_)))
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && safe_relative(Path::new(id))
        && !id.contains(['/', '\\'])
}

/// A folder name from a template name: letters, digits and dashes.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out
        .trim_end_matches('-')
        .chars()
        .take(40)
        .collect::<String>();
    if out.is_empty() {
        "template".into()
    } else {
        out
    }
}

/// A new folder under `root` named `base`, `base-2`, `base-3`, …
fn unique_dir(root: &Path, base: &str) -> Result<PathBuf, TemplateError> {
    fs::create_dir_all(root).map_err(io(root))?;
    for n in 1..1000 {
        let name = if n == 1 {
            base.to_owned()
        } else {
            format!("{base}-{n}")
        };
        let dir = root.join(name);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io(&dir)(e)),
        }
    }
    Err(TemplateError::TooLarge)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("biwrite-tpl-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn project(dir: &Path) {
        fs::create_dir_all(dir.join("figures")).unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(
            dir.join("paper.tex"),
            "\\documentclass{article}\n\\usepackage{fontspec}\n\\begin{document}\nHi\n\\end{document}\n",
        )
        .unwrap();
        fs::write(dir.join("refs.bib"), "@misc{a,title={A}}").unwrap();
        fs::write(dir.join("figures/plot.pdf"), "%PDF-1.5").unwrap();
        fs::write(dir.join("paper.pdf"), "%PDF-1.5 output").unwrap();
        fs::write(dir.join("paper.aux"), "\\relax").unwrap();
        fs::write(dir.join(".git/config"), "[core]").unwrap();
    }

    #[test]
    fn project_files_leave_out_build_output() {
        let dir = temp("files");
        project(&dir);
        let files = project_files(&dir, Some(&dir.join("paper.tex"))).unwrap();
        let names: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
        assert_eq!(
            names,
            ["figures/plot.pdf", "paper.tex", "refs.bib"]
                .map(|s| s.replace('/', std::path::MAIN_SEPARATOR_STR))
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn import_export_and_instantiate_round_trip() {
        let root = temp("roundtrip");
        let (builtin, user, src) = (
            root.join("builtin"),
            root.join("user"),
            root.join("My Paper"),
        );
        fs::create_dir_all(&builtin).unwrap();
        project(&src);

        // Folder import names the template after the folder.
        let t = import_folder(&src, &user, None).unwrap();
        assert_eq!(t.id, "my-paper");
        assert_eq!(t.manifest.main, "paper.tex");
        assert_eq!(t.manifest.engine, Some(Engine::Xelatex));
        assert_eq!(t.files, 3);

        // Export, then import the archive: a second copy with its own id.
        let zip_path = root.join("export.zip");
        assert_eq!(
            export_zip(&src, &src.join("paper.tex"), &zip_path).unwrap(),
            3
        );
        let again = import_archive(&zip_path, &user).unwrap();
        assert_eq!(again.id, "my-paper-2");
        assert_eq!(again.manifest.name, "My Paper");
        assert_eq!(list(&builtin, &user).len(), 2);

        // A new paper from the template; an existing non-empty folder is refused.
        let (dir, _) = find(&builtin, &user, "my-paper").unwrap();
        let dest = root.join("new paper");
        let main = instantiate(&dir, &dest).unwrap();
        assert_eq!(main, dest.join("paper.tex"));
        assert!(dest.join("figures/plot.pdf").is_file());
        assert!(!dest.join(MANIFEST).exists());
        assert!(matches!(
            instantiate(&dir, &dest),
            Err(TemplateError::NotEmpty(_))
        ));

        delete(&builtin, &user, "my-paper-2").unwrap();
        assert!(matches!(
            find(&builtin, &user, "../user"),
            Err(TemplateError::Unknown(_))
        ));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn zip_entries_outside_the_folder_are_refused() {
        let root = temp("zipslip");
        let zip_path = root.join("evil.zip");
        {
            let file = fs::File::create(&zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file("../escape.tex", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"x").unwrap();
            zip.finish().unwrap();
        }
        assert!(matches!(
            import_archive(&zip_path, &root.join("user")),
            Err(TemplateError::Archive(_))
        ));
        assert!(!root.join("escape.tex").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    fn zip_of(path: &Path, files: &[(&str, &str)]) {
        let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, text) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    const PAPER: &str = "\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n";

    /// A publisher's package with the papers in folders of their own (as
    /// AAAI 2026 had). The author picks one and gets that folder.
    #[test]
    fn a_package_with_several_papers_offers_each() {
        let root = temp("several");
        let zip = root.join("Author_Kit.zip");
        zip_of(
            &zip,
            &[
                ("Kit/Checklist/Checklist.tex", &PAPER.repeat(9)),
                ("Kit/Submission/paper-2026.tex", &PAPER.repeat(3)),
                ("Kit/Submission/kit.sty", ""),
                ("Kit/Camera/camera-2026.tex", PAPER),
                ("Kit/Camera/kit.sty", ""),
                ("Kit/Camera/camera-2026.pdf", "%PDF output"),
                ("Kit/Camera/plot.pdf", "%PDF figure"),
                ("__MACOSX/Kit/._x.tex", PAPER),
            ],
        );
        let draft = Draft::from_archive(&zip, &root.join("temp")).unwrap();
        assert_eq!(draft.name, "Author Kit");
        assert_eq!(
            draft.mains,
            [
                "Submission/paper-2026.tex",
                "Camera/camera-2026.tex",
                "Checklist/Checklist.tex"
            ]
        );
        let user = root.join("user");
        let t = draft
            .import("Camera/camera-2026.tex", " My venue ", &user)
            .unwrap();
        assert_eq!(
            (t.manifest.name.as_str(), t.id.as_str()),
            ("My venue", "my-venue")
        );
        assert_eq!((t.manifest.main.as_str(), t.files), ("camera-2026.tex", 3));
        assert!(user.join("my-venue/plot.pdf").is_file());
        assert!(!user.join("my-venue/camera-2026.pdf").exists());
        assert!(matches!(
            draft.import("Camera/other.tex", "", &user),
            Err(TemplateError::Unknown(_))
        ));
        drop(draft);
        assert_eq!(fs::read_dir(root.join("temp")).unwrap().count(), 0);
        fs::remove_dir_all(&root).unwrap();
    }

    /// A main file in a folder below keeps the whole project when it names
    /// files outside that folder.
    #[test]
    fn a_main_file_that_reads_from_above_keeps_the_project() {
        let root = temp("above");
        let src = root.join("project");
        fs::create_dir_all(src.join("tex")).unwrap();
        fs::write(src.join("refs.bib"), "@misc{a}").unwrap();
        fs::write(
            src.join("tex/main.tex"),
            PAPER.replace("Hi", "\\bibliography{../refs}"),
        )
        .unwrap();
        let user = root.join("user");
        let t = import_folder(&src, &user, None).unwrap();
        assert_eq!((t.manifest.main.as_str(), t.files), ("tex/main.tex", 2));
        let main = instantiate(&user.join(&t.id), &root.join("new")).unwrap();
        assert_eq!(main, root.join("new").join("tex/main.tex"));
        assert!(root.join("new/refs.bib").is_file());
        fs::remove_dir_all(&root).unwrap();
    }

    /// What the build needs comes along, the `.bbl` of an arXiv source and
    /// the engine and paths set in a `.latexmkrc`.
    #[test]
    fn a_new_paper_gets_what_its_build_needs() {
        let root = temp("needs");
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("ms.tex"), PAPER).unwrap();
        fs::write(src.join("ms.bbl"), "\\begin{thebibliography}{1}").unwrap();
        fs::write(src.join("ms.aux"), "").unwrap();
        fs::write(src.join(".latexmkrc"), "$pdf_mode = 5;\n").unwrap();
        let user = root.join("user");
        let t = import_folder(&src, &user, None).unwrap();
        assert_eq!(t.manifest.engine, Some(Engine::Xelatex));
        assert_eq!(t.files, 3);
        instantiate(&user.join(&t.id), &root.join("new")).unwrap();
        for (file, there) in [("ms.bbl", true), (".latexmkrc", true), ("ms.aux", false)] {
            assert_eq!(root.join("new").join(file).exists(), there, "{file}");
        }
        // With a `.bib` the build makes the `.bbl` again.
        fs::write(src.join("refs.bib"), "@misc{a}").unwrap();
        let t = import_folder(&src, &user, None).unwrap();
        assert_eq!(t.files, 3);
        assert!(!user.join(&t.id).join("ms.bbl").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn what_cannot_be_imported_says_why() {
        let root = temp("why");
        let user = root.join("user");
        let of = |e: Result<Template, TemplateError>| e.unwrap_err();
        fs::write(root.join("a.zip"), "not a zip").unwrap();
        assert_eq!(
            of(import_archive(&root.join("a.zip"), &user)).code(),
            "archive"
        );
        zip_of(&root.join("class.zip"), &[("x/x.cls", ""), ("x/x.dtx", "")]);
        let e = of(import_archive(&root.join("class.zip"), &user));
        assert_eq!(e.code(), "noMain");
        assert!(e.to_string().starts_with("class.zip "), "{e}");
        let src = root.join("gbk");
        fs::create_dir_all(&src).unwrap();
        let (gbk, _, _) = encoding_rs::GBK.encode("\\documentclass{ctexart}\\begin{document}中文");
        fs::write(src.join("论文.tex"), gbk).unwrap();
        let e = of(import_folder(&src, &user, None));
        assert_eq!(
            (e.code(), e.to_string().as_str()),
            ("notUtf8", "论文.tex is not UTF-8 text")
        );
        assert_eq!(list(&root.join("none"), &user).len(), 0);
        fs::remove_dir_all(&root).unwrap();
    }

    /// Formats other than `.zip`, with names in Chinese.
    #[test]
    fn other_archives_can_be_imported() {
        let root = temp("tar");
        let archives: [(&str, &[u8]); 5] = [
            ("gnu.tar.gz", include_bytes!("../tests/archives/gnu.tar.gz")),
            ("pax.tar.gz", include_bytes!("../tests/archives/pax.tar.gz")),
            (
                "pax.tar.bz2",
                include_bytes!("../tests/archives/pax.tar.bz2"),
            ),
            ("pax.tar.xz", include_bytes!("../tests/archives/pax.tar.xz")),
            ("seven.7z", include_bytes!("../tests/archives/seven.7z")),
        ];
        for (name, bytes) in archives {
            fs::write(root.join(name), bytes).unwrap();
            let t = import_archive(&root.join(name), &root.join("user"))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(
                (t.manifest.main.as_str(), t.files),
                ("main.tex", 2),
                "{name}"
            );
            let figure = root.join("user").join(&t.id).join("图/结果.pdf");
            assert!(figure.is_file(), "{name}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    /// Every archive in the folder `BIWRITE_ARCHIVES` names (packages of
    /// publishers, downloaded by hand) can be imported and used.
    #[test]
    #[ignore = "needs downloaded archives"]
    fn downloaded_archives_can_be_imported() {
        let root = temp("downloaded");
        let from = std::env::var_os("BIWRITE_ARCHIVES").expect("BIWRITE_ARCHIVES");
        for e in fs::read_dir(from).unwrap() {
            let path = e.unwrap().path();
            let draft = Draft::from_archive(&path, &root.join("temp")).unwrap();
            let t = draft
                .import(&draft.mains[0], &draft.name, &root.join("user"))
                .unwrap();
            let paper = root.join("papers").join(&t.id);
            assert!(
                instantiate(&root.join("user").join(&t.id), &paper)
                    .unwrap()
                    .is_file()
            );
            println!("{}: {} files, {:?}", path.display(), t.files, draft.mains);
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("ICLR 2027 (conference)"), "iclr-2027-conference");
        assert_eq!(slug("中文 模板"), "中文-模板");
        assert_eq!(slug("!!!"), "template");
    }
}
