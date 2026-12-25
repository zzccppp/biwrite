//! Byte-lossless LaTeX lexer.
//!
//! Every byte in the input string belongs to exactly one [`Token`] in strict
//! source order. The lexer also exposes raw environment scanning helpers used
//! by the parser for verbatim, code, comment, and TikZ environments so stray
//! delimiters inside opaque bodies never corrupt outer TeX nesting.

use std::ops::Range;

/// Kind of a lossless LaTeX token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// Control word: `\foo` or `\@bar` (`\` followed by 1+ ASCII letters or `@`).
    ControlWord,
    /// Single-character escape / control symbol: `\%`, `\$`, `\{`, `\}`, `\\`, `\,`, etc.
    ControlSymbol,
    /// `{`
    LBrace,
    /// `}`
    RBrace,
    /// `[`
    LBracket,
    /// `]`
    RBracket,
    /// `$`
    Dollar,
    /// `$$`
    DoubleDollar,
    /// `\(`
    MathParenOpen,
    /// `\)`
    MathParenClose,
    /// `\[`
    MathBracketOpen,
    /// `\]`
    MathBracketClose,
    /// Complete inline verbatim `\verb|...|` or `\verb*|...|`.
    Verb,
    /// `%...` up to (not including) the line ending.
    Comment,
    /// A single line ending: `\r\n`, `\n`, or `\r`.
    Newline,
    /// Horizontal whitespace: runs of `' '` and `'\t'`.
    Whitespace,
    /// Opaque raw body (inside verbatim/code/comment/TikZ environments).
    Raw,
    /// Ordinary prose, punctuation, digits, or UTF-8 text.
    Text,
}

/// One token with its exact byte range in the source text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub range: Range<usize>,
}

impl Token {
    pub fn slice<'a>(&self, source: &'a str) -> &'a str {
        &source[self.range.clone()]
    }
}

