use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, Visuals};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub bg: Color32,
    pub bg_dark: Color32,
    pub bg_darker: Color32,
    pub bg_light: Color32,
    pub fg: Color32,
    pub fg_dim: Color32,
    pub fg_bright: Color32,
    pub accent: Color32,
    pub selection: Color32,
    pub muted: Color32,
    pub red: Color32,
    pub green: Color32,
    pub yellow: Color32,
    pub orange: Color32,
    pub cyan: Color32,
    pub magenta: Color32,
    pub corner_radius: f32,
}

impl ThemePalette {
    pub fn light_default() -> Self {
        Self {
            is_dark: false,
            bg: hex("#eff1f5"),
            bg_dark: hex("#e6e9ef"),
            bg_darker: hex("#dce0e8"),
            bg_light: hex("#ccd0da"),
            fg: hex("#4c4f69"),
            fg_dim: hex("#6c6f85"),
            fg_bright: hex("#1e1e2e"),
            accent: hex("#1e66f5"),
            selection: hex("#bcc0cc"),
            muted: hex("#9ca0b0"),
            red: hex("#d20f39"),
            green: hex("#40a02b"),
            yellow: hex("#df8e1d"),
            orange: hex("#fe640b"),
            cyan: hex("#04a5e5"),
            magenta: hex("#8839ef"),
            corner_radius: 0.0,
        }
    }

    /// Returns high-contrast dark or light text suitable for painting on top of `bg`
    /// using linearized WCAG 2.1 relative luminance.
    pub fn contrast_foreground(bg: Color32) -> Color32 {
        fn linearize(channel: u8) -> f32 {
            let c = channel as f32 / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        let luminance = 0.2126 * linearize(bg.r())
            + 0.7152 * linearize(bg.g())
            + 0.0722 * linearize(bg.b());
        if luminance > 0.179 {
            Color32::from_rgb(16, 16, 22)
        } else {
            Color32::from_rgb(245, 246, 250)
        }
    }

    /// Returns high-contrast dark or light text suitable for painting on top of `self.accent`.
    pub fn accent_foreground(&self) -> Color32 {
        Self::contrast_foreground(self.accent)
    }

    /// Compact signature capturing theme colors so highlighter caches invalidate on theme switch.
    pub fn signature(&self) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut h = DefaultHasher::new();
        self.is_dark.hash(&mut h);
        for c in [
            self.bg,
            self.bg_dark,
            self.bg_light,
            self.fg,
            self.fg_dim,
            self.fg_bright,
            self.accent,
            self.selection,
            self.muted,
        ] {
            c.to_array().hash(&mut h);
        }
        h.finish()
    }
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self {
            is_dark: true,
            bg: hex("#1a1b26"),
            bg_dark: hex("#13141c"),
            bg_darker: hex("#0e0e14"),
            bg_light: hex("#24283b"),
            fg: hex("#a9b1d6"),
            fg_dim: hex("#565f89"),
            fg_bright: hex("#c0caf5"),
            accent: hex("#7aa2f7"),
            selection: hex("#292e42"),
            muted: hex("#414868"),
            red: hex("#f7768e"),
            green: hex("#9ece6a"),
            yellow: hex("#e0af68"),
            orange: hex("#eb927b"),
            cyan: hex("#449dab"),
            magenta: hex("#ad8ee6"),
            corner_radius: 0.0,
        }
    }
}

#[derive(Debug, Deserialize)]
struct OmarchyColorsToml {
    mode: Option<String>,
    accent: Option<String>,
    selection: Option<String>,
    muted: Option<String>,
    background: Option<String>,
    dark_background: Option<String>,
    darker_background: Option<String>,
    lighter_background: Option<String>,
    foreground: Option<String>,
    dark_foreground: Option<String>,
    bright_foreground: Option<String>,
    red: Option<String>,
    yellow: Option<String>,
    orange: Option<String>,
    green: Option<String>,
    cyan: Option<String>,
    magenta: Option<String>,
}

pub struct ThemeWatcher {
    colors_path: PathBuf,
    last_check: Instant,
    initialized: bool,
    last_signature: Option<(SystemTime, u64)>,
    pub palette: ThemePalette,
}

impl ThemeWatcher {
    pub fn new() -> Self {
        let colors_path = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/"))
            .join(".local/state/omarchy/current/theme/colors.toml");
        Self::from_path(colors_path)
    }

