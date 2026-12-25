//! Unified CST projection to [`Segment`]s and protected [`Span`]s.
//!
//! Guarantees for `segment_latex_cst`:
//! - Segments are ordered, disjoint, and on valid UTF-8 char boundaries.
//! - `range.start <= content.start <= content.end <= range.end`.
//! - Every non-blank source line lies completely inside some segment's `range`
//!   (all segment `range`s are line-aligned).
//! - Multi-block containers (`{...}`, `\begingroup...\endgroup`, `\revised{...}`,
//!   `\fcolorbox{...}{...}{\begin{minipage}...}`, transparent environments)
//!   never split unbalanced `{` / `}` across paragraphs.

use std::collections::HashMap;
use std::ops::Range;

use super::lexer::TokenKind;
use super::parser::{ArgKind, CommandArg, CstDocument, CstNode, CstNodeKind, parse_cst};
use super::preamble::{EnvRole, MacroRole, PreambleIndex};
use crate::protect::{OPEN, Span, SpanKind, placeholder_at};
use crate::segment::{Line, Segment, SegmentKind, SkipReason, lines};

/// Segment LaTeX text using the lossless CST + preamble inference engine.
pub fn segment_latex_cst(text: &str, preamble: Option<&PreambleIndex>) -> Vec<Segment> {
    if text.is_empty() {
        return Vec::new();
    }
    let cst = parse_cst(text);
    let local = PreambleIndex::from_cst(text, &cst);
    let effective = match preamble {
        Some(proj) => {
            let mut merged = proj.clone();
            merged.merge(&local);
            merged
        }
        None => local,
    };
    project_segments(text, &cst, &effective)
}

/// Extract protected spans from LaTeX text using the CST + preamble engine.
pub fn spans_latex_cst(text: &str, preamble: Option<&PreambleIndex>) -> Vec<Span> {
    if text.is_empty() {
        return Vec::new();
    }
    let cst = parse_cst(text);
    let local = PreambleIndex::from_cst(text, &cst);
    let effective = match preamble {
        Some(proj) => {
            let mut merged = proj.clone();
            merged.merge(&local);
            merged
        }
        None => local,
    };
    project_spans(text, &cst, &effective)
}

// ── Segment Projection ─────────────────────────────────────────────────

pub(crate) fn project_segments(
    text: &str,
    cst: &CstDocument,
    preamble: &PreambleIndex,
) -> Vec<Segment> {
    let all_lines: Vec<Line<'_>> = lines(text).collect();
    if all_lines.is_empty() || all_lines.iter().all(Line::is_blank) {
        return Vec::new();
    }

    let mut proj = Projector {
        text,
        lines: all_lines,
        preamble,
        out: Vec::new(),
        open: None,
        last_covered_line: None,
        pending_prefix: None,
        stopped_at_end_document: false,
        body_class_cache: HashMap::new(),
    };

    // Check for top-level `\begin{document} ... \end{document}`.
    if let Some(doc_idx) = cst.nodes.iter().position(|n| {
        matches!(
            &n.kind,
            CstNodeKind::Environment { name, .. } if name == "document"
        )
    }) {
        if let CstNodeKind::Environment {
            begin_range,
            children,
            end_range,
            ..
        } = &cst.nodes[doc_idx].kind
        {
            let begin_line = proj.line_of(begin_range.end.saturating_sub(1).max(begin_range.start));
            proj.emit_skip_block(SkipReason::Preamble, 0, begin_line);

            proj.project_nodes(children);
            proj.flush();

            if let Some(er) = end_range {
                let end_start_line = proj.line_of(er.start);
                let last_nonblank = proj
                    .lines
                    .iter()
                    .rposition(|l| !l.is_blank())
                    .unwrap_or(end_start_line);
                if last_nonblank >= end_start_line {
                    proj.emit_skip_block(SkipReason::Markup, end_start_line, last_nonblank);
                }
            }
            return proj.finish();
        }
    }

    proj.project_nodes(&cst.nodes);
    proj.finish()
}

enum OpenSeg {
    Paragraph {
        start_line: usize,
        end_line: usize,
        content_start: Option<usize>,
    },
    Skip {
        reason: SkipReason,
        start_line: usize,
        end_line: usize,
    },
}

struct Projector<'a> {
    text: &'a str,
    lines: Vec<Line<'a>>,
    preamble: &'a PreambleIndex,
    out: Vec<Segment>,
    open: Option<OpenSeg>,
    last_covered_line: Option<usize>,
    pending_prefix: Option<(usize, usize)>,
    stopped_at_end_document: bool,
    /// Memoization cache for `classify_container_body` keyed by `(ptr, len)`
    /// so nested groups are strictly O(N) total, never exponential.
    body_class_cache: HashMap<(usize, usize), BodyClass>,
}

impl<'a> Projector<'a> {
    fn finish(mut self) -> Vec<Segment> {
        self.flush();
        self.out
    }

    /// Map a byte offset to its 0-based line index in `self.lines`.
    fn line_of(&self, byte: usize) -> usize {
        let idx = self.lines.partition_point(|l| l.start <= byte);
        idx.saturating_sub(1).min(self.lines.len().saturating_sub(1))
    }

    fn flush(&mut self) {
        self.pending_prefix = None;
        match self.open.take() {
            Some(OpenSeg::Paragraph {
                start_line,
                end_line,
                content_start,
            }) => {
                let range = self.lines[start_line].start..self.lines[end_line].end;
                let cs = content_start.unwrap_or(range.end).clamp(range.start, range.end);
                self.out.push(Segment {
                    kind: SegmentKind::Paragraph,
                    range: range.clone(),
                    content: cs..range.end,
                });
            }
            Some(OpenSeg::Skip {
                reason,
                start_line,
                end_line,
            }) => {
                let range = self.lines[start_line].start..self.lines[end_line].end;
                self.out.push(Segment {
                    kind: SegmentKind::Skipped { reason },
                    content: range.start..range.start,
                    range,
                });
            }
            None => {}
        }
    }

    fn open_ends_before(&self, line_idx: usize) -> bool {
        match &self.open {
            Some(OpenSeg::Paragraph { end_line, .. } | OpenSeg::Skip { end_line, .. }) => {
                *end_line < line_idx
            }
            None => false,
        }
    }

    fn is_open_paragraph_on(&self, line_idx: usize) -> bool {
        matches!(
            self.open,
            Some(OpenSeg::Paragraph { end_line, .. }) if end_line == line_idx
        )
    }

    fn is_line_covered(&self, line_idx: usize) -> bool {
        self.last_covered_line.is_some_and(|l| line_idx <= l)
    }

    fn emit_paragraph_line(&mut self, line_idx: usize, explicit_content_start: Option<usize>) {
        if self.is_line_covered(line_idx) || self.lines[line_idx].is_blank() {
            return;
        }
        let prefix_cs = match self.pending_prefix {
            Some((pl, pcs)) if pl == line_idx => {
                self.pending_prefix = None;
                Some(pcs)
            }
            _ => None,
        };
        let line_start = self.lines[line_idx].start;
        let line_end = self.lines[line_idx].end;
        let resolved_cs = match (prefix_cs, explicit_content_start) {
            (Some(p), Some(e)) => Some(p.max(e).min(line_end)),
            (Some(p), None) => Some(p.min(line_end)),
            (None, Some(e)) => Some(e.min(line_end)),
            (None, None) => None,
        };

        if let Some(OpenSeg::Paragraph {
            end_line,
            content_start,
            ..
        }) = &mut self.open
            && *end_line + 1 == line_idx
            && prefix_cs.is_none()
            && explicit_content_start.is_none()
        {
            *end_line = line_idx;
            content_start.get_or_insert(self.lines[line_idx].text_start());
            self.last_covered_line = Some(line_idx);
            return;
        }

        self.flush();
        self.open = Some(OpenSeg::Paragraph {
            start_line: line_idx,
            end_line: line_idx,
            content_start: Some(resolved_cs.unwrap_or(line_start)),
        });
        self.last_covered_line = Some(line_idx);
    }

    fn start_item_line(&mut self, line_idx: usize, after_item: Option<usize>) {
        if self.is_line_covered(line_idx) {
            return;
        }
        let prefix_cs = match self.pending_prefix {
            Some((pl, pcs)) if pl == line_idx => {
                self.pending_prefix = None;
                Some(pcs)
            }
            _ => None,
        };
        self.flush();
        let line_end = self.lines[line_idx].end;
        let cs = after_item.map(|a| prefix_cs.map_or(a, |p| a.max(p)).min(line_end));
        self.open = Some(OpenSeg::Paragraph {
            start_line: line_idx,
            end_line: line_idx,
            content_start: cs,
        });
        self.last_covered_line = Some(line_idx);
    }

