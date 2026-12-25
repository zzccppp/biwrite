//! Lightweight LaTeX preamble and body macro signature inference.
//!
//! Scans [`CstNodeKind::MacroDef`] nodes (including those inside
//! `\makeatletter ... \makeatother` blocks) to classify custom macros and
//! environments into structural roles used during CST projection.

use std::collections::BTreeMap;

use super::lexer::{Lexer, TokenKind};
use super::parser::{CstDocument, CstNode, CstNodeKind, MacroDefKind, parse_cst};
use crate::segment::SkipReason;

/// Structural role inferred for a custom LaTeX macro.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MacroRole {
    /// 0-arg macro whose body contains only font/size/spacing/color/layout
    /// commands (e.g., `\smalleq`, `\memoryTableStyle`).
    LayoutDeclaration,
    /// 1+ arg macro whose body wraps `#k` in text/color/formatting styling
    /// (e.g., `\revised`, `\todo`, `\hl`, `\blue`, `\changed`).
    /// `text_arg_index` is the 0-based index among the macro's required `{...}`
    /// arguments.
    TransparentWrapper { text_arg_index: usize },
    /// Macro whose body is mathematical (`\ensuremath`, `$...$`, `\mathbb`,
    /// `\mathcal`, `\operatorname`, `\DeclareMathOperator`, ...).
    Math,
    /// Macro whose body is pure TeX/box/color/graphics programming
    /// (`\fcolorbox`, `\includegraphics`, `\counterwithin`, `\g@addto@macro`,
    /// `\vbox`, `\begin{tikzpicture}`, ...).
    OpaqueMarkup,
}

/// Structural role inferred for a custom LaTeX environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EnvRole {
    /// Environment skipped as a whole with the given reason.
    Skip(SkipReason),
    /// Float environment (extracts captions, skips rest as [`SkipReason::Float`]).
    Float,
    /// Transparent prose container (theorems, lemmas, remarks, custom callouts).
    Transparent,
}

/// Index of inferred macro and environment roles extracted from one or more
/// LaTeX files (e.g. `main.tex` merged with `\input{macros.tex}`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreambleIndex {
    macros: BTreeMap<String, MacroRole>,
    envs: BTreeMap<String, EnvRole>,
}

impl PreambleIndex {
    /// Extract macro and environment signatures from a LaTeX source string.
    pub fn from_latex(text: &str) -> Self {
        let cst = parse_cst(text);
        Self::from_cst(text, &cst)
    }

    /// Extract signatures from an already-parsed CST (avoids double-parsing).
    pub(crate) fn from_cst(text: &str, cst: &CstDocument) -> Self {
        let mut defs = Vec::new();
        collect_macro_defs(&cst.nodes, &mut defs);

        let mut index = Self::default();
        // Two passes handle one level of transitive macro references
        // (e.g. `\appendixwidetablesetup` calling `\appendixtablesetup`, or
        // `\myrev` wrapping `\revised`).
        for _ in 0..2 {
            for def in &defs {
                index.ingest_def(text, def);
            }
        }
        index
    }

    /// Merge another index into `self`. Entries in `other` override existing
    /// entries with the same name (matching LaTeX's `\renewcommand` semantics).
    pub fn merge(&mut self, other: &Self) {
        for (k, &v) in &other.macros {
            self.macros.insert(k.clone(), v);
        }
        for (k, &v) in &other.envs {
            self.envs.insert(k.clone(), v);
        }
    }

    /// Number of inferred custom macros.
    pub fn macro_count(&self) -> usize {
        self.macros.len()
    }

    /// Number of inferred custom environments.
    pub fn env_count(&self) -> usize {
        self.envs.len()
    }

    /// Look up the inferred role of a macro (without leading `\`).
    pub fn macro_role(&self, name: &str) -> Option<MacroRole> {
        self.macros.get(name).copied()
    }

    /// Look up the inferred role of an environment (tries exact name, then without `*`).
    pub fn env_role(&self, name: &str) -> Option<EnvRole> {
        self.envs
            .get(name)
            .or_else(|| self.envs.get(name.trim_end_matches('*')))
            .copied()
    }