/// Pull-based byte-lossless LaTeX lexer.
#[derive(Clone, Debug)]
pub struct Lexer<'a> {
    source: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            pos: 0,
        }
    }

    pub fn source(&self) -> &'a str {
        self.source
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    /// Rewind or jump to a known valid UTF-8 byte boundary.
    pub fn set_pos(&mut self, pos: usize) {
        debug_assert!(self.source.is_char_boundary(pos));
        self.pos = pos;
    }

    /// Peek at the next token without advancing.
    pub fn peek(&self) -> Option<Token> {
        let mut clone = self.clone();
        clone.next_token()
    }

    /// Peek at the next token in inline-math mode (splitting `$$` into single `$`).
    pub fn peek_single_dollar(&self) -> Option<Token> {
        let mut clone = self.clone();
        clone.next_token_single_dollar()
    }

    /// Read the next token (`$$` is emitted as [`TokenKind::DoubleDollar`]).
    pub fn next_token(&mut self) -> Option<Token> {
        self.next_token_inner(true)
    }

    /// Read the next token, always emitting `$` as a single [`TokenKind::Dollar`]
    /// (used inside single-`$` inline math so `$a$$b$` closes cleanly at the
    /// first `$`).
    pub fn next_token_single_dollar(&mut self) -> Option<Token> {
        self.next_token_inner(false)
    }

    fn next_token_inner(&mut self, combine_double_dollar: bool) -> Option<Token> {
        let start = self.pos;
        let &b = self.bytes.get(start)?;

        let (kind, end) = match b {
            b'{' => (TokenKind::LBrace, start + 1),
            b'}' => (TokenKind::RBrace, start + 1),
            b'[' => (TokenKind::LBracket, start + 1),
            b']' => (TokenKind::RBracket, start + 1),
            b'$' => {
                if combine_double_dollar && self.bytes.get(start + 1) == Some(&b'$') {
                    (TokenKind::DoubleDollar, start + 2)
                } else {
                    (TokenKind::Dollar, start + 1)
                }
            }
            b'%' => {
                let mut i = start + 1;
                while i < self.bytes.len() && self.bytes[i] != b'\n' && self.bytes[i] != b'\r' {
                    i += 1;
                }
                (TokenKind::Comment, i)
            }
            b'\r' => {
                if self.bytes.get(start + 1) == Some(&b'\n') {
                    (TokenKind::Newline, start + 2)
                } else {
                    (TokenKind::Newline, start + 1)
                }
            }
            b'\n' => (TokenKind::Newline, start + 1),
            b' ' | b'\t' => {
                let mut i = start + 1;
                while i < self.bytes.len() && matches!(self.bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                (TokenKind::Whitespace, i)
            }
            b'\\' => self.scan_backslash(start),
            _ => {
                let mut i = start + 1;
                while i < self.bytes.len() && !is_special_byte(self.bytes[i]) {
                    i += 1;
                }
                // Ensure UTF-8 boundary (ASCII special bytes are always <= 0x7F,
                // so stopping on a special byte or EOF is always a char boundary).
                (TokenKind::Text, i)
            }
        };

        self.pos = end;
        Some(Token {
            kind,
            range: start..end,
        })
    }

    fn scan_backslash(&self, start: usize) -> (TokenKind, usize) {
        match self.bytes.get(start + 1) {
            None => (TokenKind::ControlSymbol, start + 1),
            Some(b'(') => (TokenKind::MathParenOpen, start + 2),
            Some(b')') => (TokenKind::MathParenClose, start + 2),
            Some(b'[') => (TokenKind::MathBracketOpen, start + 2),
            Some(b']') => (TokenKind::MathBracketClose, start + 2),
            Some(&c) if c.is_ascii_alphabetic() || c == b'@' => {
                let mut i = start + 2;
                while i < self.bytes.len()
                    && (self.bytes[i].is_ascii_alphabetic() || self.bytes[i] == b'@')
                {
                    i += 1;
                }
                let word = &self.source[start + 1..i];
                if word == "verb"
                    && let Some(verb_end) = scan_verb_tail(self.bytes, i)
                {
                    return (TokenKind::Verb, verb_end);
                }
                (TokenKind::ControlWord, i)
            }
            Some(_) => {
                let step = self.source[start + 1..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8);
                (TokenKind::ControlSymbol, start + 1 + step)
            }
        }
    }

    /// Consume raw bytes until a matching `\end{env_name}` (or EOF).
    ///
    /// - When `allow_nesting_and_comments` is `false` (verbatim/code/comment/filecontents),
    ///   performs a literal search for `\end{env_name}` without treating `%` or `\` specially.
    /// - When `allow_nesting_and_comments` is `true` (TikZ/PGF pictures), skips `%`
    ///   comments and tracks nested `\begin{env_name}` / `\end{env_name}` pairs.
    ///
    /// Returns `Some(raw_token)` if any bytes were consumed before `\end{env_name}`
    /// (leaving `self.pos` right at `\end{env_name}` if found, or at EOF).
    pub fn scan_raw_until_end_env(
        &mut self,
        env_name: &str,
        allow_nesting_and_comments: bool,
    ) -> Option<Token> {
        let start = self.pos;
        let close_tag = format!("\\end{{{env_name}}}");

        if !allow_nesting_and_comments {
            let end = self.source[start..]
                .find(&close_tag)
                .map_or(self.bytes.len(), |rel| start + rel);
            self.pos = end;
            return (end > start).then_some(Token {
                kind: TokenKind::Raw,
                range: start..end,
            });
        }

        let open_tag = format!("\\begin{{{env_name}}}");
        let mut depth = 1usize;
        let mut i = start;
        let len = self.bytes.len();

        while i < len {
            let b = self.bytes[i];
            if b == b'%' {
                while i < len && self.bytes[i] != b'\n' && self.bytes[i] != b'\r' {
                    i += 1;
                }
                continue;
            }
            if b == b'\\' {
                if self.source[i..].starts_with(&open_tag) {
                    depth += 1;
                    i += open_tag.len();
                    continue;
                }
                if self.source[i..].starts_with(&close_tag) {
                    depth -= 1;
                    if depth == 0 {
                        self.pos = i;
                        return (i > start).then_some(Token {
                            kind: TokenKind::Raw,
                            range: start..i,
                        });
                    }
                    i += close_tag.len();
                    continue;
                }
                // Advance past backslash + next char (respecting UTF-8).
                let step = self.source[i + 1..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8);
                i += 1 + step;
                continue;
            }
            i += 1;
        }

        self.pos = len;
        (len > start).then_some(Token {
            kind: TokenKind::Raw,
            range: start..len,
        })
    }
}

/// Tokenize the entire input string losslessly (useful for testing and inspection).
pub fn tokenize(source: &str) -> Vec<Token> {
    let mut lex = Lexer::new(source);
    let mut out = Vec::new();
    while let Some(tok) = lex.next_token() {
        out.push(tok);
    }
    out
}

fn is_special_byte(b: u8) -> bool {
    matches!(
        b,
        b'\\' | b'{' | b'}' | b'[' | b']' | b'$' | b'%' | b'\n' | b'\r' | b' ' | b'\t'
    )
}

/// After `\verb`: optional `*`, then a non-letter non-whitespace ASCII delimiter
/// closed on the same line.
fn scan_verb_tail(bytes: &[u8], mut pos: usize) -> Option<usize> {
    if bytes.get(pos) == Some(&b'*') {
        pos += 1;
    }
    let delim = *bytes.get(pos)?;
    if delim.is_ascii_alphabetic() || delim.is_ascii_whitespace() || !delim.is_ascii() {
        return None;
    }
    let close = bytes[pos + 1..]
        .iter()
        .take_while(|&&c| c != b'\n' && c != b'\r')
        .position(|&c| c == delim)?;
    Some(pos + 1 + close + 1)
}
