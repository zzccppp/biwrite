//! Fault-tolerant, 100% byte-lossless LaTeX Concrete Syntax Tree (CST) parser.
//!
//! Guarantees:
//! - `parse_cst(text).reconstruct_text(text) == text` for EVERY valid UTF-8 input.
//! - Never panics, never infinite-loops, and never overflows the stack even on
//!   pathological or truncated LaTeX (unclosed `{`, stray `}`, unclosed `\begin`,
//!   unclosed `$`, deeply nested braces).
//! - Verbatim, code, comment, and TikZ environments scan raw bodies until the
//!   matching `\end{env}` so stray `{`, `}`, `$`, `%` never corrupt outer nesting.
//! - `\makeatletter ... \makeatother` forms a dedicated [`CstNodeKind::MakeatBlock`].
//! - Macro / environment definitions (`\newcommand`, `\def`, `\newenvironment`,
//!   `\newtheorem`, `\DeclareMathOperator`, `\patchcmd`, ...) parse their bodies
//!   using brace-balanced scanning so macro definitions like
//!   `\newcommand{\beq}{\begin{equation}}` never swallow subsequent text.

use std::collections::HashSet;
use std::ops::Range;

use super::lexer::{Lexer, Token, TokenKind};

/// Maximum recursive nesting depth before falling back to flat leaf tokens.
const MAX_DEPTH: usize = 128;

/// Root of a parsed LaTeX CST.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CstDocument {
    pub nodes: Vec<CstNode>,
}

impl CstDocument {
    /// Reconstruct the exact source text from the CST's leaf ranges.
    /// Always equals `source` byte-for-byte.
    pub fn reconstruct_text(&self, source: &str) -> String {
        let mut out = String::with_capacity(source.len());
        for node in &self.nodes {
            node.push_text(source, &mut out);
        }
        out
    }
}

/// A single node in the lossless CST.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CstNode {
    pub range: Range<usize>,
    pub kind: CstNodeKind,
}

impl CstNode {
    fn token(tok: Token) -> Self {
        Self {
            range: tok.range,
            kind: CstNodeKind::Token(tok.kind),
        }
    }

    pub fn push_text(&self, source: &str, out: &mut String) {
        match &self.kind {
            CstNodeKind::Token(_) => out.push_str(&source[self.range.clone()]),
            CstNodeKind::Group {
                open,
                children,
                close,
            }
            | CstNodeKind::BracketGroup {
                open,
                children,
                close,
            }
            | CstNodeKind::BeginEndGroup {
                open,
                children,
                close,
            }
            | CstNodeKind::DisplayMath {
                open,
                children,
                close,
                ..
            }
            | CstNodeKind::InlineMath {
                open,
                children,
                close,
                ..
            } => {
                out.push_str(&source[open.clone()]);
                for child in children {
                    child.push_text(source, out);
                }
                if let Some(c) = close {
                    out.push_str(&source[c.clone()]);
                }
            }
            CstNodeKind::Environment {
                begin_nodes,
                children,
                end_nodes,
                ..
            } => {
                for n in begin_nodes {
                    n.push_text(source, out);
                }
                for n in children {
                    n.push_text(source, out);
                }
                for n in end_nodes {
                    n.push_text(source, out);
                }
            }
            CstNodeKind::MakeatBlock { children, .. }
            | CstNodeKind::MacroDef { children, .. }
            | CstNodeKind::Command { children, .. } => {
                for child in children {
                    child.push_text(source, out);
                }
            }
        }
    }
}

/// Math delimiter style.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MathDelim {
    /// `$ ... $`
    Dollar,
    /// `$$ ... $$`
    DoubleDollar,
    /// `\( ... \)`
    Paren,
    /// `\[ ... \]`
    Bracket,
}

/// Kind of LaTeX / TeX macro or environment definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MacroDefKind {
    NewCommand,
    RenewCommand,
    ProvideCommand,
    DeclareRobustCommand,
    NewDocumentCommand,
    TexDef,
    NewEnvironment,
    RenewEnvironment,
    NewTheorem,
    DeclareMathOperator,
    PatchCmd,
    /// `\newtcolorbox`, `\NewTColorBox`, `\newmdenv`, `\newtcbox`, ...
    TColorBoxDef,
    /// `\newtcblisting`, `\lstnewenvironment`, `\DefineVerbatimEnvironment`, ...
    VerbatimEnvDef,
    /// `\tcbset`, `\tcbuselibrary`, `\mdfdefinestyle`, `\lstdefinestyle`, `\lstset`, `\newcolumntype`.
    StyleDef,
}

/// Argument delimiter kind on a [`CstNodeKind::Command`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArgKind {
    /// `[...]`
    Optional,
    /// `{...}`
    Required,
}

/// Metadata for an attached command argument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandArg {
    pub kind: ArgKind,
    /// Full byte range including outer delimiters `{...}` or `[...]`.
    pub range: Range<usize>,
    /// Inner byte range excluding outer delimiters.
    pub inner_range: Range<usize>,
    /// Index of the corresponding `Group` or `BracketGroup` inside `Command::children`.
    pub child_index: usize,
}

/// All CST node kinds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CstNodeKind {
    /// Single leaf token.
    Token(TokenKind),

    /// `{ ... }` brace group.
    Group {
        open: Range<usize>,
        children: Vec<CstNode>,
        close: Option<Range<usize>>,
    },

    /// `[ ... ]` optional bracket argument group.
    BracketGroup {
        open: Range<usize>,
        children: Vec<CstNode>,
        close: Option<Range<usize>>,
    },

    /// `\begingroup ... \endgroup`.
    BeginEndGroup {
        open: Range<usize>,
        children: Vec<CstNode>,
        close: Option<Range<usize>>,
    },

    /// `\begin{name} ... \end{name}`.
    Environment {
        name: String,
        /// Full range of `\begin{name}` plus any attached environment header arguments.
        begin_range: Range<usize>,
        begin_nodes: Vec<CstNode>,
        children: Vec<CstNode>,
        end_range: Option<Range<usize>>,
        end_nodes: Vec<CstNode>,
        raw_body: bool,
    },

    /// `\makeatletter ... \makeatother` opaque TeX programming block.
    MakeatBlock {
        children: Vec<CstNode>,
        closed: bool,
    },

    /// Display math (`\[...\]` or `$$...$$`).
    DisplayMath {
        delim: MathDelim,
        open: Range<usize>,
        children: Vec<CstNode>,
        close: Option<Range<usize>>,
    },

    /// Inline math (`$...$` or `\(...\)`).
    InlineMath {
        delim: MathDelim,
        open: Range<usize>,
        children: Vec<CstNode>,
        close: Option<Range<usize>>,
    },

    /// Macro, environment, theorem, or math-operator definition.
    MacroDef {
        def_kind: MacroDefKind,
        defined_name: Option<String>,
        arg_count: Option<usize>,
        has_optional_default: bool,
        body_range: Option<Range<usize>>,
        end_body_range: Option<Range<usize>>,
        children: Vec<CstNode>,
    },

    /// A LaTeX command `\name` with optional `*` and attached arguments.
    Command {
        name: String,
        cmd_range: Range<usize>,
        starred: bool,
        children: Vec<CstNode>,
        args: Vec<CommandArg>,
    },
}

