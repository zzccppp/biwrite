//! File IO and native dialogs. All file access happens here, in Rust; the
//! webview never sees or chooses paths directly.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use biwrite_core::TextFile;
use tauri::{AppHandle, Runtime, WebviewWindow, Window};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tokio::sync::oneshot;

use crate::error::{CommandError, CommandResult};

const DOC_EXTENSIONS: &[&str] = &["tex", "md", "markdown", "txt"];

/// Native "Open" dialog. `None` if cancelled.
pub async fn pick_open<R: Runtime>(
    app: &AppHandle<R>,
    window: &WebviewWindow<R>,
) -> Option<PathBuf> {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_parent(window)
        .add_filter("Documents (.tex, .md, .txt)", DOC_EXTENSIONS)
        .pick_file(move |path| {
            // The receiver only disappears if the command was cancelled.
            let _ = tx.send(path);
        });
    rx.await.ok().flatten().and_then(|p| p.into_path().ok())
}

/// Native "Save As" dialog. `None` if cancelled.
pub async fn pick_save<R: Runtime>(
    app: &AppHandle<R>,
    window: &WebviewWindow<R>,
    current: Option<&Path>,
) -> Option<PathBuf> {
    let (tx, rx) = oneshot::channel();
    let mut dialog = app
        .dialog()
        .file()
        .set_parent(window)
        .add_filter("Documents (.tex, .md, .txt)", DOC_EXTENSIONS);
    match current {
        Some(path) => {
            if let Some(dir) = path.parent() {
                dialog = dialog.set_directory(dir);
            }
            // A name not taken yet, so keeping it never replaces a file.
            if let Some(name) = fresh_path(path).file_name() {
                dialog = dialog.set_file_name(name.to_string_lossy());
            }
        }
        None => dialog = dialog.set_file_name("Untitled.md"),
    }
    dialog.save_file(move |path| {
        let _ = tx.send(path);
    });
    rx.await.ok().flatten().and_then(|p| p.into_path().ok())
}

/// `path` itself if free, else the first free `stem-2.ext`, `stem-3.ext`, …
pub fn fresh_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    // `paper-2` saved as again becomes `paper-3`, not `paper-2-2`.
    let base = match stem.rsplit_once('-') {
        Some((head, n)) if !head.is_empty() && n.parse::<u32>().is_ok() => head.to_owned(),
        _ => stem.clone(),
    };
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (2..10_000)
        .map(|n| dir.join(format!("{base}-{n}{ext}")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| path.to_path_buf())
}

/// Native "Open" dialog for one kind of file (CSV, ...). `None` if cancelled.
pub async fn pick_open_kind<R: Runtime>(
    app: &AppHandle<R>,
    window: &WebviewWindow<R>,
    label: &str,
    extensions: &[&str],
) -> Option<PathBuf> {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_parent(window)
        .add_filter(label, extensions)
        .pick_file(move |path| {
            let _ = tx.send(path);
        });
    rx.await.ok().flatten().and_then(|p| p.into_path().ok())
}

/// Native "Save" dialog for an exported file, suggesting `file_name` in
/// `dir`. `None` if cancelled.
pub async fn pick_save_kind<R: Runtime>(
    app: &AppHandle<R>,
    window: &WebviewWindow<R>,
    label: &str,
    extensions: &[&str],
    dir: Option<&Path>,
    file_name: &str,
) -> Option<PathBuf> {
    let (tx, rx) = oneshot::channel();
    let mut dialog = app
        .dialog()
        .file()
        .set_parent(window)
        .add_filter(label, extensions)
        .set_file_name(file_name);
    if let Some(dir) = dir {
        dialog = dialog.set_directory(dir);
    }
    dialog.save_file(move |path| {
        let _ = tx.send(path);
    });
    rx.await.ok().flatten().and_then(|p| p.into_path().ok())
}

/// Native folder picker. `None` if cancelled.
pub async fn pick_folder<R: Runtime>(
    app: &AppHandle<R>,
    window: &WebviewWindow<R>,
    title: &str,
) -> Option<PathBuf> {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_parent(window)
        .set_title(title)
        .pick_folder(move |path| {
            let _ = tx.send(path);
        });
    rx.await.ok().flatten().and_then(|p| p.into_path().ok())
}

/// Native "Save" dialog naming a new folder (for a new paper). `None` if
/// cancelled.
pub async fn pick_new_folder<R: Runtime>(
    app: &AppHandle<R>,
    window: &WebviewWindow<R>,
    title: &str,
    suggested: &str,
) -> Option<PathBuf> {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_parent(window)
        .set_title(title)
        .set_can_create_directories(true)
        .set_file_name(suggested)
        .save_file(move |path| {
            let _ = tx.send(path);
        });
    rx.await.ok().flatten().and_then(|p| p.into_path().ok())
}

