//! Content hashing for segments.
//!
//! The segment key is the blake3 hash of the *normalized* text, so changes that
//! only touch whitespace (re-wrapping a paragraph, trailing spaces) do not
//! invalidate a cached translation.

use std::fmt;

use crate::mode::Mode;
use crate::protect::spans;

/// Normalize text for hashing: trim and collapse every whitespace run to a
/// single ASCII space.
pub fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// `text` with each run of whitespace as one space, also at its ends.
fn single_spaced(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if !c.is_whitespace() {
            out.push(c);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out
}

/// blake3 hash of normalized segment text.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// Hash `text` after normalizing it.
    pub fn of(text: &str) -> Self {
        Self(*blake3::hash(normalize(text).as_bytes()).as_bytes())
    }

    /// Hash of a paragraph as its translation depends on it: [`Self::of`],
    /// except that whitespace inside protected spans (inline code), which the
    /// translation repeats as it is, counts when it is more than single
    /// spaces and line breaks. In LaTeX only verbatim commands keep theirs.
    pub fn of_content(text: &str, mode: Mode) -> Self {
        let keeps_whitespace = match mode {
            Mode::Plain => false,
            Mode::Markdown => text.contains(['`', '$', '[', '<']),
            Mode::Latex => ["\\verb", "\\lstinline", "\\mintinline"]
                .iter()
                .any(|command| text.contains(command)),
        };
        if !keeps_whitespace {
            return Self::of(text);
        }
        let text = text.trim();
        let mut exact = String::with_capacity(text.len());
        let (mut pos, mut irregular) = (0, false);
        for span in spans(text, mode) {
            let kept = text[span.range.clone()].replace('\n', " ");
            irregular |= kept != normalize(&kept);
            exact.push_str(&single_spaced(&text[pos..span.range.start]));
            exact.push('\0');
            exact.push_str(&kept);
            exact.push('\0');
            pos = span.range.end;
        }
        if !irregular {
            return Self::of(text);
        }
        exact.push_str(&single_spaced(&text[pos..]));
        Self::of_raw(exact.as_bytes())
    }

    /// Hash raw bytes without normalization (used for non-translatable
    /// segments, where whitespace may be significant).
    pub fn of_raw(bytes: &[u8]) -> Self {
        Self(*blake3::hash(bytes).as_bytes())
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Lowercase hex representation (64 chars).
    pub fn to_hex(&self) -> String {
        blake3::Hash::from_bytes(self.0).to_hex().to_string()
    }
}

impl fmt::Debug for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hex = self.to_hex();
        write!(f, "ContentHash({})", &hex[..12])
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_collapses_whitespace() {
        assert_eq!(normalize("  a\n\tb   c \n"), "a b c");
        assert_eq!(normalize(""), "");
        assert_eq!(normalize(" \n "), "");
    }

    #[test]
    fn hash_ignores_rewrapping() {
        let a = ContentHash::of("The quick brown\nfox jumps.");
        let b = ContentHash::of("The quick\nbrown fox   jumps.  ");
        assert_eq!(a, b);
        assert_ne!(a, ContentHash::of("The quick brown fox jumped."));
    }

    /// What was cached so far keeps its key: rewrapped prose, code, links
    /// and formulas, plain text, anything in LaTeX but verbatim text.
    #[test]
    fn keys_of_cached_translations_stay() {
        for (text, mode) in [
            ("Two  spaces\nand a `code\nspan` here.", Mode::Markdown),
            ("See [this\npage](https://a.b) and $x$.", Mode::Markdown),
            ("Use `a  b` here.", Mode::Plain),
            ("As in\n  \\cite{a,\n  b}, $x  +  y$ holds.", Mode::Latex),
            ("Run \\verb|a b|  now.", Mode::Latex),
        ] {
            assert_eq!(
                ContentHash::of_content(text, mode),
                ContentHash::of(text),
                "{text}"
            );
        }
    }

    #[test]
    fn whitespace_in_protected_text_counts() {
        for (a, b, mode) in [
            ("Use `a b` here.", "Use `a  b` here.", Mode::Markdown),
            ("Use `a  b` here.", "Use `a   b` here.", Mode::Markdown),
            ("Run \\verb|a b| now.", "Run \\verb|a  b| now.", Mode::Latex),
        ] {
            assert_ne!(
                ContentHash::of_content(a, mode),
                ContentHash::of_content(b, mode),
                "{a}"
            );
        }
        assert_eq!(
            ContentHash::of_content("Use `a  b` right  here.", Mode::Markdown),
            ContentHash::of_content(" Use\n`a  b` right here.\n", Mode::Markdown),
            "the prose around it may still be rewrapped"
        );
    }

    #[test]
    fn hex_is_64_chars() {
        assert_eq!(ContentHash::of("x").to_hex().len(), 64);
    }
}