/// Parse LaTeX source text into a 100% byte-lossless, fault-tolerant CST.
pub fn parse_cst(text: &str) -> CstDocument {
    let mut parser = Parser::new(text);
    let nodes = parser.parse_until(StopCond::Eof, 0);
    CstDocument { nodes }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopCond<'a> {
    Eof,
    RBrace,
    /// `}` stop condition for non-`\long` commands (`\section`, `\paragraph`,
    /// `\title`, ...) which in TeX cannot cross a blank line.
    RBraceNoBlank,
    EndGroup,
    Env(&'a str),
}

struct Parser<'a> {
    source: &'a str,
    lexer: Lexer<'a>,
    env_stack: Vec<String>,
    begingroup_depth: usize,
    /// Memoized failure horizons so repeated unclosed delimiters never cause O(N²) lookahead.
    no_close_double_dollar_until: usize,
    no_close_math_bracket_until: usize,
    /// Lazily populated set of `{` byte offsets that have no matching `}`.
    /// Zero cost on balanced documents; guarantees O(N) recovery on unclosed `{`
    /// so half-typed `\textbf{foo` never swallows subsequent paragraphs.
    unmatched_lbraces: Option<HashSet<usize>>,
    /// `[` byte offsets already tried as an argument with blank lines and
    /// found unclosed: tried once, or each one inside another would double
    /// the work.
    unclosed_brackets: HashSet<usize>,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            lexer: Lexer::new(source),
            env_stack: Vec::new(),
            begingroup_depth: 0,
            no_close_double_dollar_until: 0,
            no_close_math_bracket_until: 0,
            unmatched_lbraces: None,
            unclosed_brackets: HashSet::new(),
        }
    }

    fn is_known_unmatched_lbrace(&self, open_pos: usize) -> bool {
        self.unmatched_lbraces
            .as_ref()
            .is_some_and(|set| set.contains(&open_pos))
    }

    fn record_unmatched_lbrace(&mut self, open_pos: usize) {
        let set = self
            .unmatched_lbraces
            .get_or_insert_with(|| compute_unmatched_lbraces(self.source));
        set.insert(open_pos);
    }

    fn slice(&self, range: &Range<usize>) -> &'a str {
        &self.source[range.clone()]
    }

    fn parse_until(&mut self, stop: StopCond<'_>, depth: usize) -> Vec<CstNode> {
        let mut nodes = Vec::new();
        while let Some(tok) = self.lexer.peek() {
            // Check scope-closing stop conditions BEFORE consuming.
            match stop {
                StopCond::Eof => {}
                StopCond::RBrace => {
                    if tok.kind == TokenKind::RBrace {
                        break;
                    }
                    if self.is_enclosing_env_end(&tok) {
                        break;
                    }
                }
                StopCond::RBraceNoBlank => {
                    if tok.kind == TokenKind::RBrace {
                        break;
                    }
                    if tok.kind == TokenKind::Newline && self.is_blank_line_ahead() {
                        break;
                    }
                    if self.is_enclosing_env_end(&tok) {
                        break;
                    }
                }
                StopCond::EndGroup => {
                    if tok.kind == TokenKind::ControlWord && self.slice(&tok.range) == "\\endgroup"
                    {
                        break;
                    }
                    if self.is_enclosing_env_end(&tok) {
                        break;
                    }
                }
                StopCond::Env(target) => {
                    if let Some(end_name) = self.peek_end_env_name(&tok)
                        && (end_name == target || self.env_stack.iter().any(|e| e == end_name))
                    {
                        break;
                    }
                }
            }

            if depth >= MAX_DEPTH {
                if let Some(t) = self.lexer.next_token() {
                    nodes.push(CstNode::token(t));
                }
                continue;
            }

            if let Some(node) = self.parse_one(depth) {
                nodes.push(node);
            } else {
                break;
            }
        }
        nodes
    }

    fn parse_one(&mut self, depth: usize) -> Option<CstNode> {
        let tok = self.lexer.peek()?;
        match tok.kind {
            TokenKind::LBrace => Some(self.parse_group(depth)),
            TokenKind::Dollar => Some(self.parse_inline_dollar(depth)),
            TokenKind::DoubleDollar => Some(self.parse_display_double_dollar(depth)),
            TokenKind::MathParenOpen => Some(self.parse_inline_paren(depth)),
            TokenKind::MathBracketOpen => Some(self.parse_display_bracket(depth)),
            TokenKind::ControlWord => Some(self.parse_control_word(depth)),
            _ => self.lexer.next_token().map(CstNode::token),
        }
    }

    fn is_enclosing_env_end(&self, tok: &Token) -> bool {
        if self.env_stack.is_empty() {
            return false;
        }
        if let Some(name) = self.peek_end_env_name(tok) {
            return self.env_stack.iter().any(|e| e == name);
        }
        false
    }

    /// If the lexer is positioned at `\end{name}`, return `Some(name)`.
    fn peek_end_env_name(&self, tok: &Token) -> Option<&'a str> {
        if tok.kind != TokenKind::ControlWord || self.slice(&tok.range) != "\\end" {
            return None;
        }
        let mut lex = self.lexer.clone();
        let _ = lex.next_token(); // \end
        skip_ws_only(&mut lex);
        let open = lex.next_token()?;
        if open.kind != TokenKind::LBrace {
            return None;
        }
        let name_start = open.range.end;
        let mut name_end = name_start;
        while let Some(t) = lex.next_token() {
            match t.kind {
                TokenKind::RBrace => {
                    return Some(self.source[name_start..name_end].trim());
                }
                TokenKind::Newline | TokenKind::LBrace => return None,
                _ => name_end = t.range.end,
            }
        }
        None
    }

    fn parse_group(&mut self, depth: usize) -> CstNode {
        self.parse_group_inner(depth, StopCond::RBrace)
    }

    fn parse_group_no_blank(&mut self, depth: usize) -> CstNode {
        self.parse_group_inner(depth, StopCond::RBraceNoBlank)
    }

    fn parse_group_inner(&mut self, depth: usize, stop: StopCond<'_>) -> CstNode {
        let Some(open_tok) = self.lexer.next_token() else {
            return CstNode {
                range: self.lexer.pos()..self.lexer.pos(),
                kind: CstNodeKind::Token(TokenKind::LBrace),
            };
        };
        let open = open_tok.range;
        if self.is_known_unmatched_lbrace(open.start) {
            return CstNode {
                range: open,
                kind: CstNodeKind::Token(TokenKind::LBrace),
            };
        }
        let children = self.parse_until(stop, depth + 1);
        let close = match self.lexer.peek() {
            Some(t) if t.kind == TokenKind::RBrace => self.lexer.next_token().map(|c| c.range),
            _ => None,
        };
        if close.is_none() {
            // Unclosed `{` (or crossed a blank line in a non-`\long` command):
            // mark `open.start` so the outer parser emits `{` as a flat leaf
            // token instead of re-parsing it as a rogue multi-section Group.
            self.record_unmatched_lbrace(open.start);
            self.lexer.set_pos(open.end);
            return CstNode {
                range: open,
                kind: CstNodeKind::Token(TokenKind::LBrace),
            };
        }
        let end = close
            .as_ref()
            .map(|r| r.end)
            .or_else(|| children.last().map(|n| n.range.end))
            .unwrap_or(open.end);
        CstNode {
            range: open.start..end,
            kind: CstNodeKind::Group {
                open,
                children,
                close,
            },
        }
    }

    fn parse_begingroup(&mut self, open_tok: Token, depth: usize) -> CstNode {
        let open = open_tok.range;
        self.begingroup_depth += 1;
        let children = self.parse_until(StopCond::EndGroup, depth + 1);
        self.begingroup_depth = self.begingroup_depth.saturating_sub(1);
        let close = match self.lexer.peek() {
            Some(t) if t.kind == TokenKind::ControlWord && self.slice(&t.range) == "\\endgroup" => {
                self.lexer.next_token().map(|c| c.range)
            }
            _ => None,
        };
        let end = close
            .as_ref()
            .map(|r| r.end)
            .or_else(|| children.last().map(|n| n.range.end))
            .unwrap_or(open.end);
        CstNode {
            range: open.start..end,
            kind: CstNodeKind::BeginEndGroup {
                open,
                children,
                close,
            },
        }
    }

    fn parse_control_word(&mut self, depth: usize) -> CstNode {
        let saved = self.lexer.pos();
        let Some(tok) = self.lexer.next_token() else {
            return CstNode {
                range: saved..saved,
                kind: CstNodeKind::Token(TokenKind::ControlWord),
            };
        };
        let name = &self.source[tok.range.start + 1..tok.range.end];

        match name {
            "makeatletter" => return self.parse_makeat_block(tok),
            "begingroup" => return self.parse_begingroup(tok, depth),
            "begin" => return self.parse_environment_or_cmd(tok, depth),
            "vbox" | "hbox" | "vtop" => {
                if let Some(box_node) = self.try_parse_tex_box(tok.clone(), name, depth) {
                    return box_node;
                }
            }
            "expandafter" | "long" | "global" | "protected" | "outer" => {
                if let Some(def_node) = self.try_parse_prefixed_tex_def(tok.clone()) {
                    return def_node;
                }
            }
            "newcommand"
            | "renewcommand"
            | "providecommand"
            | "DeclareRobustCommand"
            | "NewDocumentCommand"
            | "RenewDocumentCommand"
            | "ProvideDocumentCommand"
            | "DeclareDocumentCommand"
            | "def"
            | "gdef"
            | "edef"
            | "xdef"
            | "let"
            | "newenvironment"
            | "renewenvironment"
            | "provideenvironment"
            | "NewDocumentEnvironment"
            | "RenewDocumentEnvironment"
            | "ProvideDocumentEnvironment"
            | "NewEnviron"
            | "RenewEnviron"
            | "newtheorem"
            | "newsiamthm"
            | "newsiamremark"
            | "declaretheorem"
            | "DeclareMathOperator"
            | "patchcmd"
            | "apptocmd"
            | "pretocmd"
            | "newtcolorbox"
            | "renewtcolorbox"
            | "NewTColorBox"
            | "RenewTColorBox"
            | "DeclareTColorBox"
            | "NewTotalTColorBox"
            | "RenewTotalTColorBox"
            | "DeclareTotalTColorBox"
            | "newtcbox"
            | "renewtcbox"
            | "NewTCBox"
            | "newtcblisting"
            | "renewtcblisting"
            | "NewTCBListing"
            | "DeclareTCBListing"
            | "tcbset"
            | "tcbuselibrary"
            | "newmdenv"
            | "renewmdenv"
            | "mdfdefinestyle"
            | "lstnewenvironment"
            | "lstdefinestyle"
            | "lstset"
            | "DefineVerbatimEnvironment"
            | "RecustomVerbatimEnvironment"
            | "newcolumntype" => {
                if let Some(def_node) = self.try_parse_macro_def(vec![CstNode::token(tok.clone())], name) {
                    return def_node;
                }
            }
            _ => {}
        }

        self.parse_command(tok, name, depth)
    }

    /// `\makeatletter ... \makeatother` opaque TeX programming block.
    /// Still harvests inner `MacroDef`s so `PreambleIndex` can infer them.
    fn parse_makeat_block(&mut self, open_tok: Token) -> CstNode {
        let start = open_tok.range.start;
        let mut children = vec![CstNode::token(open_tok)];
        let mut closed = false;

        while let Some(tok) = self.lexer.peek() {
            if tok.kind == TokenKind::ControlWord {
                let word = &self.source[tok.range.start + 1..tok.range.end];
                if word == "makeatother" {
                    if let Some(t) = self.lexer.next_token() {
                        children.push(CstNode::token(t));
                    }
                    closed = true;
                    break;
                }
                if matches!(
                    word,
                    "newcommand"
                        | "renewcommand"
                        | "providecommand"
                        | "DeclareRobustCommand"
                        | "NewDocumentCommand"
                        | "RenewDocumentCommand"
                        | "def"
                        | "gdef"
                        | "edef"
                        | "xdef"
                        | "newenvironment"
                        | "renewenvironment"
                        | "newtheorem"
                        | "DeclareMathOperator"
                        | "newtcolorbox"
                        | "renewtcolorbox"
                        | "NewTColorBox"
                        | "RenewTColorBox"
                        | "DeclareTColorBox"
                        | "newtcblisting"
                        | "renewtcblisting"
                        | "NewTCBListing"
                        | "DeclareTCBListing"
                        | "newmdenv"
                        | "renewmdenv"
                        | "lstnewenvironment"
                        | "DefineVerbatimEnvironment"
                        | "RecustomVerbatimEnvironment"
                ) {
                    let saved = self.lexer.pos();
                    if let Some(def_tok) = self.lexer.next_token() {
                        if let Some(def_node) =
                            self.try_parse_macro_def(vec![CstNode::token(def_tok)], word)
                        {
                            children.push(def_node);
                            continue;
                        }
                        self.lexer.set_pos(saved);
                    }
                }
            }
            if let Some(t) = self.lexer.next_token() {
                children.push(CstNode::token(t));
            }
        }

        let end = children.last().map_or(start, |n| n.range.end);
        CstNode {
            range: start..end,
            kind: CstNodeKind::MakeatBlock { children, closed },
        }
    }

    fn parse_environment_or_cmd(&mut self, begin_tok: Token, depth: usize) -> CstNode {
        let after_begin = self.lexer.pos();
        let mut begin_nodes = vec![CstNode::token(begin_tok.clone())];

        // Collect optional horizontal whitespace before `{env}`.
        while let Some(t) = self.lexer.peek() {
            if t.kind == TokenKind::Whitespace {
                if let Some(ws) = self.lexer.next_token() {
                    begin_nodes.push(CstNode::token(ws));
                }
            } else {
                break;
            }
        }

        // Expect `{envname}` on the same line.
        let env_name = match self.lexer.peek() {
            Some(t) if t.kind == TokenKind::LBrace => {
                let brace_pos = self.lexer.pos();
                if let Some((name, group_node)) = self.try_parse_env_name_group() {
                    begin_nodes.push(group_node);
                    name
                } else {
                    self.lexer.set_pos(brace_pos);
                    self.lexer.set_pos(after_begin);
                    return self.parse_command(begin_tok, "begin", depth);
                }
            }
            _ => {
                self.lexer.set_pos(after_begin);
                return self.parse_command(begin_tok, "begin", depth);
            }
        };

        // Attach environment header arguments (`[opts]`, and required `{...}` for envs that take them).
        self.attach_env_header_args(&env_name, &mut begin_nodes, depth);

        let begin_start = begin_tok.range.start;
        let begin_end = begin_nodes.last().map_or(begin_tok.range.end, |n| n.range.end);
        let begin_range = begin_start..begin_end;

        let raw_mode = raw_env_mode(&env_name);
        let mut children = Vec::new();
        let mut end_nodes = Vec::new();
        let mut end_range = None;

        if let Some(allow_nesting_and_comments) = raw_mode {
            if let Some(raw_tok) = self
                .lexer
                .scan_raw_until_end_env(&env_name, allow_nesting_and_comments)
            {
                children.push(CstNode::token(raw_tok));
            }
            if let Some((er, enodes)) = self.try_consume_end_env(&env_name) {
                end_range = Some(er);
                end_nodes = enodes;
            }
        } else {
            self.env_stack.push(env_name.clone());
            children = self.parse_until(StopCond::Env(&env_name), depth + 1);
            let _ = self.env_stack.pop();

            if let Some((er, enodes)) = self.try_consume_end_env(&env_name) {
                end_range = Some(er);
                end_nodes = enodes;
            }
        }

        let full_end = end_range
            .as_ref()
            .map(|r| r.end)
            .or_else(|| children.last().map(|n| n.range.end))
            .unwrap_or(begin_range.end);

        CstNode {
            range: begin_start..full_end,
            kind: CstNodeKind::Environment {
                name: env_name,
                begin_range,
                begin_nodes,
                children,
                end_range,
                end_nodes,
                raw_body: raw_mode.is_some(),
            },
        }
    }

    /// Parse `{envname}` without crossing newlines.
    fn try_parse_env_name_group(&mut self) -> Option<(String, CstNode)> {
        let open = self.lexer.next_token()?;
        if open.kind != TokenKind::LBrace {
            return None;
        }
        let mut inner = Vec::new();
        let name_start = open.range.end;
        while let Some(tok) = self.lexer.next_token() {
            match tok.kind {
                TokenKind::RBrace => {
                    let name = self.source[name_start..tok.range.start].trim().to_owned();
                    let full = open.range.start..tok.range.end;
                    return Some((
                        name,
                        CstNode {
                            range: full,
                            kind: CstNodeKind::Group {
                                open: open.range,
                                children: inner,
                                close: Some(tok.range),
                            },
                        },
                    ));
                }
                TokenKind::Newline | TokenKind::LBrace => return None,
                _ => inner.push(CstNode::token(tok)),
            }
        }
        None
    }

    fn try_consume_end_env(&mut self, expected: &str) -> Option<(Range<usize>, Vec<CstNode>)> {
        let saved = self.lexer.pos();
        let end_tok = self.lexer.next_token()?;
        if end_tok.kind != TokenKind::ControlWord || self.slice(&end_tok.range) != "\\end" {
            self.lexer.set_pos(saved);
            return None;
        }
        let mut nodes = vec![CstNode::token(end_tok.clone())];
        while let Some(t) = self.lexer.peek() {
            if t.kind == TokenKind::Whitespace {
                if let Some(ws) = self.lexer.next_token() {
                    nodes.push(CstNode::token(ws));
                }
            } else {
                break;
            }
        }
        let Some((name, grp)) = self.try_parse_env_name_group() else {
            self.lexer.set_pos(saved);
            return None;
        };
        if name != expected {
            self.lexer.set_pos(saved);
            return None;
        }
        let end_pos = grp.range.end;
        nodes.push(grp);
        Some((end_tok.range.start..end_pos, nodes))
    }

    fn attach_env_header_args(&mut self, env: &str, out: &mut Vec<CstNode>, depth: usize) {
        let base = env.trim_end_matches('*');
        let mut req_remaining = env_required_header_args(base);
        let mut opt_remaining = 3usize;

        loop {
            let saved = self.lexer.pos();
            let mut gap = Vec::new();
            while let Some(t) = self.lexer.peek() {
                if t.kind == TokenKind::Whitespace {
                    if let Some(ws) = self.lexer.next_token() {
                        gap.push(CstNode::token(ws));
                    }
                } else {
                    break;
                }
            }
            match self.lexer.peek() {
                Some(t) if t.kind == TokenKind::LBracket && opt_remaining > 0 => {
                    if let Some(brk) = self.try_parse_bracket_group(depth + 1) {
                        out.extend(gap);
                        out.push(brk);
                        opt_remaining -= 1;
                        continue;
                    }
                    self.lexer.set_pos(saved);
                    break;
                }
                Some(t) if t.kind == TokenKind::LBrace && req_remaining > 0 => {
                    let grp = self.parse_balanced_braced_group();
                    if matches!(grp.kind, CstNodeKind::Group { close: Some(_), .. }) {
                        out.extend(gap);
                        out.push(grp);
                        req_remaining -= 1;
                        continue;
                    }
                    self.lexer.set_pos(saved);
                    break;
                }
                _ => {
                    self.lexer.set_pos(saved);
                    break;
                }
            }
        }
    }

    // ── Math parsing ───────────────────────────────────────────────────

    fn parse_inline_dollar(&mut self, _depth: usize) -> CstNode {
        let Some(open_tok) = self.lexer.next_token() else {
            return CstNode {
                range: self.lexer.pos()..self.lexer.pos(),
                kind: CstNodeKind::Token(TokenKind::Dollar),
            };
        };
        let open = open_tok.range;
        let Some(close_start) = self.find_closing_single_dollar(open.end) else {
            return CstNode {
                range: open,
                kind: CstNodeKind::Token(TokenKind::Dollar),
            };
        };

        let children = tokenize_math_body(self.source, open.end, close_start, true);
        self.lexer.set_pos(close_start);
        let close = self.lexer.next_token_single_dollar().map(|t| t.range);
        let end = close
            .as_ref()
            .map(|r| r.end)
            .or_else(|| children.last().map(|n| n.range.end))
            .unwrap_or(open.end);
        CstNode {
            range: open.start..end,
            kind: CstNodeKind::InlineMath {
                delim: MathDelim::Dollar,
                open,
                children,
                close,
            },
        }
    }

    /// Find matching closing `$` for an inline `$` opened before `from`.
    /// Never crosses a blank line. First tries respecting `%` comments and
    /// nested `\text{$...$}` braces; falls back to simple unescaped `$` scan
    /// (so `$p=5%$` still closes cleanly!).
    fn find_closing_single_dollar(&self, from: usize) -> Option<usize> {
        if let Some(pos) = scan_single_dollar_end(self.source, from, true) {
            return Some(pos);
        }
        scan_single_dollar_end(self.source, from, false)
    }

    fn parse_inline_paren(&mut self, _depth: usize) -> CstNode {
        let Some(open_tok) = self.lexer.next_token() else {
            return CstNode {
                range: self.lexer.pos()..self.lexer.pos(),
                kind: CstNodeKind::Token(TokenKind::MathParenOpen),
            };
        };
        let open = open_tok.range;
        let Some(close_start) = find_math_seq_end(self.source, open.end, b"\\)", true)
            .or_else(|| find_math_seq_end(self.source, open.end, b"\\)", false))
        else {
            return CstNode {
                range: open,
                kind: CstNodeKind::Token(TokenKind::MathParenOpen),
            };
        };
        let children = tokenize_math_body(self.source, open.end, close_start, false);
        self.lexer.set_pos(close_start);
        let close = self.lexer.next_token().map(|t| t.range);
        let end = close
            .as_ref()
            .map(|r| r.end)
            .or_else(|| children.last().map(|n| n.range.end))
            .unwrap_or(open.end);
        CstNode {
            range: open.start..end,
            kind: CstNodeKind::InlineMath {
                delim: MathDelim::Paren,
                open,
                children,
                close,
            },
        }
    }

    fn parse_display_double_dollar(&mut self, _depth: usize) -> CstNode {
        let Some(open_tok) = self.lexer.next_token() else {
            return CstNode {
                range: self.lexer.pos()..self.lexer.pos(),
                kind: CstNodeKind::Token(TokenKind::DoubleDollar),
            };
        };
        let open = open_tok.range;
        if open.end < self.no_close_double_dollar_until {
            return CstNode {
                range: open,
                kind: CstNodeKind::Token(TokenKind::DoubleDollar),
            };
        }
        let Some(close_start) = find_display_math_end(self.source, open.end, b"$$") else {
            self.no_close_double_dollar_until = paragraph_end(self.source, open.end);
            return CstNode {
                range: open,
                kind: CstNodeKind::Token(TokenKind::DoubleDollar),
            };
        };
        let children = tokenize_math_body(self.source, open.end, close_start, false);
        self.lexer.set_pos(close_start);
        let close = self.lexer.next_token().map(|t| t.range);
        let end = close
            .as_ref()
            .map(|r| r.end)
            .or_else(|| children.last().map(|n| n.range.end))
            .unwrap_or(open.end);
        CstNode {
            range: open.start..end,
            kind: CstNodeKind::DisplayMath {
                delim: MathDelim::DoubleDollar,
                open,
                children,
                close,
            },
        }
    }

    fn parse_display_bracket(&mut self, _depth: usize) -> CstNode {
        let Some(open_tok) = self.lexer.next_token() else {
            return CstNode {
                range: self.lexer.pos()..self.lexer.pos(),
                kind: CstNodeKind::Token(TokenKind::MathBracketOpen),
            };
        };
        let open = open_tok.range;
        if open.end < self.no_close_math_bracket_until {
            return CstNode {
                range: open,
                kind: CstNodeKind::Token(TokenKind::MathBracketOpen),
            };
        }
        let Some(close_start) = find_display_math_end(self.source, open.end, b"\\]") else {
            self.no_close_math_bracket_until = paragraph_end(self.source, open.end);
            return CstNode {
                range: open,
                kind: CstNodeKind::Token(TokenKind::MathBracketOpen),
            };
        };
        let children = tokenize_math_body(self.source, open.end, close_start, false);
        self.lexer.set_pos(close_start);
        let close = self.lexer.next_token().map(|t| t.range);
        let end = close
            .as_ref()
            .map(|r| r.end)
            .or_else(|| children.last().map(|n| n.range.end))
            .unwrap_or(open.end);
        CstNode {
            range: open.start..end,
            kind: CstNodeKind::DisplayMath {
                delim: MathDelim::Bracket,
                open,
                children,
                close,
            },
        }
    }

    // ── TeX Box Primitives (`\vbox`, `\hbox`, `\vtop`) ─────────────────

    /// Parse `\vbox [to|spread <dimen>] { <body> }` (same-line header up to `{`).
    fn try_parse_tex_box(&mut self, first_tok: Token, name: &str, depth: usize) -> Option<CstNode> {
        let saved = self.lexer.pos();
        let cmd_start = first_tok.range.start;
        let cmd_range = first_tok.range.clone();
        let mut children = vec![CstNode::token(first_tok)];

        // Scan same-line box spec (`to \titlebox`, `spread 2pt`, whitespace) up to `{`.
        let mut found_brace = false;
        while let Some(t) = self.lexer.peek() {
            match t.kind {
                TokenKind::LBrace => {
                    found_brace = true;
                    break;
                }
                TokenKind::Newline | TokenKind::RBrace | TokenKind::Comment => break,
                _ => {
                    if let Some(tok) = self.lexer.next_token() {
                        children.push(CstNode::token(tok));
                    }
                }
            }
        }
        if !found_brace {
            self.lexer.set_pos(saved);
            return None;
        }
        let grp = self.parse_group(depth + 1);
        if !matches!(grp.kind, CstNodeKind::Group { close: Some(_), .. }) {
            self.lexer.set_pos(saved);
            return None;
        }
        let inner_range = group_inner_range(&grp);
        let range = grp.range.clone();
        let child_index = children.len();
        children.push(grp);
        let end = range.end;
        Some(CstNode {
            range: cmd_start..end,
            kind: CstNodeKind::Command {
                name: name.to_owned(),
                cmd_range,
                starred: false,
                children,
                args: vec![CommandArg {
                    kind: ArgKind::Required,
                    range,
                    inner_range,
                    child_index,
                }],
            },
        })
    }

    // ── Macro definitions ──────────────────────────────────────────────

    fn try_parse_prefixed_tex_def(&mut self, first_tok: Token) -> Option<CstNode> {
        let saved = self.lexer.pos();
        let mut prefix = vec![CstNode::token(first_tok)];

        loop {
            while let Some(t) = self.lexer.peek() {
                if t.kind == TokenKind::Whitespace {
                    if let Some(ws) = self.lexer.next_token() {
                        prefix.push(CstNode::token(ws));
                    }
                } else {
                    break;
                }
            }
            let next = self.lexer.peek()?;
            if next.kind != TokenKind::ControlWord {
                self.lexer.set_pos(saved);
                return None;
            }
            let word = &self.source[next.range.start + 1..next.range.end];
            if matches!(
                word,
                "expandafter" | "long" | "global" | "protected" | "outer"
            ) {
                if let Some(t) = self.lexer.next_token() {
                    prefix.push(CstNode::token(t));
                }
                continue;
            }
            if matches!(
                word,
                "def"
                    | "gdef"
                    | "edef"
                    | "xdef"
                    | "let"
                    | "newcommand"
                    | "renewcommand"
                    | "providecommand"
                    | "DeclareRobustCommand"
            ) {
                if let Some(t) = self.lexer.next_token() {
                    prefix.push(CstNode::token(t));
                }
                if let Some(node) = self.try_parse_macro_def(prefix, word) {
                    return Some(node);
                }
            }
            self.lexer.set_pos(saved);
            return None;
        }
    }

    fn try_parse_macro_def(&mut self, children: Vec<CstNode>, cmd: &str) -> Option<CstNode> {
        let saved = self.lexer.pos();
        let res = self.try_parse_macro_def_inner(children, cmd);
        if res.is_none() {
            self.lexer.set_pos(saved);
        }
        res
    }

    fn try_parse_macro_def_inner(&mut self, mut children: Vec<CstNode>, cmd: &str) -> Option<CstNode> {
        let saved = self.lexer.pos();
        let start = children.first()?.range.start;

        match cmd {
            "newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand" => {
                let def_kind = match cmd {
                    "newcommand" => MacroDefKind::NewCommand,
                    "renewcommand" => MacroDefKind::RenewCommand,
                    "providecommand" => MacroDefKind::ProvideCommand,
                    _ => MacroDefKind::DeclareRobustCommand,
                };
                self.consume_optional_star(&mut children);
                self.consume_ws_and_comments(&mut children, true);
                let defined_name = self.consume_macro_target(&mut children)?;
                let mut arg_count = None;
                let mut has_optional_default = false;

                // Optional `[nargs]`
                if let Some(brk_inner) = self.try_consume_def_bracket(&mut children) {
                    if let Ok(n) = brk_inner.trim().parse::<usize>() {
                        arg_count = Some(n);
                    }
                    // Optional `[default]`
                    if self.try_consume_def_bracket(&mut children).is_some() {
                        has_optional_default = true;
                    }
                }
                let body_range = self.try_consume_def_braced_body(&mut children)?;
                let end = children.last().map_or(start, |n| n.range.end);
                Some(CstNode {
                    range: start..end,
                    kind: CstNodeKind::MacroDef {
                        def_kind,
                        defined_name: Some(defined_name),
                        arg_count,
                        has_optional_default,
                        body_range: Some(body_range),
                        end_body_range: None,
                        children,
                    },
                })
            }
            "NewDocumentCommand"
            | "RenewDocumentCommand"
            | "ProvideDocumentCommand"
            | "DeclareDocumentCommand" => {
                self.consume_ws_and_comments(&mut children, true);
                let defined_name = self.consume_macro_target(&mut children)?;
                let argspec = self.try_consume_def_braced_body(&mut children)?;
                let spec_str = &self.source[argspec];
                let arg_count = count_xparse_args(spec_str);
                let has_optional_default = spec_str.contains(['O', 'o', 'd', 'D']);
                let body_range = self.try_consume_def_braced_body(&mut children)?;
                let end = children.last().map_or(start, |n| n.range.end);
                Some(CstNode {
                    range: start..end,
                    kind: CstNodeKind::MacroDef {
                        def_kind: MacroDefKind::NewDocumentCommand,
                        defined_name: Some(defined_name),
                        arg_count: Some(arg_count),
                        has_optional_default,
                        body_range: Some(body_range),
                        end_body_range: None,
                        children,
                    },
                })
            }
            "def" | "gdef" | "edef" | "xdef" => {
                self.consume_ws_only_into(&mut children);
                let defined_name = self.consume_def_or_csname_target(&mut children)?;
                // Parameter text up to `{` on the same line (not crossing newline or `}`).
                let param_start = self.lexer.pos();
                let mut found_brace = false;
                while let Some(t) = self.lexer.peek() {
                    match t.kind {
                        TokenKind::LBrace => {
                            found_brace = true;
                            break;
                        }
                        TokenKind::Newline | TokenKind::RBrace => break,
                        _ => {
                            if let Some(tok) = self.lexer.next_token() {
                                children.push(CstNode::token(tok));
                            }
                        }
                    }
                }
                if !found_brace {
                    self.lexer.set_pos(saved);
                    return None;
                }
                let param_text = &self.source[param_start..self.lexer.pos()];
                let arg_count = count_tex_def_params(param_text);
                let body_range = self.try_consume_def_braced_body(&mut children)?;
                let end = children.last().map_or(start, |n| n.range.end);
                Some(CstNode {
                    range: start..end,
                    kind: CstNodeKind::MacroDef {
                        def_kind: MacroDefKind::TexDef,
                        defined_name: Some(defined_name),
                        arg_count: Some(arg_count),
                        has_optional_default: false,
                        body_range: Some(body_range),
                        end_body_range: None,
                        children,
                    },
                })
            }
            "let" => {
                self.consume_ws_only_into(&mut children);
                let _ = self.consume_def_or_csname_target(&mut children)?;
                self.consume_ws_only_into(&mut children);
                // Optional `=` token.
                if let Some(t) = self.lexer.peek()
                    && t.kind == TokenKind::Text
                    && self.source[t.range.start..].starts_with('=')
                {
                    let eq_end = t.range.start + 1;
                    self.lexer.set_pos(eq_end);
                    children.push(CstNode {
                        range: t.range.start..eq_end,
                        kind: CstNodeKind::Token(TokenKind::Text),
                    });
                    self.consume_ws_only_into(&mut children);
                }
                // RHS target: control word, control symbol, `\csname...\endcsname`, or single char.
                let rhs = self.lexer.peek()?;
                match rhs.kind {
                    TokenKind::Newline | TokenKind::Comment => {
                        self.lexer.set_pos(saved);
                        return None;
                    }
                    TokenKind::ControlWord if self.slice(&rhs.range) == "\\csname" => {
                        let _ = self.consume_def_or_csname_target(&mut children)?;
                    }
                    TokenKind::ControlWord | TokenKind::ControlSymbol => {
                        if let Some(t) = self.lexer.next_token() {
                            children.push(CstNode::token(t));
                        }
                    }
                    _ => {
                        let step = self.source[rhs.range.start..]
                            .chars()
                            .next()
                            .map_or(1, char::len_utf8);
                        let char_end = rhs.range.start + step;
                        self.lexer.set_pos(char_end);
                        children.push(CstNode {
                            range: rhs.range.start..char_end,
                            kind: CstNodeKind::Token(rhs.kind),
                        });
                    }
                }
                let end = children.last().map_or(start, |n| n.range.end);
                Some(CstNode {
                    range: start..end,
                    kind: CstNodeKind::MacroDef {
                        def_kind: MacroDefKind::TexDef,
                        defined_name: None,
                        arg_count: None,
                        has_optional_default: false,
                        body_range: None,
                        end_body_range: None,
                        children,
                    },
                })
            }
            "newenvironment"
            | "renewenvironment"
            | "provideenvironment"
            | "NewDocumentEnvironment"
            | "RenewDocumentEnvironment"
            | "ProvideDocumentEnvironment"
            | "NewEnviron"
            | "RenewEnviron" => {
                let is_xparse = cmd.ends_with("DocumentEnvironment");
                let is_environ_pkg = matches!(cmd, "NewEnviron" | "RenewEnviron");
                let def_kind = if cmd.starts_with("renew") || cmd.starts_with("Renew") {
                    MacroDefKind::RenewEnvironment
                } else {
                    MacroDefKind::NewEnvironment
                };
                self.consume_optional_star(&mut children);
                let name_range = self.try_consume_def_braced_body(&mut children)?;
                let env_name = self.source[name_range].trim().to_owned();
                let mut arg_count = None;
                let mut has_optional_default = false;
                if is_xparse {
                    if let Some(spec_range) = self.try_consume_def_braced_body(&mut children) {
                        let spec = &self.source[spec_range];
                        arg_count = Some(count_xparse_args(spec));
                        has_optional_default = spec.contains(['O', 'o', 'd', 'D']);
                    }
                } else if let Some(brk_inner) = self.try_consume_def_bracket(&mut children) {
                    if let Ok(n) = brk_inner.trim().parse::<usize>() {
                        arg_count = Some(n);
                    }
                    if self.try_consume_def_bracket(&mut children).is_some() {
                        has_optional_default = true;
                    }
                }
                let begin_body = self.try_consume_def_braced_body(&mut children)?;
                let end_body = if is_environ_pkg {
                    None
                } else {
                    self.try_consume_def_braced_body(&mut children)
                };
                let end = children.last().map_or(start, |n| n.range.end);
                Some(CstNode {
                    range: start..end,
                    kind: CstNodeKind::MacroDef {
                        def_kind,
                        defined_name: Some(env_name),
                        arg_count,
                        has_optional_default,
                        body_range: Some(begin_body),
                        end_body_range: end_body,
                        children,
                    },
                })
            }
            "newtheorem" | "newsiamthm" | "newsiamremark" | "declaretheorem" => {
                self.consume_optional_star(&mut children);
                // `\declaretheorem[opts]{name}` has an optional bracket before `{name}`.
                if cmd == "declaretheorem" {
                    let _ = self.try_consume_def_bracket(&mut children);
                }
                let name_range = self.try_consume_def_braced_body(&mut children)?;
                let env_name = self.source[name_range].trim().to_owned();
                // Optional `[numbered_like]`, `{Title}`, `[within]`.
                let _ = self.try_consume_def_bracket(&mut children);
                let _ = self.try_consume_def_braced_body(&mut children);
                let _ = self.try_consume_def_bracket(&mut children);
                let end = children.last().map_or(start, |n| n.range.end);
                Some(CstNode {
                    range: start..end,
                    kind: CstNodeKind::MacroDef {
                        def_kind: MacroDefKind::NewTheorem,
                        defined_name: Some(env_name),
                        arg_count: None,
                        has_optional_default: false,
                        body_range: None,
                        end_body_range: None,
                        children,
                    },
                })
            }
            "DeclareMathOperator" => {
                self.consume_optional_star(&mut children);
                self.consume_ws_and_comments(&mut children, true);
                let defined_name = self.consume_macro_target(&mut children)?;
                let body_range = self.try_consume_def_braced_body(&mut children)?;
                let end = children.last().map_or(start, |n| n.range.end);
                Some(CstNode {
                    range: start..end,
                    kind: CstNodeKind::MacroDef {
                        def_kind: MacroDefKind::DeclareMathOperator,
                        defined_name: Some(defined_name),
                        arg_count: Some(0),
                        has_optional_default: false,
                        body_range: Some(body_range),
                        end_body_range: None,
                        children,
                    },
                })
            }
            "patchcmd" | "apptocmd" | "pretocmd" => {
                let expected_braces = if cmd == "patchcmd" { 4 } else { 3 };
                self.consume_ws_and_comments(&mut children, true);
                let _ = self.consume_macro_target(&mut children)?;
                for _ in 0..expected_braces {
                    if self.try_consume_def_braced_body(&mut children).is_none() {
                        break;
                    }
                }
                let end = children.last().map_or(start, |n| n.range.end);
                Some(CstNode {
                    range: start..end,
                    kind: CstNodeKind::MacroDef {
                        def_kind: MacroDefKind::PatchCmd,
                        defined_name: None,
                        arg_count: None,
                        has_optional_default: false,
                        body_range: None,
                        end_body_range: None,
                        children,
                    },
                })
            }
            "newtcolorbox"
            | "renewtcolorbox"
            | "NewTColorBox"
            | "RenewTColorBox"
            | "DeclareTColorBox"
            | "NewTotalTColorBox"
            | "RenewTotalTColorBox"
            | "DeclareTotalTColorBox"
            | "newtcbox"
            | "renewtcbox"
            | "NewTCBox"
            | "newtcblisting"
            | "renewtcblisting"
            | "NewTCBListing"
            | "DeclareTCBListing"
            | "newmdenv"
            | "renewmdenv" => {
                let is_listing = matches!(
                    cmd,
                    "newtcblisting" | "renewtcblisting" | "NewTCBListing" | "DeclareTCBListing"
                );
                let is_macro_box = matches!(cmd, "newtcbox" | "renewtcbox" | "NewTCBox");
                self.consume_optional_star(&mut children);
                // Optional leading `[init options]` before `{Name}` (e.g. `[auto counter]`).
                let init_opts = self.try_consume_def_bracket(&mut children).map(str::to_owned);
                let defined_name = if is_macro_box {
                    self.consume_ws_and_comments(&mut children, true);
                    self.consume_macro_target(&mut children)?
                } else {
                    let name_range = self.try_consume_def_braced_body(&mut children)?;
                    self.source[name_range].trim().to_owned()
                };
                // Consume all following `[...]` and `{...}` groups on this definition
                // (arg counts, default values, xparse argspecs, options, end-code).
                let mut body_range: Option<Range<usize>> = None;
                let mut end_body_range: Option<Range<usize>> = None;
                let mut consumed_any_body = false;
                for _ in 0..8 {
                    if self.try_consume_def_bracket(&mut children).is_some() {
                        continue;
                    }
                    if let Some(r) = self.try_consume_def_braced_body(&mut children) {
                        consumed_any_body = true;
                        if body_range.is_none() {
                            body_range = Some(r);
                        } else {
                            end_body_range = Some(r);
                        }
                        continue;
                    }
                    break;
                }
                if !consumed_any_body && init_opts.is_none() {
                    self.lexer.set_pos(saved);
                    return None;
                }
                let def_kind = if is_listing {
                    MacroDefKind::VerbatimEnvDef
                } else if is_macro_box {
                    MacroDefKind::StyleDef
                } else {
                    MacroDefKind::TColorBoxDef
                };
                let end = children.last().map_or(start, |n| n.range.end);
                Some(CstNode {
                    range: start..end,
                    kind: CstNodeKind::MacroDef {
                        def_kind,
                        defined_name: (!is_macro_box).then_some(defined_name),
                        arg_count: None,
                        has_optional_default: false,
                        body_range,
                        end_body_range,
                        children,
                    },
                })
            }
            "lstnewenvironment"
            | "DefineVerbatimEnvironment"
            | "RecustomVerbatimEnvironment" => {
                let name_range = self.try_consume_def_braced_body(&mut children)?;
                let env_name = self.source[name_range].trim().to_owned();
                let mut body_range = None;
                for _ in 0..6 {
                    if self.try_consume_def_bracket(&mut children).is_some() {
                        continue;
                    }
                    if let Some(r) = self.try_consume_def_braced_body(&mut children) {
                        body_range.get_or_insert(r);
                        continue;
                    }
                    break;
                }
                let end = children.last().map_or(start, |n| n.range.end);
                Some(CstNode {
                    range: start..end,
                    kind: CstNodeKind::MacroDef {
                        def_kind: MacroDefKind::VerbatimEnvDef,
                        defined_name: Some(env_name),
                        arg_count: None,
                        has_optional_default: false,
                        body_range,
                        end_body_range: None,
                        children,
                    },
                })
            }
            "tcbset" | "tcbuselibrary" | "mdfdefinestyle" | "lstdefinestyle" | "lstset"
            | "newcolumntype" => {
                let mut consumed_brace = false;
                for _ in 0..6 {
                    if self.try_consume_def_bracket(&mut children).is_some() {
                        continue;
                    }
                    if self.try_consume_def_braced_body(&mut children).is_some() {
                        consumed_brace = true;
                        continue;
                    }
                    break;
                }
                if !consumed_brace {
                    self.lexer.set_pos(saved);
                    return None;
                }
                let end = children.last().map_or(start, |n| n.range.end);
                Some(CstNode {
                    range: start..end,
                    kind: CstNodeKind::MacroDef {
                        def_kind: MacroDefKind::StyleDef,
                        defined_name: None,
                        arg_count: None,
                        has_optional_default: false,
                        body_range: None,
                        end_body_range: None,
                        children,
                    },
                })
            }
            _ => {
                self.lexer.set_pos(saved);
                None
            }
        }
    }

    fn consume_optional_star(&mut self, out: &mut Vec<CstNode>) -> bool {
        if let Some(t) = self.lexer.peek()
            && t.kind == TokenKind::Text
            && self.source[t.range.start..].starts_with('*')
        {
            let star_end = t.range.start + 1;
            self.lexer.set_pos(star_end);
            out.push(CstNode {
                range: t.range.start..star_end,
                kind: CstNodeKind::Token(TokenKind::Text),
            });
            return true;
        }
        false
    }

    fn consume_ws_only_into(&mut self, out: &mut Vec<CstNode>) {
        while let Some(t) = self.lexer.peek() {
            if t.kind == TokenKind::Whitespace {
                if let Some(ws) = self.lexer.next_token() {
                    out.push(CstNode::token(ws));
                }
            } else {
                break;
            }
        }
    }

    /// Consume horizontal whitespace, `%` comments, and (if `allow_single_newline`)
    /// at most one newline (NEVER across a blank line).
    fn consume_ws_and_comments(&mut self, out: &mut Vec<CstNode>, allow_single_newline: bool) {
        let mut saw_newline = false;
        while let Some(t) = self.lexer.peek() {
            match t.kind {
                TokenKind::Whitespace | TokenKind::Comment => {
                    if let Some(tok) = self.lexer.next_token() {
                        out.push(CstNode::token(tok));
                    }
                }
                TokenKind::Newline if allow_single_newline && !saw_newline => {
                    if let Some(tok) = self.lexer.next_token() {
                        out.push(CstNode::token(tok));
                    }
                    saw_newline = true;
                }
                _ => break,
            }
        }
    }

    /// Consume either a bare `\cmd` or `\csname ... \endcsname` target for `\def`/`\gdef`/`\let`.
    fn consume_def_or_csname_target(&mut self, out: &mut Vec<CstNode>) -> Option<String> {
        let tok = self.lexer.peek()?;
        if tok.kind == TokenKind::ControlWord {
            let word = &self.source[tok.range.start + 1..tok.range.end];
            if word == "csname" {
                let cs_tok = self.lexer.next_token()?;
                let name_start = cs_tok.range.end;
                out.push(CstNode::token(cs_tok));
                while let Some(t) = self.lexer.peek() {
                    if t.kind == TokenKind::Newline {
                        return None;
                    }
                    if t.kind == TokenKind::ControlWord && self.slice(&t.range) == "\\endcsname" {
                        let end_tok = self.lexer.next_token()?;
                        let name = self.source[name_start..end_tok.range.start]
                            .trim()
                            .to_owned();
                        out.push(CstNode::token(end_tok));
                        return Some(name);
                    }
                    if let Some(tok) = self.lexer.next_token() {
                        out.push(CstNode::token(tok));
                    }
                }
                return None;
            }
            let t = self.lexer.next_token()?;
            let name = self.source[t.range.start + 1..t.range.end].to_owned();
            out.push(CstNode::token(t));
            return Some(name);
        }
        if tok.kind == TokenKind::ControlSymbol {
            let t = self.lexer.next_token()?;
            let name = self.source[t.range.start + 1..t.range.end].to_owned();
            out.push(CstNode::token(t));
            return Some(name);
        }
        None
    }

    /// Consume either `{\foo}` or bare `\foo` as a macro definition target.
    fn consume_macro_target(&mut self, out: &mut Vec<CstNode>) -> Option<String> {
        let saved = self.lexer.pos();
        match self.lexer.peek()?.kind {
            TokenKind::ControlWord => {
                let t = self.lexer.next_token()?;
                let name = self.source[t.range.start + 1..t.range.end].to_owned();
                out.push(CstNode::token(t));
                Some(name)
            }
            TokenKind::LBrace => {
                let grp = self.parse_balanced_braced_group();
                let inner = match &grp.kind {
                    CstNodeKind::Group {
                        open,
                        close: Some(c),
                        ..
                    } => self.source[open.end..c.start].trim(),
                    _ => {
                        self.lexer.set_pos(saved);
                        return None;
                    }
                };
                let name = inner.strip_prefix('\\').unwrap_or(inner).trim().to_owned();
                if name.is_empty() {
                    self.lexer.set_pos(saved);
                    return None;
                }
                out.push(grp);
                Some(name)
            }
            _ => None,
        }
    }

    fn try_consume_def_bracket(&mut self, out: &mut Vec<CstNode>) -> Option<&'a str> {
        let saved = self.lexer.pos();
        let mut gap = Vec::new();
        self.consume_ws_and_comments(&mut gap, false);
        if self.lexer.peek().is_none_or(|t| t.kind != TokenKind::LBracket) {
            self.lexer.set_pos(saved);
            return None;
        }
        let open = self.lexer.next_token()?;
        let mut inner = Vec::new();
        let mut depth = 1usize;
        let mut brace_depth = 0usize;
        let mut close_tok = None;
        while let Some(tok) = self.lexer.next_token() {
            match tok.kind {
                TokenKind::LBrace => {
                    brace_depth += 1;
                    inner.push(CstNode::token(tok));
                }
                TokenKind::RBrace => {
                    brace_depth = brace_depth.saturating_sub(1);
                    inner.push(CstNode::token(tok));
                }
                TokenKind::LBracket if brace_depth == 0 => {
                    depth += 1;
                    inner.push(CstNode::token(tok));
                }
                TokenKind::RBracket if brace_depth == 0 => {
                    depth -= 1;
                    if depth == 0 {
                        close_tok = Some(tok);
                        break;
                    }
                    inner.push(CstNode::token(tok));
                }
                TokenKind::Newline if self.is_current_line_blank() => {
                    self.lexer.set_pos(saved);
                    return None;
                }
                _ => inner.push(CstNode::token(tok)),
            }
        }
        let close = match close_tok {
            Some(c) => c,
            None => {
                self.lexer.set_pos(saved);
                return None;
            }
        };
        let inner_str = &self.source[open.range.end..close.range.start];
        out.extend(gap);
        out.push(CstNode {
            range: open.range.start..close.range.end,
            kind: CstNodeKind::BracketGroup {
                open: open.range,
                children: inner,
                close: Some(close.range),
            },
        });
        Some(inner_str)
    }

    fn try_consume_def_braced_body(&mut self, out: &mut Vec<CstNode>) -> Option<Range<usize>> {
        let saved = self.lexer.pos();
        let mut gap = Vec::new();
        self.consume_ws_and_comments(&mut gap, true);
        if self.lexer.peek().is_none_or(|t| t.kind != TokenKind::LBrace) {
            self.lexer.set_pos(saved);
            return None;
        }
        let grp = self.parse_balanced_braced_group();
        let inner = match &grp.kind {
            CstNodeKind::Group { open, close, .. } => {
                let end = close.as_ref().map_or(grp.range.end, |c| c.start);
                open.end..end
            }
            _ => {
                self.lexer.set_pos(saved);
                return None;
            }
        };
        out.extend(gap);
        out.push(grp);
        Some(inner)
    }

    /// Parse `{ ... }` tracking ONLY balanced `{`/`}` (respecting `%` comments,
    /// `\{`, `\}`, `\verb|...|`), WITHOUT entering `\begin{env}` scopes.
    /// Used for macro definitions and environment header arguments so
    /// `\newcommand{\beq}{\begin{equation}}` never swallows the rest of the file.
    fn parse_balanced_braced_group(&mut self) -> CstNode {
        self.parse_balanced_braced_group_inner(true)
    }

    fn parse_balanced_braced_group_no_blank(&mut self) -> CstNode {
        self.parse_balanced_braced_group_inner(false)
    }

    fn parse_balanced_braced_group_inner(&mut self, allow_blank: bool) -> CstNode {
        let Some(open_tok) = self.lexer.next_token() else {
            return CstNode {
                range: self.lexer.pos()..self.lexer.pos(),
                kind: CstNodeKind::Token(TokenKind::LBrace),
            };
        };
        let open = open_tok.range;
        if self.is_known_unmatched_lbrace(open.start) {
            return CstNode {
                range: open,
                kind: CstNodeKind::Token(TokenKind::LBrace),
            };
        }
        let mut children = Vec::new();
        let mut depth = 1usize;
        let mut close = None;

        while let Some(tok) = self.lexer.next_token() {
            match tok.kind {
                TokenKind::LBrace => {
                    depth += 1;
                    children.push(CstNode::token(tok));
                }
                TokenKind::RBrace => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(tok.range);
                        break;
                    }
                    children.push(CstNode::token(tok));
                }
                TokenKind::Newline if !allow_blank && self.is_current_line_blank() => {
                    break;
                }
                _ => children.push(CstNode::token(tok)),
            }
        }

        if close.is_none() {
            self.record_unmatched_lbrace(open.start);
            self.lexer.set_pos(open.end);
            return CstNode {
                range: open,
                kind: CstNodeKind::Token(TokenKind::LBrace),
            };
        }

        let end = close
            .as_ref()
            .map(|r| r.end)
            .or_else(|| children.last().map(|n| n.range.end))
            .unwrap_or(open.end);
        CstNode {
            range: open.start..end,
            kind: CstNodeKind::Group {
                open,
                children,
                close,
            },
        }
    }

    /// Parse `{url}` for `\url`, `\nolinkurl`, and the first argument of `\href`:
    /// `%` is a literal URL percent-encoding character (e.g. `%20`), NOT a TeX
    /// comment! Still balances nested `{...}` and backslash escapes, and stops
    /// safely before a blank line if unclosed.
    fn parse_url_braced_group(&mut self) -> CstNode {
        let Some(open_tok) = self.lexer.next_token() else {
            return CstNode {
                range: self.lexer.pos()..self.lexer.pos(),
                kind: CstNodeKind::Token(TokenKind::LBrace),
            };
        };
        let open = open_tok.range;
        let b = self.source.as_bytes();
        let len = b.len();
        let mut k = open.end;
        let mut depth = 1usize;
        let mut close_pos = None;

        while k < len {
            match b[k] {
                b'\\' => {
                    let step = self.source[k + 1..]
                        .chars()
                        .next()
                        .map_or(0, char::len_utf8);
                    k += 1 + step;
                }
                b'{' => {
                    depth += 1;
                    k += 1;
                }
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        close_pos = Some(k);
                        break;
                    }
                    k += 1;
                }
                b'\n' if blank_line_after_newline(b, k) => break,
                _ => k += 1,
            }
        }

        let mut children = Vec::new();
        let body_end = close_pos.unwrap_or(k);
        if body_end > open.end {
            children.push(CstNode {
                range: open.end..body_end,
                kind: CstNodeKind::Token(TokenKind::Raw),
            });
        }
        let close = close_pos.map(|c| c..(c + 1));
        let end = close.as_ref().map_or(body_end, |r| r.end);
        self.lexer.set_pos(end);
        CstNode {
            range: open.start..end,
            kind: CstNodeKind::Group {
                open,
                children,
                close,
            },
        }
    }

    // ── General Command + Argument Parsing ─────────────────────────────

    fn parse_command(&mut self, cmd_tok: Token, name: &str, depth: usize) -> CstNode {
        let cmd_start = cmd_tok.range.start;
        let mut children = vec![CstNode::token(cmd_tok.clone())];
        let mut args = Vec::new();

        // Zero-arg declarations never consume following `[...]` or `{...}`!
        if is_zero_arg_declaration(name) {
            return CstNode {
                range: cmd_tok.range.clone(),
                kind: CstNodeKind::Command {
                    name: name.to_owned(),
                    cmd_range: cmd_tok.range,
                    starred: false,
                    children,
                    args,
                },
            };
        }

        let starred = self.consume_optional_star(&mut children);
        let cmd_range = cmd_start..children.last().map_or(cmd_tok.range.end, |n| n.range.end);

        if let Some(sig) = known_command_sig(name) {
            self.parse_known_sig_args(sig, &mut children, &mut args, depth);
        } else {
            self.parse_unknown_cmd_args(&mut children, &mut args, depth);
        }

        let end = children.last().map_or(cmd_range.end, |n| n.range.end);
        CstNode {
            range: cmd_start..end,
            kind: CstNodeKind::Command {
                name: name.to_owned(),
                cmd_range,
                starred,
                children,
                args,
            },
        }
    }

    fn parse_known_sig_args(
        &mut self,
        sig: &[ArgSlot],
        children: &mut Vec<CstNode>,
        args: &mut Vec<CommandArg>,
        depth: usize,
    ) {
        for &slot in sig {
            match slot {
                ArgSlot::Opt | ArgSlot::OptAllowBlank => {
                    let saved = self.lexer.pos();
                    let mut gap = Vec::new();
                    self.consume_ws_only_into(&mut gap);
                    let allow_blank = slot == ArgSlot::OptAllowBlank;
                    if self.lexer.peek().is_some_and(|t| t.kind == TokenKind::LBracket)
                        && let Some(brk) = self.try_parse_bracket_group_inner(depth + 1, allow_blank)
                    {
                        let inner_range = bracket_inner_range(&brk);
                        let range = brk.range.clone();
                        children.extend(gap);
                        let child_index = children.len();
                        children.push(brk);
                        args.push(CommandArg {
                            kind: ArgKind::Optional,
                            range,
                            inner_range,
                            child_index,
                        });
                        continue;
                    }
                    self.lexer.set_pos(saved);
                }
                ArgSlot::Req | ArgSlot::ReqNoBlank | ArgSlot::ReqRaw | ArgSlot::ReqRawNoBlank | ArgSlot::ReqUrl => {
                    let saved = self.lexer.pos();
                    let mut gap = Vec::new();
                    self.consume_ws_and_comments(&mut gap, true);
                    if self.lexer.peek().is_some_and(|t| t.kind == TokenKind::LBrace) {
                        let grp = match slot {
                            ArgSlot::ReqUrl => self.parse_url_braced_group(),
                            ArgSlot::ReqRaw => self.parse_balanced_braced_group(),
                            ArgSlot::ReqRawNoBlank => self.parse_balanced_braced_group_no_blank(),
                            ArgSlot::ReqNoBlank => self.parse_group_no_blank(depth + 1),
                            ArgSlot::Req => self.parse_group(depth + 1),
                            ArgSlot::Opt | ArgSlot::OptAllowBlank => unreachable!(),
                        };
                        if !matches!(grp.kind, CstNodeKind::Group { close: Some(_), .. }) {
                            self.lexer.set_pos(saved);
                            break;
                        }
                        let inner_range = group_inner_range(&grp);
                        let range = grp.range.clone();
                        children.extend(gap);
                        let child_index = children.len();
                        children.push(grp);
                        args.push(CommandArg {
                            kind: ArgKind::Required,
                            range,
                            inner_range,
                            child_index,
                        });
                    } else {
                        self.lexer.set_pos(saved);
                        break;
                    }
                }
            }
        }
    }

    /// For unknown commands (e.g. `\revised{...}`, `\todo[a]{b}`, `\mycmd{x}{y}`):
    /// attach immediately following `[...]` and `{...}` arguments separated only
    /// by horizontal whitespace or `%\n` continuation (NEVER across a plain newline!).
    fn parse_unknown_cmd_args(
        &mut self,
        children: &mut Vec<CstNode>,
        args: &mut Vec<CommandArg>,
        depth: usize,
    ) {
        let mut count = 0usize;
        while count < 9 {
            let saved = self.lexer.pos();
            let mut gap = Vec::new();
            let mut had_ws = false;
            // Allow horizontal whitespace, or `% comment` + single `\n` + ws (TeX continuation).
            loop {
                match self.lexer.peek() {
                    Some(t) if t.kind == TokenKind::Whitespace => {
                        had_ws = true;
                        if let Some(ws) = self.lexer.next_token() {
                            gap.push(CstNode::token(ws));
                        }
                    }
                    Some(t) if t.kind == TokenKind::Comment => {
                        let comment_saved = self.lexer.pos();
                        if let Some(c) = self.lexer.next_token() {
                            gap.push(CstNode::token(c));
                        }
                        if self.lexer.peek().is_some_and(|n| n.kind == TokenKind::Newline) {
                            if let Some(nl) = self.lexer.next_token() {
                                gap.push(CstNode::token(nl));
                            }
                            while let Some(w) = self.lexer.peek() {
                                if w.kind == TokenKind::Whitespace {
                                    if let Some(ws) = self.lexer.next_token() {
                                        gap.push(CstNode::token(ws));
                                    }
                                } else {
                                    break;
                                }
                            }
                            continue;
                        }
                        self.lexer.set_pos(comment_saved);
                        break;
                    }
                    _ => break,
                }
            }

            match self.lexer.peek() {
                Some(t) if t.kind == TokenKind::LBrace => {
                    let grp = self.parse_group(depth + 1);
                    if !matches!(grp.kind, CstNodeKind::Group { close: Some(_), .. }) {
                        self.lexer.set_pos(saved);
                        break;
                    }
                    let inner_range = group_inner_range(&grp);
                    let range = grp.range.clone();
                    children.extend(gap);
                    let child_index = children.len();
                    children.push(grp);
                    args.push(CommandArg {
                        kind: ArgKind::Required,
                        range,
                        inner_range,
                        child_index,
                    });
                    count += 1;
                }
                Some(t) if t.kind == TokenKind::LBracket => {
                    // Only attach `[...]` to an unknown command if there was no
                    // space before `[` OR it is followed by `{` (avoids stealing
                    // prose brackets like `\LaTeX [2024]`).
                    if let Some(brk) = self.try_parse_bracket_group(depth + 1) {
                        let followed_by_brace = {
                            let mut clone = self.lexer.clone();
                            skip_ws_only(&mut clone);
                            clone.peek().is_some_and(|n| n.kind == TokenKind::LBrace)
                        };
                        if !had_ws || followed_by_brace {
                            let inner_range = bracket_inner_range(&brk);
                            let range = brk.range.clone();
                            children.extend(gap);
                            let child_index = children.len();
                            children.push(brk);
                            args.push(CommandArg {
                                kind: ArgKind::Optional,
                                range,
                                inner_range,
                                child_index,
                            });
                            count += 1;
                            continue;
                        }
                    }
                    self.lexer.set_pos(saved);
                    break;
                }
                _ => {
                    self.lexer.set_pos(saved);
                    break;
                }
            }
        }
    }

    fn try_parse_bracket_group(&mut self, depth: usize) -> Option<CstNode> {
        self.try_parse_bracket_group_inner(depth, false)
    }

    /// Try to parse `[ ... ]` with nested `{...}` and `[...]` balanced.
    /// Returns `None` and rewinds on failure.
    fn try_parse_bracket_group_inner(
        &mut self,
        depth: usize,
        allow_blank: bool,
    ) -> Option<CstNode> {
        if !allow_blank {
            return self.read_bracket_group(depth, false);
        }
        let open = self.lexer.pos();
        if self.unclosed_brackets.contains(&open) {
            return None;
        }
        let group = self.read_bracket_group(depth, true);
        if group.is_none() {
            self.unclosed_brackets.insert(open);
        }
        group
    }

    fn read_bracket_group(&mut self, depth: usize, allow_blank: bool) -> Option<CstNode> {
        let saved = self.lexer.pos();
        let open_tok = self.lexer.next_token()?;
        if open_tok.kind != TokenKind::LBracket {
            self.lexer.set_pos(saved);
            return None;
        }
        let open = open_tok.range;
        let mut children = Vec::new();
        let mut bracket_depth = 1usize;

        while let Some(tok) = self.lexer.peek() {
            match tok.kind {
                TokenKind::RBrace => {
                    self.lexer.set_pos(saved);
                    return None;
                }
                TokenKind::Newline if !allow_blank && self.is_blank_line_ahead() => {
                    self.lexer.set_pos(saved);
                    return None;
                }
                TokenKind::LBrace if depth < MAX_DEPTH => {
                    let grp = self.parse_group(depth + 1);
                    // Unclosed `{` inside `[...]` means bracket is malformed.
                    if matches!(grp.kind, CstNodeKind::Group { close: None, .. }) {
                        self.lexer.set_pos(saved);
                        return None;
                    }
                    children.push(grp);
                }
                TokenKind::LBracket => {
                    bracket_depth += 1;
                    if let Some(t) = self.lexer.next_token() {
                        children.push(CstNode::token(t));
                    }
                }
                TokenKind::RBracket => {
                    bracket_depth -= 1;
                    let close_tok = self.lexer.next_token()?;
                    if bracket_depth == 0 {
                        return Some(CstNode {
                            range: open.start..close_tok.range.end,
                            kind: CstNodeKind::BracketGroup {
                                open,
                                children,
                                close: Some(close_tok.range),
                            },
                        });
                    }
                    children.push(CstNode::token(close_tok));
                }
                _ => {
                    if allow_blank && depth < MAX_DEPTH {
                        if let Some(node) = self.parse_one(depth + 1) {
                            children.push(node);
                        }
                    } else if let Some(t) = self.lexer.next_token() {
                        children.push(CstNode::token(t));
                    }
                }
            }
        }

        self.lexer.set_pos(saved);
        None
    }

    /// True when the lexer is positioned ON a `Newline` that is followed by a blank line.
    fn is_blank_line_ahead(&self) -> bool {
        let mut clone = self.lexer.clone();
        // Skip the current newline if positioned on it.
        if clone.peek().is_some_and(|t| t.kind == TokenKind::Newline) {
            let _ = clone.next_token();
        }
        Self::lexer_at_blank_line(&mut clone)
    }

    /// True when the lexer has ALREADY consumed a `Newline` and the line
    /// starting at `self.lexer.pos()` is blank.
    fn is_current_line_blank(&self) -> bool {
        let mut clone = self.lexer.clone();
        Self::lexer_at_blank_line(&mut clone)
    }

    fn lexer_at_blank_line(lex: &mut Lexer<'_>) -> bool {
        while let Some(t) = lex.peek() {
            match t.kind {
                TokenKind::Whitespace => {
                    let _ = lex.next_token();
                }
                TokenKind::Newline => return true,
                _ => return false,
            }
        }
        false
    }
}