/// Read a small file whole (blocking IO off the async runtime), refusing
/// anything over `max_bytes`.
pub async fn read_small_file(path: PathBuf, max_bytes: u64) -> CommandResult<Vec<u8>> {
    tokio::task::spawn_blocking(move || {
        let len = fs::metadata(&path)
            .map_err(|e| CommandError::io(&path, e))?
            .len();
        if len > max_bytes {
            return Err(CommandError::Settings(format!(
                "{}: the file is too large ({} MB)",
                path.display(),
                len / 1_000_000
            )));
        }
        fs::read(&path).map_err(|e| CommandError::io(&path, e))
    })
    .await
    .map_err(|e| CommandError::Task(e.to_string()))?
}

pub enum Unsaved<'a> {
    Glossary,
    Documents(&'a [String]),
}

/// Ask whether unsaved changes may be discarded.
pub fn ask_discard<R: Runtime>(
    app: &AppHandle<R>,
    parent: Option<&Window<R>>,
    unsaved: Unsaved<'_>,
    on_answer: impl FnOnce(bool) + Send + 'static,
) {
    #[cfg(test)]
    if let Some(dialog) = tauri::Manager::try_state::<crate::window_tests::DiscardDialog>(app) {
        let mut pending = dialog.0.lock().unwrap();
        assert!(pending.is_none(), "a discard dialog is already open");
        *pending = Some(Box::new(on_answer));
        return;
    }
    let message = match unsaved {
        Unsaved::Glossary => "Your glossary has unsaved changes. Discard them?".to_owned(),
        Unsaved::Documents([] | [_]) => {
            "Your document has unsaved changes. Discard them?".to_owned()
        }
        Unsaved::Documents(names) => format!(
            "{} documents have unsaved changes: {}. Discard them?",
            names.len(),
            names.join(", ")
        ),
    };
    let mut dialog = app
        .dialog()
        .message(message)
        .title("Unsaved changes")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Discard".into(),
            "Cancel".into(),
        ));
    if let Some(parent) = parent {
        dialog = dialog.parent(parent);
    }
    dialog.show(on_answer);
}

pub async fn confirm_discard<R: Runtime>(app: &AppHandle<R>, window: &WebviewWindow<R>) -> bool {
    let (tx, rx) = oneshot::channel();
    ask_discard(
        app,
        Some(&window.as_ref().window()),
        Unsaved::Documents(&[]),
        move |ok| {
            let _ = tx.send(ok);
        },
    );
    rx.await.unwrap_or(false)
}

/// Read and decode a text file (blocking IO off the async runtime).
pub async fn read_text_file(path: PathBuf) -> CommandResult<TextFile> {
    tokio::task::spawn_blocking(move || {
        let bytes = fs::read(&path).map_err(|e| CommandError::io(&path, e))?;
        TextFile::decode(bytes).map_err(|source| CommandError::Decode {
            path: path.display().to_string(),
            source,
        })
    })
    .await
    .map_err(|e| CommandError::Task(e.to_string()))?
}

/// Show a folder in Finder / Explorer (created first if missing).
pub fn reveal(dir: &Path) -> CommandResult<()> {
    fs::create_dir_all(dir).map_err(|e| CommandError::io(dir, e))?;
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program)
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| CommandError::io(dir, e))
}

/// Show a file selected in Finder / Explorer (its folder elsewhere).
pub fn reveal_file(path: &Path) -> CommandResult<()> {
    let spawned = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
    } else if cfg!(target_os = "windows") {
        std::process::Command::new("explorer")
            .arg(format!("/select,{}", path.display()))
            .spawn()
    } else {
        let dir = path.parent().unwrap_or(Path::new("."));
        std::process::Command::new("xdg-open").arg(dir).spawn()
    };
    spawned.map(|_| ()).map_err(|e| CommandError::io(path, e))
}

/// Links the webview may ask to open in the browser, by name. The webview
/// never passes a URL, so it cannot make the app open anything else.
pub fn known_link(name: &str) -> Option<&'static str> {
    match name {
        "skill" => Some("https://github.com/qzkinhit/research-builder"),
        "repo" => Some("https://github.com/zzccppp/biwrite"),
        "releases" => Some("https://github.com/zzccppp/biwrite/releases"),
        "manual-zh" | "manual-en" => Some(manual_url(&name[7..])),
        "import-zh" => Some(
            "https://github.com/zzccppp/biwrite/blob/master/docs/import-template.md#%E4%B8%AD%E6%96%87",
        ),
        "import-en" => {
            Some("https://github.com/zzccppp/biwrite/blob/master/docs/import-template.md#english")
        }
        _ => None,
    }
}