    fn ingest_def(&mut self, source: &str, def: &RawDef<'_>) {
        let Some(name) = def.defined_name else {
            return;
        };
        if name.is_empty() {
            return;
        }
        match def.def_kind {
            MacroDefKind::NewTheorem => {
                self.envs.insert(name.to_owned(), EnvRole::Transparent);
            }
            MacroDefKind::DeclareMathOperator => {
                self.macros.insert(name.to_owned(), MacroRole::Math);
            }
            MacroDefKind::NewEnvironment | MacroDefKind::RenewEnvironment => {
                let begin_body = def.body_range.clone().map_or("", |r| &source[r]);
                let end_body = def.end_body_range.clone().map_or("", |r| &source[r]);
                let role = infer_env_role(begin_body, end_body, self);
                self.envs.insert(name.to_owned(), role);
            }
            MacroDefKind::NewCommand
            | MacroDefKind::RenewCommand
            | MacroDefKind::ProvideCommand
            | MacroDefKind::DeclareRobustCommand
            | MacroDefKind::NewDocumentCommand
            | MacroDefKind::TexDef => {
                let Some(body_range) = &def.body_range else {
                    return;
                };
                let body = &source[body_range.clone()];
                let arg_count = def.arg_count.unwrap_or(0);
                if let Some(role) =
                    infer_macro_role(body, arg_count, def.has_optional_default, self)
                {
                    self.macros.insert(name.to_owned(), role);
                }
            }
            MacroDefKind::VerbatimEnvDef => {
                self.envs
                    .insert(name.to_owned(), EnvRole::Skip(SkipReason::Code));
            }
            MacroDefKind::TColorBoxDef => {
                let body = def.body_range.clone().map_or("", |r| &source[r]);
                let end_body = def.end_body_range.clone().map_or("", |r| &source[r]);
                let is_listing_only =
                    contains_listing_only(body) || contains_listing_only(end_body);
                let role = if is_listing_only {
                    EnvRole::Skip(SkipReason::Code)
                } else {
                    EnvRole::Transparent
                };
                self.envs.insert(name.to_owned(), role);
            }
            MacroDefKind::PatchCmd | MacroDefKind::StyleDef => {}
        }
    }
}

fn contains_listing_only(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("listing only")
}

struct RawDef<'a> {
    def_kind: MacroDefKind,
    defined_name: Option<&'a str>,
    arg_count: Option<usize>,
    has_optional_default: bool,
    body_range: Option<std::ops::Range<usize>>,
    end_body_range: Option<std::ops::Range<usize>>,
}

fn collect_macro_defs<'a>(nodes: &'a [CstNode], out: &mut Vec<RawDef<'a>>) {
    for node in nodes {
        match &node.kind {
            CstNodeKind::MacroDef {
                def_kind,
                defined_name,
                arg_count,
                has_optional_default,
                body_range,
                end_body_range,
                ..
            } => {
                out.push(RawDef {
                    def_kind: *def_kind,
                    defined_name: defined_name.as_deref(),
                    arg_count: *arg_count,
                    has_optional_default: *has_optional_default,
                    body_range: body_range.clone(),
                    end_body_range: end_body_range.clone(),
                });
            }
            CstNodeKind::Group { children, .. }
            | CstNodeKind::BeginEndGroup { children, .. }
            | CstNodeKind::MakeatBlock { children, .. }
            | CstNodeKind::Environment { children, .. } => {
                collect_macro_defs(children, out);
            }
            _ => {}
        }
    }
}

// ── Environment Role Inference ─────────────────────────────────────────

fn infer_env_role(begin_body: &str, end_body: &str, known: &PreambleIndex) -> EnvRole {
    let combined = [begin_body, end_body];
    for text in combined {
        let code = strip_comments(text);
        if code.contains("\\[") || code.contains("$$") {
            return EnvRole::Skip(SkipReason::Math);
        }
        for env in extract_begin_envs(&code) {
            if let Some(role) = builtin_or_known_env_role(env, known) {
                return role;
            }
        }
    }
    EnvRole::Transparent
}