// ── Static Tables & Low-Level Scanning Helpers ─────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArgSlot {
    Opt,
    /// Optional `[...]` that may contain blank lines and nested blocks (e.g. `\twocolumn[...]`).
    OptAllowBlank,
    Req,
    /// Required arg for non-`\long` commands (`\section`, `\paragraph`, `\title`, ...) that cannot cross blank lines.
    ReqNoBlank,
    /// Required arg parsed with balanced braces only (no env scoping), e.g., labels/keys/affiliation blocks.
    ReqRaw,
    /// Required single-paragraph raw arg (`\cite`, `\ref`, `\label`, ...) that cannot cross blank lines.
    ReqRawNoBlank,
    /// Required URL arg (`\url`, `\nolinkurl`, `\href` 1st arg) where `%` is literal, not a comment.
    ReqUrl,
}

fn known_command_sig(name: &str) -> Option<&'static [ArgSlot]> {
    use ArgSlot::{Opt, OptAllowBlank, Req, ReqNoBlank, ReqRaw, ReqRawNoBlank, ReqUrl};
    const ONE_OPT: &[ArgSlot] = &[Opt];
    const ONE_OPT_BLANK: &[ArgSlot] = &[OptAllowBlank];
    const ONE_REQ: &[ArgSlot] = &[Req];
    const ONE_RAW: &[ArgSlot] = &[ReqRaw];
    const ONE_RAW_NB: &[ArgSlot] = &[ReqRawNoBlank];
    const ONE_URL: &[ArgSlot] = &[ReqUrl];
    const TWO_RAW: &[ArgSlot] = &[ReqRaw, ReqRaw];
    const TWO_RAW_NB: &[ArgSlot] = &[ReqRawNoBlank, ReqRawNoBlank];
    const THREE_RAW: &[ArgSlot] = &[ReqRaw, ReqRaw, ReqRaw];
    const FOUR_RAW: &[ArgSlot] = &[ReqRaw, ReqRaw, ReqRaw, ReqRaw];
    const OPT_REQ: &[ArgSlot] = &[Opt, Req];
    const OPT_REQ_NB: &[ArgSlot] = &[Opt, ReqNoBlank];
    const OPT_RAW: &[ArgSlot] = &[Opt, ReqRaw];
    const OPT_REQ_OPT: &[ArgSlot] = &[Opt, Req, Opt];
    const OPT_RAW_OPT: &[ArgSlot] = &[Opt, ReqRaw, Opt];
    const CITE_SIG: &[ArgSlot] = &[Opt, Opt, ReqRawNoBlank];
    const CAPTIONOF_SIG: &[ArgSlot] = &[ReqRawNoBlank, Opt, Req];
    const HREF_SIG: &[ArgSlot] = &[Opt, ReqUrl, Req];
    const TEXTCOLOR_SIG: &[ArgSlot] = &[Opt, ReqRawNoBlank, Req];
    const FCOLORBOX_SIG: &[ArgSlot] = &[Opt, Opt, ReqRawNoBlank, ReqRawNoBlank, Req];
    const COLORBOX_SIG: &[ArgSlot] = &[Opt, ReqRawNoBlank, Req];
    const RESIZEBOX_SIG: &[ArgSlot] = &[ReqRawNoBlank, ReqRawNoBlank, Req];
    const SCALEBOX_SIG: &[ArgSlot] = &[ReqRawNoBlank, Opt, Req];
    const ROTATEBOX_SIG: &[ArgSlot] = &[Opt, ReqRawNoBlank, Req];
    const RAISEBOX_SIG: &[ArgSlot] = &[ReqRawNoBlank, Opt, Opt, Req];
    const ADJUSTBOX_SIG: &[ArgSlot] = &[ReqRawNoBlank, Req];
    const PARBOX_SIG: &[ArgSlot] = &[Opt, Opt, Opt, ReqRawNoBlank, Req];
    const MAKEBOX_SIG: &[ArgSlot] = &[Opt, Opt, Req];
    const SBOX_SIG: &[ArgSlot] = &[ReqRawNoBlank, Opt, Opt, Req];
    const TEXORPDF_SIG: &[ArgSlot] = &[Req, ReqRaw];

    match name {
        "item" | "cormark" | "fnmark" | "tnotemark" => Some(ONE_OPT),
        "twocolumn" => Some(ONE_OPT_BLANK),
        "part" | "chapter" | "section" | "subsection" | "subsubsection" | "paragraph"
        | "subparagraph" => Some(OPT_REQ_NB),
        "caption" | "subcaption" | "title" | "subtitle" | "icmltitle" => Some(OPT_REQ),
        "author" => Some(OPT_REQ_OPT),
        "affiliation" | "affil" | "institute" | "address" | "email" | "ead" | "cortext"
        | "fntext" | "tnotetext" | "shortauthors" | "shorttitle" | "date" => Some(OPT_RAW_OPT),
        "captionof" => Some(CAPTIONOF_SIG),
        "cite" | "citep" | "citet" | "citealp" | "citealt" | "citeauthor" | "citeyear"
        | "citeyearpar" | "citenum" | "Cite" | "Citep" | "Citet" | "Citealp" | "Citealt"
        | "Citeauthor" | "parencite" | "Parencite" | "textcite" | "Textcite" | "autocite"
        | "Autocite" | "footcite" | "smartcite" | "supercite" | "nocite" => Some(CITE_SIG),
        "url" | "nolinkurl" => Some(ONE_URL),
        "ref" | "eqref" | "autoref" | "Autoref" | "cref" | "Cref" | "cpageref" | "Cpageref"
        | "pageref" | "nameref" | "vref" | "Vref" | "label" | "end" => Some(ONE_RAW_NB),
        "input" | "include" | "bibliography" | "bibliographystyle" | "graphicspath"
        | "thispagestyle" | "pagestyle" | "cline" | "stepcounter" | "refstepcounter"
        | "vspace" | "hspace" | "linespread" | "setstretch" | "fontfamily" | "fontseries"
        | "fontshape" | "fontencoding" | "usebox" | "newsavebox" | "newlength" | "newcounter"
        | "hypersetup" | "lstset" | "tikzset" | "pgfplotsset" | "geometry" | "bibstyle"
        | "setcitestyle" | "icmltitlerunning" | "icmlkeywords" | "printAffiliationsAndNotice" => {
            Some(ONE_RAW)
        }
        "crefrange" | "Crefrange" | "cpagerefrange" => Some(TWO_RAW_NB),
        "setlength" | "addtolength" | "setcounter" | "addtocounter" | "numberwithin"
        | "counterwithin" | "crefalias" | "fontsize" | "colorlet" | "lstdefinestyle"
        | "BeforeBeginEnvironment" | "AfterEndEnvironment" | "AtBeginEnvironment"
        | "AtEndEnvironment" | "icmlsetsymbol" | "icmlauthor" | "icmlaffiliation"
        | "icmlcorrespondingauthor" => Some(TWO_RAW),
        "definecolor" | "crefname" | "Crefname" => Some(THREE_RAW),
        "usefont" => Some(FOUR_RAW),
        "includegraphics" | "usepackage" | "RequirePackage" | "documentclass" | "captionsetup"
        | "addbibresource" | "color" | "pagecolor" | "printbibliography" | "fancyhead"
        | "fancyfoot" => Some(OPT_RAW),
        "href" => Some(HREF_SIG),
        "textcolor" => Some(TEXTCOLOR_SIG),
        "fcolorbox" => Some(FCOLORBOX_SIG),
        "colorbox" => Some(COLORBOX_SIG),
        "resizebox" => Some(RESIZEBOX_SIG),
        "scalebox" => Some(SCALEBOX_SIG),
        "rotatebox" => Some(ROTATEBOX_SIG),
        "raisebox" => Some(RAISEBOX_SIG),
        "adjustbox" => Some(ADJUSTBOX_SIG),
        "parbox" => Some(PARBOX_SIG),
        "makebox" | "framebox" => Some(MAKEBOX_SIG),
        "sbox" | "savebox" => Some(SBOX_SIG),
        "texorpdfstring" => Some(TEXORPDF_SIG),
        "textbf" | "textit" | "emph" | "textrm" | "textsf" | "texttt" | "textmd" | "textup"
        | "textsl" | "textsc" | "underline" | "uline" | "footnote" | "enquote" | "fbox"
        | "mbox" | "centerline" | "thanks" => Some(ONE_REQ),
        _ => None,
    }
}

