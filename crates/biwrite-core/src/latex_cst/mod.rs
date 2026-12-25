//! Pure-Rust lossless LaTeX Concrete Syntax Tree (CST), lightweight preamble
//! macro signature inference, and unified projection to translation segments
//! and protected spans.
//!
//! Architecture:
//! 1. [`lexer`] + [`parser`]: 100% byte-lossless, fault-tolerant CST where
//!    [`CstDocument::reconstruct_text`] always equals the original source.
//! 2. [`preamble`]: Lightweight inference of custom macro and environment roles
//!    from preamble and body definitions ([`PreambleIndex`]).
//! 3. [`project`]: Unified projection of CST + [`PreambleIndex`] into
//!    [`Segment`](crate::segment::Segment)s and [`Span`](crate::protect::Span)s.

pub mod lexer;
pub mod parser;
pub mod preamble;
pub mod project;

pub use lexer::{Token, TokenKind};
pub use parser::{
    ArgKind, CommandArg, CstDocument, CstNode, CstNodeKind, MacroDefKind, MathDelim, parse_cst,
};
pub use preamble::{EnvRole, MacroRole, PreambleIndex};
pub use project::{segment_latex_cst, spans_latex_cst};

/// Selects which LaTeX segmentation and span-protection engine to use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LatexEngine {
    /// Original line-based scanner.
    Legacy,
    /// Lossless CST + preamble macro signature inference engine.
    #[default]
    Cst,
}

#[cfg(test)]
mod tests;