    fn close_paragraph_at_inline_shell(&mut self, line_idx: usize, shell_start: usize) {
        if let Some(OpenSeg::Paragraph {
            start_line,
            end_line,
            content_start,
        }) = self.open.take()
        {
            let range = self.lines[start_line].start..self.lines[end_line].end;
            let end_bound = if end_line == line_idx {
                shell_start.clamp(range.start, range.end)
            } else {
                range.end
            };
            let cs = content_start
                .unwrap_or(end_bound)
                .clamp(range.start, end_bound);
            self.out.push(Segment {
                kind: SegmentKind::Paragraph,
                range,
                content: cs..end_bound,
            });
            self.pending_prefix = None;
        }
    }

    fn emit_skip_line(&mut self, reason: SkipReason, line_idx: usize) {
        if self.is_line_covered(line_idx) || self.lines[line_idx].is_blank() {
            return;
        }
        self.pending_prefix = None;
        if let Some(OpenSeg::Skip {
            reason: r,
            end_line,
            ..
        }) = &mut self.open
            && *r == reason
            && *end_line + 1 == line_idx
        {
            *end_line = line_idx;
            self.last_covered_line = Some(line_idx);
            return;
        }
        self.flush();
        self.open = Some(OpenSeg::Skip {
            reason,
            start_line: line_idx,
            end_line: line_idx,
        });
        self.last_covered_line = Some(line_idx);
    }

    fn emit_skip_block(&mut self, reason: SkipReason, start_line: usize, end_line: usize) {
        let start_line = match self.last_covered_line {
            Some(l) if l >= start_line => l + 1,
            _ => start_line,
        };
        if start_line > end_line {
            return;
        }
        self.pending_prefix = None;
        if let Some(OpenSeg::Skip {
            reason: r,
            end_line: open_end,
            ..
        }) = &mut self.open
            && *r == reason
            && *open_end + 1 == start_line
        {
            *open_end = end_line;
            self.last_covered_line = Some(end_line);
            return;
        }
        self.flush();
        if matches!(reason, SkipReason::Markup | SkipReason::Comment) {
            self.open = Some(OpenSeg::Skip {
                reason,
                start_line,
                end_line,
            });
        } else {
            let range = self.lines[start_line].start..self.lines[end_line].end;
            self.out.push(Segment {
                kind: SegmentKind::Skipped { reason },
                content: range.start..range.start,
                range,
            });
        }
        self.last_covered_line = Some(end_line);
    }

    fn emit_heading(&mut self, level: u8, start_line: usize, end_line: usize, content: Range<usize>) {
        if self.is_line_covered(start_line) {
            return;
        }
        self.flush();
        let range = self.lines[start_line].start..self.lines[end_line].end;
        let mut cs = content.start.clamp(range.start, range.end);
        let mut ce = content.end.clamp(cs, range.end);
        ce = strip_one_trailing_newline_indent(self.text, cs, ce);
        if cs > ce {
            cs = ce;
        }
        self.out.push(Segment {
            kind: SegmentKind::Heading { level },
            range,
            content: cs..ce,
        });
        self.last_covered_line = Some(end_line);
    }

    fn emit_caption(&mut self, start_line: usize, end_line: usize, content: Range<usize>) {
        if self.is_line_covered(start_line) {
            return;
        }
        self.flush();
        let range = self.lines[start_line].start..self.lines[end_line].end;
        let mut cs = content.start.clamp(range.start, range.end);
        let mut ce = content.end.clamp(cs, range.end);
        // Exclude a single trailing newline + horizontal indent right before `}`
        // so a trailing `% comment` inside `\captionof{...}{...\n% comment\n}`
        // can never comment out the closing `}` after translation.
        ce = strip_one_trailing_newline_indent(self.text, cs, ce);
        if cs > ce {
            cs = ce;
        }
        self.out.push(Segment {
            kind: SegmentKind::Caption,
            range,
            content: cs..ce,
        });
        self.last_covered_line = Some(end_line);
    }

    // ── Recursive CST Walk ─────────────────────────────────────────────