/// Declarations that take ZERO arguments in LaTeX (must NEVER steal a following `{...}` or `[...]`).
fn is_zero_arg_declaration(name: &str) -> bool {
    matches!(
        name,
        "maketitle"
            | "maketitlesupplementary"
            | "tableofcontents"
            | "listoffigures"
            | "listoftables"
            | "appendix"
            | "newpage"
            | "clearpage"
            | "cleardoublepage"
            | "centering"
            | "raggedright"
            | "raggedleft"
            | "smallskip"
            | "medskip"
            | "bigskip"
            | "smallbreak"
            | "medbreak"
            | "bigbreak"
            | "goodbreak"
            | "vfill"
            | "hfill"
            | "noindent"
            | "indent"
            | "par"
            | "small"
            | "footnotesize"
            | "scriptsize"
            | "tiny"
            | "normalsize"
            | "large"
            | "Large"
            | "LARGE"
            | "huge"
            | "Huge"
            | "em"
            | "bf"
            | "it"
            | "rm"
            | "sf"
            | "tt"
            | "sc"
            | "sl"
            | "bfseries"
            | "mdseries"
            | "itshape"
            | "upshape"
            | "slshape"
            | "scshape"
            | "rmfamily"
            | "sffamily"
            | "ttfamily"
            | "normalfont"
            | "selectfont"
            | "hline"
            | "toprule"
            | "midrule"
            | "bottomrule"
            | "onecolumn"
            | "frontmatter"
            | "mainmatter"
            | "backmatter"
            | "balance"
            | "nobalance"
            | "FloatBarrier"
            | "endgroup"
            | "allowdisplaybreaks"
            | "displaystyle"
            | "textstyle"
            | "scriptstyle"
            | "scriptscriptstyle"
            | "relax"
            | "protect"
            | "nointerlineskip"
            | "sloppy"
            | "fussy"
            | "flushbottom"
            | "raggedbottom"
            | "phantomsection"
            | "quad"
            | "qquad"
            | "enspace"
            | "thinspace"
            | "ldots"
            | "dots"
            | "cdots"
            | "vdots"
            | "ddots"
            | "fi"
            | "else"
            | "iclrfinalcopy"
            | "cvprfinalcopy"
            | "endinput"
    )
}

