//! The Chinese mirror as a compilable document: the composed translation
//! with Chinese font support added, compiled with XeLaTeX into a folder of
//! its own. Every change keeps line numbers, so SyncTeX lines of the
//! mirror PDF are lines of the composed text.

use crate::project::uncommented;

/// Where the mirror build lives, relative to the project folder.
pub const MIRROR_DIR: &str = ".biwrite/zh";

/// Where the English mirror of a Chinese document is built.
pub const EN_MIRROR_DIR: &str = ".biwrite/en";

/// Where a document is built to see whether it compiles, apart from the
/// PDFs shown.
pub const CHECK_DIR: &str = ".biwrite/check";

/// Where a mirror (translated PDF) diagnosis/repair loop runs isolated builds.
pub const CHECK_MIRROR_DIR: &str = ".biwrite/check-mirror";

/// Where the source-language baseline check runs during mirror diagnosis.
pub const CHECK_BASELINE_DIR: &str = ".biwrite/check-baseline";

/// XeTeX-only compatibility guard injected on line 1 (adding zero newlines)
/// so documents written for pdfLaTeX compile cleanly as XeLaTeX mirrors:
/// - Under XeTeX (`\ifdefined\XeTeXversion`), `\ifpdf` is false (XeTeX emits
///   XDV rather than direct pdfTeX PDF), so legacy classes and styles (such as
///   `siamproceedings`/`siamart`) take their `\else` branch and load
///   `dvips`-only packages (`hypdvips`, `breakurl`) that error on XeTeX's
///   `hxetex.def` driver or emit PostScript `\headerps@out` specials.
/// - `\usepackage[utf8]{inputenc}` is a no-op under XeTeX and omits
///   `\DeclareUnicodeCharacter`, so preambles that declare fallback glyphs
///   (e.g. `\DeclareUnicodeCharacter{211D}{\ensuremath{\mathbb R}}`) would
///   otherwise error with `Undefined control sequence`.
///
/// Stays a complete no-op under pdfTeX and LuaTeX.
const XETEX_COMPAT_GUARD: &str = "\\ifdefined\\XeTeXversion\
\\expandafter\\def\\csname ver@hypdvips.sty\\endcsname{9999/12/31}\
\\expandafter\\def\\csname ver@breakurl.sty\\endcsname{9999/12/31}\
\\expandafter\\def\\csname opt@breakurl.sty\\endcsname{preserveurlmacro,hyphenbreaks,anythingbreaks,vertfit}\
\\providecommand\\DeclareUnicodeCharacter[2]{}\
\\AtBeginDocument{\\providecommand\\burl{\\url}}\\fi";

/// pdfTeX-only integer register directives commonly found in arXiv preambles.
/// Defining a fake `\newcount\pdfoutput` under XeTeX tricks `ifpdf`,
/// `hyperref`, and `microtype` into selecting pdfTeX drivers and crashing on
/// pdfTeX-only primitives (`\pdfcatalog`, `\pdfdest`, `\pdfprotrudechars`).
/// Instead we wrap assignments in the mirror preamble with `\ifdefined`,
/// preserving exact line numbers and leaving `\pdfoutput` undefined in XeTeX.
const PDFTEX_INT_DIRECTIVES: &[&str] = &[
    "pdfoutput",
    "pdfminorversion",
    "pdfcompresslevel",
    "pdfobjcompresslevel",
    "pdfinclusioncopyfonts",
    "pdfimageresolution",
    "pdfpkresolution",
    "pdfdecimaldigits",
    "pdfgentounicode",
];

/// The mirror text with Chinese support: `ctex` (plain scheme, so headings
/// and dates stay as the class sets them) loaded right before
/// `\begin{document}`, on the same line.
pub fn with_chinese(text: &str) -> String {
    with_chinese_compat(text, "").0
}

