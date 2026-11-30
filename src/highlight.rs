use crate::theme::ThemePalette;
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontFamily, FontId};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Style, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

pub struct CodeHighlighter {
    pub syntax_set: SyntaxSet,
    pub theme_set: ThemeSet,
}

impl CodeHighlighter {
    pub fn new() -> Self {
        Self {
            syntax_set: SyntaxSet::load_defaults_newlines(),
            theme_set: ThemeSet::load_defaults(),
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

        if code.is_empty() {
            return job;
        }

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

        job
    }

    /// Highlights raw Markdown source in Source Mode (`Ctrl+/`).
    pub fn layout_markdown_source(
        &self,
        source: &str,
        font_size: f32,
        wrap_width: f32,
        palette: &ThemePalette,
    ) -> LayoutJob {
        let mut job = LayoutJob::default();
        job.wrap.max_width = wrap_width;
        let font_id = FontId::new(font_size, FontFamily::Monospace);

        let mut in_fence = false;
        for line in LinesWithEndings::from(source) {
            let trimmed = line.trim_start();
            let color = if trimmed.starts_with("```") {
                in_fence = !in_fence;
                palette.cyan
            } else if in_fence {
                palette.green
            } else if trimmed.starts_with('#') {
                palette.accent
            } else if trimmed.starts_with('>') {
                palette.magenta
            } else if trimmed.starts_with("- [") || trimmed.starts_with("* [") {
                palette.yellow
            } else if trimmed.starts_with("- ")
                || trimmed.starts_with("* ")
                || trimmed.starts_with("|")
            {
                palette.orange
            } else if trimmed == "---" || trimmed == "---\n" {
                palette.muted
            } else {
                palette.fg
            };

            job.append(
                line,
                0.0,
                TextFormat {
                    font_id: font_id.clone(),
                    color,
                    ..Default::default()
                },
            );
        }
        job
    }
}

fn syntect_to_egui(style: Style) -> Color32 {
    let fg = style.foreground;
    Color32::from_rgba_unmultiplied(fg.r, fg.g, fg.b, fg.a)
}