/// Environments whose body should be scanned raw until `\end{env}`.
/// Returns `Some(allow_nesting_and_comments)`:
/// - `Some(false)` for verbatim/code/comment/filecontents
/// - `Some(true)` for TikZ/PGF pictures
/// - `None` for normal structured environments
fn raw_env_mode(env: &str) -> Option<bool> {
    let base = env.trim_end_matches('*');
    match base {
        "verbatim" | "Verbatim" | "BVerbatim" | "LVerbatim" | "lstlisting" | "minted"
        | "comment" | "filecontents" | "pycode" | "luacode" => Some(false),
        "tikzpicture" | "pgfpicture" | "pspicture" | "circuitikz" => Some(true),
        _ => None,
    }
}

/// How many required `{...}` header arguments immediately follow `\begin{env}`.
fn env_required_header_args(base_env: &str) -> usize {
    match base_env {
        "minipage" | "tabular" | "array" | "longtable" | "supertabular" | "xtabular"
        | "mpsupertabular" | "mpxtabular" | "blkarray" | "nicematrix" | "NiceTabular"
        | "NiceArray" | "tblr" | "talltblr" | "longtblr" | "tabu" | "longtabu"
        | "thebibliography" | "subfigure" | "subtable" | "multicols" | "alignat" | "xalignat"
        | "xxalignat" | "alignedat" | "paracol" | "lrbox" | "varwidth" | "Sbox" | "fminipage"
        | "column" | "block" | "exampleblock" | "alertblock" | "spacing" => 1,
        "tabularx" | "tabulary" | "NiceTabularX" | "wrapfigure" | "wraptable" | "list"
        | "empheq" | "adjustwidth" | "changemargin" => 2,
        _ => 0,
    }
}