/// The user guide on GitHub, in Chinese for `"zh"`, else in English.
pub fn manual_url(lang: &str) -> &'static str {
    if lang == "zh" {
        "https://github.com/zzccppp/biwrite/blob/master/docs/manual/BiWrite-Manual-zh.pdf"
    } else {
        "https://github.com/zzccppp/biwrite/blob/master/docs/manual/BiWrite-Manual-en.pdf"
    }
}

/// Open a URL in the default browser.
pub fn open_url(url: &str) -> CommandResult<()> {
    let (program, args): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
        ("open", vec![url])
    } else if cfg!(target_os = "windows") {
        ("cmd", vec!["/C", "start", "", url])
    } else {
        ("xdg-open", vec![url])
    };
    std::process::Command::new(program)
        .args(args)
        .spawn()
        .map(|_| ())
        .map_err(|e| CommandError::Settings(format!("could not open {url}: {e}")))
}

/// Distinguishes temp files of saves that might overlap.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Write `bytes` atomically: unique temp file in the same directory, fsync,
/// rename, fsync the directory. Symlinks are resolved so the link target is
/// updated, and the original file's permissions are kept.
pub async fn write_file_atomic(path: PathBuf, bytes: Vec<u8>) -> CommandResult<()> {
    tokio::task::spawn_blocking(move || write_atomic_blocking(&path, &bytes))
        .await
        .map_err(|e| CommandError::Task(e.to_string()))?
}

pub(crate) fn write_atomic_blocking(path: &Path, bytes: &[u8]) -> CommandResult<()> {
    write_atomic_with(path, bytes, false)
}

/// Like [`write_file_atomic`], for secrets: on Unix the file is readable by
/// its owner only from the moment it is created, whatever was there before.
pub async fn write_private_atomic(path: PathBuf, bytes: Vec<u8>) -> CommandResult<()> {
    tokio::task::spawn_blocking(move || write_atomic_with(&path, &bytes, true))
        .await
        .map_err(|e| CommandError::Task(e.to_string()))?
}

fn write_atomic_with(path: &Path, bytes: &[u8], private: bool) -> CommandResult<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = target.parent().unwrap_or(Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".into());
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}-{n}.biwrite-tmp", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        if let Ok(meta) = fs::metadata(&target)
            && !private
        {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        fs::rename(&tmp, &target)?;
        sync_dir(dir)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| CommandError::io(&target, e))
}

/// Persist the rename itself (directory entry) on Unix.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn secrets_are_written_for_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("biwrite-private-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("keys.txt");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_private_atomic(path.clone(), b"sk-secret".to_vec())
            .await
            .unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(fs::read_to_string(&path).unwrap(), "sk-secret");
        // Ordinary writes keep the file's permissions.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_atomic_blocking(&path, b"text").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fresh_names_count_up() {
        let dir = std::env::temp_dir().join(format!("biwrite-fresh-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("paper.tex");
        assert_eq!(fresh_path(&a), a);
        fs::write(&a, "x").unwrap();
        assert_eq!(fresh_path(&a), dir.join("paper-2.tex"));
        fs::write(dir.join("paper-2.tex"), "x").unwrap();
        assert_eq!(
            fresh_path(&dir.join("paper-2.tex")),
            dir.join("paper-3.tex")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn atomic_write_replaces_content_byte_for_byte() {
        let dir = std::env::temp_dir().join(format!("biwrite-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.tex");
        fs::write(&path, b"old").unwrap();
        let bytes = "\u{feff}new\r\ncontent\r\n".as_bytes().to_vec();
        write_atomic_blocking(&path, &bytes).unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".biwrite-tmp"))
            .collect();
        assert!(leftovers.is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn open_then_save_unedited_is_byte_identical() {
        let dir = std::env::temp_dir().join(format!("biwrite-test-rt-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("paper.tex");
        let original = b"\\section{Intro}\r\nMixed\nendings\r\n\r\nand trailing   \n".to_vec();
        fs::write(&path, &original).unwrap();
        let file = TextFile::decode(fs::read(&path).unwrap()).unwrap();
        // The editor round-trips the normalized text unchanged.
        let editor_text = file.text().to_owned();
        write_atomic_blocking(&path, &file.encode(&editor_text)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::remove_dir_all(&dir).unwrap();
    }
}
