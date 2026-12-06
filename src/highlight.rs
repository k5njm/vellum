use crate::markdown::parse_inline_spans;
use crate::theme::{mono_font_id, ThemePalette};
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontFamily, FontId, Stroke};
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Style, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CodeCacheKey {
    code_hash: u64,
    code_len: usize,
    lang_hash: u64,
    is_dark: bool,
    font_size_bits: u32,
    wrap_width_bits: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SourceCacheKey {
    source_hash: u64,
    source_len: usize,
    palette_sig: u64,
    font_size_bits: u32,
    wrap_width_bits: u32,
}

const MAX_HIGHLIGHT_CACHE_ENTRIES: usize = 128;
const MAX_SOURCE_CACHE_ENTRIES: usize = 16;

pub struct CodeHighlighter {
    pub syntax_set: SyntaxSet,
    pub theme_set: ThemeSet,
    cache: RefCell<HashMap<CodeCacheKey, LayoutJob>>,
    source_cache: RefCell<HashMap<SourceCacheKey, LayoutJob>>,
}

impl CodeHighlighter {
    pub fn new() -> Self {
        Self {
            syntax_set: SyntaxSet::load_defaults_newlines(),
            theme_set: ThemeSet::load_defaults(),
            cache: RefCell::new(HashMap::new()),
            source_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn theme_name(&self, is_dark: bool) -> &'static str {
        if is_dark {
            "base16-ocean.dark"
        } else {
            "base16-ocean.light"
        }
    }

    pub fn layout_code(
        &self,
        code: &str,
        lang: &str,
        font_size: f32,
        wrap_width: f32,
        palette: &ThemePalette,
    ) -> LayoutJob {
        if code.is_empty() {
            let mut job = LayoutJob::default();
            job.wrap.max_width = wrap_width;
            return job;
        }

        let key = CodeCacheKey {
            code_hash: hash_str(code),
            code_len: code.len(),
            lang_hash: hash_str(lang.trim()),
            is_dark: palette.is_dark,
            font_size_bits: font_size.to_bits(),
            wrap_width_bits: wrap_width.round().to_bits(),
        };
        if let Some(cached) = self.cache.borrow().get(&key) {
            return cached.clone();
        }

        let mut job = LayoutJob::default();
        job.wrap.max_width = wrap_width;

        let syntax = if lang.trim().is_empty() {
            self.syntax_set.find_syntax_plain_text()
        } else {
            self.syntax_set
                .find_syntax_by_token(lang.trim())
                .or_else(|| self.syntax_set.find_syntax_by_extension(lang.trim()))
                .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text())
        };

        let theme = &self.theme_set.themes[self.theme_name(palette.is_dark)];
        let mut h = HighlightLines::new(syntax, theme);
        let font_id = FontId::new(font_size, FontFamily::Monospace);

        for line in LinesWithEndings::from(code) {
            match h.highlight_line(line, &self.syntax_set) {
                Ok(ranges) => {
                    for (style, text) in ranges {
                        job.append(
                            text,
                            0.0,
                            TextFormat {
                                font_id: font_id.clone(),
                                color: syntect_to_egui(style),
                                ..Default::default()
                            },
                        );
                    }
                }
                Err(_) => {
                    job.append(
                        line,
                        0.0,
                        TextFormat {
                            font_id: font_id.clone(),
                            color: palette.fg,
                            ..Default::default()
                        },
                    );
                }
            }
        }

        let mut cache = self.cache.borrow_mut();
        if cache.len() >= MAX_HIGHLIGHT_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(key, job.clone());

        job
    }

    /// Highlights Markdown source in Omawrite-style live-formatted Code mode (`Ctrl+/`):
    /// preserves every raw byte 1:1 (exact cursor alignment) while dimming syntax markers
    /// (`#`, `**`, `*`, `_`, `` ` ``, `-`) and styling headings, bold, italic, multi-backtick
    /// inline code pills, links, blockquotes, tables, and fenced code blocks (`` ``` `` / `~~~`).
    /// Results are cached per `(source, wrap_width, font_size, palette)`.
    pub fn layout_markdown_source(
        &self,
        source: &str,
        font_size: f32,
        wrap_width: f32,
        palette: &ThemePalette,
    ) -> LayoutJob {
        let line_height = Some(font_size * 1.65);

        if source.is_empty() {
            let mut job = LayoutJob::default();
            job.wrap.max_width = wrap_width;
            job.append(
                "",
                0.0,
                TextFormat {
                    font_id: mono_font_id(font_size, false, false),
                    color: palette.fg,
                    line_height,
                    ..Default::default()
                },
            );
            return job;
        }

        let key = SourceCacheKey {
            source_hash: hash_str(source),
            source_len: source.len(),
            palette_sig: palette.signature(),
            font_size_bits: font_size.to_bits(),
            wrap_width_bits: wrap_width.round().to_bits(),
        };
        if let Some(cached) = self.source_cache.borrow().get(&key) {
            return cached.clone();
        }

        let mut job = LayoutJob::default();
        job.wrap.max_width = wrap_width;

        let syntax_dim = palette.fg_dim.gamma_multiply(0.85);
        let code_pill_bg = if palette.is_dark {
            palette.selection
        } else {
            palette.bg_light
        };
        let fence_bg = palette.bg_dark;

        // Track CommonMark fence state: Some((fence_byte, fence_len))
        let mut active_fence: Option<(u8, usize)> = None;
        let mut fence_highlighter: Option<HighlightLines<'_>> = None;

        for line in LinesWithEndings::from(source) {
            let leading_ws = line.len() - line.trim_start().len();
            let trimmed = &line[leading_ws..];
            let trimmed_no_nl = trimmed.trim_end_matches(&['\n', '\r'][..]);

            if let Some((open_ch, open_len)) = active_fence {
                if is_closing_fence(trimmed_no_nl, open_ch, open_len) {
                    active_fence = None;
                    fence_highlighter = None;
                    job.append(
                        line,
                        0.0,
                        TextFormat {
                            font_id: mono_font_id(font_size * 0.92, false, false),
                            color: syntax_dim,
                            background: fence_bg,
                            line_height,
                            ..Default::default()
                        },
                    );
                    continue;
                }

                if let Some(ref mut h) = fence_highlighter {
                    if let Ok(ranges) = h.highlight_line(line, &self.syntax_set) {
                        for (style, text) in ranges {
                            job.append(
                                text,
                                0.0,
                                TextFormat {
                                    font_id: mono_font_id(font_size * 0.92, false, false),
                                    color: syntect_to_egui(style),
                                    background: fence_bg,
                                    line_height,
                                    ..Default::default()
                                },
                            );
                        }
                        continue;
                    }
                }
                job.append(
                    line,
                    0.0,
                    TextFormat {
                        font_id: mono_font_id(font_size * 0.92, false, false),
                        color: palette.fg,
                        background: fence_bg,
                        line_height,
                        ..Default::default()
                    },
                );
                continue;
            }

            // Check for CommonMark opening fence (` ``` ` / ` ```` ` / `~~~`)
            if let Some((f_ch, f_len, lang)) = parse_opening_fence(trimmed_no_nl) {
                active_fence = Some((f_ch, f_len));
                let syntax = if lang.is_empty() {
                    self.syntax_set.find_syntax_plain_text()
                } else {
                    self.syntax_set
                        .find_syntax_by_token(lang)
                        .or_else(|| self.syntax_set.find_syntax_by_extension(lang))
                        .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text())
                };
                let theme = &self.theme_set.themes[self.theme_name(palette.is_dark)];
                fence_highlighter = Some(HighlightLines::new(syntax, theme));
                job.append(
                    line,
                    0.0,
                    TextFormat {
                        font_id: mono_font_id(font_size * 0.92, false, false),
                        color: syntax_dim,
                        background: fence_bg,
                        line_height,
                        ..Default::default()
                    },
                );
                continue;
            }

            // Horizontal rule (--- / *** / ___)
            if is_thematic_break(trimmed_no_nl) {
                job.append(
                    line,
                    0.0,
                    TextFormat {
                        font_id: mono_font_id(font_size, false, false),
                        color: palette.muted,
                        line_height,
                        ..Default::default()
                    },
                );
                continue;
            }

            // ATX Headings: `# Title` .. `###### Title`
            if let Some((hashes_end, level)) = detect_atx_heading(trimmed) {
                if leading_ws > 0 {
                    job.append(
                        &line[..leading_ws],
                        0.0,
                        TextFormat {
                            font_id: mono_font_id(font_size, false, false),
                            color: palette.fg,
                            line_height,
                            ..Default::default()
                        },
                    );
                }
                let heading_scale = match level {
                    1 => 1.18,
                    2 => 1.08,
                    _ => 1.02,
                };
                let h_size = font_size * heading_scale;
                let h_lh = Some(h_size * 1.65);
                job.append(
                    &trimmed[..hashes_end],
                    0.0,
                    TextFormat {
                        font_id: mono_font_id(h_size, false, false),
                        color: syntax_dim,
                        line_height: h_lh,
                        ..Default::default()
                    },
                );
                append_omawrite_inline(
                    &mut job,
                    &trimmed[hashes_end..],
                    h_size,
                    h_lh,
                    true,
                    false,
                    palette.fg_bright,
                    syntax_dim,
                    code_pill_bg,
                    palette,
                );
                continue;
            }

            // Blockquote (`> `)
            if trimmed.starts_with('>') {
                if leading_ws > 0 {
                    job.append(
                        &line[..leading_ws],
                        0.0,
                        TextFormat {
                            font_id: mono_font_id(font_size, false, false),
                            color: palette.fg,
                            line_height,
                            ..Default::default()
                        },
                    );
                }
                let marker_len = if trimmed.starts_with("> ") { 2 } else { 1 };
                job.append(
                    &trimmed[..marker_len],
                    0.0,
                    TextFormat {
                        font_id: mono_font_id(font_size, true, false),
                        color: palette.accent.gamma_multiply(0.75),
                        line_height,
                        ..Default::default()
                    },
                );
                append_omawrite_inline(
                    &mut job,
                    &trimmed[marker_len..],
                    font_size,
                    line_height,
                    false,
                    true,
                    palette.fg.gamma_multiply(0.9),
                    syntax_dim,
                    code_pill_bg,
                    palette,
                );
                continue;
            }

            // Task list / bullet / ordered list marker prefix
            if let Some((prefix_len, is_checked_task)) = detect_list_prefix(trimmed) {
                if leading_ws > 0 {
                    job.append(
                        &line[..leading_ws],
                        0.0,
                        TextFormat {
                            font_id: mono_font_id(font_size, false, false),
                            color: palette.fg,
                            line_height,
                            ..Default::default()
                        },
                    );
                }
                job.append(
                    &trimmed[..prefix_len],
                    0.0,
                    TextFormat {
                        font_id: mono_font_id(font_size, is_checked_task, false),
                        color: if is_checked_task {
                            palette.accent
                        } else {
                            syntax_dim
                        },
                        line_height,
                        ..Default::default()
                    },
                );
                append_omawrite_inline(
                    &mut job,
                    &trimmed[prefix_len..],
                    font_size,
                    line_height,
                    false,
                    false,
                    palette.fg,
                    syntax_dim,
                    code_pill_bg,
                    palette,
                );
                continue;
            }

            // Pipe table separator row (`| --- | :--- |`)
            if trimmed.starts_with('|')
                && trimmed_no_nl
                    .chars()
                    .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
            {
                job.append(
                    line,
                    0.0,
                    TextFormat {
                        font_id: mono_font_id(font_size, false, false),
                        color: syntax_dim,
                        line_height,
                        ..Default::default()
                    },
                );
                continue;
            }

            // Normal paragraph (and table content) line with full inline Markdown parsing
            let is_pipe_row = trimmed.starts_with('|');
            if is_pipe_row {
                if leading_ws > 0 {
                    job.append(
                        &line[..leading_ws],
                        0.0,
                        TextFormat {
                            font_id: mono_font_id(font_size, false, false),
                            color: palette.fg,
                            line_height,
                            ..Default::default()
                        },
                    );
                }
                append_omawrite_pipe_row(
                    &mut job,
                    trimmed,
                    font_size,
                    line_height,
                    palette.fg,
                    syntax_dim,
                    code_pill_bg,
                    palette,
                );
            } else {
                append_omawrite_inline(
                    &mut job,
                    line,
                    font_size,
                    line_height,
                    false,
                    false,
                    palette.fg,
                    syntax_dim,
                    code_pill_bg,
                    palette,
                );
            }
        }

        let mut cache = self.source_cache.borrow_mut();
        if cache.len() >= MAX_SOURCE_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(key, job.clone());
        job
    }
}