    fn project_nodes(&mut self, nodes: &[CstNode]) {
        let mut i = 0;
        while i < nodes.len() && !self.stopped_at_end_document {
            // Skip horizontal whitespace and handle newlines / blank lines.
            match &nodes[i].kind {
                CstNodeKind::Token(TokenKind::Whitespace) => {
                    i += 1;
                    continue;
                }
                CstNodeKind::Token(TokenKind::Newline) => {
                    let next_line = self.line_of(nodes[i].range.end);
                    if next_line < self.lines.len() && self.lines[next_line].is_blank() {
                        self.flush();
                    }
                    i += 1;
                    continue;
                }
                _ => {}
            }

            let cur_line = self.line_of(nodes[i].range.start);

            // Check if a stray `\end{document}` appears without `\begin{document}`.
            if is_end_document_cmd(&nodes[i], self.text) {
                let last_nonblank = self
                    .lines
                    .iter()
                    .rposition(|l| !l.is_blank())
                    .unwrap_or(cur_line);
                if last_nonblank >= cur_line {
                    self.emit_skip_block(SkipReason::Markup, cur_line, last_nonblank);
                }
                self.stopped_at_end_document = true;
                return;
            }

            // Find the end of the current line's top-level sibling run in `nodes`.
            let line_end_idx = find_same_line_end(nodes, i, self.lines[cur_line].end).max(i + 1);

            // 1. Comment-only line.
            if nodes[i..line_end_idx].iter().all(|n| {
                matches!(
                    n.kind,
                    CstNodeKind::Token(TokenKind::Whitespace | TokenKind::Comment)
                )
            }) {
                self.emit_skip_line(SkipReason::Comment, cur_line);
                i = line_end_idx;
                continue;
            }

            // 2. Check if leading markup declarations/commands precede a major block
            //    construct on this same line (e.g. `\noindent\fcolorbox{...}{...}{\begin{minipage}...}`,
            //    `\small\begin{equation}...`, `\centering\begin{table}...`).
            let lead_end = self.leading_markup_prefix_end(nodes, i, line_end_idx);

            // If EVERY node on this line is pure non-prose markup (or comments / MacroDef /
            // MakeatBlock / pure-markup groups / TeX conditionals / `\\[2pt]`), skip the line(s)!
            if lead_end == line_end_idx {
                let mut max_line = cur_line;
                let mut has_graphics = false;
                for n in &nodes[i..line_end_idx] {
                    let nl = self.line_of(n.range.end.saturating_sub(1).max(n.range.start));
                    max_line = max_line.max(nl);
                    if self.node_has_graphics(n) {
                        has_graphics = true;
                    }
                }
                let reason = if has_graphics && max_line > cur_line {
                    SkipReason::Float
                } else {
                    SkipReason::Markup
                };
                if max_line == cur_line {
                    self.emit_skip_line(reason, cur_line);
                } else {
                    self.emit_skip_block(reason, cur_line, max_line);
                }
                i = line_end_idx;
                continue;
            }

            // Now `lead_idx = lead_end` points to the first non-pure-markup node on `cur_line`!
            let lead_idx = lead_end;
            let target = &nodes[lead_idx];
            let prefix_start = nodes[i].range.start;
            let target_end_line =
                self.line_of(target.range.end.saturating_sub(1).max(target.range.start));
            let after_target_line_end =
                find_same_line_end(nodes, lead_idx + 1, self.lines[target_end_line].end);
            let trailing_slice = &nodes[lead_idx + 1..after_target_line_end];

            // 3. Standalone Heading (`\title`, `\section`, `\subsection`, ...).
            if lead_idx == i
                && let Some((level, title_range)) = heading_command(target)
                && self.is_heading_trailing_noise(trailing_slice)
            {
                if self.text[title_range.clone()].trim().is_empty()
                    || self.heading_contains_table_or_skip_env(target)
                {
                    self.emit_skip_block(SkipReason::Markup, cur_line, target_end_line);
                } else {
                    self.emit_heading(level, cur_line, target_end_line, title_range);
                }
                i = after_target_line_end;
                continue;
            }

            // 4. Standalone `\captionof{type}{body}` (or `\caption`/`\subcaption` outside float).
            if let Some(body_range) = caption_command(target)
                && self.is_heading_trailing_noise(trailing_slice)
            {
                self.emit_caption(cur_line, target_end_line, body_range);
                i = after_target_line_end;
                continue;
            }

            // 5. Environment (`\begin{env} ... \end{env}`).
            if let CstNodeKind::Environment {
                name,
                begin_range,
                children,
                end_range,
                ..
            } = &target.kind
            {
                match self.classify_env(name) {
                    EnvClass::Skip(reason) => {
                        if self.is_block_trailing_nonprose(trailing_slice) {
                            self.emit_skip_block(reason, cur_line, target_end_line);
                            i = after_target_line_end;
                            continue;
                        }
                        if cur_line < target_end_line {
                            // Multi-line skip env followed by prose on its `\end{...}` line
                            // (e.g. `\end{equation} where $\bm{u} = ...`).
                            self.emit_skip_block(reason, cur_line, target_end_line - 1);
                            let cs = skip_horiz_ws(self.text, target.range.end);
                            self.pending_prefix = Some((target_end_line, cs));
                            i = lead_idx + 1;
                            continue;
                        }
                        // Single-line skip env followed by prose on the same line -> inline prose.
                    }
                    EnvClass::Float => {
                        self.project_float(cur_line, target_end_line, children);
                        i = if self.is_block_trailing_nonprose(trailing_slice) {
                            after_target_line_end
                        } else {
                            lead_idx + 1
                        };
                        continue;
                    }
                    EnvClass::Transparent => {
                        // If a transparent layout env (e.g. `minipage`, `center`) contains ONLY
                        // graphics/boxes/markup with zero prose & zero captions, skip it cleanly!
                        if matches!(
                            name.trim_end_matches('*'),
                            "minipage" | "center" | "flushleft" | "flushright" | "samepage"
                        ) && let BodyClass::PureMarkup { has_graphics } =
                            self.classify_container_body(children)
                            && self.is_block_trailing_nonprose(trailing_slice)
                        {
                            let reason = if has_graphics {
                                SkipReason::Float
                            } else {
                                SkipReason::Markup
                            };
                            self.emit_skip_block(reason, cur_line, target_end_line);
                            i = after_target_line_end;
                            continue;
                        }
                        self.project_transparent_container(
                            prefix_start,
                            begin_range.end,
                            children,
                            end_range.clone(),
                        );
                        i = if self.is_block_trailing_nonprose(trailing_slice) {
                            after_target_line_end
                        } else {
                            lead_idx + 1
                        };
                        continue;
                    }
                }
            }

            // 6. DisplayMath (`\[...\]`, `$$...$$`).
            if matches!(target.kind, CstNodeKind::DisplayMath { .. }) {
                if self.is_block_trailing_nonprose(trailing_slice) {
                    self.emit_skip_block(SkipReason::Math, cur_line, target_end_line);
                    i = after_target_line_end;
                    continue;
                }
                if cur_line < target_end_line {
                    // Multi-line display math followed by prose on its `\]` line.
                    self.emit_skip_block(SkipReason::Math, cur_line, target_end_line - 1);
                    let cs = skip_horiz_ws(self.text, target.range.end);
                    self.pending_prefix = Some((target_end_line, cs));
                    i = lead_idx + 1;
                    continue;
                }
                // Single-line display math with trailing prose on the same line -> inline prose.
            }

            // 7. `Group` (`{ ... }`) or `BeginEndGroup` (`\begingroup ... \endgroup`).
            if let CstNodeKind::Group {
                open,
                children,
                close,
            }
            | CstNodeKind::BeginEndGroup {
                open,
                children,
                close,
            } = &target.kind
            {
                let trailing_nonprose = self.is_block_trailing_nonprose(trailing_slice);
                if trailing_nonprose {
                    match self.classify_container_body(children) {
                        BodyClass::PureMarkup { has_graphics } => {
                            let reason = if has_graphics && target_end_line > cur_line {
                                SkipReason::Float
                            } else {
                                SkipReason::Markup
                            };
                            self.emit_skip_block(reason, cur_line, target_end_line);
                            i = after_target_line_end;
                            continue;
                        }
                        BodyClass::WrappedSkip(reason) => {
                            self.emit_skip_block(reason, cur_line, target_end_line);
                            i = after_target_line_end;
                            continue;
                        }
                        BodyClass::WrappedFloat => {
                            self.project_float(cur_line, target_end_line, children);
                            i = after_target_line_end;
                            continue;
                        }
                        BodyClass::HasBlocks => {
                            let open_end = self.group_open_shell_end(open.end, children);
                            self.project_transparent_container(
                                prefix_start,
                                open_end,
                                children,
                                close.clone(),
                            );
                            i = after_target_line_end;
                            continue;
                        }
                        BodyClass::SingleProse => {
                            let standalone_open = self.is_standalone_open_line(open.end, children);
                            let standalone_close = close
                                .as_ref()
                                .is_some_and(|c| self.is_standalone_close_line(c));
                            if standalone_open || standalone_close {
                                let open_end = self.group_open_shell_end(open.end, children);
                                self.project_transparent_container(
                                    prefix_start,
                                    open_end,
                                    children,
                                    close.clone(),
                                );
                                i = after_target_line_end;
                                continue;
                            }
                        }
                    }
                } else if matches!(self.classify_container_body(children), BodyClass::HasBlocks) {
                    // Even with unexpected trailing tokens, a multi-block group must
                    // be unwrapped so braces never split across paragraphs.
                    let open_end = self.group_open_shell_end(open.end, children);
                    self.project_transparent_container(
                        prefix_start,
                        open_end,
                        children,
                        close.clone(),
                    );
                    i = lead_idx + 1;
                    continue;
                }
            }

            // 8. Transparent / Box / Layout Wrapper Command (e.g. `\revised{...}`,
            //    `\textcolor{blue}{...}`, `\fcolorbox{c1}{c2}{...}`, `\resizebox{w}{h}{...}`).
            if let Some(wrap) = self.wrapper_command_body(target) {
                let trailing_nonprose = self.is_block_trailing_nonprose(trailing_slice);
                let body_class = self.classify_container_body(wrap.body_children);

                if trailing_nonprose {
                    match body_class {
                        BodyClass::WrappedSkip(reason) => {
                            self.emit_skip_block(reason, cur_line, target_end_line);
                            i = after_target_line_end;
                            continue;
                        }
                        BodyClass::WrappedFloat => {
                            self.project_float(cur_line, target_end_line, wrap.body_children);
                            i = after_target_line_end;
                            continue;
                        }
                        BodyClass::PureMarkup { has_graphics } if wrap.skip_if_pure_markup => {
                            let reason = if has_graphics && target_end_line > cur_line {
                                SkipReason::Float
                            } else {
                                SkipReason::Markup
                            };
                            self.emit_skip_block(reason, cur_line, target_end_line);
                            i = after_target_line_end;
                            continue;
                        }
                        BodyClass::HasBlocks => {
                            self.project_transparent_container(
                                prefix_start,
                                wrap.body_open_end,
                                wrap.body_children,
                                wrap.body_close.clone(),
                            );
                            i = after_target_line_end;
                            continue;
                        }
                        BodyClass::SingleProse | BodyClass::PureMarkup { .. } => {
                            let standalone_open =
                                self.is_standalone_open_line(wrap.body_open_end, wrap.body_children);
                            let standalone_close = wrap
                                .body_close
                                .as_ref()
                                .is_some_and(|c| self.is_standalone_close_line(c));
                            if standalone_open || standalone_close {
                                self.project_transparent_container(
                                    prefix_start,
                                    wrap.body_open_end,
                                    wrap.body_children,
                                    wrap.body_close.clone(),
                                );
                                i = after_target_line_end;
                                continue;
                            }
                        }
                    }
                } else if matches!(body_class, BodyClass::HasBlocks) {
                    self.project_transparent_container(
                        prefix_start,
                        wrap.body_open_end,
                        wrap.body_children,
                        wrap.body_close.clone(),
                    );
                    i = lead_idx + 1;
                    continue;
                }
            }

            // 9. `\item` / `\item[label]` starts a new paragraph.
            if lead_idx == i
                && let CstNodeKind::Command { name, .. } = &target.kind
                && name == "item"
            {
                let after = skip_horiz_ws(self.text, target.range.end);
                let line_end = self.lines[cur_line].end;
                let content_start = (after < line_end).then_some(after);
                self.start_item_line(cur_line, content_start);
                // If `\item` is followed on the same line by a multi-line skip/display-math
                // block, handle it via normal line continuation below; otherwise advance to
                // the end of the line.
                if let Some(split_pos) =
                    self.find_midline_multiline_skip(nodes, lead_idx + 1, line_end_idx, cur_line)
                {
                    let block = &nodes[split_pos];
                    let block_end = self.line_of(block.range.end.saturating_sub(1).max(block.range.start));
                    let trim_end = trim_end_horiz_ws(self.text, block.range.start);
                    self.close_paragraph_at_inline_shell(cur_line, trim_end);
                    let reason = self.node_skip_reason(block).unwrap_or(SkipReason::Math);
                    let after_block_end =
                        find_same_line_end(nodes, split_pos + 1, self.lines[block_end].end);
                    let block_trailing = &nodes[split_pos + 1..after_block_end];
                    if self.is_block_trailing_nonprose(block_trailing) {
                        self.emit_skip_block(reason, cur_line + 1, block_end);
                        i = after_block_end;
                    } else {
                        self.emit_skip_block(reason, cur_line + 1, block_end.saturating_sub(1));
                        let cs = skip_horiz_ws(self.text, block.range.end);
                        self.pending_prefix = Some((block_end, cs));
                        i = split_pos + 1;
                    }
                } else {
                    let max_line = self.max_line_of_slice(&nodes[i..line_end_idx], cur_line);
                    for l in (cur_line + 1)..=max_line {
                        if self.lines[l].is_blank() {
                            self.flush();
                        } else {
                            self.emit_paragraph_line(l, None);
                        }
                    }
                    i = line_end_idx;
                }
                continue;
            }

            // 10. Ordinary prose paragraph line.
            // Check if a multi-line Skip/Float environment or DisplayMath starts mid-line after prose.
            if let Some(split_pos) =
                self.find_midline_multiline_skip_or_float(nodes, i, line_end_idx, cur_line)
            {
                let block = &nodes[split_pos];
                let block_end =
                    self.line_of(block.range.end.saturating_sub(1).max(block.range.start));
                self.emit_paragraph_line(cur_line, None);
                let trim_end = trim_end_horiz_ws(self.text, block.range.start);
                self.close_paragraph_at_inline_shell(cur_line, trim_end);
                let after_block_end =
                    find_same_line_end(nodes, split_pos + 1, self.lines[block_end].end);
                let block_trailing = &nodes[split_pos + 1..after_block_end];

                if let CstNodeKind::Environment { name, children, .. } = &block.kind
                    && self.classify_env(name) == EnvClass::Float
                {
                    self.project_float(cur_line + 1, block_end, children);
                    i = if self.is_block_trailing_nonprose(block_trailing) {
                        after_block_end
                    } else {
                        split_pos + 1
                    };
                } else {
                    let reason = self.node_skip_reason(block).unwrap_or(SkipReason::Math);
                    if self.is_block_trailing_nonprose(block_trailing) {
                        self.emit_skip_block(reason, cur_line + 1, block_end);
                        i = after_block_end;
                    } else {
                        self.emit_skip_block(reason, cur_line + 1, block_end.saturating_sub(1));
                        let cs = skip_horiz_ws(self.text, block.range.end);
                        self.pending_prefix = Some((block_end, cs));
                        i = split_pos + 1;
                    }
                }
                continue;
            }

            // Emit the line (and any continuation lines covered by an inline multi-line node,
            // e.g. multi-line inline `$...$` or `\textbf{a\nb}`), respecting blank lines.
            let max_line = self.max_line_of_slice(&nodes[i..line_end_idx], cur_line);
            for l in cur_line..=max_line {
                if self.lines[l].is_blank() {
                    self.flush();
                } else {
                    self.emit_paragraph_line(l, None);
                }
            }
            i = line_end_idx;
        }
    }

