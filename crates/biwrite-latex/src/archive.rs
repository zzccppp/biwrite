//! Unpacking the archives that templates come in. All but `.rar` are read
//! here: the `tar` program of Windows garbles Chinese names in a tar, and
//! that of older Windows knows no `.7z`. A `.rar` goes to it, for lack of a
//! free reader.

use std::fs;
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::templates::{TemplateError, io};

/// Most files and bytes unpacked. More than one template may hold, since a
/// publisher's package has several, with their documentation.
const MAX_FILES: usize = 6000;
const MAX_BYTES: u64 = 400 * 1024 * 1024;

/// How long `tar` may take.
const PATIENCE: Duration = Duration::from_secs(120);

/// A folder holding what was in an archive, removed when dropped.
#[derive(Debug)]
pub(crate) struct Unpacked(PathBuf);

impl Unpacked {
    pub(crate) fn dir(&self) -> &Path {
        &self.0
    }
}

impl Drop for Unpacked {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `file` without the extension of an archive (`paper.tar.gz` → `paper`).
pub(crate) fn stem(file: &str) -> &str {
    let lower = file.to_ascii_lowercase();
    for x in [
        ".tar.gz", ".tar.bz2", ".tar.xz", ".tgz", ".tbz2", ".txz", ".tar", ".zip", ".rar", ".7z",
        ".gz",
    ] {
        if lower.ends_with(x) && lower.len() > x.len() {
            return &file[..file.len() - x.len()];
        }
    }
    file
}

/// Unpack `archive` into a new folder under `temp`.
pub(crate) fn unpack(archive: &Path, temp: &Path) -> Result<Unpacked, TemplateError> {
    let head = head(archive)?;
    let unpacked = new_folder(temp)?;
    let dest = unpacked.dir();
    let file = BufReader::new(fs::File::open(archive).map_err(io(archive))?);
    // By the first bytes, whatever the file is called.
    if head.starts_with(b"PK") {
        unzip(file, dest)?;
    } else if head.starts_with(b"7z\xBC\xAF\x27\x1C") {
        un7z(file, dest)?;
    } else if head.starts_with(b"\x1F\x8B") {
        untar(flate2::read::MultiGzDecoder::new(file), dest)?;
    } else if head.starts_with(b"BZh") {
        untar(bzip2::read::MultiBzDecoder::new(file), dest)?;
    } else if head.starts_with(b"\xFD7zXZ\0") {
        untar(lzma_rust2::XzReader::new(file, true), dest)?;
    } else if head.get(257..262) == Some(b"ustar") {
        untar(file, dest)?;
    } else if head.starts_with(b"Rar!") {
        run_tar(archive, dest)?;
    } else {
        return Err(TemplateError::Archive("not an archive".into()));
    }
    Ok(unpacked)
}

fn head(archive: &Path) -> Result<Vec<u8>, TemplateError> {
    let mut head = Vec::new();
    fs::File::open(archive)
        .and_then(|f| f.take(512).read_to_end(&mut head))
        .map_err(io(archive))?;
    Ok(head)
}

fn new_folder(temp: &Path) -> Result<Unpacked, TemplateError> {
    fs::create_dir_all(temp).map_err(io(temp))?;
    let id = std::process::id();
    for n in 0..1000 {
        let dir = temp.join(format!("biwrite-import-{id}-{n}"));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(Unpacked(dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io(&dir)(e)),
        }
    }
    Err(TemplateError::TooLarge)
}

/// Unzip into `dest`, refusing entries that would land outside it and
/// archives over the limits.
fn unzip(file: impl Read + Seek, dest: &Path) -> Result<(), TemplateError> {
    let unreadable = |e: zip::result::ZipError| TemplateError::Archive(e.to_string());
    let mut zip = zip::ZipArchive::new(file).map_err(unreadable)?;
    if zip.len() > MAX_FILES {
        return Err(TemplateError::TooLarge);
    }
    let mut left = MAX_BYTES;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(unreadable)?;
        let name = entry_name(entry.name_raw());
        if !entry.is_dir() && !name.ends_with(['/', '\\']) {
            put(&mut entry, &name, dest, &mut left)?;
        }
    }
    Ok(())
}

/// Unpack a `.7z` into `dest`, under the rules of [`unzip`].
fn un7z(file: impl Read + Seek, dest: &Path) -> Result<(), TemplateError> {
    let unreadable = |e: sevenz_rust2::Error| TemplateError::Archive(e.to_string());
    let mut archive = sevenz_rust2::ArchiveReader::new(file, sevenz_rust2::Password::empty())
        .map_err(unreadable)?;
    if archive.archive().files.len() > MAX_FILES {
        return Err(TemplateError::TooLarge);
    }
    let mut left = MAX_BYTES;
    let mut done = Ok(());
    archive
        .for_each_entries(|entry, mut bytes| {
            if !entry.is_directory() && !entry.is_anti_item() {
                done = put(&mut bytes, entry.name(), dest, &mut left);
            }
            Ok(done.is_ok())
        })
        .map_err(unreadable)?;
    done
}