/// Parses a CommonMark opening code fence (` ```lang ` or `~~~lang`).
/// Backtick fences cannot contain backticks in their info string (which distinguishes
/// inline ```` ```code``` ```` at start of line from a real fenced block).
fn parse_opening_fence(trimmed_no_nl: &str) -> Option<(u8, usize, &str)> {
    let bytes = trimmed_no_nl.as_bytes();
    let first = *bytes.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = bytes.iter().take_while(|&&b| b == first).count();
    if count < 3 {
        return None;
    }
    let info = &trimmed_no_nl[count..];
    if first == b'`' && info.contains('`') {
        return None;
    }
    let lang = info.split_whitespace().next().unwrap_or("");
    Some((first, count, lang))
}

/// CommonMark closing fence: at least `open_len` matching fence characters and nothing
/// else except optional trailing whitespace.
fn is_closing_fence(trimmed_no_nl: &str, open_ch: u8, open_len: usize) -> bool {
    let bytes = trimmed_no_nl.as_bytes();
    let count = bytes.iter().take_while(|&&b| b == open_ch).count();
    count >= open_len && trimmed_no_nl[count..].trim().is_empty()
}

fn is_thematic_break(trimmed: &str) -> bool {
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            continue;
        }
        if !matches!(ch, '-' | '*' | '_') {
            return false;
        }
        if let Some(m) = marker {
            if m != ch {
                return false;
            }
        } else {
            marker = Some(ch);
        }
        count += 1;
    }
    count >= 3
}