    /// Project a transparent container (environment, group, or wrapper command),
    /// keeping its opening and closing shells outside translatable `content`.
    fn project_transparent_container(
        &mut self,
        open_start: usize,
        open_end: usize,
        inner_nodes: &[CstNode],
        close_range: Option<Range<usize>>,
    ) {
        let open_first_line = self.line_of(open_start);
        let open_last_line = self.line_of(open_end.saturating_sub(1).max(open_start));

        // Skip any inner nodes strictly before `open_end` (e.g. layout declarations
        // absorbed into a group's opening shell like `{\em`).
        let start_idx = inner_nodes
            .iter()
            .position(|n| n.range.start >= open_end)
            .unwrap_or(inner_nodes.len());
        let body = &inner_nodes[start_idx..];

        let has_content_on_open_line = has_meaningful_on_first_line(body);

        if !has_content_on_open_line {
            self.flush();
            for l in open_first_line..=open_last_line {
                if !self.lines[l].is_blank() {
                    self.emit_skip_line(SkipReason::Markup, l);
                }
            }
        } else {
            if open_first_line < open_last_line {
                self.flush();
                for l in open_first_line..open_last_line {
                    if !self.lines[l].is_blank() {
                        self.emit_skip_line(SkipReason::Markup, l);
                    }
                }
            }
            if self.open_ends_before(open_last_line) {
                self.flush();
            }
            let cs = skip_horiz_ws(self.text, open_end);
            self.pending_prefix = Some(match self.pending_prefix {
                Some((pl, prev_cs)) if pl == open_last_line => (open_last_line, prev_cs.max(cs)),
                _ => (open_last_line, cs),
            });
        }

        self.project_nodes(body);

        if let Some(close) = close_range {
            let close_first_line = self.line_of(close.start);
            let close_last_line = self.line_of(close.end.saturating_sub(1).max(close.start));
            if self.is_open_paragraph_on(close_first_line) {
                self.close_paragraph_at_inline_shell(close_first_line, close.start);
                for l in (close_first_line + 1)..=close_last_line {
                    if !self.lines[l].is_blank() {
                        self.emit_skip_line(SkipReason::Markup, l);
                    }
                }
            } else {
                for l in close_first_line..=close_last_line {
                    if !self.lines[l].is_blank() {
                        self.emit_skip_line(SkipReason::Markup, l);
                    }
                }
            }
        }
    }

    /// Project a float (`figure`, `table`, `wrapfigure`, `threeparttable`, ...):
    /// extract all `\caption`, `\subcaption`, and `\captionof` commands as
    /// [`SegmentKind::Caption`], and skip the remaining non-blank lines as
    /// [`SkipReason::Float`].
    fn project_float(&mut self, start_line: usize, end_line: usize, children: &[CstNode]) {
        self.flush();
        let mut captions = Vec::new();
        collect_float_captions(children, &mut captions);

        let mut cursor_line = start_line;
        for (cap_range, content_range) in captions {
            let first = self.line_of(cap_range.start);
            let last = self.line_of(cap_range.end.saturating_sub(1).max(cap_range.start));
            if first < cursor_line || first > end_line {
                continue;
            }
            let last = last.min(end_line);
            self.emit_float_nonblank(cursor_line, first);
            self.emit_caption(first, last, content_range);
            cursor_line = last + 1;
        }
        self.emit_float_nonblank(cursor_line, end_line + 1);
    }

    fn emit_float_nonblank(&mut self, from_line: usize, to_line_excl: usize) {
        if from_line >= to_line_excl {
            return;
        }
        let first = (from_line..to_line_excl).find(|&l| !self.lines[l].is_blank());
        let last = (from_line..to_line_excl)
            .rev()
            .find(|&l| !self.lines[l].is_blank());
        if let (Some(f), Some(l)) = (first, last) {
            self.emit_skip_block(SkipReason::Float, f, l);
        }
    }

    // ── Classification Helpers ─────────────────────────────────────────

    fn classify_env(&self, name: &str) -> EnvClass {
        let base = name.trim_end_matches('*');
        if let Some(reason) = builtin_skip_env(base) {
            return EnvClass::Skip(reason);
        }
        if is_builtin_float_env(base) {
            return EnvClass::Float;
        }
        match self.preamble.env_role(name) {
            Some(EnvRole::Skip(reason)) => EnvClass::Skip(reason),
            Some(EnvRole::Float) => EnvClass::Float,
            Some(EnvRole::Transparent) | None => EnvClass::Transparent,
        }
    }

    fn node_skip_reason(&self, node: &CstNode) -> Option<SkipReason> {
        match &node.kind {
            CstNodeKind::DisplayMath { .. } => Some(SkipReason::Math),
            CstNodeKind::MakeatBlock { .. } | CstNodeKind::MacroDef { .. } => {
                Some(SkipReason::Markup)
            }
            CstNodeKind::Environment { name, .. } => match self.classify_env(name) {
                EnvClass::Skip(r) => Some(r),
                _ => None,
            },
            _ => None,
        }
    }

    fn find_midline_multiline_skip_or_float(
        &self,
        nodes: &[CstNode],
        from: usize,
        to: usize,
        cur_line: usize,
    ) -> Option<usize> {
        for (offset, n) in nodes[from..to].iter().enumerate() {
            let end_line = self.line_of(n.range.end.saturating_sub(1).max(n.range.start));
            if end_line <= cur_line {
                continue;
            }
            if self.node_skip_reason(n).is_some() {
                return Some(from + offset);
            }
            if let CstNodeKind::Environment { name, .. } = &n.kind
                && self.classify_env(name) == EnvClass::Float
            {
                return Some(from + offset);
            }
        }
        None
    }

    fn find_midline_multiline_skip(
        &self,
        nodes: &[CstNode],
        from: usize,
        to: usize,
        cur_line: usize,
    ) -> Option<usize> {
        for (offset, n) in nodes[from..to].iter().enumerate() {
            let end_line = self.line_of(n.range.end.saturating_sub(1).max(n.range.start));
            if end_line > cur_line && self.node_skip_reason(n).is_some() {
                return Some(from + offset);
            }
        }
        None
    }

    fn max_line_of_slice(&self, slice: &[CstNode], cur_line: usize) -> usize {
        let mut max_line = cur_line;
        for n in slice {
            let nl = self.line_of(n.range.end.saturating_sub(1).max(n.range.start));
            max_line = max_line.max(nl);
        }
        max_line
    }

    /// Advance past leading pure-markup nodes (e.g. `\noindent`, `\small`, `\setlength{...}{...}`,
    /// `\MakeatBlock`, `\MacroDef`, `\\[2pt]`, `\ifdim...\fi`, pure-markup groups) on a line.
    fn leading_markup_prefix_end(&mut self, nodes: &[CstNode], start: usize, end: usize) -> usize {
        let mut idx = start;
        while idx < end {
            if let Some(next) = self.consume_pure_markup_unit(nodes, idx, end) {
                idx = next;
            } else {
                break;
            }
        }
        idx
    }