/// Single-pass O(N) scan returning byte offsets of all unmatched `{` tokens,
/// honoring comments, escapes, `\verb|...|`, URL `%` arguments, and raw
/// verbatim/code/comment/TikZ environments.
fn compute_unmatched_lbraces(source: &str) -> HashSet<usize> {
    let mut lex = Lexer::new(source);
    let mut stack: Vec<usize> = Vec::new();
    while let Some(tok) = lex.next_token() {
        match tok.kind {
            TokenKind::LBrace => stack.push(tok.range.start),
            TokenKind::RBrace => {
                let _ = stack.pop();
            }
            TokenKind::ControlWord => {
                let name = &source[tok.range.start + 1..tok.range.end];
                if name == "begin" {
                    let saved = lex.pos();
                    skip_ws_only(&mut lex);
                    if let Some(open) = lex.next_token()
                        && open.kind == TokenKind::LBrace
                    {
                        let name_start = open.range.end;
                        let mut env_name = None;
                        while let Some(t) = lex.next_token() {
                            match t.kind {
                                TokenKind::RBrace => {
                                    env_name = Some(source[name_start..t.range.start].trim());
                                    break;
                                }
                                TokenKind::Newline | TokenKind::LBrace => break,
                                _ => {}
                            }
                        }
                        if let Some(env) = env_name
                            && let Some(allow_nesting) = raw_env_mode(env)
                        {
                            let _ = lex.scan_raw_until_end_env(env, allow_nesting);
                            continue;
                        }
                    }
                    lex.set_pos(saved);
                } else if matches!(name, "url" | "nolinkurl" | "href") {
                    let saved = lex.pos();
                    skip_ws_only(&mut lex);
                    if lex.peek().is_some_and(|t| t.kind == TokenKind::LBrace) {
                        if let Some(open) = lex.next_token() {
                            let b = source.as_bytes();
                            let mut k = open.range.end;
                            let mut d = 1usize;
                            let mut closed = false;
                            while k < b.len() {
                                match b[k] {
                                    b'\\' => {
                                        let step = source[k + 1..]
                                            .chars()
                                            .next()
                                            .map_or(0, char::len_utf8);
                                        k += 1 + step;
                                    }
                                    b'{' => {
                                        d += 1;
                                        k += 1;
                                    }
                                    b'}' => {
                                        d -= 1;
                                        k += 1;
                                        if d == 0 {
                                            closed = true;
                                            break;
                                        }
                                    }
                                    b'\n' if blank_line_after_newline(b, k) => break,
                                    _ => k += 1,
                                }
                            }
                            if closed {
                                lex.set_pos(k);
                                continue;
                            }
                        }
                    }
                    lex.set_pos(saved);
                }
            }
            _ => {}
        }
    }
    stack.into_iter().collect()
}