/// Unpack the files of a tar into `dest`, under the rules of [`unzip`].
/// Links are left out.
fn untar(tar: impl Read, dest: &Path) -> Result<(), TemplateError> {
    let unreadable = |e: std::io::Error| TemplateError::Archive(e.to_string());
    let mut tar = tar::Archive::new(tar);
    let mut left = MAX_BYTES;
    for (i, entry) in tar.entries().map_err(unreadable)?.enumerate() {
        if i >= MAX_FILES {
            return Err(TemplateError::TooLarge);
        }
        let mut entry = entry.map_err(unreadable)?;
        if entry.header().entry_type().is_file() {
            let name = entry_name(&entry.path_bytes());
            put(&mut entry, &name, dest, &mut left)?;
        }
    }
    Ok(())
}

/// Write one file of an archive below `dest`, with `left` bytes still
/// allowed. Its folders are made with it, so entries for folders are not
/// needed.
fn put(
    entry: &mut impl Read,
    name: &str,
    dest: &Path,
    left: &mut u64,
) -> Result<(), TemplateError> {
    let Some(rel) = inside(name) else {
        return Err(TemplateError::Archive(format!("unsafe path {name}")));
    };
    let to = dest.join(rel);
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(io(parent))?;
    }
    let mut bytes = Vec::new();
    // One byte past what is left tells an entry that is too large.
    entry
        .take(*left + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| TemplateError::Archive(e.to_string()))?;
    *left = left
        .checked_sub(bytes.len() as u64)
        .ok_or(TemplateError::TooLarge)?;
    fs::write(&to, &bytes).map_err(io(&to))
}

/// The name of a zip entry. Chinese Windows programs write names in GBK and
/// do not say so.
fn entry_name(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(name) => name.to_owned(),
        Err(_) => encoding_rs::GBK.decode_without_bom_handling(raw).0.into(),
    }
}

/// `name` as a path below the folder unpacked into. `None` when it leads
/// out of it.
fn inside(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    if name.starts_with(['/', '\\']) || name.contains('\0') {
        return None;
    }
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            p if cfg!(windows) && p.contains(':') => return None,
            p => out.push(p),
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Unpack with the system's `tar`, which refuses entries that would land
/// outside `dest` itself.
fn run_tar(archive: &Path, dest: &Path) -> Result<(), TemplateError> {
    let failed = |why: String| TemplateError::Archive(why);
    let mut cmd = Command::new(tar_program());
    cmd.arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // An app started from the Finder has no locale, and `tar` then cannot
    // write names that are not ASCII.
    #[cfg(unix)]
    cmd.env("LC_ALL", "en_US.UTF-8");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| failed(format!("tar: {e}")))?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| failed(e.to_string()))? {
            break status;
        }
        let over = over_limits(dest);
        if over || started.elapsed() > PATIENCE {
            let _ = child.kill();
            let _ = child.wait();
            return Err(if over {
                TemplateError::TooLarge
            } else {
                failed("tar did not finish".into())
            });
        }
        std::thread::sleep(Duration::from_millis(60));
    };
    if over_limits(dest) {
        return Err(TemplateError::TooLarge);
    }
    if !status.success() {
        return Err(failed(format!("tar: {status}")));
    }
    Ok(())
}

fn tar_program() -> PathBuf {
    if cfg!(windows) {
        // Not another `tar` on the PATH (the one of Git reads fewer formats).
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        PathBuf::from(root).join("System32").join("tar.exe")
    } else if cfg!(target_os = "macos") {
        "/usr/bin/tar".into()
    } else {
        "tar".into()
    }
}

fn over_limits(dir: &Path) -> bool {
    let (mut files, mut bytes) = (0usize, 0u64);
    let mut folders = vec![dir.to_path_buf()];
    while let Some(dir) = folders.pop() {
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(meta) = e.metadata() else { continue };
            files += 1;
            bytes += meta.len();
            if meta.is_dir() {
                folders.push(e.path());
            }
            if files > MAX_FILES || bytes > MAX_BYTES {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems() {
        assert_eq!(stem("AuthorKit27.zip"), "AuthorKit27");
        assert_eq!(stem("2609.24137.tar.gz"), "2609.24137");
        assert_eq!(stem("LaTeX_VLDBJ_Template.RAR"), "LaTeX_VLDBJ_Template");
        assert_eq!(stem("模板.7z"), "模板");
        assert_eq!(stem(".zip"), ".zip");
    }

    #[test]
    fn names_from_chinese_windows_are_read() {
        assert_eq!(entry_name("图/结果.pdf".as_bytes()), "图/结果.pdf");
        let (gbk, _, _) = encoding_rs::GBK.encode("图/结果.pdf");
        assert_eq!(entry_name(&gbk), "图/结果.pdf");
    }

    #[test]
    fn entries_stay_inside() {
        assert_eq!(inside("a/./b.tex"), Some(PathBuf::from("a").join("b.tex")));
        assert_eq!(inside("a\\b.tex"), Some(PathBuf::from("a").join("b.tex")));
        for bad in ["../x", "a/../../x", "/etc/x", "\\\\host\\x", ""] {
            assert_eq!(inside(bad), None, "{bad}");
        }
    }
}