    pub fn from_path(colors_path: PathBuf) -> Self {
        let mut watcher = Self {
            colors_path,
            last_check: Instant::now() - Duration::from_secs(10),
            initialized: false,
            last_signature: None,
            palette: ThemePalette::default(),
        };
        watcher.poll_reload();
        watcher
    }

    /// Checks every ~600ms if Omarchy's `colors.toml` changed (handles symlink swaps cleanly).
    /// Returns `true` when the palette changed and should be re-applied to `egui::Context`.
    pub fn poll_reload(&mut self) -> bool {
        if self.last_check.elapsed() < Duration::from_millis(600) {
            return false;
        }
        self.last_check = Instant::now();

        let sig = fs::metadata(&self.colors_path)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));

        if self.initialized && sig == self.last_signature {
            return false;
        }
        self.initialized = true;
        self.last_signature = sig;

        let mut palette = load_palette_from_file(&self.colors_path).unwrap_or_default();
        palette.corner_radius = detect_hyprland_rounding().unwrap_or(0.0);
        self.palette = palette;
        true
    }

    pub fn apply_to_ctx(&self, ctx: &egui::Context) {
        let p = &self.palette;
        let mut visuals = if p.is_dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };

        let r = CornerRadius::same(p.corner_radius.clamp(0.0, 12.0) as u8);
        let r_small = CornerRadius::same(p.corner_radius.clamp(0.0, 4.0) as u8);

        visuals.panel_fill = p.bg;
        visuals.window_fill = p.bg_dark;
        visuals.extreme_bg_color = p.bg_darker;
        visuals.faint_bg_color = p.bg_light;
        visuals.code_bg_color = p.bg_dark;
        visuals.override_text_color = Some(p.fg);
        visuals.hyperlink_color = p.accent;
        visuals.selection.bg_fill = p.selection;
        visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);
        visuals.window_corner_radius = r;
        visuals.menu_corner_radius = r;
        visuals.window_stroke = Stroke::new(1.0_f32, p.muted);

        visuals.widgets.noninteractive.bg_fill = p.bg;
        visuals.widgets.noninteractive.weak_bg_fill = p.bg_dark;
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.fg);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.muted.gamma_multiply(0.55));
        visuals.widgets.noninteractive.corner_radius = r_small;

        visuals.widgets.inactive.bg_fill = p.bg_light;
        visuals.widgets.inactive.weak_bg_fill = p.bg_light;
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.fg);
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.muted.gamma_multiply(0.5));
        visuals.widgets.inactive.corner_radius = r_small;

        visuals.widgets.hovered.bg_fill = p.selection;
        visuals.widgets.hovered.weak_bg_fill = p.selection;
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.fg_bright);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent);
        visuals.widgets.hovered.corner_radius = r_small;

        visuals.widgets.active.bg_fill = p.selection;
        visuals.widgets.active.weak_bg_fill = p.selection;
        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.fg_bright);
        visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, p.accent);
        visuals.widgets.active.corner_radius = r_small;

        ctx.set_visuals(visuals);
    }
}

pub fn load_palette_from_file(path: &Path) -> Option<ThemePalette> {
    let raw = fs::read_to_string(path).ok()?;
    let parsed: OmarchyColorsToml = toml::from_str(&raw).ok()?;
    let is_dark = parsed
        .mode
        .as_deref()
        .map(|m| !m.eq_ignore_ascii_case("light"))
        .unwrap_or(true);
    let mut p = if is_dark {
        ThemePalette::default()
    } else {
        ThemePalette::light_default()
    };
    p.is_dark = is_dark;
    if let Some(c) = parsed.background.as_deref().and_then(parse_hex) {
        p.bg = c;
    }
    if let Some(c) = parsed.dark_background.as_deref().and_then(parse_hex) {
        p.bg_dark = c;
    }
    if let Some(c) = parsed.darker_background.as_deref().and_then(parse_hex) {
        p.bg_darker = c;
    }
    if let Some(c) = parsed.lighter_background.as_deref().and_then(parse_hex) {
        p.bg_light = c;
    }
    if let Some(c) = parsed.foreground.as_deref().and_then(parse_hex) {
        p.fg = c;
    }
    if let Some(c) = parsed.dark_foreground.as_deref().and_then(parse_hex) {
        p.fg_dim = c;
    }
    if let Some(c) = parsed.bright_foreground.as_deref().and_then(parse_hex) {
        p.fg_bright = c;
    }
    if let Some(c) = parsed.accent.as_deref().and_then(parse_hex) {
        p.accent = c;
    }
    if let Some(c) = parsed.selection.as_deref().and_then(parse_hex) {
        p.selection = c;
    }
    if let Some(c) = parsed.muted.as_deref().and_then(parse_hex) {
        p.muted = c;
    }
    if let Some(c) = parsed.red.as_deref().and_then(parse_hex) {
        p.red = c;
    }
    if let Some(c) = parsed.green.as_deref().and_then(parse_hex) {
        p.green = c;
    }
    if let Some(c) = parsed.yellow.as_deref().and_then(parse_hex) {
        p.yellow = c;
    }
    if let Some(c) = parsed.orange.as_deref().and_then(parse_hex) {
        p.orange = c;
    }
    if let Some(c) = parsed.cyan.as_deref().and_then(parse_hex) {
        p.cyan = c;
    }
    if let Some(c) = parsed.magenta.as_deref().and_then(parse_hex) {
        p.magenta = c;
    }
    Some(p)
}

