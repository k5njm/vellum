use crate::editor::history::UndoHistory;
use crate::editor::wysiwyg::{
    apply_inline_wrap, consume_exact_key, insert_block_after_active, is_wysiwyg_block_focused,
    render_wysiwyg, set_active_block_heading, toggle_active_blockquote, CursorPlacement,
    EditorAction, WysiwygState,
};
use crate::export::{export_html_file, export_pdf_file};
use crate::highlight::CodeHighlighter;
use crate::images::LocalImageCache;
use crate::io::{
    atomic_write, clear_recovery_backup, file_signature, normalized_parent, read_markdown_file,
    reveal_in_file_manager, scan_workspace_tree, validate_new_filename, write_recovery_backup,
    FileSignature, TreeEntry,
};
use crate::markdown::{Block, BlockKind, Document, OutlineEntry, TableAlign};
use crate::theme::{configure_fonts, font_id, FontPreset, ThemePalette, ThemeWatcher};
use crate::ui::icons::{quiet_icon_button, Icon};
use crate::ui::sidebar::{render_sidebar, SidebarAction, SidebarTab};
use egui::{
    Align, Color32, CursorIcon, Event, Frame, Id, Key, Margin, Modifiers, MouseWheelUnit,
    PopupCloseBehavior, RichText, ScrollArea, Sense, SidePanel, Stroke, TextEdit, TopBottomPanel,
    Ui, Vec2, ViewportCommand,
};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// Poll interval for the lightweight background watcher that tracks the open file's
/// `(mtime, len, ino)` signature so live reload works even when Vellum is unfocused
/// in a split pane without scheduling idle repaints on hidden workspaces.
const FILE_WATCH_INTERVAL: Duration = Duration::from_millis(500);

/// Multiplier for `MouseWheelUnit::Point` (touchpad / precision scroll) events.
/// Wayland/Hyprland (with Omarchy's default `touchpad.scroll_factor = 0.4`) delivers
/// raw logical pixel deltas at 1:1 in egui without kinetic coasting, so amplifying
/// touchpad deltas keeps scrolling brisk and responsive across long documents.
const POINT_SCROLL_MULTIPLIER: f32 = 7.0;

/// Points scrolled per discrete mouse-wheel line notch (egui default is 40.0).
const LINE_SCROLL_SPEED: f32 = 200.0;

/// Maximum per-event magnitude for `MouseWheelUnit::Point` chunks so egui treats
/// touchpad deltas as immediate smooth input rather than queueing them in its
/// 100ms exponential smoothing buffer (which triggers when `delta.length() >= 8.0`).
const MAX_DIRECT_POINT_DELTA: f32 = 7.0;

const WELCOME_DOC: &str = r#"# Vellum

A quiet, **100% local**, Omarchy-styled Markdown editor with full WYSIWYG rendering and an Omawrite-style Code mode.

## Quick Start

