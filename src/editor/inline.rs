use crate::markdown::parse_inline_spans;
use crate::theme::{font_id, ThemePalette};
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, Stroke};

/// Builds a `LayoutJob` for an **active** (focused) `egui::TextEdit`.
/// Preserves every byte 1:1 so cursor offsets and selections match perfectly,
/// while dimming Markdown syntax markers (`**`, `*`, `` ` ``, `[...]`) and styling
/// the inner text live (Typora-style!).
pub fn layout_inline_editing(
    text: &str,
    base_size: f32,
    base_bold: bool,
    base_italic: bool,
    base_color: Color32,
    wrap_width: f32,
    palette: &ThemePalette,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap_width;

    if text.is_empty() {
        // Seed an empty section with the target font so egui computes the full
        // heading/body row height and cursor height instead of falling back to
        // default body size and clipping hint_text.
        job.append(
            "",
            0.0,
            TextFormat {
                font_id: font_id(base_size, base_bold, base_italic, false),
                color: base_color,
                ..Default::default()
            },
        );
        return job;
    }

    for span in parse_inline_spans(text) {
        let slice = &text[span.start..span.end];
        let st = &span.style;
        let bold = base_bold || st.bold;
        let italic = base_italic || st.italic;
        let mono = st.code;
        let size = if mono { base_size * 0.9 } else { base_size };

        let (color, bg, underline, strikethrough) = if st.is_syntax {
            (
                palette.fg_dim.gamma_multiply(0.85),
                if mono {
                    palette.bg_light.gamma_multiply(0.6)
                } else {
                    Color32::TRANSPARENT
                },
                Stroke::NONE,
                Stroke::NONE,
            )
        } else if mono {
            (
                palette.orange,
                palette.bg_light,
                Stroke::NONE,
                Stroke::NONE,
            )
        } else if st.link.is_some() {
            (
                palette.accent,
                Color32::TRANSPARENT,
                Stroke::new(1.0_f32, palette.accent),
                Stroke::NONE,
            )
        } else if st.strikethrough {
            (
                palette.fg_dim,
                Color32::TRANSPARENT,
                Stroke::NONE,
                Stroke::new(1.2_f32, palette.fg_dim),
            )
        } else {
            let fg = if st.bold && !base_bold {
                palette.fg_bright
            } else {
                base_color
            };
            (fg, Color32::TRANSPARENT, Stroke::NONE, Stroke::NONE)
        };

        job.append(
            slice,
            0.0,
            TextFormat {
                font_id: font_id(size, bold, italic, mono),
                color,
                background: bg,
                underline,
                strikethrough,
                ..Default::default()
            },
        );
    }

    job
}

/// Builds a clean WYSIWYG `LayoutJob` for an **inactive** (rendered) block,
/// completely hiding Markdown syntax markers (`**`, `*`, `` ` ``, `~~`, `[](url)`).
/// Optionally highlights a search query term if `search_query` is non-empty.
pub fn layout_inline_rendered(
    text: &str,
    base_size: f32,
    base_bold: bool,
    base_italic: bool,
    base_color: Color32,
    base_strike: bool,
    wrap_width: f32,
    palette: &ThemePalette,
    search_query: &str,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap_width;

    if text.is_empty() {
        // Seed an empty section with the target font so egui computes the full
        // heading/body row height and cursor height instead of falling back to
        // default body size and clipping hint_text.
        job.append(
            "",
            0.0,
            TextFormat {
                font_id: font_id(base_size, base_bold, base_italic, false),
                color: base_color,
                ..Default::default()
            },
        );
        return job;
    }

    let query_lower = search_query.to_lowercase();

    for span in parse_inline_spans(text) {
        if span.style.is_syntax {
            continue;
        }
        let slice = &text[span.start..span.end];
        let st = &span.style;
        let bold = base_bold || st.bold;
        let italic = base_italic || st.italic;
        let mono = st.code;
        let size = if mono { base_size * 0.9 } else { base_size };

        let (color, bg, underline, strikethrough) = if mono {
            (
                palette.orange,
                palette.bg_light,
                Stroke::NONE,
                if base_strike {
                    Stroke::new(1.2_f32, palette.fg_dim)
                } else {
                    Stroke::NONE
                },
            )
        } else if st.link.is_some() {
            (
                palette.accent,
                Color32::TRANSPARENT,
                Stroke::new(1.0_f32, palette.accent),
                Stroke::NONE,
            )
        } else if st.strikethrough || base_strike {
            (
                palette.fg_dim,
                Color32::TRANSPARENT,
                Stroke::NONE,
                Stroke::new(1.2_f32, palette.fg_dim),
            )
        } else {
            let fg = if st.bold && !base_bold {
                palette.fg_bright
            } else {
                base_color
            };
            (fg, Color32::TRANSPARENT, Stroke::NONE, Stroke::NONE)
        };

        let format = TextFormat {
            font_id: font_id(size, bold, italic, mono),
            color,
            background: bg,
            underline,
            strikethrough,
            ..Default::default()
        };

        if query_lower.is_empty() {
            job.append(slice, 0.0, format);
        } else {
            append_with_search_highlight(&mut job, slice, &query_lower, format, palette);
        }
    }

    job
}

