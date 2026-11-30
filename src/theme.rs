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
    last_signature: Option<(SystemTime, u64)>,
    pub palette: ThemePalette,
}

impl ThemeWatcher {
    pub fn new() -> Self {
        let colors_path = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/"))
            .join(".local/state/omarchy/current/theme/colors.toml");
        let mut watcher = Self {
            colors_path,
            last_check: Instant::now() - Duration::from_secs(10),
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

        if sig == self.last_signature && self.last_signature.is_some() {
            return false;
        }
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
    let mut p = ThemePalette::default();
    p.is_dark = parsed
        .mode
        .as_deref()
        .map(|m| !m.eq_ignore_ascii_case("light"))
        .unwrap_or(true);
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

pub fn font_family_bold() -> FontFamily {
    FontFamily::Name(Arc::from("bold"))
}

pub fn font_family_italic() -> FontFamily {
    FontFamily::Name(Arc::from("italic"))
}

pub fn font_family_bold_italic() -> FontFamily {
    FontFamily::Name(Arc::from("bold_italic"))
}

pub fn font_id(size: f32, bold: bool, italic: bool, mono: bool) -> FontId {
    if mono {
        FontId::new(size, FontFamily::Monospace)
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

/// Loads crisp system Noto Sans (Regular/Bold/Italic/BoldItalic) and JetBrainsMono fonts
/// into `egui`, falling back gracefully to egui's bundled fonts if any are absent.
pub fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let regular = load_first_font(&[
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
    ]);
    let bold = load_first_font(&[
        "/usr/share/fonts/noto/NotoSans-Bold.ttf",
        "/usr/share/fonts/liberation/LiberationSans-Bold.ttf",
        "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
    ]);
    let italic = load_first_font(&[
        "/usr/share/fonts/noto/NotoSans-Italic.ttf",
        "/usr/share/fonts/liberation/LiberationSans-Italic.ttf",
        "/usr/share/fonts/TTF/DejaVuSans-Oblique.ttf",
    ]);
    let bold_italic = load_first_font(&[
        "/usr/share/fonts/noto/NotoSans-BoldItalic.ttf",
        "/usr/share/fonts/liberation/LiberationSans-BoldItalic.ttf",
        "/usr/share/fonts/TTF/DejaVuSans-BoldOblique.ttf",
    ]);
    let mono = load_first_font(&[
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf",
        "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    ]);

    let default_prop = fonts
        .families
        .get(&FontFamily::Proportional)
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

    if let Some(bytes) = mono {
        fonts
            .font_data
            .insert("sys_mono".to_owned(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "sys_mono".to_owned());
    }

    // Bold family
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

    // Italic family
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

    // Bold-Italic family
    let mut bi_chain = default_prop;
    if let Some(bytes) = bold_italic {
        fonts.font_data.insert(
            "sys_bold_italic".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        bi_chain.insert(0, "sys_bold_italic".to_owned());
    } else if fonts.font_data.contains_key("sys_bold") {
        bi_chain.insert(0, "sys_bold".to_owned());
    }
    fonts.families.insert(font_family_bold_italic(), bi_chain);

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