fn extract_begin_envs(code: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = code;
    while let Some(pos) = rest.find("\\begin{") {
        let after = &rest[pos + "\\begin{".len()..];
        let Some(close) = after.find('}') else {
            break;
        };
        out.push(after[..close].trim());
        rest = &after[close + 1..];
    }
    out
}

fn builtin_or_known_env_role(env: &str, known: &PreambleIndex) -> Option<EnvRole> {
    let base = env.trim_end_matches('*');
    if matches!(
        base,
        "equation"
            | "align"
            | "alignat"
            | "xalignat"
            | "xxalignat"
            | "gather"
            | "multline"
            | "flalign"
            | "eqnarray"
            | "displaymath"
            | "math"
            | "subequations"
            | "empheq"
            | "IEEEeqnarray"
            | "dmath"
            | "dgroup"
            | "dseries"
            | "darray"
            | "numcases"
            | "subnumcases"
            | "cases"
            | "dcases"
            | "rcases"
            | "drcases"
            | "aligned"
            | "alignedat"
            | "gathered"
            | "split"
            | "matrix"
            | "pmatrix"
            | "bmatrix"
            | "Bmatrix"
            | "vmatrix"
            | "Vmatrix"
            | "smallmatrix"
            | "psmallmatrix"
            | "bsmallmatrix"
    ) {
        return Some(EnvRole::Skip(SkipReason::Math));
    }
    if matches!(
        base,
        "tabular"
            | "tabularx"
            | "tabulary"
            | "longtable"
            | "supertabular"
            | "xtabular"
            | "array"
            | "blkarray"
            | "nicematrix"
            | "NiceTabular"
            | "NiceTabularX"
            | "NiceArray"
            | "talltblr"
            | "longtblr"
            | "tblr"
            | "tabu"
            | "longtabu"
    ) {
        return Some(EnvRole::Skip(SkipReason::Table));
    }
    if matches!(
        base,
        "algorithm"
            | "algorithmic"
            | "algorithm2e"
            | "algpseudocode"
            | "verbatim"
            | "Verbatim"
            | "BVerbatim"
            | "LVerbatim"
            | "lstlisting"
            | "minted"
            | "filecontents"
    ) {
        return Some(EnvRole::Skip(SkipReason::Code));
    }
    if base == "comment" {
        return Some(EnvRole::Skip(SkipReason::Comment));
    }
    if matches!(
        base,
        "tikzpicture" | "pgfpicture" | "pspicture" | "circuitikz"
    ) {
        return Some(EnvRole::Skip(SkipReason::Float));
    }
    if matches!(
        base,
        "figure"
            | "table"
            | "wrapfigure"
            | "wraptable"
            | "sidewaysfigure"
            | "sidewaystable"
            | "subfigure"
            | "subtable"
            | "SCfigure"
            | "SCtable"
            | "floatingfigure"
            | "threeparttable"
            | "threeparttablex"
    ) {
        return Some(EnvRole::Float);
    }
    known.env_role(env)
}

// ── Macro Role Inference ───────────────────────────────────────────────