/// Tokenize the math body `start..end` using a sub-lexer clamped to `end` so
/// no token (such as `%` inside `$p=5%$`) can ever overshoot the closing delimiter.
fn tokenize_math_body(source: &str, start: usize, end: usize, single_dollar: bool) -> Vec<CstNode> {
    let mut sub = Lexer::new(&source[..end]);
    sub.set_pos(start);
    let mut children = Vec::new();
    while let Some(tok) = if single_dollar {
        sub.next_token_single_dollar()
    } else {
        sub.next_token()
    } {
        children.push(CstNode::token(tok));
    }
    children
}

fn skip_ws_only(lex: &mut Lexer<'_>) {
    while let Some(t) = lex.peek() {
        if t.kind == TokenKind::Whitespace {
            let _ = lex.next_token();
        } else {
            break;
        }
    }
}

fn group_inner_range(node: &CstNode) -> Range<usize> {
    match &node.kind {
        CstNodeKind::Group { open, close, .. } => {
            let end = close.as_ref().map_or(node.range.end, |c| c.start);
            open.end..end
        }
        _ => node.range.clone(),
    }
}

fn bracket_inner_range(node: &CstNode) -> Range<usize> {
    match &node.kind {
        CstNodeKind::BracketGroup { open, close, .. } => {
            let end = close.as_ref().map_or(node.range.end, |c| c.start);
            open.end..end
        }
        _ => node.range.clone(),
    }
}