fn detect_atx_heading(trimmed: &str) -> Option<(usize, usize)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &trimmed[hashes..];
    if rest.starts_with(' ') || rest.starts_with('\t') {
        Some((hashes + 1, hashes))
    } else {
        None
    }
}

fn detect_list_prefix(trimmed: &str) -> Option<(usize, bool)> {
    for bullet in ["- [x] ", "- [X] ", "* [x] ", "* [X] "] {
        if trimmed.starts_with(bullet) {
            return Some((bullet.len(), true));
        }
    }
    for bullet in ["- [ ] ", "* [ ] "] {
        if trimmed.starts_with(bullet) {
            return Some((bullet.len(), false));
        }
    }
    for bullet in ["- ", "* ", "+ "] {
        if trimmed.starts_with(bullet) {
            return Some((bullet.len(), false));
        }
    }
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 {
        let rest = &trimmed[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") {
            return Some((digits + 2, false));
        }
    }
    None
}

/// Renders a pipe-table row by parsing inline spans first so `|` inside code spans
/// (e.g. `` `a | b` ``) never breaks the code pill, while dimming structural pipe separators.
#[allow(clippy::too_many_arguments)]
fn append_omawrite_pipe_row(
    job: &mut LayoutJob,
    text: &str,
    font_size: f32,
    line_height: Option<f32>,
    base_color: Color32,
    syntax_dim: Color32,
    code_pill_bg: Color32,
    palette: &ThemePalette,
) {
    for span in parse_inline_spans(text) {
        let slice = &text[span.start..span.end];
        let st = &span.style;
        if !st.code && !st.is_syntax && slice.contains('|') {
            let mut seg_start = 0;
            for (idx, ch) in slice.char_indices() {
                if ch == '|' {
                    if idx > seg_start {
                        append_styled_span(
                            job,
                            &slice[seg_start..idx],
                            st,
                            font_size,
                            line_height,
                            false,
                            false,
                            base_color,
                            syntax_dim,
                            code_pill_bg,
                            palette,
                        );
                    }
                    job.append(
                        "|",
                        0.0,
                        TextFormat {
                            font_id: mono_font_id(font_size, false, false),
                            color: syntax_dim,
                            line_height,
                            ..Default::default()
                        },
                    );
                    seg_start = idx + 1;
                }
            }
            if seg_start < slice.len() {
                append_styled_span(
                    job,
                    &slice[seg_start..],
                    st,
                    font_size,
                    line_height,
                    false,
                    false,
                    base_color,
                    syntax_dim,
                    code_pill_bg,
                    palette,
                );
            }
        } else {
            append_styled_span(
                job,
                slice,
                st,
                font_size,
                line_height,
                false,
                false,
                base_color,
                syntax_dim,
                code_pill_bg,
                palette,
            );
        }
    }
}