    /// If `nodes[idx..end]` begins with a pure non-prose markup unit (whitespace,
    /// comment, markup command, `MacroDef`, `MakeatBlock`, `\\[*][dim]`, `\ifdim...\fi`,
    /// or pure-markup group), return the next index past it.
    fn consume_pure_markup_unit(&mut self, nodes: &[CstNode], idx: usize, end: usize) -> Option<usize> {
        let n = &nodes[idx];
        match &n.kind {
            CstNodeKind::Token(TokenKind::Whitespace | TokenKind::Comment) => Some(idx + 1),
            CstNodeKind::Token(TokenKind::ControlSymbol) => {
                // `\\` (possibly followed by `*` and `[2pt]`) is layout markup.
                if &self.text[n.range.clone()] == "\\\\" {
                    let mut next = idx + 1;
                    // Optional `*`
                    if next < end
                        && matches!(nodes[next].kind, CstNodeKind::Token(TokenKind::Text))
                        && &self.text[nodes[next].range.clone()] == "*"
                    {
                        next += 1;
                    }
                    // Optional `[dim]`
                    if next < end && matches!(nodes[next].kind, CstNodeKind::Token(TokenKind::LBracket))
                    {
                        if let Some(close_rel) = nodes[next + 1..end]
                            .iter()
                            .position(|t| matches!(t.kind, CstNodeKind::Token(TokenKind::RBracket)))
                        {
                            next = next + 1 + close_rel + 1;
                        }
                    } else if next < end && matches!(nodes[next].kind, CstNodeKind::BracketGroup { .. })
                    {
                        next += 1;
                    }
                    return Some(next);
                }
                None
            }
            CstNodeKind::MakeatBlock { .. } | CstNodeKind::MacroDef { .. } => Some(idx + 1),
            CstNodeKind::Command { name, args, .. } => {
                // TeX conditionals (`\ifdim`, `\ifnum`, `\ifdefined`, ...) on a single line.
                if matches!(
                    name.as_str(),
                    "ifdim"
                        | "ifnum"
                        | "ifodd"
                        | "ifvoid"
                        | "ifhbox"
                        | "ifvbox"
                        | "ifx"
                        | "ifmmode"
                        | "ifdefined"
                        | "ifdef"
                        | "ifcsdef"
                ) {
                    if let Some(fi_rel) = nodes[idx + 1..end].iter().position(|t| {
                        matches!(&t.kind, CstNodeKind::Command { name, .. } if name == "fi")
                    }) {
                        return Some(idx + 1 + fi_rel + 1);
                    }
                }
                // TeX glue/register assignments (`\hsize\textwidth`, `\linewidth\hsize`,
                // `\vskip 0.625in minus 0.125in`) on the same line.
                if matches!(name.as_str(), "hsize" | "vsize" | "linewidth" | "textwidth")
                    && idx + 1 < end
                    && matches!(
                        &nodes[idx + 1].kind,
                        CstNodeKind::Command { name, .. }
                            if matches!(name.as_str(), "hsize" | "vsize" | "linewidth" | "textwidth")
                    )
                {
                    return Some(idx + 2);
                }
                if matches!(name.as_str(), "vskip" | "hskip") {
                    // Consume glue tokens (`0.625in plus 0.5fil minus 0.125in`) up to next command/newline.
                    let mut next = idx + 1;
                    while next < end {
                        match &nodes[next].kind {
                            CstNodeKind::Token(TokenKind::Whitespace | TokenKind::Comment) => {
                                next += 1;
                            }
                            CstNodeKind::Token(TokenKind::Text)
                                if is_tex_glue_text(&self.text[nodes[next].range.clone()]) =>
                            {
                                next += 1;
                            }
                            _ => break,
                        }
                    }
                    return Some(next);
                }
                if self.is_pure_markup_command(name, args) {
                    return Some(idx + 1);
                }
                None
            }
            CstNodeKind::Group { children, .. } | CstNodeKind::BeginEndGroup { children, .. } => {
                if matches!(
                    self.classify_container_body(children),
                    BodyClass::PureMarkup { .. }
                ) {
                    return Some(idx + 1);
                }
                None
            }
            _ => None,
        }
    }

    fn is_pure_markup_command(&self, name: &str, args: &[CommandArg]) -> bool {
        if is_markup_with_args(name) {
            return true;
        }
        if is_markup_declaration(name) {
            // `\small{prose}` is prose (parsed as Command("small") + Group),
            // whereas bare `\small` has no args.
            return args.is_empty();
        }
        match self.preamble.macro_role(name) {
            Some(MacroRole::LayoutDeclaration) => args.is_empty(),
            Some(MacroRole::OpaqueMarkup) => true,
            _ => false,
        }
    }

    fn node_has_graphics(&self, node: &CstNode) -> bool {
        match &node.kind {
            CstNodeKind::Command { name, .. } => {
                matches!(name.as_str(), "includegraphics" | "sbox" | "savebox" | "usebox")
            }
            CstNodeKind::Group { children, .. }
            | CstNodeKind::BeginEndGroup { children, .. }
            | CstNodeKind::Environment { children, .. } => {
                children.iter().any(|c| self.node_has_graphics(c))
            }
            _ => false,
        }
    }

    /// Trailing nodes allowed after a heading/caption on the same line:
    /// whitespace, `\label{...}`, and `%` comments.
    fn is_heading_trailing_noise(&self, slice: &[CstNode]) -> bool {
        slice.iter().all(|n| match &n.kind {
            CstNodeKind::Token(TokenKind::Whitespace | TokenKind::Comment) => true,
            CstNodeKind::Command { name, .. } if name == "label" => true,
            _ => false,
        })
    }

    /// Trailing nodes on the closing line of a block construct that contain NO prose
    /// (whitespace, comments, pure markup commands like `\hfill\figonesep\hfill`,
    /// stray closing shells).
    fn is_block_trailing_nonprose(&mut self, slice: &[CstNode]) -> bool {
        let mut idx = 0;
        while idx < slice.len() {
            if let Some(next) = self.consume_pure_markup_unit(slice, idx, slice.len()) {
                idx = next;
            } else {
                return false;
            }
        }
        true
    }

    /// Classify the interior of a `Group`, `BeginEndGroup`, wrapper `Command`,
    /// or layout `Environment`. Memoized per slice so deeply nested groups stay O(N).
    fn classify_container_body(&mut self, children: &[CstNode]) -> BodyClass {
        let key = (children.as_ptr() as usize, children.len());
        if let Some(&cached) = self.body_class_cache.get(&key) {
            return cached;
        }
        let res = self.classify_container_body_uncached(children);
        self.body_class_cache.insert(key, res);
        res
    }