/// Scan forward from `from` for the closing `$` of single-dollar inline math.
/// Never spans a blank line. When `respect_comments_and_nesting` is true,
/// `%` comments are skipped and `$...$` nested inside `{...}` (e.g. `\text{$x$}`)
/// is paired cleanly.
fn scan_single_dollar_end(source: &str, from: usize, respect_comments_and_nesting: bool) -> Option<usize> {
    let b = source.as_bytes();
    let len = b.len();
    let mut k = from;
    let mut brace_depth = 0usize;
    let mut nested_math = false;

    while k < len {
        match b[k] {
            b'\\' => {
                let step = source[k + 1..].chars().next().map_or(0, char::len_utf8);
                k += 1 + step;
                continue;
            }
            b'%' if respect_comments_and_nesting => {
                while k < len && b[k] != b'\n' && b[k] != b'\r' {
                    k += 1;
                }
                continue;
            }
            b'{' if respect_comments_and_nesting => {
                brace_depth += 1;
                k += 1;
                continue;
            }
            b'}' if respect_comments_and_nesting => {
                if brace_depth == 0 {
                    // Stray closing brace inside math; fall back or ignore.
                    k += 1;
                    continue;
                }
                brace_depth -= 1;
                if brace_depth == 0 {
                    nested_math = false;
                }
                k += 1;
                continue;
            }
            b'$' => {
                if respect_comments_and_nesting && brace_depth > 0 {
                    nested_math = !nested_math;
                    k += 1;
                    continue;
                }
                if !nested_math {
                    return Some(k);
                }
                k += 1;
                continue;
            }
            b'\n' if blank_line_after_newline(b, k) => return None,
            _ => k += 1,
        }
    }
    None
}

/// Find start byte of `close` (`\)`) within the current paragraph (no blank lines).
fn find_math_seq_end(
    source: &str,
    from: usize,
    close: &[u8],
    respect_comments: bool,
) -> Option<usize> {
    let b = source.as_bytes();
    let len = b.len();
    let mut k = from;
    while k < len {
        if b[k..].starts_with(close) {
            return Some(k);
        }
        if b[k] == b'%' && respect_comments {
            while k < len && b[k] != b'\n' && b[k] != b'\r' {
                k += 1;
            }
            continue;
        }
        if b[k] == b'\\' {
            let step = source[k + 1..].chars().next().map_or(0, char::len_utf8);
            k += 1 + step;
            continue;
        }
        if b[k] == b'\n' && blank_line_after_newline(b, k) {
            return None;
        }
        k += 1;
    }
    None
}

/// Find start byte of display math closer (`\]` or `$$`).
/// Allows multi-line display math (stops at `\end{document}` or blank line?
/// Display math in LaTeX generally does not span blank lines; checking without
/// crossing blank lines matches `protect/scan.rs::find_seq`, while allowing
/// comments and multi-line formulas!).
/// Wait: some papers put a blank line inside `\[ ... \]`? Almost never (TeX
/// rejects blank lines in display math), EXCEPT we check within paragraph first
/// and if not found on same paragraph we do NOT cross blank lines so an unclosed
/// `\[` or `$$` never swallows the entire paper!
fn find_display_math_end(source: &str, from: usize, close: &[u8]) -> Option<usize> {
    find_math_seq_end(source, from, close, true)
        .or_else(|| find_math_seq_end(source, from, close, false))
}

/// Where the paragraph `from` is in ends: at the next blank line, else at
/// the end.
fn paragraph_end(source: &str, from: usize) -> usize {
    let b = source.as_bytes();
    (from..b.len())
        .find(|&k| b[k] == b'\n' && blank_line_after_newline(b, k))
        .unwrap_or(b.len())
}

fn blank_line_after_newline(b: &[u8], nl: usize) -> bool {
    let mut i = nl + 1;
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r') {
        i += 1;
    }
    i < b.len() && b[i] == b'\n'
}

fn count_xparse_args(spec: &str) -> usize {
    let mut count = 0usize;
    let mut chars = spec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            'm' | 'o' | 'O' | 'r' | 'R' | 'd' | 'D' | 'v' | 'u' | 'g' | 'G' => count += 1,
            // Skip braced default value specs like `O{default}`.
            '{' => {
                let mut depth = 1usize;
                for ch in chars.by_ref() {
                    if ch == '{' {
                        depth += 1;
                    } else if ch == '}' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    count
}

fn count_tex_def_params(param_text: &str) -> usize {
    let b = param_text.as_bytes();
    let mut max_param = 0usize;
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == b'#' && b[i + 1].is_ascii_digit() {
            let n = usize::from(b[i + 1] - b'0');
            if n > max_param {
                max_param = n;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    max_param
}