/// Reuses Vellum's inline Markdown parser (`parse_inline_spans`) so Omawrite Code mode
/// gets multi-backtick spans, nested formatting (`**bold `code`**`), `_italic_`,
/// word-boundary `__`, and balanced-paren links with guaranteed 1:1 byte preservation.
#[allow(clippy::too_many_arguments)]
fn append_omawrite_inline(
    job: &mut LayoutJob,
    text: &str,
    font_size: f32,
    line_height: Option<f32>,
    base_bold: bool,
    base_italic: bool,
    base_color: Color32,
    syntax_dim: Color32,
    code_pill_bg: Color32,
    palette: &ThemePalette,
) {
    if text.is_empty() {
        return;
    }
    for span in parse_inline_spans(text) {
        append_styled_span(
            job,
            &text[span.start..span.end],
            &span.style,
            font_size,
            line_height,
            base_bold,
            base_italic,
            base_color,
            syntax_dim,
            code_pill_bg,
            palette,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn append_styled_span(
    job: &mut LayoutJob,
    slice: &str,
    st: &crate::markdown::InlineStyle,
    font_size: f32,
    line_height: Option<f32>,
    base_bold: bool,
    base_italic: bool,
    base_color: Color32,
    syntax_dim: Color32,
    code_pill_bg: Color32,
    palette: &ThemePalette,
) {
    let bold = base_bold || st.bold;
    let italic = base_italic || st.italic;

    let (color, bg, underline, strikethrough, span_bold, span_italic) = if st.is_syntax {
        (
            syntax_dim,
            if st.code {
                code_pill_bg
            } else {
                Color32::TRANSPARENT
            },
            Stroke::NONE,
            Stroke::NONE,
            false,
            false,
        )
    } else if st.code {
        (
            palette.fg_bright,
            code_pill_bg,
            Stroke::NONE,
            Stroke::NONE,
            bold,
            false,
        )
    } else if st.link.is_some() {
        (
            palette.accent,
            Color32::TRANSPARENT,
            Stroke::new(1.0_f32, palette.accent.gamma_multiply(0.55)),
            Stroke::NONE,
            bold,
            italic,
        )
    } else if st.strikethrough {
        (
            palette.fg_dim,
            Color32::TRANSPARENT,
            Stroke::NONE,
            Stroke::new(1.0_f32, palette.fg_dim),
            bold,
            italic,
        )
    } else {
        let fg = if st.bold && !base_bold {
            palette.fg_bright
        } else {
            base_color
        };
        (
            fg,
            Color32::TRANSPARENT,
            Stroke::NONE,
            Stroke::NONE,
            bold,
            italic,
        )
    };

    job.append(
        slice,
        0.0,
        TextFormat {
            font_id: mono_font_id(font_size, span_bold, span_italic),
            color,
            background: bg,
            underline,
            strikethrough,
            line_height,
            ..Default::default()
        },
    );
}

fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn syntect_to_egui(style: Style) -> Color32 {
    let fg = style.foreground;
    Color32::from_rgba_unmultiplied(fg.r, fg.g, fg.b, fg.a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_markdown_source_preserves_exact_utf8_bytes() {
        let hl = CodeHighlighter::new();
        let palette = ThemePalette::default();
        let src = "# Héllo 🌍 日本語\n\n\
            Text with **bold `code`**, _italic_, ``code with `tick` ``, and [Wiki](https://en.wikipedia.org/wiki/Rust_(lang)).\n\n\
            - [x] Done with __init__ identifier\n\
            > Quoted *line* with `a | b`\n\n\
            | Col | Value |\n\
            | --- | --- |\n\
            | `a | b` | **ok** |\n\n\
            ````markdown\n\
            ```rust\n\
            fn hi() {}\n\
            ```\n\
            ````\n\n\
            ~~~\n\
            tilde fence\n\
            ~~~\n";

        let job = hl.layout_markdown_source(src, 15.5, 740.0, &palette);
        assert_eq!(job.text, src, "1:1 byte preservation violated");
        assert!(!job.sections.is_empty());

        // Second call hits cache identically
        let cached = hl.layout_markdown_source(src, 15.5, 740.0, &palette);
        assert_eq!(cached.text, src);
    }

    #[test]
    fn layout_markdown_source_empty_seeds_font_section() {
        let hl = CodeHighlighter::new();
        let palette = ThemePalette::default();
        let job = hl.layout_markdown_source("", 15.5, 740.0, &palette);
        assert_eq!(job.text, "");
        assert_eq!(job.sections.len(), 1);
    }

    #[test]
    fn opening_and_closing_fence_follow_commonmark_rules() {
        assert_eq!(parse_opening_fence("```rust"), Some((b'`', 3, "rust")));
        assert_eq!(parse_opening_fence("````md"), Some((b'`', 4, "md")));
        assert_eq!(parse_opening_fence("~~~python"), Some((b'~', 3, "python")));
        // Inline triple-backtick code span at start of line is NOT a fence
        assert_eq!(parse_opening_fence("```inline```"), None);
        // 3 backticks cannot close a 4-backtick fence
        assert!(!is_closing_fence("```", b'`', 4));
        assert!(is_closing_fence("````  ", b'`', 4));
        assert!(!is_closing_fence("```extra", b'`', 3));
    }
}