/// Like [`with_chinese`], also injecting optional mirror-only compatibility
/// preamble lines (`extra_preamble`, never written to the source file) right
/// before `\begin{document}`.
///
/// Returns `(prepared_text, added_lines, begin_doc_line_1based)`:
/// - `added_lines` is how many extra newlines `extra_preamble` inserted before
///   `\begin{document}` (0 when empty).
/// - `begin_doc_line_1based` is the 1-based line of `\begin{document}` in the
///   *original* `text` (so any TeX error on a line strictly after
///   `begin_doc_line_1based + added_lines` maps back to `line - added_lines`
///   in the composed mirror).
pub fn with_chinese_compat(text: &str, extra_preamble: &str) -> (String, usize, Option<usize>) {
    let extra = extra_preamble.trim();
    let mut out = String::with_capacity(text.len() + extra.len() + XETEX_COMPAT_GUARD.len() + 128);
    if !text.starts_with(XETEX_COMPAT_GUARD) {
        out.push_str(XETEX_COMPAT_GUARD);
    }
    let needs_ctex = !crate::cjk::supported(text);
    let begin_at = begin_document(text);
    let begin_line = begin_at.map(|at| text[..at].matches('\n').count() + 1);
    let Some(at) = begin_at else {
        out.push_str(&sanitize_pdftex_preamble(text));
        return (out, 0, None);
    };
    out.push_str(&sanitize_pdftex_preamble(&text[..at]));
    if needs_ctex {
        out.push_str("\\usepackage[UTF8,scheme=plain]{ctex}");
    }
    let added_lines = if !extra.is_empty() {
        out.push('\n');
        out.push_str(extra);
        out.push('\n');
        extra.matches('\n').count() + 2
    } else {
        0
    };
    out.push_str(&text[at..]);
    (out, added_lines, begin_line)
}

/// Guard pdfTeX-only integer register assignments (e.g. `\pdfoutput=1`,
/// `\pdfminorversion=7`, `\pdfcompresslevel=9`) in `preamble` outside `%`
/// comments with `\ifdefined\<reg>...\fi` so XeTeX skips them without defining
/// fake pdfTeX counters and without changing any line number.
fn sanitize_pdftex_preamble(preamble: &str) -> String {
    let mut out = String::with_capacity(preamble.len() + 64);
    for line in preamble.split_inclusive('\n') {
        let code_end = line_code_end(line);
        let code = &line[..code_end];
        let bytes = code.as_bytes();
        let mut copied = 0usize;
        let mut i = 0usize;

        while i < bytes.len() {
            if bytes[i] != b'\\' {
                i += 1;
                continue;
            }
            let Some(&next) = bytes.get(i + 1) else {
                break;
            };
            if !next.is_ascii_alphabetic() {
                // Skip escaped single character (`\\`, `\%`, `\{`, etc.).
                let ch_len = code[i + 1..].chars().next().map_or(1, char::len_utf8);
                i += 1 + ch_len;
                continue;
            }
            let mut name_end = i + 2;
            while name_end < bytes.len() && bytes[name_end].is_ascii_alphabetic() {
                name_end += 1;
            }
            let name = &code[i + 1..name_end];
            if PDFTEX_INT_DIRECTIVES.contains(&name)
                && let Some(assign_len) = int_assignment_len(&code[name_end..])
                && ends_with_cs(&code[..i], "ifnum").is_none()
            {
                let wrap_start =
                    ends_with_cs(&code[copied..i], "global").map_or(i, |rel| copied + rel);
                if !already_ifdefined_guarded(&code[..wrap_start], name) {
                    let val_end = name_end + assign_len;
                    out.push_str(&line[copied..wrap_start]);
                    out.push_str("\\ifdefined\\");
                    out.push_str(name);
                    out.push_str(&line[wrap_start..val_end]);
                    out.push_str("\\fi");
                    copied = val_end;
                    i = val_end;
                    continue;
                }
            }
            i = name_end;
        }
        out.push_str(&line[copied..]);
    }
    out
}