fn detect_hyprland_rounding() -> Option<f32> {
    let out = Command::new("hyprctl")
        .args(["getoption", "decoration:rounding"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("int:") {
            if let Ok(v) = rest.trim().parse::<f32>() {
                return Some(v.max(0.0));
            }
        }
    }
    None
}

pub fn parse_hex(s: &str) -> Option<Color32> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color32::from_rgb(r, g, b))
}

fn hex(s: &str) -> Color32 {
    parse_hex(s).unwrap_or(Color32::GRAY)
}

pub fn color_to_css(c: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontPreset {
    Sans,
    Duo,
    Mono,
}

impl FontPreset {
    pub fn next(self) -> Self {
        match self {
            Self::Sans => Self::Duo,
            Self::Duo => Self::Mono,
            Self::Mono => Self::Sans,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sans => "Sans",
            Self::Duo => "iA Writer Duo",
            Self::Mono => "iA Writer Mono",
        }
    }
}

pub fn font_family_bold() -> FontFamily {
    FontFamily::Name(Arc::from("bold"))
}

pub fn font_family_italic() -> FontFamily {
    FontFamily::Name(Arc::from("italic"))
}

pub fn font_family_bold_italic() -> FontFamily {
    FontFamily::Name(Arc::from("bold_italic"))
}

pub fn font_family_mono_bold() -> FontFamily {
    FontFamily::Name(Arc::from("mono_bold"))
}

pub fn font_family_mono_italic() -> FontFamily {
    FontFamily::Name(Arc::from("mono_italic"))
}

pub fn font_family_mono_bold_italic() -> FontFamily {
    FontFamily::Name(Arc::from("mono_bold_italic"))
}

pub fn font_id(size: f32, bold: bool, italic: bool, mono: bool) -> FontId {
    if mono {
        mono_font_id(size, bold, italic)
    } else if bold && italic {
        FontId::new(size, font_family_bold_italic())
    } else if bold {
        FontId::new(size, font_family_bold())
    } else if italic {
        FontId::new(size, font_family_italic())
    } else {
        FontId::new(size, FontFamily::Proportional)
    }
}

pub fn mono_font_id(size: f32, bold: bool, italic: bool) -> FontId {
    if bold && italic {
        FontId::new(size, font_family_mono_bold_italic())
    } else if bold {
        FontId::new(size, font_family_mono_bold())
    } else if italic {
        FontId::new(size, font_family_mono_italic())
    } else {
        FontId::new(size, FontFamily::Monospace)
    }
}

/// Loads system typography for the selected preset plus full Regular/Bold/Italic/BoldItalic
/// monospace (iA Writer Mono S / JetBrainsMono) for Omawrite-style Markdown editing.
pub fn configure_fonts(ctx: &egui::Context, preset: FontPreset) {
    let mut fonts = FontDefinitions::default();

    let (reg_candidates, bold_candidates, italic_candidates, bi_candidates): (
        &[&str],
        &[&str],
        &[&str],
        &[&str],
    ) = match preset {
        FontPreset::Sans => (
            &[
                "/usr/share/fonts/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
            ],
            &[
                "/usr/share/fonts/noto/NotoSans-Bold.ttf",
                "/usr/share/fonts/liberation/LiberationSans-Bold.ttf",
                "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
            ],
            &[
                "/usr/share/fonts/noto/NotoSans-Italic.ttf",
                "/usr/share/fonts/liberation/LiberationSans-Italic.ttf",
                "/usr/share/fonts/TTF/DejaVuSans-Oblique.ttf",
            ],
            &[
                "/usr/share/fonts/noto/NotoSans-BoldItalic.ttf",
                "/usr/share/fonts/liberation/LiberationSans-BoldItalic.ttf",
                "/usr/share/fonts/TTF/DejaVuSans-BoldOblique.ttf",
            ],
        ),
        FontPreset::Duo => (
            &[
                "/usr/share/fonts/ttf-ia-writer/iAWriterDuoS-Regular.ttf",
                "/usr/share/fonts/ttf-ia-writer/iAWriterQuattroS-Regular.ttf",
                "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            ],
            &[
                "/usr/share/fonts/ttf-ia-writer/iAWriterDuoS-Bold.ttf",
                "/usr/share/fonts/ttf-ia-writer/iAWriterQuattroS-Bold.ttf",
                "/usr/share/fonts/noto/NotoSans-Bold.ttf",
            ],
            &[
                "/usr/share/fonts/ttf-ia-writer/iAWriterDuoS-Italic.ttf",
                "/usr/share/fonts/ttf-ia-writer/iAWriterQuattroS-Italic.ttf",
                "/usr/share/fonts/noto/NotoSans-Italic.ttf",
            ],
            &[
                "/usr/share/fonts/ttf-ia-writer/iAWriterDuoS-BoldItalic.ttf",
                "/usr/share/fonts/ttf-ia-writer/iAWriterQuattroS-BoldItalic.ttf",
                "/usr/share/fonts/noto/NotoSans-BoldItalic.ttf",
            ],
        ),
        FontPreset::Mono => (
            &[
                "/usr/share/fonts/ttf-ia-writer/iAWriterMonoS-Regular.ttf",
                "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf",
                "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
            ],
            &[
                "/usr/share/fonts/ttf-ia-writer/iAWriterMonoS-Bold.ttf",
                "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Bold.ttf",
                "/usr/share/fonts/liberation/LiberationMono-Bold.ttf",
            ],
            &[
                "/usr/share/fonts/ttf-ia-writer/iAWriterMonoS-Italic.ttf",
                "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Italic.ttf",
                "/usr/share/fonts/liberation/LiberationMono-Italic.ttf",
            ],
            &[
                "/usr/share/fonts/ttf-ia-writer/iAWriterMonoS-BoldItalic.ttf",
                "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-BoldItalic.ttf",
                "/usr/share/fonts/liberation/LiberationMono-BoldItalic.ttf",
            ],
        ),
    };

    let regular = load_first_font(reg_candidates);
    let bold = load_first_font(bold_candidates);
    let italic = load_first_font(italic_candidates);
    let bold_italic = load_first_font(bi_candidates);

    let mono_regular = load_first_font(&[
        "/usr/share/fonts/ttf-ia-writer/iAWriterMonoS-Regular.ttf",
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf",
        "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    ]);
    let mono_bold = load_first_font(&[
        "/usr/share/fonts/ttf-ia-writer/iAWriterMonoS-Bold.ttf",
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Bold.ttf",
        "/usr/share/fonts/liberation/LiberationMono-Bold.ttf",
    ]);
    let mono_italic = load_first_font(&[
        "/usr/share/fonts/ttf-ia-writer/iAWriterMonoS-Italic.ttf",
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Italic.ttf",
        "/usr/share/fonts/liberation/LiberationMono-Italic.ttf",
    ]);
    let mono_bold_italic = load_first_font(&[
        "/usr/share/fonts/ttf-ia-writer/iAWriterMonoS-BoldItalic.ttf",
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-BoldItalic.ttf",
        "/usr/share/fonts/liberation/LiberationMono-BoldItalic.ttf",
    ]);

    let default_prop = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let default_mono = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    if let Some(bytes) = regular {
        fonts
            .font_data
            .insert("sys_regular".to_owned(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "sys_regular".to_owned());
    }

    if let Some(bytes) = mono_regular {
        fonts
            .font_data
            .insert("sys_mono".to_owned(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "sys_mono".to_owned());
    }

    // Proportional Bold / Italic / BoldItalic
    let mut bold_chain = default_prop.clone();
    if let Some(bytes) = bold {
        fonts
            .font_data
            .insert("sys_bold".to_owned(), Arc::new(FontData::from_owned(bytes)));
        bold_chain.insert(0, "sys_bold".to_owned());
    } else if fonts.font_data.contains_key("sys_regular") {
        bold_chain.insert(0, "sys_regular".to_owned());
    }
    fonts.families.insert(font_family_bold(), bold_chain);

    let mut italic_chain = default_prop.clone();
    if let Some(bytes) = italic {
        fonts
            .font_data
            .insert("sys_italic".to_owned(), Arc::new(FontData::from_owned(bytes)));
        italic_chain.insert(0, "sys_italic".to_owned());
    } else if fonts.font_data.contains_key("sys_regular") {
        italic_chain.insert(0, "sys_regular".to_owned());
    }
    fonts.families.insert(font_family_italic(), italic_chain);

    let mut bi_chain = default_prop;
    if let Some(bytes) = bold_italic {
        fonts.font_data.insert(
            "sys_bold_italic".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        bi_chain.insert(0, "sys_bold_italic".to_owned());
    } else if fonts.font_data.contains_key("sys_bold") {
        bi_chain.insert(0, "sys_bold".to_owned());
    } else if fonts.font_data.contains_key("sys_regular") {
        bi_chain.insert(0, "sys_regular".to_owned());
    }
    fonts.families.insert(font_family_bold_italic(), bi_chain);

    // Monospace Bold / Italic / BoldItalic (used in Omawrite-style Markdown mode)
    let mut m_bold_chain = default_mono.clone();
    if let Some(bytes) = mono_bold {
        fonts.font_data.insert(
            "sys_mono_bold".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        m_bold_chain.insert(0, "sys_mono_bold".to_owned());
    } else if fonts.font_data.contains_key("sys_mono") {
        m_bold_chain.insert(0, "sys_mono".to_owned());
    }
    fonts.families.insert(font_family_mono_bold(), m_bold_chain);

    let mut m_italic_chain = default_mono.clone();
    if let Some(bytes) = mono_italic {
        fonts.font_data.insert(
            "sys_mono_italic".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        m_italic_chain.insert(0, "sys_mono_italic".to_owned());
    } else if fonts.font_data.contains_key("sys_mono") {
        m_italic_chain.insert(0, "sys_mono".to_owned());
    }
    fonts
        .families
        .insert(font_family_mono_italic(), m_italic_chain);

    let mut m_bi_chain = default_mono;
    if let Some(bytes) = mono_bold_italic {
        fonts.font_data.insert(
            "sys_mono_bi".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        m_bi_chain.insert(0, "sys_mono_bi".to_owned());
    } else if fonts.font_data.contains_key("sys_mono_bold") {
        m_bi_chain.insert(0, "sys_mono_bold".to_owned());
    } else if fonts.font_data.contains_key("sys_mono") {
        m_bi_chain.insert(0, "sys_mono".to_owned());
    }
    fonts
        .families
        .insert(font_family_mono_bold_italic(), m_bi_chain);

    ctx.set_fonts(fonts);
}

fn load_first_font(candidates: &[&str]) -> Option<Vec<u8>> {
    for path in candidates {
        if let Ok(bytes) = fs::read(path) {
            return Some(bytes);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_foreground_uses_wcag_linear_luminance() {
        // Dark accents -> light text
        assert_eq!(
            ThemePalette::contrast_foreground(Color32::from_rgb(18, 22, 48)),
            Color32::from_rgb(245, 246, 250)
        );
        // Light & saturated mid-bright accents -> dark text
        assert_eq!(
            ThemePalette::contrast_foreground(Color32::from_rgb(255, 255, 255)),
            Color32::from_rgb(16, 16, 22)
        );
        assert_eq!(
            ThemePalette::contrast_foreground(Color32::from_rgb(0, 160, 0)),
            Color32::from_rgb(16, 16, 22)
        );
        assert_eq!(
            ThemePalette::contrast_foreground(Color32::from_rgb(200, 100, 0)),
            Color32::from_rgb(16, 16, 22)
        );
    }

    #[test]
    fn partial_light_theme_uses_light_defaults() {
        let path = std::env::temp_dir().join(format!(
            "vellum-light-theme-{}.toml",
            std::process::id()
        ));
        fs::write(&path, "mode = \"light\"\naccent = \"#1e66f5\"\n").unwrap();
        let p = load_palette_from_file(&path).unwrap();
        assert!(!p.is_dark);
        assert_eq!(p.bg, ThemePalette::light_default().bg);
        assert_eq!(p.bg_dark, ThemePalette::light_default().bg_dark);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn theme_watcher_is_idempotent_when_file_missing() {
        let missing = PathBuf::from("/nonexistent/vellum-missing-colors.toml");
        let mut watcher = ThemeWatcher::from_path(missing);
        watcher.last_check = Instant::now() - Duration::from_secs(2);
        assert!(!watcher.poll_reload());
    }
}