    fn classify_container_body_uncached(&mut self, children: &[CstNode]) -> BodyClass {
        let mut skip_reason: Option<SkipReason> = None;
        let mut has_float = false;
        let mut has_blocks = false;
        let mut has_prose = false;
        let mut has_bare_unknown_cmd = false;
        let mut has_graphics = false;
        let mut prev_was_newline = false;

        let mut i = 0;
        while i < children.len() {
            let n = &children[i];
            match &n.kind {
                CstNodeKind::Token(TokenKind::Whitespace) => {
                    i += 1;
                    continue;
                }
                CstNodeKind::Token(TokenKind::Newline) => {
                    if prev_was_newline {
                        // Blank line inside container -> multi-paragraph block container!
                        has_blocks = true;
                    }
                    prev_was_newline = true;
                    i += 1;
                    continue;
                }
                CstNodeKind::Token(TokenKind::Comment) => {
                    // Standalone comment line inside a container is a block boundary.
                    if prev_was_newline || i == 0 {
                        has_blocks = true;
                    }
                    i += 1;
                    continue;
                }
                _ => {
                    prev_was_newline = false;
                }
            }

            // Pure markup unit (skip Group/BeginEndGroup here since they are
            // handled directly in the match below in a single pass).
            if !matches!(
                n.kind,
                CstNodeKind::Group { .. } | CstNodeKind::BeginEndGroup { .. }
            ) && let Some(next) = self.consume_pure_markup_unit(children, i, children.len())
            {
                for u in &children[i..next] {
                    if self.node_has_graphics(u) {
                        has_graphics = true;
                    }
                    // A standalone markup line like `\smallskip` splits paragraphs inside a box.
                    if matches!(
                        &u.kind,
                        CstNodeKind::Command { name, .. }
                            if matches!(name.as_str(), "smallskip" | "medskip" | "bigskip" | "vspace")
                    ) {
                        has_blocks = true;
                    }
                }
                i = next;
                continue;
            }

            match &n.kind {
                CstNodeKind::DisplayMath { .. } => {
                    has_blocks = true;
                    skip_reason.get_or_insert(SkipReason::Math);
                }
                CstNodeKind::Environment {
                    name,
                    children: env_children,
                    ..
                } => {
                    has_blocks = true;
                    match self.classify_env(name) {
                        EnvClass::Skip(r) => {
                            skip_reason.get_or_insert(r);
                        }
                        EnvClass::Float => {
                            has_float = true;
                        }
                        EnvClass::Transparent => {
                            if matches!(
                                name.trim_end_matches('*'),
                                "minipage" | "center" | "flushleft" | "flushright" | "samepage"
                            ) {
                                match self.classify_container_body(env_children) {
                                    BodyClass::PureMarkup {
                                        has_graphics: inner_g,
                                    } => {
                                        has_graphics |= inner_g;
                                    }
                                    BodyClass::WrappedSkip(r) => {
                                        skip_reason.get_or_insert(r);
                                    }
                                    BodyClass::WrappedFloat => {
                                        has_float = true;
                                    }
                                    BodyClass::HasBlocks | BodyClass::SingleProse => {
                                        has_prose = true;
                                    }
                                }
                            } else {
                                has_prose = true;
                            }
                        }
                    }
                }
                CstNodeKind::Command { name, args, .. } => {
                    if heading_command(n).is_some()
                        || caption_command(n).is_some()
                        || name == "item"
                    {
                        has_blocks = true;
                        has_prose = true;
                    } else if let Some(wrap) = self.wrapper_command_body(n) {
                        match self.classify_container_body(wrap.body_children) {
                            BodyClass::PureMarkup {
                                has_graphics: inner_g,
                            } if wrap.skip_if_pure_markup => {
                                has_graphics |= inner_g;
                            }
                            BodyClass::WrappedSkip(r) => {
                                has_blocks = true;
                                skip_reason.get_or_insert(r);
                            }
                            BodyClass::WrappedFloat => {
                                has_blocks = true;
                                has_float = true;
                            }
                            BodyClass::HasBlocks => {
                                has_blocks = true;
                                has_prose = true;
                            }
                            BodyClass::SingleProse | BodyClass::PureMarkup { .. } => {
                                has_prose = true;
                            }
                        }
                    } else if args.is_empty() && !is_protected_command(name) {
                        // A bare 0-arg unknown command (e.g. `\smalleq` without a
                        // preamble definition) acts as a layout declaration when it
                        // wraps a skip/float block with no prose siblings.
                        has_bare_unknown_cmd = true;
                    } else {
                        has_prose = true;
                    }
                }
                CstNodeKind::Group {
                    children: inner, ..
                }
                | CstNodeKind::BeginEndGroup {
                    children: inner, ..
                } => match self.classify_container_body(inner) {
                    BodyClass::PureMarkup {
                        has_graphics: inner_g,
                    } => {
                        has_graphics |= inner_g;
                    }
                    BodyClass::WrappedSkip(r) => {
                        has_blocks = true;
                        skip_reason.get_or_insert(r);
                    }
                    BodyClass::WrappedFloat => {
                        has_blocks = true;
                        has_float = true;
                    }
                    BodyClass::HasBlocks => {
                        has_blocks = true;
                        has_prose = true;
                    }
                    BodyClass::SingleProse => {
                        has_prose = true;
                    }
                },
                _ => {
                    has_prose = true;
                }
            }

            i += 1;
        }

        if has_prose {
            if has_blocks {
                BodyClass::HasBlocks
            } else {
                BodyClass::SingleProse
            }
        } else if has_float {
            BodyClass::WrappedFloat
        } else if let Some(r) = skip_reason {
            BodyClass::WrappedSkip(r)
        } else if has_bare_unknown_cmd {
            BodyClass::SingleProse
        } else {
            BodyClass::PureMarkup { has_graphics }
        }
    }

    /// For a `{ ... }` or `\begingroup ... \endgroup` being unwrapped, advance
    /// the opening shell past any immediately leading layout declarations on the
    /// SAME line (e.g. `{\em\n`, `{\small\n`, `{\raggedright\n`).
    fn group_open_shell_end(&mut self, open_end: usize, children: &[CstNode]) -> usize {
        let open_line = self.line_of(open_end);
        let line_end = self.lines[open_line].end;
        let same_line_end = find_same_line_end(children, 0, line_end);
        let prefix_end = self.leading_markup_prefix_end(children, 0, same_line_end);
        if prefix_end > 0 {
            children[prefix_end - 1].range.end
        } else {
            open_end
        }
    }

    /// True if nothing translatable follows `open_end` (after any layout declarations)
    /// on the opening line.
    fn is_standalone_open_line(&mut self, open_end: usize, children: &[CstNode]) -> bool {
        let shell_end = self.group_open_shell_end(open_end, children);
        let start_idx = children
            .iter()
            .position(|n| n.range.start >= shell_end)
            .unwrap_or(children.len());
        !has_meaningful_on_first_line(&children[start_idx..])
    }

    /// True if `close` (`}` or `\endgroup`) sits on its own line (only whitespace
    /// precedes it on its line).
    fn is_standalone_close_line(&self, close: &Range<usize>) -> bool {
        let l = self.line_of(close.start);
        self.text[self.lines[l].start..close.start]
            .trim()
            .is_empty()
    }

    /// If `node` is a wrapper command with a braced body argument (either known
    /// box/styling wrapper, `PreambleIndex::TransparentWrapper`, or an unknown
    /// command taking a `{...}` body), return details of its body argument.
    fn wrapper_command_body<'n>(&self, node: &'n CstNode) -> Option<WrapperBody<'n>> {
        let CstNodeKind::Command {
            name,
            children,
            args,
            ..
        } = &node.kind
        else {
            return None;
        };

        // Never unwrap protected commands, headings, captions, math macros, or opaque macros.
        if name == "twocolumn" {
            let opt = args.iter().find(|a| a.kind == ArgKind::Optional)?;
            let brk = children.get(opt.child_index)?;
            let CstNodeKind::BracketGroup {
                open,
                children: brk_children,
                close,
            } = &brk.kind
            else {
                return None;
            };
            return Some(WrapperBody {
                body_open_end: open.end,
                body_children: brk_children,
                body_close: close.clone(),
                skip_if_pure_markup: true,
            });
        }

        if is_protected_command(name)
            || heading_level(name).is_some()
            || matches!(name.as_str(), "caption" | "subcaption" | "captionof" | "item")
            || is_markup_with_args(name)
            || is_markup_declaration(name)
            || matches!(
                self.preamble.macro_role(name),
                Some(MacroRole::Math | MacroRole::OpaqueMarkup | MacroRole::LayoutDeclaration)
            )
        {
            return None;
        }

        let req_args: Vec<&CommandArg> = args
            .iter()
            .filter(|a| a.kind == ArgKind::Required)
            .collect();
        if req_args.is_empty() {
            return None;
        }

        let (body_req_idx, skip_if_pure_markup) =
            if let Some(MacroRole::TransparentWrapper { text_arg_index }) =
                self.preamble.macro_role(name)
            {
                (text_arg_index.min(req_args.len() - 1), false)
            } else {
                match name.as_str() {
                    "resizebox" => (2, true),
                    "fcolorbox" => (2, true),
                    "colorbox" | "textcolor" | "scalebox" | "rotatebox" | "raisebox"
                    | "adjustbox" | "parbox" => (1, name != "textcolor"),
                    "fbox" | "mbox" | "makebox" | "framebox" | "centerline" | "vbox" | "hbox"
                    | "vtop" => (0, true),
                    "textbf" | "textit" | "emph" | "textrm" | "textsf" | "texttt" | "textmd"
                    | "textup" | "textsl" | "textsc" | "underline" | "uline" | "enquote" => {
                        (0, false)
                    }
                    // Unknown command (e.g. `\revised{...}` when preamble is unavailable):
                    // assume the last required `{...}` argument is the body.
                    _ => (req_args.len() - 1, false),
                }
            };

        let arg = *req_args.get(body_req_idx)?;
        let grp = children.get(arg.child_index)?;
        let CstNodeKind::Group {
            open,
            children: body_children,
            close,
        } = &grp.kind
        else {
            return None;
        };

        Some(WrapperBody {
            body_open_end: open.end,
            body_children,
            body_close: close.clone(),
            skip_if_pure_markup,
        })
    }
    /// True if a heading/title command contains a skipped table/float/code environment
    /// (e.g. `\icmltitle{\texorpdfstring{...\begin{tabular}...}{...}}`), in which case
    /// emitting it as a translatable heading would leak raw tabular markup.
    fn heading_contains_table_or_skip_env(&self, node: &CstNode) -> bool {
        match &node.kind {
            CstNodeKind::Environment { name, .. } => matches!(
                self.classify_env(name),
                EnvClass::Skip(SkipReason::Table | SkipReason::Code | SkipReason::Float)
                    | EnvClass::Float
            ),
            CstNodeKind::Command { children, .. }
            | CstNodeKind::Group { children, .. }
            | CstNodeKind::BracketGroup { children, .. }
            | CstNodeKind::BeginEndGroup { children, .. } => children
                .iter()
                .any(|c| self.heading_contains_table_or_skip_env(c)),
            _ => false,
        }
    }
}