/// Byte offset of the first unescaped `%` comment in `line`, or `line.len()`.
fn line_code_end(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                let ch_len = line[i + 1..].chars().next().map_or(0, char::len_utf8);
                i += 1 + ch_len;
            }
            b'%' => return i,
            _ => i += 1,
        }
    }
    line.len()
}

/// If `rest` begins with an optional `=` and signed integer literal (TeX
/// integer assignment value), returns its byte length.
fn int_assignment_len(rest: &str) -> Option<usize> {
    let b = rest.as_bytes();
    let mut k = 0;
    while matches!(b.get(k), Some(b' ' | b'\t')) {
        k += 1;
    }
    if b.get(k) == Some(&b'=') {
        k += 1;
        while matches!(b.get(k), Some(b' ' | b'\t')) {
            k += 1;
        }
    }
    while matches!(b.get(k), Some(b'+' | b'-')) {
        k += 1;
        while matches!(b.get(k), Some(b' ' | b'\t')) {
            k += 1;
        }
    }
    let digits_start = k;
    while matches!(b.get(k), Some(b'0'..=b'9')) {
        k += 1;
    }
    (k > digits_start).then_some(k)
}

/// If `prefix` (ignoring trailing spaces/tabs) ends with `\{cs}` where the
/// leading `\` is not escaped, returns the byte offset of that `\`.
fn ends_with_cs(prefix: &str, cs: &str) -> Option<usize> {
    let trimmed = prefix.trim_end_matches([' ', '\t']);
    let rest = trimmed.strip_suffix(cs)?;
    let slash_pos = rest.len().checked_sub(1)?;
    if rest.as_bytes()[slash_pos] != b'\\' {
        return None;
    }
    let prev_slashes = rest.as_bytes()[..slash_pos]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count();
    if prev_slashes % 2 == 1 {
        return None;
    }
    Some(slash_pos)
}

/// Whether `prefix` immediately ends with `\ifdefined\<name>` (ignoring spaces).
fn already_ifdefined_guarded(prefix: &str, name: &str) -> bool {
    ends_with_cs(prefix, name)
        .and_then(|pos| ends_with_cs(&prefix[..pos], "ifdefined"))
        .is_some()
}

/// Inject optional mirror-only preamble compatibility lines without adding
/// `ctex` (used for English mirrors of Chinese documents, if ever needed).
pub fn with_compat_preamble(text: &str, extra_preamble: &str) -> (String, usize, Option<usize>) {
    let extra = extra_preamble.trim();
    if extra.is_empty() {
        return (
            text.to_owned(),
            0,
            begin_document(text).map(|at| text[..at].matches('\n').count() + 1),
        );
    }
    let begin_at = begin_document(text);
    let begin_line = begin_at.map(|at| text[..at].matches('\n').count() + 1);
    let Some(at) = begin_at else {
        return (text.to_owned(), 0, None);
    };
    let mut out = String::with_capacity(text.len() + extra.len() + 8);
    out.push_str(&text[..at]);
    out.push('\n');
    out.push_str(extra);
    out.push('\n');
    out.push_str(&text[at..]);
    let added = extra.matches('\n').count() + 2;
    (out, added, begin_line)
}

/// Byte offset of the first `\begin{document}` outside a comment.
fn begin_document(text: &str) -> Option<usize> {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let code = uncommented(line);
        if let Some(i) = code.find("\\begin{document}") {
            return Some(start + i);
        }
        start += line.len();
    }
    None
}