fn infer_macro_role(
    body: &str,
    arg_count: usize,
    has_optional_default: bool,
    known: &PreambleIndex,
) -> Option<MacroRole> {
    let code = strip_comments(body);
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return None;
    }

    let words = extract_control_words(trimmed);
    let envs = extract_begin_envs(trimmed);

    // 1. Pure TeX / graphics / box programming macros -> OpaqueMarkup.
    //    Check before math so filenames like `fig/memory_supp/#2.jpg` never
    //    trigger `_` math heuristics.
    let has_opaque_env = envs.iter().any(|e| {
        matches!(
            e.trim_end_matches('*'),
            "tikzpicture" | "pgfpicture" | "pspicture" | "axis" | "tabular" | "tabularx"
        )
    });
    let has_opaque_cmd = words.iter().any(|&w| {
        is_opaque_programming_cmd(w) || matches!(known.macro_role(w), Some(MacroRole::OpaqueMarkup))
    });
    if has_opaque_env || has_opaque_cmd {
        return Some(MacroRole::OpaqueMarkup);
    }

    // 2. Strong math indicators -> Math.
    let has_math_env = envs.iter().any(|e| {
        matches!(
            builtin_or_known_env_role(e, known),
            Some(EnvRole::Skip(SkipReason::Math))
        )
    });
    let has_math_delim = has_unescaped_math_delim(trimmed);
    let has_math_cmd = words
        .iter()
        .any(|&w| is_math_cmd(w) || matches!(known.macro_role(w), Some(MacroRole::Math)));
    if has_math_env || has_math_delim || has_math_cmd {
        return Some(MacroRole::Math);
    }

    // 3. 0-arg macros: check if body is pure layout/font/spacing/color commands.
    if arg_count == 0 {
        if !words.is_empty() && is_pure_layout_body(trimmed, &words, known) {
            return Some(MacroRole::LayoutDeclaration);
        }
        // Check for bare `^` or `_` math shorthand (e.g. `\def\x{a_1}`).
        if has_math_script_outside_args(trimmed) {
            return Some(MacroRole::Math);
        }
        return None;
    }

    // 4. 1+ arg macros: check if body wraps `#k` in text/color/formatting styling.
    let params = extract_param_refs(trimmed);
    if !params.is_empty() {
        // Pure math scripts on a parameter (e.g. `\newcommand{\sub}[1]{x_{#1}}`).
        if has_math_script_outside_args(trimmed) {
            return Some(MacroRole::Math);
        }
        if is_text_wrapper_body(&words, known) {
            // Prefer the last parameter that is NOT consumed as a color/width/key
            // argument (for `\newcommand{\note}[2]{\textcolor{#1}{#2}}`, that's `#2`;
            // for `\newcommand{\revised}[1]{\textcolor{black}{#1}}`, that's `#1`).
            let opt_shift = usize::from(has_optional_default);
            let chosen_param = *params.iter().max().unwrap_or(&1);
            let text_arg_index = chosen_param
                .saturating_sub(1)
                .saturating_sub(opt_shift);
            return Some(MacroRole::TransparentWrapper { text_arg_index });
        }
    }

    None
}

/// Remove `%...` comments (preserving `\%`).
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut lex = Lexer::new(text);
    while let Some(tok) = lex.next_token() {
        if tok.kind != TokenKind::Comment {
            out.push_str(&text[tok.range]);
        }
    }
    out
}

fn extract_control_words(code: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut lex = Lexer::new(code);
    while let Some(tok) = lex.next_token() {
        if tok.kind == TokenKind::ControlWord {
            out.push(&code[tok.range.start + 1..tok.range.end]);
        }
    }
    out
}