struct WrapperBody<'a> {
    body_open_end: usize,
    body_children: &'a [CstNode],
    body_close: Option<Range<usize>>,
    skip_if_pure_markup: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnvClass {
    Skip(SkipReason),
    Float,
    Transparent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyClass {
    PureMarkup { has_graphics: bool },
    WrappedSkip(SkipReason),
    WrappedFloat,
    HasBlocks,
    SingleProse,
}

/// Find the end index in `nodes` of all nodes starting on or before `line_end`
/// (stopping before any `Newline` token).
fn find_same_line_end(nodes: &[CstNode], from: usize, line_end: usize) -> usize {
    let mut k = from;
    while k < nodes.len() {
        if matches!(nodes[k].kind, CstNodeKind::Token(TokenKind::Newline)) {
            break;
        }
        if nodes[k].range.start > line_end {
            break;
        }
        k += 1;
    }
    k
}

/// True if `nodes` contains any non-whitespace, non-comment node before the first `Newline`.
fn has_meaningful_on_first_line(nodes: &[CstNode]) -> bool {
    for n in nodes {
        match n.kind {
            CstNodeKind::Token(TokenKind::Newline) => return false,
            CstNodeKind::Token(TokenKind::Whitespace | TokenKind::Comment) => continue,
            _ => return true,
        }
    }
    false
}

/// Collect `(full_cmd_range, body_inner_range)` for every `\caption`, `\subcaption`,
/// and `\captionof` inside a float, descending through groups and transparent
/// containers while skipping math/tabular/verbatim/MacroDef/MakeatBlock subtrees.
fn collect_float_captions(nodes: &[CstNode], out: &mut Vec<(Range<usize>, Range<usize>)>) {
    for n in nodes {
        if let Some(body) = caption_command(n) {
            out.push((n.range.clone(), body));
            continue;
        }
        match &n.kind {
            CstNodeKind::Group { children, .. }
            | CstNodeKind::BeginEndGroup { children, .. } => {
                collect_float_captions(children, out);
            }
            CstNodeKind::Environment {
                name,
                children,
                raw_body,
                ..
            } => {
                if !raw_body && builtin_skip_env(name.trim_end_matches('*')).is_none() {
                    collect_float_captions(children, out);
                }
            }
            CstNodeKind::Command {
                name,
                children,
                args,
                ..
            } if matches!(
                name.as_str(),
                "resizebox" | "scalebox" | "adjustbox" | "parbox" | "fcolorbox" | "colorbox"
            ) =>
            {
                if let Some(last_req) = args.iter().rev().find(|a| a.kind == ArgKind::Required)
                    && let Some(CstNode {
                        kind: CstNodeKind::Group { children: inner, .. },
                        ..
                    }) = children.get(last_req.child_index)
                {
                    collect_float_captions(inner, out);
                }
            }
            _ => {}
        }
    }
}

fn heading_level(name: &str) -> Option<u8> {
    match name {
        "title" | "icmltitle" | "part" | "chapter" => Some(1),
        "subtitle" | "section" => Some(2),
        "subsection" => Some(3),
        "subsubsection" => Some(4),
        "paragraph" => Some(5),
        "subparagraph" => Some(6),
        _ => None,
    }
}

fn is_tex_glue_text(s: &str) -> bool {
    s.split_whitespace().all(|tok| {
        matches!(tok, "plus" | "minus")
            || tok
                .trim_start_matches(['+', '-'])
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit() || c == '.')
    })
}

fn heading_command(node: &CstNode) -> Option<(u8, Range<usize>)> {
    let CstNodeKind::Command {
        name,
        children,
        args,
        ..
    } = &node.kind
    else {
        return None;
    };
    let level = heading_level(name)?;
    let req = args.iter().find(|a| a.kind == ArgKind::Required)?;
    // Require the heading's `{...}` group to be properly closed.
    if let Some(CstNode {
        kind: CstNodeKind::Group { close: Some(_), .. },
        ..
    }) = children.get(req.child_index)
    {
        Some((level, req.inner_range.clone()))
    } else {
        None
    }
}

fn caption_command(node: &CstNode) -> Option<Range<usize>> {
    let CstNodeKind::Command {
        name,
        children,
        args,
        ..
    } = &node.kind
    else {
        return None;
    };
    let req_index = match name.as_str() {
        "caption" | "subcaption" => 0,
        "captionof" => 1,
        _ => return None,
    };
    let req = args
        .iter()
        .filter(|a| a.kind == ArgKind::Required)
        .nth(req_index)?;
    if let Some(CstNode {
        kind: CstNodeKind::Group { close: Some(_), .. },
        ..
    }) = children.get(req.child_index)
    {
        Some(req.inner_range.clone())
    } else {
        None
    }
}

fn is_end_document_cmd(node: &CstNode, source: &str) -> bool {
    let CstNodeKind::Command { name, args, .. } = &node.kind else {
        return false;
    };
    if name != "end" {
        return false;
    }
    args.iter()
        .find(|a| a.kind == ArgKind::Required)
        .is_some_and(|a| source[a.inner_range.clone()].trim() == "document")
}

/// Strip at most one trailing `\r?\n[ \t]*` from `text[start..end]`.
fn strip_one_trailing_newline_indent(text: &str, start: usize, end: usize) -> usize {
    let slice = &text[start..end];
    let without_ws = slice.trim_end_matches([' ', '\t']);
    if let Some(before_nl) = without_ws
        .strip_suffix("\r\n")
        .or_else(|| without_ws.strip_suffix('\n'))
    {
        start + before_nl.len()
    } else {
        end
    }
}

fn skip_horiz_ws(text: &str, mut pos: usize) -> usize {
    let b = text.as_bytes();
    while pos < b.len() && matches!(b[pos], b' ' | b'\t') {
        pos += 1;
    }
    pos
}

fn trim_end_horiz_ws(text: &str, mut pos: usize) -> usize {
    let b = text.as_bytes();
    while pos > 0 && matches!(b[pos - 1], b' ' | b'\t') {
        pos -= 1;
    }
    pos
}

// ── Built-in Environment & Command Tables ──────────────────────────────

fn builtin_skip_env(base: &str) -> Option<SkipReason> {
    match base {
        // Math environments
        "equation" | "align" | "alignat" | "xalignat" | "xxalignat" | "gather" | "multline"
        | "flalign" | "eqnarray" | "displaymath" | "math" | "subequations" | "empheq"
        | "IEEEeqnarray" | "dmath" | "dgroup" | "dseries" | "darray" | "numcases"
        | "subnumcases" | "cases" | "dcases" | "rcases" | "drcases" | "aligned" | "alignedat"
        | "gathered" | "split" | "matrix" | "pmatrix" | "bmatrix" | "Bmatrix" | "vmatrix"
        | "Vmatrix" | "smallmatrix" | "psmallmatrix" | "bsmallmatrix" => Some(SkipReason::Math),
        // Table environments
        "tabular" | "tabularx" | "tabulary" | "longtable" | "supertabular" | "xtabular"
        | "mpsupertabular" | "mpxtabular" | "array" | "blkarray" | "nicematrix"
        | "NiceTabular" | "NiceTabularX" | "NiceArray" | "talltblr" | "longtblr" | "tblr"
        | "tabu" | "longtabu" | "deluxetable" => Some(SkipReason::Table),
        // Code / algorithm / verbatim environments
        "algorithm" | "algorithmic" | "algorithm2e" | "algpseudocode" | "verbatim" | "Verbatim"
        | "BVerbatim" | "LVerbatim" | "lstlisting" | "minted" | "filecontents" | "pycode"
        | "luacode" => Some(SkipReason::Code),
        // Comment environment
        "comment" => Some(SkipReason::Comment),
        // Graphics / picture environments
        "tikzpicture" | "pgfpicture" | "pspicture" | "circuitikz" | "axis" => {
            Some(SkipReason::Float)
        }
        // Bibliography environment
        "thebibliography" => Some(SkipReason::Markup),
        _ => None,
    }
}

fn is_builtin_float_env(base: &str) -> bool {
    matches!(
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
            | "marginfigure"
            | "margintable"
            | "figurehere"
            | "tablehere"
    )
}