fn append_with_search_highlight(
    job: &mut LayoutJob,
    slice: &str,
    query_lower: &str,
    base_fmt: TextFormat,
    palette: &ThemePalette,
) {
    if query_lower.is_empty() || slice.is_empty() {
        job.append(slice, 0.0, base_fmt);
        return;
    }

    // Build folded string alongside exact byte-range mapping back to `slice`
    // so multi-byte Unicode case-folding (e.g. 'İ' 2->3 bytes, 'ẞ' 3->2 bytes)
    // can never slice across a UTF-8 character boundary.
    let mut folded = String::with_capacity(slice.len());
    let mut orig_ranges: Vec<(usize, usize)> = Vec::new();
    for (byte_start, ch) in slice.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            let start_in_folded = folded.len();
            folded.push(lc);
            for _ in start_in_folded..folded.len() {
                orig_ranges.push((byte_start, byte_end));
            }
        }
    }

    let mut pos = 0usize; // byte offset in `slice`
    let mut fpos = 0usize; // byte offset in `folded`
    while fpos < folded.len() {
        let Some(rel) = folded[fpos..].find(query_lower) else {
            break;
        };
        let f_start = fpos + rel;
        let f_end = f_start + query_lower.len();
        if f_start >= orig_ranges.len() || f_end == 0 || f_end > orig_ranges.len() {
            break;
        }
        let match_start = orig_ranges[f_start].0;
        let match_end = orig_ranges[f_end - 1].1;
        if match_start > pos && slice.is_char_boundary(match_start) {
            job.append(&slice[pos..match_start], 0.0, base_fmt.clone());
        }
        if match_end > match_start.max(pos)
            && slice.is_char_boundary(match_start.max(pos))
            && slice.is_char_boundary(match_end)
        {
            let mut hi_fmt = base_fmt.clone();
            hi_fmt.background = palette.yellow;
            hi_fmt.color = ThemePalette::contrast_foreground(palette.yellow);
            job.append(&slice[match_start.max(pos)..match_end], 0.0, hi_fmt);
            pos = match_end;
        }
        fpos = f_end;
    }

    if pos < slice.len() {
        job.append(&slice[pos..], 0.0, base_fmt);
    }
}

/// Extracts the first link URL inside `text` if present (used for link quick-open hints).
pub fn first_link_url(text: &str) -> Option<String> {
    parse_inline_spans(text)
        .into_iter()
        .find_map(|s| s.style.link)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_highlight_handles_unicode_case_folding_without_panicking() {
        let palette = ThemePalette::light_default();
        // 'İ' (2->3 bytes) + 'ẞ' (3->2 bytes): total byte lengths cancel out!
        let tricky = "İẞ and İİK test";
        let job = layout_inline_rendered(
            tricky,
            16.0,
            false,
            false,
            palette.fg,
            false,
            600.0,
            &palette,
            "i",
        );
        assert_eq!(job.text, tricky);
    }

    #[test]
    fn empty_inline_editing_seeds_heading_section() {
        let palette = ThemePalette::default();
        let job = layout_inline_editing("", 30.0, true, false, palette.fg_bright, 600.0, &palette);
        assert_eq!(job.sections.len(), 1);
        assert_eq!(job.sections[0].format.font_id.size, 30.0);
    }
}