fn extract_param_refs(code: &str) -> Vec<usize> {
    let b = code.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == b'#' {
            if b[i + 1] == b'#' {
                // Skip `##1` (inner macro definition parameter).
                i += 2;
                continue;
            }
            if b[i + 1].is_ascii_digit() && b[i + 1] != b'0' {
                let n = usize::from(b[i + 1] - b'0');
                if !out.contains(&n) {
                    out.push(n);
                }
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn has_unescaped_math_delim(code: &str) -> bool {
    let mut lex = Lexer::new(code);
    while let Some(tok) = lex.next_token() {
        if matches!(
            tok.kind,
            TokenKind::Dollar
                | TokenKind::DoubleDollar
                | TokenKind::MathParenOpen
                | TokenKind::MathBracketOpen
        ) {
            return true;
        }
    }
    false
}

fn has_math_script_outside_args(code: &str) -> bool {
    let b = code.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if matches!(b[i], b'^' | b'_') {
            return true;
        }
        i += 1;
    }
    false
}

fn is_opaque_programming_cmd(w: &str) -> bool {
    matches!(
        w,
        "includegraphics"
            | "fcolorbox"
            | "counterwithin"
            | "numberwithin"
            | "g@addto@macro"
            | "patchcmd"
            | "apptocmd"
            | "pretocmd"
            | "csname"
            | "endcsname"
            | "expandafter"
            | "sbox"
            | "savebox"
            | "usebox"
            | "newsavebox"
            | "vbox"
            | "hbox"
            | "vtop"
            | "leaders"
            | "hrule"
            | "vrule"
            | "tikz"
            | "draw"
            | "fill"
            | "addplot"
            | "foreach"
            | "marginpar"
            | "PackageError"
            | "ClassError"
            | "crefalias"
            | "crefname"
            | "Crefname"
            | "ifdim"
            | "ifnum"
            | "ifx"
            | "ifcsname"
            | "catcode"
            | "makeatletter"
            | "AtBeginDocument"
            | "AtEndDocument"
            | "AddToHook"
    )
}

fn is_math_cmd(w: &str) -> bool {
    matches!(
        w,
        "ensuremath"
            | "mathbb"
            | "mathcal"
            | "mathfrak"
            | "mathscr"
            | "mathsf"
            | "mathtt"
            | "mathbf"
            | "mathrm"
            | "mathit"
            | "mathnormal"
            | "mathbin"
            | "mathrel"
            | "mathop"
            | "mathord"
            | "boldsymbol"
            | "bm"
            | "operatorname"
            | "DeclareMathOperator"
            | "sum"
            | "prod"
            | "int"
            | "iint"
            | "iiint"
            | "oint"
            | "frac"
            | "dfrac"
            | "tfrac"
            | "sqrt"
            | "left"
            | "right"
            | "hat"
            | "widehat"
            | "tilde"
            | "widetilde"
            | "bar"
            | "overline"
            | "vec"
            | "dot"
            | "ddot"
            | "nabla"
            | "partial"
            | "infty"
            | "forall"
            | "exists"
            | "in"
            | "notin"
            | "subset"
            | "subseteq"
            | "supset"
            | "supseteq"
            | "cup"
            | "cap"
            | "times"
            | "cdot"
            | "cdots"
            | "otimes"
            | "oplus"
            | "le"
            | "ge"
            | "leq"
            | "geq"
            | "neq"
            | "ne"
            | "approx"
            | "equiv"
            | "sim"
            | "simeq"
            | "propto"
            | "to"
            | "mapsto"
            | "rightarrow"
            | "Rightarrow"
            | "leftarrow"
            | "Leftarrow"
            | "iff"
            | "arg"
            | "min"
            | "max"
            | "sup"
            | "inf"
            | "lim"
            | "limsup"
            | "liminf"
            | "log"
            | "exp"
            | "det"
            | "dim"
            | "ker"
            | "Pr"
            | "Vert"
            | "vert"
            | "langle"
            | "rangle"
            | "alpha"
            | "beta"
            | "gamma"
            | "delta"
            | "epsilon"
            | "varepsilon"
            | "zeta"
            | "eta"
            | "theta"
            | "vartheta"
            | "iota"
            | "kappa"
            | "lambda"
            | "mu"
            | "nu"
            | "xi"
            | "pi"
            | "rho"
            | "sigma"
            | "tau"
            | "upsilon"
            | "phi"
            | "varphi"
            | "chi"
            | "psi"
            | "omega"
            | "Gamma"
            | "Delta"
            | "Theta"
            | "Lambda"
            | "Xi"
            | "Pi"
            | "Sigma"
            | "Upsilon"
            | "Phi"
            | "Psi"
            | "Omega"
    )
}

fn is_layout_cmd(w: &str) -> bool {
    matches!(
        w,
        "small"
            | "footnotesize"
            | "scriptsize"
            | "tiny"
            | "normalsize"
            | "large"
            | "Large"
            | "LARGE"
            | "huge"
            | "Huge"
            | "fontsize"
            | "selectfont"
            | "fontfamily"
            | "fontseries"
            | "fontshape"
            | "fontencoding"
            | "usefont"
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
            | "em"
            | "bf"
            | "it"
            | "rm"
            | "sf"
            | "tt"
            | "sc"
            | "sl"
            | "color"
            | "definecolor"
            | "colorlet"
            | "pagecolor"
            | "rowcolor"
            | "rowcolors"
            | "cellcolor"
            | "columncolor"
            | "setlength"
            | "addtolength"
            | "setcounter"
            | "addtocounter"
            | "renewcommand"
            | "linespread"
            | "setstretch"
            | "captionsetup"
            | "centering"
            | "raggedright"
            | "raggedleft"
            | "noindent"
            | "indent"
            | "par"
            | "smallskip"
            | "medskip"
            | "bigskip"
            | "vspace"
            | "hspace"
            | "vskip"
            | "hskip"
            | "vfill"
            | "hfill"
            | "allowdisplaybreaks"
            | "displaystyle"
            | "textstyle"
            | "scriptstyle"
            | "scriptscriptstyle"
            | "abovedisplayskip"
            | "belowdisplayskip"
            | "abovedisplayshortskip"
            | "belowdisplayshortskip"
            | "tabcolsep"
            | "arraystretch"
            | "baselinestretch"
            | "aboverulesep"
            | "belowrulesep"
            | "parskip"
            | "parindent"
            | "fboxsep"
            | "fboxrule"
            | "bibsep"
            | "itemsep"
            | "topsep"
            | "partopsep"
            | "parsep"
            | "floatsep"
            | "textfloatsep"
            | "intextsep"
            | "abovecaptionskip"
            | "belowcaptionskip"
            | "begingroup"
            | "endgroup"
            | "relax"
            | "sloppy"
            | "fussy"
            | "tabularxcolumn"
            | "arraybackslash"
            | "long"
            | "def"
            | "refheader"
            | "@makecaption"
            | "reftablesetup"
    )
}

fn is_pure_layout_body(code: &str, words: &[&str], known: &PreambleIndex) -> bool {
    let all_layout_cmds = words
        .iter()
        .all(|&w| is_layout_cmd(w) || matches!(known.macro_role(w), Some(MacroRole::LayoutDeclaration)));
    if !all_layout_cmds {
        return false;
    }
    // Verify there is no bare prose text outside `{...}` / `[...]` command arguments.
    let mut lex = Lexer::new(code);
    let mut brace_depth = 0usize;
    let mut bracket_depth = 0usize;
    while let Some(tok) = lex.next_token() {
        match tok.kind {
            TokenKind::LBrace => brace_depth += 1,
            TokenKind::RBrace => brace_depth = brace_depth.saturating_sub(1),
            TokenKind::LBracket => bracket_depth += 1,
            TokenKind::RBracket => bracket_depth = bracket_depth.saturating_sub(1),
            TokenKind::Text if brace_depth == 0 && bracket_depth == 0 => {
                let s = &code[tok.range];
                // Allow pure punctuation/stars/digits (e.g. `*` on `\vspace*`), reject words.
                if s.chars().any(|c| c.is_alphabetic()) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

fn is_text_wrapper_body(words: &[&str], known: &PreambleIndex) -> bool {
    if words.is_empty() {
        // e.g. `\newcommand{\id}[1]{#1}` or `{#1}` -> transparent wrapper!
        return true;
    }
    words.iter().any(|&w| {
        matches!(
            w,
            "textcolor"
                | "color"
                | "colorbox"
                | "hl"
                | "soul"
                | "textbf"
                | "textit"
                | "emph"
                | "textrm"
                | "textsf"
                | "texttt"
                | "textmd"
                | "textup"
                | "textsl"
                | "textsc"
                | "underline"
                | "uline"
                | "uwave"
                | "sout"
                | "xout"
                | "fbox"
                | "mbox"
                | "parbox"
                | "enspace"
                | "quad"
                | "qquad"
                | "small"
                | "footnotesize"
                | "scriptsize"
                | "tiny"
                | "normalsize"
                | "large"
                | "Large"
                | "bfseries"
                | "itshape"
                | "sffamily"
                | "rmfamily"
                | "ttfamily"
                | "normalfont"
                | "em"
                | "bf"
                | "it"
                | "raggedright"
                | "raggedleft"
                | "centering"
                | "noindent"
                | "par"
                | "vspace"
                | "smallskip"
                | "medskip"
                | "bigskip"
                | "begingroup"
                | "endgroup"
        ) || matches!(
            known.macro_role(w),
            Some(MacroRole::TransparentWrapper { .. } | MacroRole::LayoutDeclaration)
        )
    })
}