fn is_markup_with_args(name: &str) -> bool {
    matches!(
        name,
        "begin"
            | "end"
            | "label"
            | "includegraphics"
            | "input"
            | "include"
            | "vspace"
            | "hspace"
            | "vskip"
            | "hskip"
            | "setlength"
            | "addtolength"
            | "setcounter"
            | "addtocounter"
            | "stepcounter"
            | "refstepcounter"
            | "renewcommand"
            | "newcommand"
            | "providecommand"
            | "thispagestyle"
            | "pagestyle"
            | "bibliographystyle"
            | "bibliography"
            | "printbibliography"
            | "addbibresource"
            | "nocite"
            | "graphicspath"
            | "cline"
            | "pagebreak"
            | "nopagebreak"
            | "linebreak"
            | "nolinebreak"
            | "captionsetup"
            | "definecolor"
            | "colorlet"
            | "color"
            | "pagecolor"
            | "rowcolor"
            | "rowcolors"
            | "crefalias"
            | "crefname"
            | "Crefname"
            | "numberwithin"
            | "counterwithin"
            | "linespread"
            | "setstretch"
            | "fontsize"
            | "fontfamily"
            | "fontseries"
            | "fontshape"
            | "fontencoding"
            | "usefont"
            | "sbox"
            | "savebox"
            | "usebox"
            | "newsavebox"
            | "newlength"
            | "newcounter"
            | "hypersetup"
            | "lstset"
            | "tikzset"
            | "pgfplotsset"
            | "geometry"
            | "usepackage"
            | "RequirePackage"
            | "documentclass"
            | "setcitestyle"
            | "BeforeBeginEnvironment"
            | "AfterEndEnvironment"
            | "AtBeginEnvironment"
            | "AtEndEnvironment"
            | "fancyhead"
            | "fancyfoot"
            | "icmltitlerunning"
            | "icmlsetsymbol"
            | "icmlauthor"
            | "icmlaffiliation"
            | "icmlcorrespondingauthor"
            | "icmlkeywords"
            | "printAffiliationsAndNotice"
            | "author"
            | "affil"
            | "affiliation"
            | "institute"
            | "address"
            | "date"
            | "email"
            | "ead"
            | "cormark"
            | "cortext"
            | "fnmark"
            | "fntext"
            | "tnotemark"
            | "tnotetext"
            | "shortauthors"
            | "shorttitle"
            | "thanks"
    )
}

fn is_markup_declaration(name: &str) -> bool {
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
            | "twocolumn"
            | "frontmatter"
            | "mainmatter"
            | "backmatter"
            | "balance"
            | "nobalance"
            | "FloatBarrier"
            | "begingroup"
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
            | "iclrfinalcopy"
            | "cvprfinalcopy"
            | "endinput"
            | "fi"
            | "else"
    )
}

// ── Protected Span Projection (`spans_latex_cst`) ──────────────────────

pub(crate) fn project_spans(
    text: &str,
    cst: &CstDocument,
    preamble: &PreambleIndex,
) -> Vec<Span> {
    let mut out = Vec::new();
    collect_spans(text, &cst.nodes, preamble, &mut out);
    out
}

fn collect_spans(
    text: &str,
    nodes: &[CstNode],
    preamble: &PreambleIndex,
    out: &mut Vec<Span>,
) {
    for node in nodes {
        match &node.kind {
            CstNodeKind::InlineMath { .. } | CstNodeKind::DisplayMath { .. } => {
                out.push(Span {
                    range: node.range.clone(),
                    kind: SpanKind::Math,
                });
            }
            CstNodeKind::Token(TokenKind::Verb) => {
                out.push(Span {
                    range: node.range.clone(),
                    kind: SpanKind::Code,
                });
            }
            CstNodeKind::Token(TokenKind::Comment) => {
                out.push(Span {
                    range: node.range.clone(),
                    kind: SpanKind::Comment,
                });
            }
            CstNodeKind::Token(TokenKind::Text) => {
                collect_placeholder_literals(text, &node.range, out);
            }
            CstNodeKind::Token(TokenKind::Raw) => {
                // Fallback for unclosed raw/URL nodes: protect any unescaped `%`
                // comments so Protector::restore(mask(s)) == s ALWAYS holds.
                collect_raw_fallback_spans(text, &node.range, out);
            }
            CstNodeKind::Environment {
                name,
                children,
                end_range,
                raw_body,
                ..
            } => {
                let skip = builtin_skip_env(name.trim_end_matches('*')).or_else(|| {
                    match preamble.env_role(name) {
                        Some(EnvRole::Skip(r)) => Some(r),
                        _ => None,
                    }
                });
                if end_range.is_some() {
                    match skip {
                        Some(SkipReason::Math) => {
                            out.push(Span {
                                range: node.range.clone(),
                                kind: SpanKind::Math,
                            });
                            continue;
                        }
                        Some(SkipReason::Code) if *raw_body => {
                            out.push(Span {
                                range: node.range.clone(),
                                kind: SpanKind::Code,
                            });
                            continue;
                        }
                        Some(SkipReason::Comment) if *raw_body => {
                            out.push(Span {
                                range: node.range.clone(),
                                kind: SpanKind::Comment,
                            });
                            continue;
                        }
                        Some(SkipReason::Float) if *raw_body => {
                            out.push(Span {
                                range: node.range.clone(),
                                kind: SpanKind::Command,
                            });
                            continue;
                        }
                        Some(SkipReason::Table) => {
                            out.push(Span {
                                range: node.range.clone(),
                                kind: SpanKind::Command,
                            });
                            continue;
                        }
                        _ => {}
                    }
                }
                collect_spans(text, children, preamble, out);
            }
            CstNodeKind::Command {
                name,
                children,
                args,
                ..
            } => {
                if let Some(protected_req_count) = protected_required_args(name) {
                    let req_args: Vec<&CommandArg> = args
                        .iter()
                        .filter(|a| a.kind == ArgKind::Required)
                        .collect();
                    if req_args.len() >= protected_req_count {
                        let last_protected = req_args[protected_req_count - 1];
                        // Require properly closed `{...}` argument.
                        let closed = matches!(
                            children.get(last_protected.child_index),
                            Some(CstNode {
                                kind: CstNodeKind::Group { close: Some(_), .. },
                                ..
                            })
                        );
                        if closed {
                            out.push(Span {
                                range: node.range.start..last_protected.range.end,
                                kind: SpanKind::Command,
                            });
                            // For `\href{url}{link text}`, recurse into `{link text}`
                            // (and any subsequent children) so math/refs inside the link
                            // text are still protected while the link text remains translatable!
                            let next_child = last_protected.child_index + 1;
                            if next_child < children.len() {
                                collect_spans(text, &children[next_child..], preamble, out);
                            }
                            continue;
                        }
                    }
                }
                collect_spans(text, children, preamble, out);
            }
            CstNodeKind::Group { children, .. }
            | CstNodeKind::BracketGroup { children, .. }
            | CstNodeKind::BeginEndGroup { children, .. }
            | CstNodeKind::MakeatBlock { children, .. }
            | CstNodeKind::MacroDef { children, .. } => {
                collect_spans(text, children, preamble, out);
            }
            CstNodeKind::Token(_) => {}
        }
    }
}

fn collect_raw_fallback_spans(text: &str, range: &Range<usize>, out: &mut Vec<Span>) {
    let bytes = text.as_bytes();
    let mut i = range.start;
    while i < range.end {
        if bytes[i] == b'\\' {
            let step = text[i + 1..].chars().next().map_or(0, char::len_utf8);
            i += 1 + step;
            continue;
        }
        if bytes[i] == b'%' {
            let start = i;
            while i < range.end && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            out.push(Span {
                range: start..i,
                kind: SpanKind::Comment,
            });
            continue;
        }
        if bytes[i] == 0xE2
            && let Some((len, _)) = placeholder_at(&text[i..range.end])
        {
            out.push(Span {
                range: i..(i + len),
                kind: SpanKind::Literal,
            });
            i += len;
            continue;
        }
        i += 1;
    }
}

fn collect_placeholder_literals(text: &str, range: &Range<usize>, out: &mut Vec<Span>) {
    let slice = &text[range.clone()];
    if !slice.contains(OPEN) {
        return;
    }
    let mut rel = 0usize;
    while let Some(found) = slice[rel..].find(OPEN) {
        let pos = rel + found;
        if let Some((len, _)) = placeholder_at(&slice[pos..]) {
            out.push(Span {
                range: (range.start + pos)..(range.start + pos + len),
                kind: SpanKind::Literal,
            });
            rel = pos + len;
        } else {
            rel = pos + OPEN.len_utf8();
        }
    }
}

fn is_protected_command(name: &str) -> bool {
    protected_required_args(name).is_some()
}

/// Number of required `{...}` arguments protected together with `name`.
/// `\href` protects only its first required `{url}` argument, keeping `{text}` translatable.
fn protected_required_args(name: &str) -> Option<usize> {
    match name {
        "cite" | "citep" | "citet" | "citealp" | "citealt" | "citeauthor" | "citeyear"
        | "citeyearpar" | "citenum" | "Cite" | "Citep" | "Citet" | "Citealp" | "Citealt"
        | "Citeauthor" | "parencite" | "Parencite" | "textcite" | "Textcite" | "autocite"
        | "Autocite" | "footcite" | "smartcite" | "supercite" | "nocite" | "ref" | "eqref"
        | "autoref" | "Autoref" | "cref" | "Cref" | "cpageref" | "Cpageref" | "pageref"
        | "nameref" | "vref" | "Vref" | "label" | "url" | "nolinkurl" | "href" => Some(1),
        "crefrange" | "Crefrange" | "cpagerefrange" => Some(2),
        _ => None,
    }
}