/// The root text with the `\input`, `\include` or `\subfile` of `from`
/// (a path relative to the root's folder, without `.tex`) pointed at `to`.
/// `None` when the root does not include `from`.
///
/// `\include` writes an `.aux` file named after the part, and TeX since 2025
/// writes none into a folder with a hidden one in its name (`.biwrite`). A
/// part there is read with `\input` on pages of its own, which typesets the
/// same.
pub fn redirect_include(root: &str, from: &str, to: &str) -> Option<String> {
    const COMMANDS: [&str; 3] = ["\\input{", "\\include{", "\\subfile{"];
    let mut out = String::with_capacity(root.len() + to.len());
    let mut found = false;
    let hidden = to
        .split('/')
        .any(|folder| folder.starts_with('.') && !matches!(folder, "." | ".."));
    // Left out by an `\includeonly`, it is not read (and writes nothing).
    let as_input =
        hidden && includes_only(root).is_none_or(|names| names.iter().any(|n| n == from));
    for line in root.split_inclusive('\n') {
        let code = uncommented(line).len().min(line.len());
        let mut copied = 0;
        let mut i = 0;
        while i < code {
            let rest = &line[i..code];
            let Some(cmd) = COMMANDS.iter().find(|c| rest.starts_with(**c)) else {
                i += rest.chars().next().map_or(1, char::len_utf8);
                continue;
            };
            let arg = i + cmd.len();
            let Some(len) = line[arg..code].find('}') else {
                break;
            };
            let name = line[arg..arg + len].trim();
            if name.trim_end_matches(".tex").trim_start_matches("./") == from {
                if as_input && *cmd == "\\include{" {
                    out.push_str(&line[copied..i]);
                    out.push_str("\\clearpage\\input{");
                    out.push_str(to);
                    out.push_str("}\\clearpage ");
                    copied = arg + len + 1;
                } else {
                    out.push_str(&line[copied..arg]);
                    out.push_str(to);
                    copied = arg + len;
                }
                found = true;
            }
            i = arg + len;
        }
        out.push_str(&line[copied..]);
    }
    // An `\includeonly` list names it too, or the copy is left out.
    found.then(|| includeonly_to(&out, from, to))
}

/// The names in the `\includeonly{…}` of `root`, without `.tex`. `None`
/// when it has none.
fn includes_only(root: &str) -> Option<Vec<String>> {
    const COMMAND: &str = "\\includeonly{";
    let code = uncommented(root);
    let list = &code[code.find(COMMAND)? + COMMAND.len()..];
    let names = list[..list.find('}')?].split(',').map(|name| {
        let name = name.trim().trim_start_matches("./");
        name.trim_end_matches(".tex").to_owned()
    });
    Some(names.collect())
}

/// `root` with `from` in its `\includeonly{…}` list read as `to`.
fn includeonly_to(root: &str, from: &str, to: &str) -> String {
    const COMMAND: &str = "\\includeonly{";
    let mut out = String::with_capacity(root.len());
    for line in root.split_inclusive('\n') {
        let code = uncommented(line).len().min(line.len());
        let list = line[..code].find(COMMAND).and_then(|i| {
            let arg = i + COMMAND.len();
            line[arg..code].find('}').map(|len| (arg, arg + len))
        });
        let Some((start, end)) = list else {
            out.push_str(line);
            continue;
        };
        let names: Vec<String> = line[start..end]
            .split(',')
            .map(|name| {
                if name
                    .trim()
                    .trim_end_matches(".tex")
                    .trim_start_matches("./")
                    == from
                {
                    to.to_owned()
                } else {
                    name.to_owned()
                }
            })
            .collect();
        out.push_str(&line[..start]);
        out.push_str(&names.join(","));
        out.push_str(&line[end..]);
    }
    out
}