- Click the **Sidebar** icon below (or `Ctrl+Shift+L`) for the Outline & Files drawer
- Click the **WYSIWYG / Code** icon below (or `Ctrl+/`) to switch between full Markdown rendering and Omawrite-style formatted Markdown
- Click **A** to cycle typography (`Sans`, `iA Writer Duo`, `iA Writer Mono`)
- Type `# `, `- `, `- [ ] `, `> `, ```` ```rust ````, or `| A | B |` anywhere to format live

- [x] Full GFM rendering (tables, syntax-highlighted code blocks, checkboxes, local images)
- [x] Live Omarchy theme sync & atomic crash-safe file saves
- [ ] Open a `.md` file (`Ctrl+O`) to begin writing

> **Quiet by default**: No top menu bar—every extra action lives under the bottom-left `⋯` menu or keyboard shortcuts (`F1`).
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorMode {
    Wysiwyg,
    Source,
}

#[derive(Debug, Clone)]
enum PendingAction {
    CloseApp,
    NewDocument,
    OpenFile(PathBuf),
    OpenFileDialog,
}

struct Toast {
    message: String,
    is_error: bool,
    expires: Instant,
}

enum BgJobResult {
    PdfExport(Result<PathBuf, String>),
}

struct FileWatcher {
    _stop_tx: mpsc::Sender<()>,
    rx: Receiver<()>,
}

impl FileWatcher {
    fn start(
        path: PathBuf,
        initial_sig: Option<FileSignature>,
        ctx: Option<egui::Context>,
        poll_interval: Duration,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            let mut last_sig = initial_sig;
            while let Err(mpsc::RecvTimeoutError::Timeout) = stop_rx.recv_timeout(poll_interval) {
                let sig = file_signature(&path);
                if sig != last_sig {
                    last_sig = sig;
                    if tx.send(()).is_err() {
                        break;
                    }
                    if let Some(ref egui_ctx) = ctx {
                        egui_ctx.request_repaint();
                    }
                }
            }
        });
        Self {
            _stop_tx: stop_tx,
            rx,
        }
    }
}

enum DialogResult {
    OpenFile(Option<PathBuf>),
    SaveAs {
        path: Option<PathBuf>,
        then: Option<PendingAction>,
    },
    OpenFolder(Option<PathBuf>),
    ExportHtml(Option<PathBuf>),
    ExportPdf(Option<PathBuf>),
    InsertImage {
        path: Option<PathBuf>,
        replace_block_idx: Option<usize>,
    },
}

pub struct VellumApp {
    doc: Document,
    source_buffer: String,
    mode: EditorMode,
    wysiwyg: WysiwygState,
    history: UndoHistory,
    wysiwyg_dirty_since_sync: bool,
    source_dirty_since_sync: bool,
    cached_source_outline: (u64, usize, Vec<OutlineEntry>),

    current_file: Option<PathBuf>,
    last_disk_sig: Option<FileSignature>,
    file_watcher: Option<FileWatcher>,
    external_change_detected: bool,
    external_file_deleted: bool,
    last_mtime_check: Instant,
    dirty: bool,
    last_recovery_write: Instant,
    recovery_dirty: bool,
    was_focused: bool,

    workspace_root: Option<PathBuf>,
    workspace_tree: Vec<TreeEntry>,
    sidebar_open: bool,
    sidebar_tab: SidebarTab,
    sidebar_filter: String,

    find_open: bool,
    replace_open: bool,
    find_needs_focus: bool,
    find_query: String,
    replace_text: String,
    find_match_cursor: usize,

    show_shortcuts: bool,
    new_file_modal: bool,
    new_file_needs_focus: bool,
    new_file_name: String,
    new_file_error: Option<String>,
    pending_unsaved: Option<PendingAction>,
    allow_close_now: bool,

    bg_rx: Option<Receiver<BgJobResult>>,
    dialog_rx: Option<Receiver<DialogResult>>,

    toast: Option<Toast>,
    last_window_title: String,
    font_preset: FontPreset,
    theme_watcher: ThemeWatcher,
    highlighter: CodeHighlighter,
    images: LocalImageCache,
}

impl VellumApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_path: Option<PathBuf>) -> Self {
        let font_preset = FontPreset::Sans;
        configure_fonts(&cc.egui_ctx, font_preset);
        cc.egui_ctx.options_mut(|o| {
            o.line_scroll_speed = LINE_SCROLL_SPEED;
        });
        let theme_watcher = ThemeWatcher::new();
        theme_watcher.apply_to_ctx(&cc.egui_ctx);

        let show_welcome = initial_path.is_none() && consume_first_run_welcome();
        let initial_md = if show_welcome { WELCOME_DOC } else { "" };

        let mut app = Self {
            doc: if initial_md.is_empty() {
                Document::default()
            } else {
                Document::from_markdown(initial_md)
            },
            source_buffer: initial_md.to_string(),
            mode: EditorMode::Wysiwyg,
            wysiwyg: WysiwygState {
                request_focus: if initial_path.is_none() && !show_welcome {
                    Some((0, CursorPlacement::Start))
                } else {
                    None
                },
                ..WysiwygState::default()
            },
            history: UndoHistory::new(),
            wysiwyg_dirty_since_sync: false,
            source_dirty_since_sync: false,
            cached_source_outline: (0, 0, Vec::new()),

            current_file: None,
            last_disk_sig: None,
            file_watcher: None,
            external_change_detected: false,
            external_file_deleted: false,
            last_mtime_check: Instant::now(),
            dirty: false,
            last_recovery_write: Instant::now(),
            recovery_dirty: false,
            was_focused: true,

            workspace_root: None,
            workspace_tree: Vec::new(),
            sidebar_open: false,
            sidebar_tab: SidebarTab::Outline,
            sidebar_filter: String::new(),

            find_open: false,
            replace_open: false,
            find_needs_focus: false,
            find_query: String::new(),
            replace_text: String::new(),
            find_match_cursor: 0,

            show_shortcuts: false,
            new_file_modal: false,
            new_file_needs_focus: false,
            new_file_name: String::new(),
            new_file_error: None,
            pending_unsaved: None,
            allow_close_now: false,

            bg_rx: None,
            dialog_rx: None,

            toast: None,
            last_window_title: String::new(),
            font_preset,
            theme_watcher,
            highlighter: CodeHighlighter::new(),
            images: LocalImageCache::default(),
        };

        if let Some(path) = initial_path {
            if path.is_dir() {
                app.set_workspace(path);
                app.sidebar_tab = SidebarTab::Files;
                app.sidebar_open = true;
            } else if path.is_file() {
                app.load_file_now(&cc.egui_ctx, path);
            } else {
                // Non-existent file path passed on CLI -> start a new file targeted at that path
                app.doc = Document::default();
                app.source_buffer = String::new();
                let parent = normalized_parent(&path);
                if parent.is_dir() {
                    app.set_workspace(parent);
                }
                app.current_file = Some(path);
                app.dirty = false;
                app.restart_file_watcher(&cc.egui_ctx);
                app.wysiwyg.request_focus = Some((0, CursorPlacement::Start));
            }
        }

        app
    }

    fn set_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some(Toast {
            message: msg.into(),
            is_error,
            expires: Instant::now() + Duration::from_secs(if is_error { 6 } else { 3 }),
        });
    }

    fn current_markdown(&self) -> String {
        match self.mode {
            EditorMode::Wysiwyg => {
                if self.wysiwyg_dirty_since_sync || self.source_buffer.is_empty() {
                    self.doc.to_markdown()
                } else {
                    self.source_buffer.clone()
                }
            }
            EditorMode::Source => self.source_buffer.clone(),
        }
    }

    fn doc_title(&self) -> String {
        self.current_file
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("Untitled.md")
            .to_string()
    }

    fn base_dir(&self) -> Option<PathBuf> {
        self.current_file
            .as_ref()
            .map(|p| normalized_parent(p))
            .or_else(|| self.workspace_root.clone())
    }

    fn set_workspace(&mut self, dir: PathBuf) {
        self.workspace_tree = scan_workspace_tree(&dir);
        self.workspace_root = Some(dir);
    }

    fn refresh_workspace(&mut self) {
        if let Some(root) = self.workspace_root.clone() {
            self.workspace_tree = scan_workspace_tree(&root);
        }
    }

    fn toggle_mode(&mut self) {
        self.wysiwyg.all_selected = false;
        match self.mode {
            EditorMode::Wysiwyg => {
                if self.wysiwyg_dirty_since_sync {
                    self.source_buffer = self.doc.to_markdown();
                    self.wysiwyg_dirty_since_sync = false;
                }
                self.source_dirty_since_sync = false;
                self.mode = EditorMode::Source;
            }
            EditorMode::Source => {
                if self.source_dirty_since_sync {
                    self.history
                        .push_structural(&self.doc, self.wysiwyg.active_block);
                    self.doc = Document::from_markdown(&self.source_buffer);
                    self.wysiwyg.active_block = Some(0);
                    self.source_dirty_since_sync = false;
                    self.wysiwyg_dirty_since_sync = false;
                }
                self.mode = EditorMode::Wysiwyg;
            }
        }
    }

    fn active_outline(&mut self) -> Vec<OutlineEntry> {
        match self.mode {
            EditorMode::Wysiwyg => self.doc.outline(),
            EditorMode::Source => {
                let mut h = DefaultHasher::new();
                self.source_buffer.hash(&mut h);
                let hash = h.finish();
                let len = self.source_buffer.len();
                if self.cached_source_outline.0 != hash || self.cached_source_outline.1 != len {
                    let parsed = Document::from_markdown(&self.source_buffer);
                    self.cached_source_outline = (hash, len, parsed.outline());
                }
                self.cached_source_outline.2.clone()
            }
        }
    }

    fn mark_wysiwyg_dirty(&mut self) {
        self.dirty = true;
        self.recovery_dirty = true;
        self.wysiwyg_dirty_since_sync = true;
    }

    fn mark_source_dirty(&mut self) {
        self.dirty = true;
        self.recovery_dirty = true;
        self.source_dirty_since_sync = true;
    }

    fn surrender_any_focus(ctx: &egui::Context) {
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
    }

    fn request_or_run(&mut self, ctx: &egui::Context, action: PendingAction) {
        if self.dirty {
            Self::surrender_any_focus(ctx);
            self.pending_unsaved = Some(action);
        } else {
            self.execute_pending_action(ctx, action);
        }
    }

    fn execute_pending_action(&mut self, ctx: &egui::Context, action: PendingAction) {
        match action {
            PendingAction::CloseApp => {
                clear_recovery_backup(self.current_file.as_deref());
                self.allow_close_now = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
                ctx.request_repaint();
            }
            PendingAction::NewDocument => {
                clear_recovery_backup(self.current_file.as_deref());
                self.doc = Document::default();
                self.source_buffer.clear();
                self.wysiwyg_dirty_since_sync = false;
                self.source_dirty_since_sync = false;
                self.current_file = None;
                self.last_disk_sig = None;
                self.file_watcher = None;
                self.external_change_detected = false;
                self.external_file_deleted = false;
                self.dirty = false;
                self.recovery_dirty = false;
                self.history.clear();
                self.images.clear();
                self.wysiwyg.active_block = Some(0);
                self.wysiwyg.all_selected = false;
                self.wysiwyg.request_focus = Some((0, CursorPlacement::Start));
            }
            PendingAction::OpenFile(path) => {
                clear_recovery_backup(self.current_file.as_deref());
                self.load_file_now(ctx, path);
            }
            PendingAction::OpenFileDialog => {
                self.open_file_dialog_async(ctx);
            }
        }
    }

    fn spawn_file_dialog<F>(&mut self, ctx: &egui::Context, f: F)
    where
        F: FnOnce() -> DialogResult + Send + 'static,
    {
        if self.dialog_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.dialog_rx = Some(rx);
        let ctx_clone = ctx.clone();
        std::thread::spawn(move || {
            let result = f();
            let _ = tx.send(result);
            ctx_clone.request_repaint();
        });
    }

    fn open_file_dialog_async(&mut self, ctx: &egui::Context) {
        let base_dir = self.base_dir();
        self.spawn_file_dialog(ctx, move || {
            let mut dlg = rfd::FileDialog::new()
                .add_filter("Markdown", &["md", "markdown", "mdown", "mkd", "txt"]);
            if let Some(dir) = base_dir {
                dlg = dlg.set_directory(dir);
            }
            DialogResult::OpenFile(dlg.pick_file())
        });
    }

    fn restart_file_watcher(&mut self, ctx: &egui::Context) {
        self.file_watcher = self.current_file.clone().map(|path| {
            FileWatcher::start(
                path,
                self.last_disk_sig,
                Some(ctx.clone()),
                FILE_WATCH_INTERVAL,
            )
        });
    }

    fn check_external_file_changes(&mut self) {
        let Some(path) = self.current_file.clone() else {
            return;
        };
        let disk_sig = file_signature(&path);
        if disk_sig == self.last_disk_sig && !self.external_file_deleted {
            return;
        }
        if disk_sig.is_none() {
            if self.last_disk_sig.is_some() {
                self.external_change_detected = true;
                self.external_file_deleted = true;
            }
            return;
        }

        if !self.dirty {
            // Buffer is clean: auto-reload seamlessly while preserving viewport and active block.
            if let Ok((content, sig)) = read_markdown_file(&path) {
                self.doc = Document::from_markdown(&content);
                self.source_buffer = content;
                self.wysiwyg_dirty_since_sync = false;
                self.source_dirty_since_sync = false;
                self.last_disk_sig = sig.or(disk_sig);
                self.external_change_detected = false;
                self.external_file_deleted = false;
                self.history.clear();
                let max_block = self.doc.blocks.len().saturating_sub(1);
                if let Some(active) = self.wysiwyg.active_block {
                    self.wysiwyg.active_block = Some(active.min(max_block));
                }
                self.wysiwyg.active_table_cell = None;
                self.wysiwyg.all_selected = false;
                self.set_toast(format!("Reloaded {}", self.doc_title()), false);
            }
            // On transient read errors (e.g. non-atomic writer mid-flush), keep last_disk_sig
            // untouched so the next check retries cleanly.
        } else {
            self.external_change_detected = true;
            self.external_file_deleted = false;
        }
    }

    fn load_file_now(&mut self, ctx: &egui::Context, path: PathBuf) {
        match read_markdown_file(&path) {
            Ok((content, sig)) => {
                self.doc = Document::from_markdown(&content);
                self.source_buffer = content;
                self.wysiwyg_dirty_since_sync = false;
                self.source_dirty_since_sync = false;
                self.last_disk_sig = sig;
                self.external_change_detected = false;
                self.external_file_deleted = false;
                self.dirty = false;
                self.recovery_dirty = false;
                self.history.clear();
                self.images.clear();
                self.wysiwyg.active_block = Some(0);
                self.wysiwyg.active_table_cell = None;
                self.wysiwyg.all_selected = false;
                if self.workspace_root.is_none() {
                    let parent = normalized_parent(&path);
                    if parent.is_dir() {
                        self.set_workspace(parent);
                    }
                }
                self.current_file = Some(path);
                self.restart_file_watcher(ctx);
                self.set_toast(format!("Opened {}", self.doc_title()), false);
            }
            Err(e) => {
                self.set_toast(e, true);
            }
        }
    }

    fn save_current(&mut self, ctx: &egui::Context, then: Option<PendingAction>) -> bool {
        if let Some(path) = self.current_file.clone() {
            // Re-verify disk signature before overwriting if we haven't already warned the user.
            if !self.external_change_detected {
                let disk_sig = file_signature(&path);
                if disk_sig != self.last_disk_sig {
                    self.external_change_detected = true;
                    self.external_file_deleted = disk_sig.is_none();
                    self.set_toast(
                        "File changed on disk — click Reload or press Ctrl+S again to overwrite",
                        true,
                    );
                    return false;
                }
            }

            let content = self.current_markdown();
            match atomic_write(&path, &content) {
                Ok(sig) => {
                    self.source_buffer = content;
                    self.wysiwyg_dirty_since_sync = false;
                    self.last_disk_sig = sig;
                    self.external_change_detected = false;
                    self.external_file_deleted = false;
                    self.dirty = false;
                    self.recovery_dirty = false;
                    clear_recovery_backup(Some(&path));
                    self.restart_file_watcher(ctx);
                    self.set_toast(format!("Saved {}", self.doc_title()), false);
                    if let Some(action) = then {
                        self.execute_pending_action(ctx, action);
                    }
                    true
                }
                Err(e) => {
                    self.set_toast(e, true);
                    false
                }
            }
        } else {
            self.save_as_async(ctx, then);
            true
        }
    }

    fn save_as_async(&mut self, ctx: &egui::Context, then: Option<PendingAction>) {
        let doc_title = self.doc_title();
        let base_dir = self.base_dir();
        self.spawn_file_dialog(ctx, move || {
            let mut dlg = rfd::FileDialog::new()
                .add_filter("Markdown", &["md", "markdown"])
                .set_file_name(doc_title);
            if let Some(dir) = base_dir {
                dlg = dlg.set_directory(dir);
            }
            DialogResult::SaveAs {
                path: dlg.save_file(),
                then,
            }
        });
    }

    fn complete_save_as(&mut self, ctx: &egui::Context, mut path: PathBuf, then: Option<PendingAction>) {
        if path.extension().is_none() {
            path.set_extension("md");
        }
        let content = self.current_markdown();
        match atomic_write(&path, &content) {
            Ok(sig) => {
                clear_recovery_backup(self.current_file.as_deref());
                self.source_buffer = content;
                self.wysiwyg_dirty_since_sync = false;
                self.current_file = Some(path.clone());
                self.last_disk_sig = sig;
                self.external_change_detected = false;
                self.external_file_deleted = false;
                self.dirty = false;
                self.recovery_dirty = false;
                self.restart_file_watcher(ctx);
                if self.workspace_root.is_none() {
                    let parent = normalized_parent(&path);
                    if parent.is_dir() {
                        self.set_workspace(parent);
                    }
                } else {
                    self.refresh_workspace();
                }
                self.set_toast(format!("Saved {}", self.doc_title()), false);
                if let Some(action) = then {
                    self.execute_pending_action(ctx, action);
                }
            }
            Err(e) => {
                self.set_toast(e, true);
            }
        }
    }

    fn open_folder_dialog(&mut self, ctx: &egui::Context) {
        let base_dir = self.base_dir();
        self.spawn_file_dialog(ctx, move || {
            let mut dlg = rfd::FileDialog::new();
            if let Some(dir) = base_dir {
                dlg = dlg.set_directory(dir);
            }
            DialogResult::OpenFolder(dlg.pick_folder())
        });
    }

    fn export_html_dialog(&mut self, ctx: &egui::Context) {
        let stem = self
            .current_file
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("document")
            .to_string();
        let base_dir = self.base_dir();
        self.spawn_file_dialog(ctx, move || {
            let mut dlg = rfd::FileDialog::new()
                .add_filter("HTML Document", &["html"])
                .set_file_name(format!("{stem}.html"));
            if let Some(dir) = base_dir {
                dlg = dlg.set_directory(dir);
            }
            DialogResult::ExportHtml(dlg.save_file())
        });
    }

    fn export_pdf_dialog(&mut self, ctx: &egui::Context) {
        if self.bg_rx.is_some() {
            self.set_toast("A PDF export is already running…", false);
            return;
        }
        let stem = self
            .current_file
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("document")
            .to_string();
        let base_dir = self.base_dir();
        self.spawn_file_dialog(ctx, move || {
            let mut dlg = rfd::FileDialog::new()
                .add_filter("PDF Document", &["pdf"])
                .set_file_name(format!("{stem}.pdf"));
            if let Some(dir) = base_dir {
                dlg = dlg.set_directory(dir);
            }
            DialogResult::ExportPdf(dlg.save_file())
        });
    }

    fn start_pdf_export(&mut self, ctx: &egui::Context, path: PathBuf) {
        let md = self.current_markdown();
        let title = self.doc_title();
        let base_dir = self.base_dir();
        let palette = self.theme_watcher.palette.clone();
        let ctx_clone = ctx.clone();

        let (tx, rx) = mpsc::channel();
        self.bg_rx = Some(rx);
        self.set_toast("Exporting PDF…", false);

        std::thread::spawn(move || {
            let hl = CodeHighlighter::new();
            let res = export_pdf_file(&path, &md, &title, base_dir.as_deref(), &hl, &palette)
                .map(|()| path);
            let _ = tx.send(BgJobResult::PdfExport(res));
            ctx_clone.request_repaint();
        });
    }

    fn insert_image_dialog(&mut self, ctx: &egui::Context, replace_block_idx: Option<usize>) {
        let base_dir = self.base_dir();
        self.spawn_file_dialog(ctx, move || {
            let mut dlg = rfd::FileDialog::new()
                .add_filter("Images", &["png", "jpg", "jpeg", "webp", "gif"]);
            if let Some(dir) = base_dir {
                dlg = dlg.set_directory(dir);
            }
            DialogResult::InsertImage {
                path: dlg.pick_file(),
                replace_block_idx,
            }
        });
    }

    fn complete_insert_image(&mut self, chosen: PathBuf, replace_block_idx: Option<usize>) {
        let display_path = if let Some(base) = self.base_dir() {
            chosen
                .strip_prefix(&base)
                .map(|rel| rel.to_string_lossy().to_string())
                .unwrap_or_else(|_| chosen.to_string_lossy().to_string())
        } else {
            chosen.to_string_lossy().to_string()
        };
        let alt = chosen
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("image")
            .to_string();

        if let Some(idx) = replace_block_idx {
            if matches!(
                self.doc.blocks.get(idx).map(|b| &b.kind),
                Some(BlockKind::Image { .. })
            ) {
                self.history
                    .push_structural(&self.doc, self.wysiwyg.active_block);
                if let Some(BlockKind::Image { path, alt: a, .. }) =
                    self.doc.blocks.get_mut(idx).map(|b| &mut b.kind)
                {
                    *path = display_path;
                    if a.is_empty() {
                        *a = alt;
                    }
                }
                self.mark_wysiwyg_dirty();
            }
        } else {
            insert_block_after_active(
                &mut self.doc,
                &mut self.wysiwyg,
                &mut self.history,
                Block::new(BlockKind::Image {
                    alt,
                    path: display_path,
                    title: String::new(),
                }),
            );
            self.mark_wysiwyg_dirty();
        }
    }

    /// Processes keyboard accelerators for the Unsaved Changes modal *before* any
    /// editor panel runs so `S` / `C` / `D` / `Enter` can never leak into a `TextEdit`.
    fn handle_unsaved_modal_keys(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_unsaved.clone() else {
            return;
        };
        let key_cancel = consume_exact_key(ctx, Modifiers::NONE, Key::Escape)
            || consume_exact_key(ctx, Modifiers::NONE, Key::C);
        let key_discard = consume_exact_key(ctx, Modifiers::NONE, Key::D);
        let key_save = consume_exact_key(ctx, Modifiers::NONE, Key::S)
            || consume_exact_key(ctx, Modifiers::NONE, Key::Enter);

        if key_cancel {
            self.pending_unsaved = None;
        } else if key_discard {
            self.pending_unsaved = None;
            self.execute_pending_action(ctx, pending);
        } else if key_save {
            self.pending_unsaved = None;
            self.save_current(ctx, Some(pending));
        }
    }

    fn handle_global_shortcuts(&mut self, ctx: &egui::Context) {
        if self.pending_unsaved.is_some() {
            return;
        }
        if self.new_file_modal {
            if consume_exact_key(ctx, Modifiers::NONE, Key::Escape) {
                self.new_file_modal = false;
                self.new_file_error = None;
            }
            return;
        }

        let cmd = Modifiers::COMMAND;
        let cmd_shift = Modifiers::COMMAND | Modifiers::SHIFT;

        // Check Ctrl+Shift+* shortcuts BEFORE Ctrl+* so modifiers can never collide.
        if consume_exact_key(ctx, cmd_shift, Key::S) {
            self.save_as_async(ctx, None);
        } else if consume_exact_key(ctx, cmd, Key::S) {
            self.save_current(ctx, None);
        }

        if consume_exact_key(ctx, cmd_shift, Key::O) {
            self.open_folder_dialog(ctx);
        } else if consume_exact_key(ctx, cmd, Key::O) {
            self.request_or_run(ctx, PendingAction::OpenFileDialog);
        }

        if consume_exact_key(ctx, cmd_shift, Key::L) {
            self.sidebar_open = !self.sidebar_open;
        }

        if consume_exact_key(ctx, cmd, Key::Slash) {
            self.toggle_mode();
        }

        if consume_exact_key(ctx, cmd, Key::N) {
            self.request_or_run(ctx, PendingAction::NewDocument);
        }

        if consume_exact_key(ctx, cmd, Key::F) {
            self.wysiwyg.all_selected = false;
            self.find_open = true;
            self.replace_open = false;
            self.find_needs_focus = true;
            self.wysiwyg.search_query = self.find_query.clone();
        }
        if consume_exact_key(ctx, cmd, Key::H) {
            self.wysiwyg.all_selected = false;
            self.find_open = true;
            self.replace_open = true;
            self.find_needs_focus = true;
            self.wysiwyg.search_query = self.find_query.clone();
        }

        if consume_exact_key(ctx, Modifiers::NONE, Key::F8) && self.mode == EditorMode::Wysiwyg {
            self.wysiwyg.focus_mode = !self.wysiwyg.focus_mode;
        }
        if consume_exact_key(ctx, Modifiers::NONE, Key::F1) {
            self.show_shortcuts = !self.show_shortcuts;
        }

        // Only consume Escape when an overlay/bar or whole-document selection is active
        // (never block table cell exit or popups).
        if (self.show_shortcuts || self.find_open || self.wysiwyg.all_selected)
            && consume_exact_key(ctx, Modifiers::NONE, Key::Escape)
        {
            if self.show_shortcuts {
                self.show_shortcuts = false;
            } else if self.find_open {
                self.find_open = false;
                self.wysiwyg.search_query.clear();
            } else if self.wysiwyg.all_selected {
                self.wysiwyg.all_selected = false;
                let idx = self
                    .wysiwyg
                    .active_block
                    .unwrap_or(0)
                    .min(self.doc.blocks.len().saturating_sub(1));
                self.wysiwyg.active_block = Some(idx);
                self.wysiwyg.request_focus = Some((idx, CursorPlacement::End));
            }
        }

        // WYSIWYG-specific shortcuts: only fire when Shortcuts modal is closed and no utility
        // input (Find, Replace, Sidebar Filter, Image Alt/Path) holds keyboard focus.
        let any_focused = ctx.memory(|m| m.focused()).is_some();
        if self.wysiwyg.all_selected && (any_focused || self.mode != EditorMode::Wysiwyg || self.show_shortcuts) {
            self.wysiwyg.all_selected = false;
        }
        let wysiwyg_edit_eligible = self.mode == EditorMode::Wysiwyg
            && !self.show_shortcuts
            && (!any_focused || is_wysiwyg_block_focused(ctx, &self.doc, &self.wysiwyg));

        if wysiwyg_edit_eligible {
            // Ctrl/Cmd+A selects the entire document in WYSIWYG mode (matching Code mode muscle memory).
            // Fall through so a fast same-frame Cmd+A -> Cmd+C immediately copies the whole document.
            if consume_exact_key(ctx, cmd, Key::A) {
                self.wysiwyg.all_selected = true;
                self.wysiwyg.request_focus = None;
                self.wysiwyg.request_table_cell_focus = None;
                Self::surrender_any_focus(ctx);
            }

            if self.wysiwyg.all_selected {
                if self.handle_whole_doc_selection_events(ctx) {
                    return;
                }
            }

            if consume_exact_key(ctx, cmd_shift, Key::Q) {
                self.wysiwyg.all_selected = false;
                if toggle_active_blockquote(&mut self.doc, &mut self.wysiwyg, &mut self.history) {
                    self.mark_wysiwyg_dirty();
                }
                return;
            }

            if consume_exact_key(ctx, cmd_shift, Key::Z) || consume_exact_key(ctx, cmd, Key::Y) {
                self.wysiwyg.all_selected = false;
                if let Some(snap) = self.history.redo(&self.doc, self.wysiwyg.active_block) {
                    self.doc = snap.doc;
                    self.wysiwyg.active_block = snap.active_block;
                    if let Some(idx) = snap.active_block {
                        self.wysiwyg.request_focus = Some((idx, CursorPlacement::End));
                    }
                    self.mark_wysiwyg_dirty();
                }
            } else if consume_exact_key(ctx, cmd, Key::Z) {
                self.wysiwyg.all_selected = false;
                if let Some(snap) = self.history.undo(&self.doc, self.wysiwyg.active_block) {
                    self.doc = snap.doc;
                    self.wysiwyg.active_block = snap.active_block;
                    if let Some(idx) = snap.active_block {
                        self.wysiwyg.request_focus = Some((idx, CursorPlacement::End));
                    }
                    self.mark_wysiwyg_dirty();
                }
            }

            if consume_exact_key(ctx, cmd, Key::B)
                && apply_inline_wrap(
                    ctx,
                    &mut self.doc,
                    &mut self.wysiwyg,
                    &mut self.history,
                    "**",
                    "**",
                )
            {
                self.mark_wysiwyg_dirty();
            }
            if consume_exact_key(ctx, cmd, Key::I)
                && apply_inline_wrap(
                    ctx,
                    &mut self.doc,
                    &mut self.wysiwyg,
                    &mut self.history,
                    "*",
                    "*",
                )
            {
                self.mark_wysiwyg_dirty();
            }
            if consume_exact_key(ctx, cmd, Key::E)
                && apply_inline_wrap(
                    ctx,
                    &mut self.doc,
                    &mut self.wysiwyg,
                    &mut self.history,
                    "`",
                    "`",
                )
            {
                self.mark_wysiwyg_dirty();
            }
            if consume_exact_key(ctx, cmd, Key::K)
                && apply_inline_wrap(
                    ctx,
                    &mut self.doc,
                    &mut self.wysiwyg,
                    &mut self.history,
                    "[",
                    "](https://)",
                )
            {
                self.mark_wysiwyg_dirty();
            }
            if consume_exact_key(ctx, cmd_shift, Key::X)
                && apply_inline_wrap(
                    ctx,
                    &mut self.doc,
                    &mut self.wysiwyg,
                    &mut self.history,
                    "~~",
                    "~~",
                )
            {
                self.mark_wysiwyg_dirty();
            }

            for (key, lvl) in [
                (Key::Num0, 0),
                (Key::Num1, 1),
                (Key::Num2, 2),
                (Key::Num3, 3),
                (Key::Num4, 4),
                (Key::Num5, 5),
                (Key::Num6, 6),
            ] {
                if consume_exact_key(ctx, cmd, key)
                    && set_active_block_heading(
                        &mut self.doc,
                        &mut self.wysiwyg,
                        &mut self.history,
                        lvl,
                    )
                {
                    self.mark_wysiwyg_dirty();
                }
            }

            if consume_exact_key(ctx, cmd_shift, Key::C) {
                insert_block_after_active(
                    &mut self.doc,
                    &mut self.wysiwyg,
                    &mut self.history,
                    Block::new(BlockKind::CodeBlock {
                        lang: "rust".into(),
                        code: String::new(),
                    }),
                );
                self.mark_wysiwyg_dirty();
            }
            if consume_exact_key(ctx, cmd_shift, Key::T) {
                insert_block_after_active(
                    &mut self.doc,
                    &mut self.wysiwyg,
                    &mut self.history,
                    Block::new(BlockKind::Table {
                        alignments: vec![TableAlign::None, TableAlign::None],
                        headers: vec!["Column 1".into(), "Column 2".into()],
                        rows: vec![vec![String::new(), String::new()]],
                    }),
                );
                self.mark_wysiwyg_dirty();
            }
        }

        // Plain Ctrl+Q (checked after Ctrl+Shift+Q so blockquote toggle never quits the app!)
        if consume_exact_key(ctx, cmd, Key::Q) {
            self.request_or_run(ctx, PendingAction::CloseApp);
        }
    }

    /// Handles clipboard, deletion, navigation, and replacement input while the entire
    /// WYSIWYG document is selected via `Ctrl/Cmd+A`. Returns `true` when an event was handled.
    fn handle_whole_doc_selection_events(&mut self, ctx: &egui::Context) -> bool {
        let mut copy_requested = false;
        let mut cut_requested = false;
        let mut pasted_text: Option<String> = None;
        let mut typed_text = String::new();

        ctx.input_mut(|i| {
            let no_cmd = !i.modifiers.command && !i.modifiers.ctrl && !i.modifiers.alt;
            let mut kept = Vec::with_capacity(i.events.len());
            for ev in i.events.drain(..) {
                match ev {
                    Event::Copy => copy_requested = true,
                    Event::Cut => cut_requested = true,
                    Event::Paste(s) => pasted_text = Some(s),
                    Event::Text(s) if no_cmd && !s.is_empty() && !s.chars().all(char::is_control) => {
                        typed_text.push_str(&s);
                    }
                    other => kept.push(other),
                }
            }
            i.events = kept;
        });

        if copy_requested {
            ctx.copy_text(self.current_markdown());
            self.set_toast("Copied entire document", false);
            return true;
        }

        if cut_requested {
            ctx.copy_text(self.current_markdown());
            self.history
                .push_structural(&self.doc, self.wysiwyg.active_block);
            self.doc = Document::default();
            self.wysiwyg.all_selected = false;
            self.wysiwyg.active_block = Some(0);
            self.wysiwyg.active_table_cell = None;
            self.wysiwyg.request_focus = Some((0, CursorPlacement::Start));
            self.mark_wysiwyg_dirty();
            self.set_toast("Cut entire document", false);
            return true;
        }

        if let Some(pasted) = pasted_text {
            self.history
                .push_structural(&self.doc, self.wysiwyg.active_block);
            self.doc = Document::from_markdown(&pasted);
            self.wysiwyg.all_selected = false;
            self.wysiwyg.active_block = Some(0);
            self.wysiwyg.active_table_cell = None;
            self.wysiwyg.request_focus = Some((0, CursorPlacement::Start));
            self.mark_wysiwyg_dirty();
            return true;
        }

        if consume_exact_key(ctx, Modifiers::NONE, Key::Backspace)
            || consume_exact_key(ctx, Modifiers::NONE, Key::Delete)
        {
            self.history
                .push_structural(&self.doc, self.wysiwyg.active_block);
            self.doc = Document::default();
            self.wysiwyg.all_selected = false;
            self.wysiwyg.active_block = Some(0);
            self.wysiwyg.active_table_cell = None;
            self.wysiwyg.request_focus = Some((0, CursorPlacement::Start));
            self.mark_wysiwyg_dirty();
            return true;
        }

        if !typed_text.is_empty() {
            self.history
                .push_structural(&self.doc, self.wysiwyg.active_block);
            self.doc = Document {
                blocks: vec![Block::paragraph(typed_text)],
            };
            self.wysiwyg.all_selected = false;
            self.wysiwyg.active_block = Some(0);
            self.wysiwyg.active_table_cell = None;
            self.wysiwyg.request_focus = Some((0, CursorPlacement::End));
            self.mark_wysiwyg_dirty();
            return true;
        }

        if consume_exact_key(ctx, Modifiers::NONE, Key::ArrowUp)
            || consume_exact_key(ctx, Modifiers::NONE, Key::ArrowLeft)
            || consume_exact_key(ctx, Modifiers::NONE, Key::Home)
        {
            self.wysiwyg.all_selected = false;
            self.wysiwyg.active_block = Some(0);
            self.wysiwyg.request_focus = Some((0, CursorPlacement::Start));
            return true;
        }

        if consume_exact_key(ctx, Modifiers::NONE, Key::ArrowDown)
            || consume_exact_key(ctx, Modifiers::NONE, Key::ArrowRight)
            || consume_exact_key(ctx, Modifiers::NONE, Key::End)
        {
            let last = self.doc.blocks.len().saturating_sub(1);
            self.wysiwyg.all_selected = false;
            self.wysiwyg.active_block = Some(last);
            self.wysiwyg.request_focus = Some((last, CursorPlacement::End));
            return true;
        }

        false
    }

    fn find_matching_blocks(&self) -> Vec<usize> {
        let q = self.find_query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        match self.mode {
            EditorMode::Wysiwyg => self
                .doc
                .blocks
                .iter()
                .enumerate()
                .filter_map(|(i, b)| {
                    if b.searchable_text().to_lowercase().contains(&q) {
                        Some(i)
                    } else {
                        None
                    }
                })
                .collect(),
            EditorMode::Source => self
                .source_buffer
                .lines()
                .enumerate()
                .filter_map(|(i, line)| {
                    if line.to_lowercase().contains(&q) {
                        Some(i)
                    } else {
                        None
                    }
                })
                .collect(),
        }
    }

    fn jump_to_match(&mut self, delta: isize) {
        if self.mode != EditorMode::Wysiwyg {
            return;
        }
        let matches = self.find_matching_blocks();
        if matches.is_empty() {
            return;
        }
        let len = matches.len() as isize;
        self.find_match_cursor =
            ((self.find_match_cursor as isize + delta).rem_euclid(len)) as usize;
        let block_idx = matches[self.find_match_cursor];
        let block_id = self.doc.blocks[block_idx].id;
        self.wysiwyg.active_block = Some(block_idx);
        self.wysiwyg.scroll_to_block = Some(block_id);
    }

    fn replace_all_matches(&mut self) {
        let q = self.find_query.trim().to_string();
        if q.is_empty() {
            return;
        }
        let rep = self.replace_text.clone();
        match self.mode {
            EditorMode::Wysiwyg => {
                // Only snapshot undo history if at least one replacement will occur.
                let mut preview_doc = self.doc.clone();
                let mut count = 0usize;
                for block in &mut preview_doc.blocks {
                    match &mut block.kind {
                        BlockKind::Heading { text, .. }
                        | BlockKind::Paragraph { text }
                        | BlockKind::BlockQuote { text }
                        | BlockKind::ListItem { text, .. } => {
                            let (replaced, c) = replace_case_insensitive(text, &q, &rep);
                            if c > 0 {
                                *text = replaced;
                                count += c;
                            }
                        }
                        BlockKind::CodeBlock { code, .. } => {
                            let (replaced, c) = replace_case_insensitive(code, &q, &rep);
                            if c > 0 {
                                *code = replaced;
                                count += c;
                            }
                        }
                        BlockKind::Table { headers, rows, .. } => {
                            for h in headers.iter_mut() {
                                let (replaced, c) = replace_case_insensitive(h, &q, &rep);
                                if c > 0 {
                                    *h = replaced;
                                    count += c;
                                }
                            }
                            for row in rows.iter_mut() {
                                for cell in row.iter_mut() {
                                    let (replaced, c) = replace_case_insensitive(cell, &q, &rep);
                                    if c > 0 {
                                        *cell = replaced;
                                        count += c;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if count > 0 {
                    self.history
                        .push_structural(&self.doc, self.wysiwyg.active_block);
                    self.doc = preview_doc;
                    self.mark_wysiwyg_dirty();
                }
                self.set_toast(format!("Replaced {count} occurrence(s)"), false);
            }
            EditorMode::Source => {
                let (replaced, count) = replace_case_insensitive(&self.source_buffer, &q, &rep);
                if count > 0 {
                    self.source_buffer = replaced;
                    self.mark_source_dirty();
                }
                self.set_toast(format!("Replaced {count} occurrence(s)"), false);
            }
        }
    }

    fn poll_background_housekeeping(&mut self, ctx: &egui::Context) {
        // 0. Poll async file dialogs (off GUI thread so Wayland ping/pong never stalls)
        if let Some(rx) = &self.dialog_rx {
            if let Ok(result) = rx.try_recv() {
                self.dialog_rx = None;
                match result {
                    DialogResult::OpenFile(Some(path)) => {
                        clear_recovery_backup(self.current_file.as_deref());
                        self.load_file_now(ctx, path);
                    }
                    DialogResult::SaveAs {
                        path: Some(path),
                        then,
                    } => {
                        self.complete_save_as(ctx, path, then);
                    }
                    DialogResult::OpenFolder(Some(folder)) => {
                        self.set_workspace(folder);
                        self.sidebar_open = true;
                        self.sidebar_tab = SidebarTab::Files;
                    }
                    DialogResult::ExportHtml(Some(path)) => {
                        let md = self.current_markdown();
                        match export_html_file(
                            &path,
                            &md,
                            &self.doc_title(),
                            &self.highlighter,
                            &self.theme_watcher.palette,
                        ) {
                            Ok(()) => {
                                self.set_toast(format!("Exported HTML → {}", path.display()), false)
                            }
                            Err(e) => self.set_toast(e, true),
                        }
                    }
                    DialogResult::ExportPdf(Some(path)) => {
                        self.start_pdf_export(ctx, path);
                    }
                    DialogResult::InsertImage {
                        path: Some(chosen),
                        replace_block_idx,
                    } => {
                        self.complete_insert_image(chosen, replace_block_idx);
                    }
                    _ => {}
                }
            }
        }

        // 0b. Poll async background jobs (PDF export)
        if let Some(rx) = &self.bg_rx {
            if let Ok(msg) = rx.try_recv() {
                self.bg_rx = None;
                match msg {
                    BgJobResult::PdfExport(Ok(path)) => {
                        self.set_toast(format!("Exported PDF → {}", path.display()), false);
                    }
                    BgJobResult::PdfExport(Err(e)) => {
                        self.set_toast(e, true);
                    }
                }
            }
        }

        // 1. Live Omarchy theme watcher
        if self.theme_watcher.poll_reload() {
            self.theme_watcher.apply_to_ctx(ctx);
        }

        // 2. External file modification / deletion check (watcher event + 1.5s fallback while active)
        let mut watcher_fired = false;
        if let Some(watcher) = &self.file_watcher {
            while watcher.rx.try_recv().is_ok() {
                watcher_fired = true;
            }
        }
        if watcher_fired || self.last_mtime_check.elapsed() >= Duration::from_millis(1500) {
            self.last_mtime_check = Instant::now();
            self.check_external_file_changes();
        }

        let is_focused = ctx.input(|i| i.focused);

        // 3. Local crash-recovery autosave (every 10s when dirty, or immediately on focus loss)
        let focus_just_lost = self.was_focused && !is_focused;
        self.was_focused = is_focused;
        if self.recovery_dirty
            && (focus_just_lost || self.last_recovery_write.elapsed() >= Duration::from_secs(10))
        {
            self.last_recovery_write = Instant::now();
            let content = self.current_markdown();
            if write_recovery_backup(self.current_file.as_deref(), &content).is_ok() {
                self.recovery_dirty = false;
            }
        }

        // 4. Expire transient toasts naturally by timestamp (never wipe on focus loss)
        if let Some(toast) = &self.toast {
            if Instant::now() >= toast.expires {
                self.toast = None;
            }
        }

        // Only schedule gentle background repaints while focused (or while an async export runs)
        // so hidden Hyprland workspaces never trigger occluded Wayland redraws.
        if is_focused || self.bg_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(750));
        } else if let Some(toast) = &self.toast {
            let remaining = toast.expires.saturating_duration_since(Instant::now());
            ctx.request_repaint_after(remaining + Duration::from_millis(50));
        }
    }
}

fn consume_first_run_welcome() -> bool {
    let state_dir = dirs::state_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))
        .map(|d| d.join("vellum"));
    let Some(dir) = state_dir else {
        return false;
    };
    consume_first_run_marker(&dir.join("welcomed"))
}

fn consume_first_run_marker(marker: &Path) -> bool {
    if marker.exists() {
        return false;
    }
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(marker, b"1\n");
    true
}

impl eframe::App for VellumApp {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        scale_raw_scroll_events(&mut raw_input.events);
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background_housekeeping(ctx);

        // Guard window close if unsaved changes exist
        if ctx.input(|i| i.viewport().close_requested()) && self.dirty && !self.allow_close_now {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            Self::surrender_any_focus(ctx);
            self.pending_unsaved = Some(PendingAction::CloseApp);
        }
        if self.allow_close_now {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }

        // Process Unsaved Changes modal keys BEFORE any editor widget can swallow or type them.
        self.handle_unsaved_modal_keys(ctx);
        if self.allow_close_now {
            return;
        }

        // Update window title only when it changes (avoids per-frame Wayland IPC during scroll)
        let dirty_mark = if self.dirty { "● " } else { "" };
        let title = format!("{dirty_mark}{} — Vellum", self.doc_title());
        if title != self.last_window_title {
            self.last_window_title = title.clone();
            ctx.send_viewport_cmd(ViewportCommand::Title(title));
        }

        self.handle_global_shortcuts(ctx);
        if self.allow_close_now {
            return;
        }

        let palette = self.theme_watcher.palette.clone();
        let modal_open = self.pending_unsaved.is_some() || self.new_file_modal;

        // 1. Quiet Omawrite-style bottom chrome (no top bar, no harsh divider lines)
        let stats = match self.mode {
            EditorMode::Wysiwyg => self.doc.stats(),
            EditorMode::Source => {
                let words = self.source_buffer.split_whitespace().count();
                let chars = self.source_buffer.chars().count();
                crate::markdown::DocStats {
                    words,
                    chars,
                    blocks: self.source_buffer.lines().count(),
                    reading_minutes: if words == 0 { 0 } else { words.div_ceil(220) },
                }
            }
        };

        TopBottomPanel::bottom("vellum_bottom_bar")
            .exact_height(34.0)
            .show_separator_line(false)
            .frame(
                Frame::NONE
                    .fill(palette.bg)
                    .inner_margin(Margin::symmetric(14, 5)),
            )
            .show(ctx, |ui| {
                ui.add_enabled_ui(!modal_open, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;

                        // Omawrite-inspired minimal left icon strip:
                        // Save · Open · Font (A) · Sidebar/Outline · WYSIWYG/Code · More
                        if quiet_icon_button(
                            ui,
                            Icon::Save,
                            false,
                            self.dirty,
                            "Save (Ctrl+S)",
                            &palette,
                        )
                        .clicked()
                        {
                            self.save_current(ctx, None);
                        }

                        if quiet_icon_button(
                            ui,
                            Icon::Open,
                            false,
                            false,
                            "Open File (Ctrl+O)",
                            &palette,
                        )
                        .clicked()
                        {
                            self.request_or_run(ctx, PendingAction::OpenFileDialog);
                        }

                        let font_tip = if self.mode == EditorMode::Source {
                            format!(
                                "WYSIWYG typography: {} (click to cycle)",
                                self.font_preset.label()
                            )
                        } else {
                            format!(
                                "Typography: {} (click to cycle)",
                                self.font_preset.label()
                            )
                        };
                        if quiet_icon_button(ui, Icon::Font, false, false, &font_tip, &palette)
                            .clicked()
                        {
                            self.font_preset = self.font_preset.next();
                            configure_fonts(ctx, self.font_preset);
                            self.set_toast(format!("Font: {}", self.font_preset.label()), false);
                        }

                        // Sidebar / Outline toggle (default closed)
                        if quiet_icon_button(
                            ui,
                            Icon::Sidebar,
                            self.sidebar_open,
                            false,
                            if self.sidebar_open {
                                "Hide Outline & Files (Ctrl+Shift+L)"
                            } else {
                                "Show Outline & Files (Ctrl+Shift+L)"
                            },
                            &palette,
                        )
                        .clicked()
                        {
                            self.sidebar_open = !self.sidebar_open;
                        }

                        // WYSIWYG / Omawrite-style Code toggle (default WYSIWYG)
                        let is_code_mode = self.mode == EditorMode::Source;
                        if quiet_icon_button(
                            ui,
                            if is_code_mode {
                                Icon::ModeWysiwyg
                            } else {
                                Icon::ModeCode
                            },
                            is_code_mode,
                            false,
                            if is_code_mode {
                                "Switch to WYSIWYG Mode (Ctrl+/)"
                            } else {
                                "Switch to Code Mode (Ctrl+/)"
                            },
                            &palette,
                        )
                        .clicked()
                        {
                            self.toggle_mode();
                        }

                        // Compact overflow menu for all remaining Vellum actions
                        let more_id = Id::new("vellum_more_menu");
                        let more_resp = quiet_icon_button(
                            ui,
                            Icon::More,
                            ui.memory(|m| m.is_popup_open(more_id)),
                            false,
                            "More actions",
                            &palette,
                        );
                        if more_resp.clicked() {
                            ui.memory_mut(|m| m.toggle_popup(more_id));
                        }
                        egui::popup_above_or_below_widget(
                            ui,
                            more_id,
                            &more_resp,
                            egui::AboveOrBelow::Above,
                            PopupCloseBehavior::CloseOnClickOutside,
                            |ui| {
                                ui.set_min_width(220.0);
                                if ui.button("New Document  (Ctrl+N)").clicked() {
                                    ui.memory_mut(|m| m.close_popup());
                                    self.request_or_run(ctx, PendingAction::NewDocument);
                                }
                                if ui.button("Open Folder…  (Ctrl+Shift+O)").clicked() {
                                    ui.memory_mut(|m| m.close_popup());
                                    self.open_folder_dialog(ctx);
                                }
                                if ui.button("Save As…  (Ctrl+Shift+S)").clicked() {
                                    ui.memory_mut(|m| m.close_popup());
                                    self.save_as_async(ctx, None);
                                }
                                if let Some(file_path) = self.current_file.clone() {
                                    if ui.button("Reveal in Files").clicked() {
                                        ui.memory_mut(|m| m.close_popup());
                                        reveal_in_file_manager(&file_path);
                                    }
                                }
                                ui.separator();
                                if self.mode == EditorMode::Wysiwyg {
                                    if ui.button("Insert Local Image…").clicked() {
                                        ui.memory_mut(|m| m.close_popup());
                                        self.insert_image_dialog(ctx, None);
                                    }
                                }
                                if ui.button("Find & Replace  (Ctrl+H)").clicked() {
                                    ui.memory_mut(|m| m.close_popup());
                                    self.find_open = true;
                                    self.replace_open = true;
                                    self.find_needs_focus = true;
                                    self.wysiwyg.search_query = self.find_query.clone();
                                }
                                if self.mode == EditorMode::Wysiwyg
                                    && ui
                                        .checkbox(&mut self.wysiwyg.focus_mode, "Focus Mode  (F8)")
                                        .clicked()
                                {
                                    ui.memory_mut(|m| m.close_popup());
                                }
                                ui.separator();
                                if ui.button("Export HTML…").clicked() {
                                    ui.memory_mut(|m| m.close_popup());
                                    self.export_html_dialog(ctx);
                                }
                                if ui.button("Export PDF…").clicked() {
                                    ui.memory_mut(|m| m.close_popup());
                                    self.export_pdf_dialog(ctx);
                                }
                                ui.separator();
                                if ui.button("Keyboard Shortcuts  (F1)").clicked() {
                                    ui.memory_mut(|m| m.close_popup());
                                    self.show_shortcuts = true;
                                }
                            },
                        );

                        ui.add_space(8.0);

                        // Reserve right-side space for the word count so long status messages truncate cleanly.
                        let word_label = if stats.words == 1 {
                            "1 Word".to_string()
                        } else {
                            format!("{} Words", stats.words)
                        };
                        let avail_status_w = (ui.available_width() - 96.0).max(40.0);

                        if let Some(toast) = &self.toast {
                            let color = if toast.is_error {
                                palette.red
                            } else {
                                palette.fg_dim
                            };
                            ui.add_sized(
                                [avail_status_w, 20.0],
                                egui::Label::new(
                                    RichText::new(toast.message.as_str())
                                        .font(font_id(11.5, false, false, true))
                                        .color(color),
                                )
                                .truncate(),
                            )
                            .on_hover_text(toast.message.as_str());
                        } else {
                            let file_label = if self.dirty {
                                format!("● {}", self.doc_title())
                            } else {
                                self.doc_title()
                            };
                            let label_color = if self.dirty {
                                if palette.is_dark {
                                    palette.yellow.gamma_multiply(0.85)
                                } else {
                                    palette.orange
                                }
                            } else {
                                palette.fg_dim.gamma_multiply(0.8)
                            };
                            if let Some(file_path) = self.current_file.clone() {
                                let resp = ui.add_sized(
                                    [avail_status_w, 20.0],
                                    egui::Label::new(
                                        RichText::new(file_label)
                                            .font(font_id(11.5, false, false, true))
                                            .color(label_color),
                                    )
                                    .truncate()
                                    .selectable(false)
                                    .sense(Sense::click()),
                                );
                                if resp.hovered() {
                                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                }
                                if resp
                                    .on_hover_text(format!(
                                        "Reveal in Files\n{}",
                                        file_path.display()
                                    ))
                                    .clicked()
                                {
                                    reveal_in_file_manager(&file_path);
                                }
                            } else {
                                ui.add_sized(
                                    [avail_status_w, 20.0],
                                    egui::Label::new(
                                        RichText::new(file_label)
                                            .font(font_id(11.5, false, false, true))
                                            .color(label_color),
                                    )
                                    .truncate(),
                                );
                            }
                        }

                        // Bottom-right quiet word count (matches Omawrite's "281 Words")
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(word_label)
                                    .font(font_id(11.5, false, false, true))
                                    .color(palette.fg_dim),
                            )
                            .on_hover_text(format!(
                                "{} chars · {} min read",
                                stats.chars, stats.reading_minutes
                            ));
                        });
                    });
                });
            });

        // 2. Left Sidebar (Outline & Files, closed by default)
        if self.sidebar_open {
            let outline = self.active_outline();
            SidePanel::left("vellum_sidebar")
                .resizable(true)
                .default_width(235.0)
                .width_range(170.0..=360.0)
                .show_separator_line(false)
                .frame(
                    Frame::NONE
                        .fill(palette.bg_dark)
                        .stroke(Stroke::new(1.0_f32, palette.muted.gamma_multiply(0.22))),
                )
                .show(ctx, |ui| {
                    ui.add_enabled_ui(!modal_open, |ui| {
                        if let Some(action) = render_sidebar(
                            ui,
                            &mut self.sidebar_tab,
                            &mut self.sidebar_filter,
                            self.workspace_root.as_deref(),
                            &self.workspace_tree,
                            self.current_file.as_deref(),
                            &outline,
                            &palette,
                        ) {
                            match action {
                                SidebarAction::OpenFile(p) => {
                                    self.request_or_run(ctx, PendingAction::OpenFile(p));
                                }
                                SidebarAction::OpenFolderDialog => {
                                    self.open_folder_dialog(ctx);
                                }
                                SidebarAction::NewFileInWorkspace => {
                                    Self::surrender_any_focus(ctx);
                                    self.new_file_name = "untitled.md".to_string();
                                    self.new_file_error = None;
                                    self.new_file_needs_focus = true;
                                    self.new_file_modal = true;
                                }
                                SidebarAction::RefreshWorkspace => {
                                    self.refresh_workspace();
                                }
                                SidebarAction::JumpToBlock {
                                    block_index,
                                    block_id,
                                    outline_ordinal,
                                } => {
                                    let (target_idx, target_id) = if self.mode == EditorMode::Source
                                    {
                                        self.toggle_mode();
                                        let fresh_outline = self.doc.outline();
                                        if let Some(entry) = fresh_outline.get(outline_ordinal) {
                                            (entry.block_index, entry.block_id)
                                        } else {
                                            (0, self.doc.blocks.first().map_or(0, |b| b.id))
                                        }
                                    } else {
                                        (block_index, block_id)
                                    };
                                    self.wysiwyg.all_selected = false;
                                    self.wysiwyg.active_block = Some(target_idx);
                                    self.wysiwyg.scroll_to_block = Some(target_id);
                                    self.wysiwyg.request_focus =
                                        Some((target_idx, CursorPlacement::End));
                                }
                            }
                        }
                    });
                });
        }

        // 3. Main Editor Panel
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(palette.bg))
            .show(ctx, |ui| {
                ui.add_enabled_ui(!modal_open, |ui| {
                    // External disk modification / deletion warning banner
                    if self.external_change_detected {
                        let warn_color = if palette.is_dark {
                            palette.yellow
                        } else {
                            palette.orange
                        };
                        Frame::NONE
                            .fill(warn_color.gamma_multiply(0.16))
                            .inner_margin(Margin::symmetric(14, 6))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    let msg = if self.external_file_deleted {
                                        "This file was deleted or moved on disk outside Vellum."
                                    } else {
                                        "This file changed on disk outside Vellum."
                                    };
                                    ui.label(RichText::new(msg).color(warn_color).size(13.0));
                                    if !self.external_file_deleted
                                        && ui.small_button("Reload from disk").clicked()
                                    {
                                        if let Some(p) = self.current_file.clone() {
                                            self.request_or_run(ctx, PendingAction::OpenFile(p));
                                        }
                                    }
                                    if ui.small_button("Keep my version").clicked() {
                                        self.external_change_detected = false;
                                        self.external_file_deleted = false;
                                        if let Some(p) = &self.current_file {
                                            self.last_disk_sig = file_signature(p);
                                        }
                                        self.restart_file_watcher(ctx);
                                    }
                                });
                            });
                    }

                    // Floating Find & Replace Bar
                    if self.find_open {
                        Frame::NONE
                            .fill(palette.bg_dark)
                            .stroke(Stroke::new(1.0_f32, palette.muted.gamma_multiply(0.5)))
                            .inner_margin(Margin::symmetric(12, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Find:").size(12.5).color(palette.fg_dim),
                                    );
                                    let find_id = Id::new("vellum_find_input");
                                    let resp = ui.add(
                                        TextEdit::singleline(&mut self.find_query)
                                            .id(find_id)
                                            .desired_width(210.0)
                                            .hint_text("Search document…"),
                                    );
                                    if self.find_needs_focus {
                                        resp.request_focus();
                                        self.find_needs_focus = false;
                                    }
                                    if resp.changed() {
                                        self.wysiwyg.search_query = self.find_query.clone();
                                        self.find_match_cursor = 0;
                                    }
                                    if resp.lost_focus()
                                        && ui.input(|i| i.key_pressed(Key::Enter))
                                    {
                                        self.jump_to_match(1);
                                        resp.request_focus();
                                    }
                                    let matches = self.find_matching_blocks();
                                    let unit = if self.mode == EditorMode::Wysiwyg {
                                        "block(s)"
                                    } else {
                                        "line(s)"
                                    };
                                    ui.label(
                                        RichText::new(format!("{} {unit}", matches.len()))
                                            .size(12.0)
                                            .color(palette.fg_dim),
                                    );
                                    if self.mode == EditorMode::Wysiwyg {
                                        if ui.small_button("Prev").clicked() {
                                            self.jump_to_match(-1);
                                        }
                                        if ui.small_button("Next").clicked() {
                                            self.jump_to_match(1);
                                        }
                                    }
                                    if ui
                                        .small_button(if self.replace_open {
                                            "Hide Replace"
                                        } else {
                                            "Replace"
                                        })
                                        .clicked()
                                    {
                                        self.replace_open = !self.replace_open;
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(Align::Center),
                                        |ui| {
                                            if ui.small_button("×").clicked() {
                                                self.find_open = false;
                                                self.wysiwyg.search_query.clear();
                                            }
                                        },
                                    );
                                });
                                if self.replace_open {
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Replace:")
                                                .size(12.5)
                                                .color(palette.fg_dim),
                                        );
                                        ui.add(
                                            TextEdit::singleline(&mut self.replace_text)
                                                .desired_width(210.0)
                                                .hint_text("Replacement text…"),
                                        );
                                        if ui.small_button("Replace All").clicked() {
                                            self.replace_all_matches();
                                        }
                                    });
                                }
                            });
                    }

                    // Editor Body
                    match self.mode {
                        EditorMode::Wysiwyg => {
                            let base_dir = self.base_dir();
                            ScrollArea::vertical()
                                .id_salt("vellum_wysiwyg_scroll")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    let res = render_wysiwyg(
                                        ui,
                                        &mut self.doc,
                                        &mut self.wysiwyg,
                                        &mut self.history,
                                        &self.highlighter,
                                        &mut self.images,
                                        &palette,
                                        base_dir.as_deref(),
                                    );
                                    if res.modified {
                                        self.mark_wysiwyg_dirty();
                                    }
                                    for action in res.actions {
                                        match action {
                                            EditorAction::OpenLocalMarkdown(p) => {
                                                self.request_or_run(
                                                    ctx,
                                                    PendingAction::OpenFile(p),
                                                );
                                            }
                                            EditorAction::CopyToast(msg) => {
                                                self.set_toast(msg, false);
                                            }
                                            EditorAction::BrowseImageForBlock(idx) => {
                                                self.insert_image_dialog(ctx, Some(idx));
                                            }
                                        }
                                    }
                                });
                        }
                        EditorMode::Source => {
                            let avail_w = ui.available_width();
                            let max_w = 740.0_f32;
                            let side_pad = ((avail_w - max_w) * 0.5).max(32.0);
                            let col_w = (avail_w - side_pad * 2.0).max(260.0);

                            ScrollArea::vertical()
                                .id_salt("vellum_source_scroll")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    Frame::NONE
                                        .inner_margin(Margin {
                                            left: 0,
                                            right: 0,
                                            top: 44,
                                            bottom: 96,
                                        })
                                        .show(ui, |ui| {
                                            ui.horizontal_top(|ui| {
                                                ui.spacing_mut().item_spacing.x = 0.0;
                                                ui.add_space(side_pad);
                                                let p_clone = palette.clone();
                                                let hl = &self.highlighter;
                                                let mut layouter =
                                                    move |ui: &Ui, s: &str, wrap_width: f32| {
                                                        let job = hl.layout_markdown_source(
                                                            s, 15.5, wrap_width, &p_clone,
                                                        );
                                                        ui.fonts(|f| f.layout_job(job))
                                                    };
                                                let resp = ui.add(
                                                    TextEdit::multiline(&mut self.source_buffer)
                                                        .frame(false)
                                                        .font(font_id(15.5, false, false, true))
                                                        .code_editor()
                                                        .desired_width(col_w)
                                                        .desired_rows(36)
                                                        .layouter(&mut layouter),
                                                );
                                                if resp.changed() {
                                                    self.mark_source_dirty();
                                                }
                                                ui.add_space(side_pad);
                                            });
                                        });
                                });
                        }
                    }
                });
            });

        // 4. Modals (Unsaved changes, New File, Shortcuts)
        self.render_modals(ctx, &palette);
    }
}

impl VellumApp {
    fn render_modals(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        if let Some(pending) = self.pending_unsaved.clone() {
            // Full-viewport translucent dimming scrim behind the dialog
            let screen_rect = ctx.screen_rect();
            let scrim_color = if palette.is_dark {
                Color32::from_rgba_unmultiplied(6, 7, 14, 175)
            } else {
                Color32::from_rgba_unmultiplied(20, 22, 30, 110)
            };
            egui::Area::new(Id::new("vellum_unsaved_scrim"))
                .fixed_pos(screen_rect.min)
                .order(egui::Order::Middle)
                .interactable(true)
                .show(ctx, |ui| {
                    let (_, resp) = ui.allocate_exact_size(screen_rect.size(), Sense::click());
                    ui.painter()
                        .rect_filled(screen_rect, egui::CornerRadius::ZERO, scrim_color);
                    if resp.clicked() {
                        self.pending_unsaved = None;
                    }
                });

            let radius = egui::CornerRadius::same(palette.corner_radius.clamp(0.0, 8.0) as u8);
            let card_bg = if palette.is_dark {
                blend_opaque(palette.bg, palette.bg_light, 0.55)
            } else {
                palette.bg
            };
            let btn_bg = if palette.is_dark {
                palette.bg_dark
            } else {
                palette.bg_dark
            };
            let btn_hover = if palette.is_dark {
                palette.bg_light
            } else {
                palette.selection
            };

            egui::Area::new(Id::new("vellum_unsaved_dialog"))
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    Frame::NONE
                        .fill(card_bg)
                        .stroke(Stroke::new(1.0_f32, palette.muted.gamma_multiply(0.85)))
                        .corner_radius(radius)
                        .inner_margin(Margin::same(24))
                        .show(ui, |ui| {
                            ui.set_width(360.0);
                            ui.label(
                                RichText::new("Unsaved changes")
                                    .font(font_id(18.0, true, false, true))
                                    .color(palette.fg_bright),
                            );
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(format!(
                                    "Save changes to {} first?",
                                    self.doc_title()
                                ))
                                .font(font_id(14.0, false, false, true))
                                .color(palette.fg),
                            );
                            ui.add_space(22.0);

                            let btn_w = (360.0 - 20.0) / 3.0;
                            let btn_h = 36.0;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;

                                if omawrite_modal_button(
                                    ui,
                                    "C",
                                    "ancel",
                                    Vec2::new(btn_w, btn_h),
                                    btn_bg,
                                    btn_hover,
                                    palette.fg,
                                    Stroke::new(1.0_f32, palette.muted.gamma_multiply(0.8)),
                                    radius,
                                )
                                .clicked()
                                {
                                    self.pending_unsaved = None;
                                }

                                if omawrite_modal_button(
                                    ui,
                                    "D",
                                    "iscard",
                                    Vec2::new(btn_w, btn_h),
                                    btn_bg,
                                    btn_hover,
                                    palette.fg,
                                    Stroke::new(1.0_f32, palette.muted.gamma_multiply(0.8)),
                                    radius,
                                )
                                .clicked()
                                {
                                    self.pending_unsaved = None;
                                    self.execute_pending_action(ctx, pending.clone());
                                }

                                let accent_fg = palette.accent_foreground();
                                if omawrite_modal_button(
                                    ui,
                                    "S",
                                    "ave",
                                    Vec2::new(btn_w, btn_h),
                                    palette.accent,
                                    blend_opaque(palette.accent, Color32::WHITE, 0.12),
                                    accent_fg,
                                    Stroke::new(1.0_f32, palette.fg_bright.gamma_multiply(0.9)),
                                    radius,
                                )
                                .clicked()
                                {
                                    self.pending_unsaved = None;
                                    self.save_current(ctx, Some(pending.clone()));
                                }
                            });
                        });
                });
        }

        if self.new_file_modal {
            egui::Window::new("New Markdown File")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label("File name:");
                    let input_id = Id::new("vellum_new_file_input");
                    let resp = ui.add(
                        TextEdit::singleline(&mut self.new_file_name)
                            .id(input_id)
                            .desired_width(240.0),
                    );
                    if self.new_file_needs_focus {
                        resp.request_focus();
                        self.new_file_needs_focus = false;
                    }
                    if resp.changed() {
                        self.new_file_error = None;
                    }
                    if let Some(err) = &self.new_file_error {
                        ui.add_space(4.0);
                        ui.label(RichText::new(err.as_str()).size(12.0).color(palette.red));
                    }
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Create").clicked() || enter {
                            if let Some(root) = self.workspace_root.clone() {
                                match validate_new_filename(&self.new_file_name) {
                                    Err(e) => {
                                        self.new_file_error = Some(e);
                                    }
                                    Ok(name) => {
                                        let target = root.join(&name);
                                        if target.exists() {
                                            self.new_file_error =
                                                Some(format!("\"{name}\" already exists."));
                                        } else {
                                            let title = target
                                                .file_stem()
                                                .and_then(|s| s.to_str())
                                                .unwrap_or("Untitled");
                                            let initial = format!("# {title}\n\n");
                                            match atomic_write(&target, &initial) {
                                                Ok(_) => {
                                                    self.refresh_workspace();
                                                    self.new_file_modal = false;
                                                    self.new_file_error = None;
                                                    self.request_or_run(
                                                        ctx,
                                                        PendingAction::OpenFile(target),
                                                    );
                                                }
                                                Err(e) => self.new_file_error = Some(e),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if ui.button("Cancel").clicked() {
                            self.new_file_modal = false;
                            self.new_file_error = None;
                        }
                    });
                });
        }

        if self.show_shortcuts {
            let mut open = self.show_shortcuts;
            egui::Window::new("Keyboard Shortcuts")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    egui::Grid::new("vellum_shortcuts_grid")
                        .striped(true)
                        .spacing(Vec2::new(24.0, 6.0))
                        .show(ui, |ui| {
                            let rows = [
                                ("Ctrl+/", "Toggle WYSIWYG / Code Mode"),
                                ("Ctrl+A", "Select Entire Document (WYSIWYG)"),
                                ("Ctrl+S / Ctrl+Shift+S", "Atomic Save / Save As"),
                                ("Ctrl+O / Ctrl+Shift+O", "Open File / Open Folder"),
                                ("Ctrl+N / Ctrl+Q", "New Document / Quit"),
                                ("Ctrl+Shift+L", "Toggle Outline & Files Sidebar"),
                                ("Ctrl+F / Ctrl+H", "Find / Find & Replace"),
                                ("F1 / Esc", "Shortcuts / Close Overlay"),
                                ("F8", "Focus Mode (WYSIWYG)"),
                                ("Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y", "Undo / Redo"),
                                ("Ctrl+B / Ctrl+I / Ctrl+E", "Bold / Italic / Code (WYSIWYG)"),
                                ("Ctrl+K / Ctrl+Shift+X", "Link / Strikethrough (WYSIWYG)"),
                                ("Ctrl+1..6 / Ctrl+0", "Heading 1–6 / Paragraph (WYSIWYG)"),
                                ("Ctrl+Shift+C / Ctrl+Shift+T", "Code Block / Table (WYSIWYG)"),
                                ("Ctrl+Shift+Q", "Toggle Blockquote (WYSIWYG)"),
                                ("Tab / Shift+Tab", "Indent List / Navigate Table Cells"),
                                ("Shift+Enter / Ctrl+Enter", "Soft Line Break / Exit Code Block"),
                                ("Ctrl+Click Link", "Open Link Safely"),
                            ];
                            for (key, desc) in rows {
                                ui.label(
                                    RichText::new(key)
                                        .font(font_id(12.5, true, false, true))
                                        .color(palette.accent),
                                );
                                ui.label(RichText::new(desc).size(13.0));
                                ui.end_row();
                            }
                        });
                });
            self.show_shortcuts = open;
        }
    }
}