/// The files a `\bibliography{a,b}` of `text` names (comments ignored), as
/// written.
pub fn bibliographies(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let code = uncommented(line);
        for (i, _) in code.match_indices("\\bibliography{") {
            let rest = &code[i + "\\bibliography{".len()..];
            let Some(end) = rest.find('}') else { continue };
            out.extend(
                rest[..end]
                    .split(',')
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned),
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_includeonly_list_names_the_copy_too() {
        let root = "\\includeonly{sections/intro,sections/method}\n\\begin{document}\n\\include{sections/method}\n% \\includeonly{sections/method}\n\\end{document}\n";
        let out = redirect_include(root, "sections/method", ".biwrite/zh/sections/method").unwrap();
        assert!(
            out.starts_with("\\includeonly{sections/intro,.biwrite/zh/sections/method}\n"),
            "{out}"
        );
        assert!(
            out.contains("\n\\clearpage\\input{.biwrite/zh/sections/method}\\clearpage \n"),
            "{out}"
        );
        assert!(
            out.contains("% \\includeonly{sections/method}"),
            "a comment stays: {out}"
        );
    }

    #[test]
    fn an_included_part_in_a_hidden_folder_is_input() {
        let root = "\\include{a}\\include{b} % \\include{a}\n\\end{document}\n";
        assert_eq!(
            redirect_include(root, "a", ".biwrite/zh/a").unwrap(),
            "\\clearpage\\input{.biwrite/zh/a}\\clearpage \\include{b} % \\include{a}\n\\end{document}\n"
        );
        assert_eq!(
            redirect_include(root, "b", "../zh/b").unwrap(),
            "\\include{a}\\include{../zh/b} % \\include{a}\n\\end{document}\n"
        );
        // Not among the parts to typeset.
        let some = format!("\\includeonly{{\n  b, ./c.tex}}\n{root}");
        let out = redirect_include(&some, "a", ".biwrite/zh/a").unwrap();
        assert!(
            out.contains("\n\\include{.biwrite/zh/a}\\include{b}"),
            "{out}"
        );
        let out = redirect_include(&some, "b", ".biwrite/zh/b").unwrap();
        assert!(out.contains("\\input{.biwrite/zh/b}"), "{out}");
    }

    #[test]
    fn bibliographies_are_read_as_written() {
        let text = "\\bibliographystyle{IEEEtran}\n% \\bibliography{old}\n\\bibliography{../refs, bib/more,IEEEabrv}\n";
        assert_eq!(bibliographies(text), ["../refs", "bib/more", "IEEEabrv"]);
        assert!(bibliographies("\\addbibresource{refs.bib}").is_empty());
    }

    const DOC: &str = "\\pdfoutput=1\n\\documentclass{article}\n% \\begin{document} in a comment\n\\usepackage{amsmath}\n\\begin{document}\n中文段落。\n\\end{document}\n";

    #[test]
    fn chinese_support_keeps_line_numbers() {
        let zh = with_chinese(DOC);
        assert_eq!(zh.lines().count(), DOC.lines().count());
        let line = zh.lines().nth(4).unwrap();
        assert_eq!(
            line,
            "\\usepackage[UTF8,scheme=plain]{ctex}\\begin{document}"
        );
        // Never defines a fake `\newcount\pdfoutput` that fools ifpdf/hyperref/microtype.
        assert!(!zh.contains("\\newcount\\pdfoutput"));
        assert!(!zh.contains("\\newcount\\pdfminorversion"));
        assert!(zh.starts_with(XETEX_COMPAT_GUARD));
        assert!(
            zh.lines()
                .next()
                .unwrap()
                .ends_with("\\ifdefined\\pdfoutput\\pdfoutput=1\\fi")
        );
        assert!(zh.lines().nth(2).unwrap().starts_with('%'));
    }

    #[test]
    fn documents_with_chinese_support_are_left_alone() {
        let doc = "\\documentclass{ctexart}\n\\begin{document}\nx\n\\end{document}\n";
        assert_eq!(with_chinese(doc), format!("{XETEX_COMPAT_GUARD}{doc}"));
        assert_eq!(with_chinese(doc).lines().count(), doc.lines().count());
        let doc = "\\documentclass{article}\n\\usepackage[UTF8]{ctex}\n\\begin{document}\n\\end{document}";
        assert!(!with_chinese(doc).contains("scheme=plain"));
    }

    #[test]
    fn pdftex_directives_are_guarded_without_faking_pdfoutput_or_shifting_lines() {
        let doc = concat!(
            "\\pdfoutput=1 % arXiv\n",
            "\\documentclass{article}\n",
            "\\pdfminorversion = 7\n",
            "\\pdfcompresslevel=9\n",
            "\\pdfobjcompresslevel=2\n",
            "\\global\\pdfoutput=1\n",
            "% \\pdfoutput=1 in comment\n",
            "\\ifdefined\\pdfminorversion\\pdfminorversion=7\\relax\\fi\n",
            "\\ifnum\\pdfoutput=1\\relax\\fi\n",
            "\\ifx\\pdfoutput\\undefined\\else\\pdfoutput=1\\fi\n",
            "\\begin{document}\n",
            "Body mentions \\pdfoutput=1 literally.\n",
            "\\end{document}\n",
        );
        let zh = with_chinese(doc);
        assert_eq!(zh.lines().count(), doc.lines().count());
        let ls: Vec<&str> = zh.lines().collect();
        assert!(ls[0].ends_with("\\ifdefined\\pdfoutput\\pdfoutput=1\\fi % arXiv"));
        assert_eq!(ls[1], "\\documentclass{article}");
        assert_eq!(
            ls[2],
            "\\ifdefined\\pdfminorversion\\pdfminorversion = 7\\fi"
        );
        assert_eq!(
            ls[3],
            "\\ifdefined\\pdfcompresslevel\\pdfcompresslevel=9\\fi"
        );
        assert_eq!(
            ls[4],
            "\\ifdefined\\pdfobjcompresslevel\\pdfobjcompresslevel=2\\fi"
        );
        assert_eq!(ls[5], "\\ifdefined\\pdfoutput\\global\\pdfoutput=1\\fi");
        assert_eq!(ls[6], "% \\pdfoutput=1 in comment");
        assert_eq!(
            ls[7],
            "\\ifdefined\\pdfminorversion\\pdfminorversion=7\\relax\\fi"
        );
        assert_eq!(ls[8], "\\ifnum\\pdfoutput=1\\relax\\fi");
        assert_eq!(
            ls[9],
            "\\ifx\\pdfoutput\\undefined\\else\\ifdefined\\pdfoutput\\pdfoutput=1\\fi\\fi"
        );
        assert_eq!(ls[11], "Body mentions \\pdfoutput=1 literally.");
        // Calling `with_chinese` twice is idempotent.
        assert_eq!(with_chinese(&zh), zh);
    }

    #[test]
    fn chinese_compat_preamble_reports_exact_line_shift() {
        let (zh, added, begin_line) =
            with_chinese_compat(DOC, "\\xeCJKsetup{CJKecglue={}}\n\\providecommand{\\foo}{}");
        assert_eq!(begin_line, Some(5));
        assert_eq!(added, 3);
        assert_eq!(zh.lines().count(), DOC.lines().count() + added);
        assert!(zh.contains("\\usepackage[UTF8,scheme=plain]{ctex}\n\\xeCJKsetup"));
        assert!(zh.contains("\\providecommand{\\foo}{}\n\\begin{document}"));
    }

    #[test]
    fn includes_are_redirected() {
        let root = "\\begin{document}\n\\input{sections/intro}\n% \\input{sections/intro}\n\\include{sections/method.tex}\n\\end{document}\n";
        let out = redirect_include(root, "sections/intro", ".biwrite/zh/sections/intro").unwrap();
        assert!(out.contains("\\input{.biwrite/zh/sections/intro}\n% \\input{sections/intro}"));
        assert_eq!(out.lines().count(), root.lines().count());
        let out = redirect_include(root, "sections/method", "x/method").unwrap();
        assert!(out.contains("\\include{x/method}"));
        assert!(redirect_include(root, "sections/other", "x").is_none());
    }
}