/// Blends two opaque RGB colors without lowering alpha (prevents translucent dark cards).
fn blend_opaque(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round() as u8 };
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

/// Case-insensitive, UTF-8-safe replacement matching the semantics of `find_matching_blocks`.
fn replace_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> (String, usize) {
    let q_lower = needle.to_lowercase();
    if q_lower.is_empty() || haystack.is_empty() {
        return (haystack.to_string(), 0);
    }

    let mut folded = String::with_capacity(haystack.len());
    let mut orig_ranges: Vec<(usize, usize)> = Vec::new();
    for (byte_start, ch) in haystack.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            let start = folded.len();
            folded.push(lc);
            for _ in start..folded.len() {
                orig_ranges.push((byte_start, byte_end));
            }
        }
    }

    let mut out = String::with_capacity(haystack.len());
    let mut pos = 0usize;
    let mut fpos = 0usize;
    let mut count = 0usize;

    while fpos < folded.len() {
        let Some(rel) = folded[fpos..].find(&q_lower) else {
            break;
        };
        let f_start = fpos + rel;
        let f_end = f_start + q_lower.len();
        if f_start >= orig_ranges.len() || f_end == 0 || f_end > orig_ranges.len() {
            break;
        }
        let m_start = orig_ranges[f_start].0;
        let m_end = orig_ranges[f_end - 1].1;
        if m_start >= pos
            && m_end > m_start
            && haystack.is_char_boundary(m_start)
            && haystack.is_char_boundary(m_end)
        {
            out.push_str(&haystack[pos..m_start]);
            out.push_str(replacement);
            pos = m_end;
            count += 1;
        }
        fpos = f_end;
    }

    if count == 0 {
        return (haystack.to_string(), 0);
    }
    out.push_str(&haystack[pos..]);
    (out, count)
}

/// Paints a crisp Omawrite-style rectangular modal button with an underlined access key
/// (e.g., `C` + `ancel`, `D` + `iscard`, `S` + `ave`).
#[allow(clippy::too_many_arguments)]
fn omawrite_modal_button(
    ui: &mut Ui,
    accel: &str,
    rest: &str,
    size: Vec2,
    fill: Color32,
    hover_fill: Color32,
    text_color: Color32,
    stroke: Stroke,
    radius: egui::CornerRadius,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let bg = if resp.hovered() { hover_fill } else { fill };
    ui.painter()
        .rect(rect, radius, bg, stroke, egui::StrokeKind::Inside);

    let mut job = egui::text::LayoutJob::default();
    let base_fmt = egui::text::TextFormat {
        font_id: font_id(13.5, false, false, true),
        color: text_color,
        ..Default::default()
    };
    let mut accel_fmt = base_fmt.clone();
    accel_fmt.underline = Stroke::new(1.0_f32, text_color);
    job.append(accel, 0.0, accel_fmt);
    job.append(rest, 0.0, base_fmt);

    let galley = ui.fonts(|f| f.layout_job(job));
    let text_pos = egui::pos2(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    ui.painter().galley(text_pos, galley, text_color);
    resp
}

/// Scales non-zoom `MouseWheelUnit::Point` (touchpad) events and splits large deltas
/// into sub-8pt chunks so egui applies them immediately in the current frame without
/// routing touchpad gestures through its laggy exponential mouse-wheel smoother.
fn scale_raw_scroll_events(events: &mut Vec<Event>) {
    let mut out = Vec::with_capacity(events.len());
    for ev in events.drain(..) {
        match ev {
            Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta,
                modifiers,
            } if !(modifiers.ctrl || modifiers.mac_cmd || modifiers.command) => {
                let scaled = delta * POINT_SCROLL_MULTIPLIER;
                let len = scaled.length();
                if len <= MAX_DIRECT_POINT_DELTA {
                    out.push(Event::MouseWheel {
                        unit: MouseWheelUnit::Point,
                        delta: scaled,
                        modifiers,
                    });
                } else {
                    let chunks = (len / MAX_DIRECT_POINT_DELTA).ceil().clamp(2.0, 256.0) as usize;
                    let piece = scaled / chunks as f32;
                    for _ in 0..chunks {
                        out.push(Event::MouseWheel {
                            unit: MouseWheelUnit::Point,
                            delta: piece,
                            modifiers,
                        });
                    }
                }
            }
            other => out.push(other),
        }
    }
    *events = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_scroll_events_are_scaled_and_kept_below_smoothing_threshold() {
        let mut events = vec![Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: Vec2::new(0.0, -10.0),
            modifiers: Modifiers::NONE,
        }];
        scale_raw_scroll_events(&mut events);

        assert!(events.len() >= 10);
        let mut total = Vec2::ZERO;
        for ev in &events {
            if let Event::MouseWheel { unit, delta, .. } = ev {
                assert_eq!(*unit, MouseWheelUnit::Point);
                assert!(
                    delta.length() < 8.0,
                    "chunk {} exceeds egui smoothing cutoff",
                    delta.length()
                );
                total += *delta;
            } else {
                panic!("unexpected event: {ev:?}");
            }
        }
        assert!((total.y - (-70.0)).abs() < 1e-4, "total.y = {}", total.y);
    }

    #[test]
    fn zoom_and_line_scroll_events_are_not_altered_by_point_scaler() {
        let mut events = vec![
            Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: Vec2::new(0.0, 5.0),
                modifiers: Modifiers::CTRL,
            },
            Event::MouseWheel {
                unit: MouseWheelUnit::Line,
                delta: Vec2::new(0.0, -1.0),
                modifiers: Modifiers::NONE,
            },
        ];
        scale_raw_scroll_events(&mut events);
        assert_eq!(events.len(), 2);
        match events[0] {
            Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta,
                modifiers,
            } => {
                assert_eq!(delta, Vec2::new(0.0, 5.0));
                assert!(modifiers.ctrl);
            }
            ref other => panic!("unexpected: {other:?}"),
        }
        match events[1] {
            Event::MouseWheel {
                unit: MouseWheelUnit::Line,
                delta,
                ..
            } => {
                assert_eq!(delta, Vec2::new(0.0, -1.0));
            }
            ref other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn first_run_welcome_marker_triggers_only_once() {
        let tmp = std::env::temp_dir().join(format!("vellum_welcome_test_{}", std::process::id()));
        let marker = tmp.join("welcomed");
        let _ = std::fs::remove_dir_all(&tmp);

        assert!(consume_first_run_marker(&marker));
        assert!(marker.exists());
        assert!(!consume_first_run_marker(&marker));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn case_insensitive_replace_handles_mixed_case_and_unicode() {
        let (res, count) = replace_case_insensitive("Hello hello HELLO İẞ", "hello", "hi");
        assert_eq!(count, 3);
        assert_eq!(res, "hi hi hi İẞ");

        let (res2, count2) = replace_case_insensitive("İẞ and İİK", "i", "X");
        assert!(count2 >= 1);
        assert!(!res2.is_empty());
    }

    #[test]
    fn blend_opaque_preserves_full_alpha() {
        let c = blend_opaque(Color32::from_rgb(20, 20, 30), Color32::from_rgb(60, 70, 90), 0.5);
        assert_eq!(c.a(), 255);
    }

    #[test]
    fn file_watcher_stays_silent_until_disk_change_and_tracks_delete_recreate() {
        let tmp = std::env::temp_dir().join(format!("vellum_watch_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let file = tmp.join("live.md");
        std::fs::write(&file, "# Initial\n").unwrap();

        let initial_sig = file_signature(&file);
        let watcher = FileWatcher::start(file.clone(), initial_sig, None, Duration::from_millis(25));

        // Unchanged file must not fire notifications
        assert!(watcher.rx.recv_timeout(Duration::from_millis(90)).is_err());

        // External edit triggers promptly
        std::fs::write(&file, "# Updated content\n").unwrap();
        assert!(watcher.rx.recv_timeout(Duration::from_millis(500)).is_ok());

        // Deleting the file triggers promptly
        std::fs::remove_file(&file).unwrap();
        assert!(watcher.rx.recv_timeout(Duration::from_millis(500)).is_ok());

        // Recreating the file triggers promptly
        std::fs::write(&file, "# Recreated\n").unwrap();
        assert!(watcher.rx.recv_timeout(Duration::from_millis(500)).is_ok());

        drop(watcher);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn consume_exact_key_does_not_conflate_shift_modifiers() {
        let ctx = egui::Context::default();
        let mut raw = egui::RawInput::default();
        raw.modifiers = Modifiers::COMMAND | Modifiers::SHIFT;
        raw.events.push(Event::Key {
            key: Key::Q,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND | Modifiers::SHIFT,
        });
        ctx.begin_pass(raw);
        // Ctrl+Q must NOT match Ctrl+Shift+Q!
        assert!(!consume_exact_key(&ctx, Modifiers::COMMAND, Key::Q));
        assert!(consume_exact_key(
            &ctx,
            Modifiers::COMMAND | Modifiers::SHIFT,
            Key::Q
        ));
        let _ = ctx.end_pass();
    }

    fn make_test_app(markdown: &str) -> VellumApp {
        VellumApp {
            doc: Document::from_markdown(markdown),
            source_buffer: markdown.to_string(),
            mode: EditorMode::Wysiwyg,
            wysiwyg: WysiwygState::default(),
            history: UndoHistory::new(),
            wysiwyg_dirty_since_sync: false,
            source_dirty_since_sync: false,
            cached_source_outline: (0, 0, Vec::new()),
            current_file: None,
            last_disk_sig: None,
            file_watcher: None,
            external_change_detected: false,
            external_file_deleted: false,
            last_mtime_check: Instant::now(),
            dirty: false,
            last_recovery_write: Instant::now(),
            recovery_dirty: false,
            was_focused: true,
            workspace_root: None,
            workspace_tree: Vec::new(),
            sidebar_open: false,
            sidebar_tab: SidebarTab::Outline,
            sidebar_filter: String::new(),
            find_open: false,
            replace_open: false,
            find_needs_focus: false,
            find_query: String::new(),
            replace_text: String::new(),
            find_match_cursor: 0,
            show_shortcuts: false,
            new_file_modal: false,
            new_file_needs_focus: false,
            new_file_name: String::new(),
            new_file_error: None,
            pending_unsaved: None,
            allow_close_now: false,
            bg_rx: None,
            dialog_rx: None,
            toast: None,
            last_window_title: String::new(),
            font_preset: FontPreset::Sans,
            theme_watcher: ThemeWatcher::new(),
            highlighter: CodeHighlighter::new(),
            images: LocalImageCache::default(),
        }
    }

    fn copied_texts(output: &egui::FullOutput) -> Vec<String> {
        output
            .platform_output
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn wysiwyg_ctrl_a_then_copy_copies_entire_document() {
        let md = "# Heading One\n\nFirst paragraph.\n\n## Section Two\n\nSecond paragraph.\n";
        let mut app = make_test_app(md);
        let ctx = egui::Context::default();

        // Simulate focus inside the first block's TextEdit before pressing Ctrl+A.
        let first_block_id = app.doc.blocks[0].id;
        let first_edit_id = Id::new(("vellum_block_edit", first_block_id));

        // Frame 1: Ctrl+A selects the whole document and surrenders single-block focus.
        let mut raw = egui::RawInput::default();
        raw.modifiers = Modifiers::COMMAND;
        raw.events.push(Event::Key {
            key: Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        });
        ctx.begin_pass(raw);
        ctx.memory_mut(|m| m.request_focus(first_edit_id));
        assert!(ctx.memory(|m| m.has_focus(first_edit_id)));
        app.handle_global_shortcuts(&ctx);
        let _ = ctx.end_pass();
        assert!(app.wysiwyg.all_selected);
        assert!(ctx.memory(|m| m.focused()).is_none());

        // Frame 2: Ctrl+C (Event::Copy) copies the entire Markdown document.
        let mut raw_copy = egui::RawInput::default();
        raw_copy.events.push(Event::Copy);
        ctx.begin_pass(raw_copy);
        app.handle_global_shortcuts(&ctx);
        let out = ctx.end_pass();

        assert_eq!(copied_texts(&out), vec![md.to_string()]);
        assert!(app.wysiwyg.all_selected);
    }

    #[test]
    fn wysiwyg_same_frame_ctrl_a_and_copy_copies_entire_document() {
        let md = "# Alpha\n\nBeta\n";
        let mut app = make_test_app(md);
        let ctx = egui::Context::default();

        let mut raw = egui::RawInput::default();
        raw.modifiers = Modifiers::COMMAND;
        raw.events.push(Event::Key {
            key: Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        });
        raw.events.push(Event::Copy);
        ctx.begin_pass(raw);
        app.handle_global_shortcuts(&ctx);
        let out = ctx.end_pass();

        assert_eq!(copied_texts(&out), vec![md.to_string()]);
    }

    #[test]
    fn wysiwyg_ctrl_a_backspace_and_undo_round_trips_document() {
        let md = "# Title\n\nBody paragraph.\n";
        let mut app = make_test_app(md);
        let ctx = egui::Context::default();

        // Select all + Backspace
        let mut raw = egui::RawInput::default();
        raw.modifiers = Modifiers::COMMAND;
        raw.events.push(Event::Key {
            key: Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        });
        ctx.begin_pass(raw);
        app.handle_global_shortcuts(&ctx);
        let _ = ctx.end_pass();

        let mut raw_bs = egui::RawInput::default();
        raw_bs.events.push(Event::Key {
            key: Key::Backspace,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        ctx.begin_pass(raw_bs);
        app.handle_global_shortcuts(&ctx);
        let _ = ctx.end_pass();

        assert!(!app.wysiwyg.all_selected);
        assert_eq!(app.doc.blocks.len(), 1);
        assert_eq!(app.doc.to_markdown().trim(), "");

        // Ctrl+Z restores all blocks
        let mut raw_undo = egui::RawInput::default();
        raw_undo.modifiers = Modifiers::COMMAND;
        raw_undo.events.push(Event::Key {
            key: Key::Z,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        });
        ctx.begin_pass(raw_undo);
        app.handle_global_shortcuts(&ctx);
        let _ = ctx.end_pass();

        assert_eq!(app.doc.blocks.len(), 2);
        assert!(app.doc.to_markdown().contains("# Title"));
        assert!(app.doc.to_markdown().contains("Body paragraph."));
    }

    #[test]
    fn wysiwyg_ctrl_a_does_not_steal_focus_from_utility_inputs() {
        let mut app = make_test_app("# One\n\nTwo\n");
        let ctx = egui::Context::default();

        let find_id = Id::new("vellum_find_input");

        let mut raw = egui::RawInput::default();
        raw.modifiers = Modifiers::COMMAND;
        raw.events.push(Event::Key {
            key: Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        });
        ctx.begin_pass(raw);
        ctx.memory_mut(|m| m.request_focus(find_id));
        app.handle_global_shortcuts(&ctx);
        assert!(!app.wysiwyg.all_selected);
        assert!(ctx.memory(|m| m.has_focus(find_id)));
        let _ = ctx.end_pass();
    }
}
