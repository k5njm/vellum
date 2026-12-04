use crate::editor::history::UndoHistory;
use crate::editor::wysiwyg::{
    apply_inline_wrap, insert_block_after_active, render_wysiwyg, set_active_block_heading,
    toggle_active_blockquote, CursorPlacement, EditorAction, WysiwygState,
};
use crate::export::{export_html_file, export_pdf_file};
use crate::highlight::CodeHighlighter;
use crate::images::LocalImageCache;
use crate::io::{
    atomic_write, clear_recovery_backup, file_mtime, read_markdown_file, reveal_in_file_manager,
    scan_workspace_tree, write_recovery_backup, TreeEntry,
};
use crate::markdown::{Block, BlockKind, Document, ListKind, TableAlign};
use crate::theme::{configure_fonts, font_id, ThemeWatcher};
use crate::ui::sidebar::{render_sidebar, SidebarAction, SidebarTab};
use egui::{
    Align, CornerRadius, CursorIcon, Event, Frame, Key, Margin, Modifiers, MouseWheelUnit,
    RichText, ScrollArea, Sense, SidePanel, Stroke, TextEdit, TopBottomPanel, Ui, Vec2,
    ViewportCommand,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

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

const WELCOME_DOC: &str = r#"# Welcome to Vellum

A fast, **100% local**, memory-safe Rust Markdown editor inspired by Typora.

## Quick Start

Type standard Markdown anywhere and it formats immediately:

- Type `# ` through `###### ` for headings (`Ctrl+1`..`Ctrl+6`)
- Type `- `, `1. `, or `- [ ] ` for lists and interactive checkboxes
- Type `> ` for a blockquote, or `---` + Enter for a divider
- Type ```` ```rust ```` + Enter for a syntax-highlighted code block
- Type `| Column A | Column B |` + Enter for an editable GFM table
- Press `Ctrl+/` anytime to toggle **WYSIWYG** and **Source Mode**

- [x] Pure Rust native GPU renderer (`egui` + `wgpu`)
- [x] Live Omarchy theme sync & atomic crash-safe file saves
- [ ] Open a `.md` file (`Ctrl+O`) or folder (`Ctrl+Shift+O`) to begin writing

> **Privacy & Safety**: Vellum never makes network requests, blocks remote tracking images, saves files atomically, and sanitizes all HTML & PDF exports.

```rust
fn main() {
    println!("Fast, safe, local Markdown editing.");
}
```

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+/` | Toggle WYSIWYG / Source Mode |
| `Ctrl+S` | Atomic Save |
| `Ctrl+B` / `Ctrl+I` | Bold / Italic |
| `Ctrl+Shift+L` | Toggle Sidebar |
| `F8` | Focus Mode |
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

pub struct VellumApp {
    doc: Document,
    source_buffer: String,
    mode: EditorMode,
    wysiwyg: WysiwygState,
    history: UndoHistory,

    current_file: Option<PathBuf>,
    last_disk_mtime: Option<SystemTime>,
    external_change_detected: bool,
    last_mtime_check: Instant,
    dirty: bool,
    last_recovery_write: Instant,
    recovery_dirty: bool,

    workspace_root: Option<PathBuf>,
    workspace_tree: Vec<TreeEntry>,
    sidebar_open: bool,
    sidebar_tab: SidebarTab,
    sidebar_filter: String,

    find_open: bool,
    replace_open: bool,
    find_query: String,
    replace_text: String,
    find_match_cursor: usize,

    show_shortcuts: bool,
    new_file_modal: bool,
    new_file_name: String,
    pending_unsaved: Option<PendingAction>,
    allow_close_now: bool,

    toast: Option<Toast>,
    last_window_title: String,
    theme_watcher: ThemeWatcher,
    highlighter: CodeHighlighter,
    images: LocalImageCache,
}

impl VellumApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_path: Option<PathBuf>) -> Self {
        configure_fonts(&cc.egui_ctx);
        cc.egui_ctx.options_mut(|o| {
            o.line_scroll_speed = LINE_SCROLL_SPEED;
        });
        let theme_watcher = ThemeWatcher::new();
        theme_watcher.apply_to_ctx(&cc.egui_ctx);

        let mut app = Self {
            doc: Document::from_markdown(WELCOME_DOC),
            source_buffer: WELCOME_DOC.to_string(),
            mode: EditorMode::Wysiwyg,
            wysiwyg: WysiwygState::default(),
            history: UndoHistory::new(),

            current_file: None,
            last_disk_mtime: None,
            external_change_detected: false,
            last_mtime_check: Instant::now(),
            dirty: false,
            last_recovery_write: Instant::now(),
            recovery_dirty: false,

            workspace_root: None,
            workspace_tree: Vec::new(),
            sidebar_open: true,
            sidebar_tab: SidebarTab::Outline,
            sidebar_filter: String::new(),

            find_open: false,
            replace_open: false,
            find_query: String::new(),
            replace_text: String::new(),
            find_match_cursor: 0,

            show_shortcuts: false,
            new_file_modal: false,
            new_file_name: String::new(),
            pending_unsaved: None,
            allow_close_now: false,

            toast: None,
            last_window_title: String::new(),
            theme_watcher,
            highlighter: CodeHighlighter::new(),
            images: LocalImageCache::default(),
        };

        if let Some(path) = initial_path {
            if path.is_dir() {
                app.set_workspace(path);
                app.sidebar_tab = SidebarTab::Files;
            } else if path.is_file() {
                app.load_file_now(path);
            } else {
                // Non-existent file path passed on CLI -> start a new file targeted at that path
                app.doc = Document::default();
                app.source_buffer = String::new();
                if let Some(parent) = path.parent() {
                    if parent.is_dir() {
                        app.set_workspace(parent.to_path_buf());
                    }
                }
                app.current_file = Some(path);
                app.dirty = false;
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
            EditorMode::Wysiwyg => self.doc.to_markdown(),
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
            .and_then(|p| p.parent().map(Path::to_path_buf))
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
        match self.mode {
            EditorMode::Wysiwyg => {
                self.source_buffer = self.doc.to_markdown();
                self.mode = EditorMode::Source;
            }
            EditorMode::Source => {
                self.history.push_structural(&self.doc, self.wysiwyg.active_block);
                self.doc = Document::from_markdown(&self.source_buffer);
                self.wysiwyg.active_block = Some(0);
                self.mode = EditorMode::Wysiwyg;
            }
        }
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.recovery_dirty = true;
    }

    fn request_or_run(&mut self, action: PendingAction) {
        if self.dirty {
            self.pending_unsaved = Some(action);
        } else {
            self.execute_pending_action(action);
        }
    }

    fn execute_pending_action(&mut self, action: PendingAction) {
        match action {
            PendingAction::CloseApp => {
                self.allow_close_now = true;
            }
            PendingAction::NewDocument => {
                clear_recovery_backup(self.current_file.as_deref());
                self.doc = Document::default();
                self.source_buffer.clear();
                self.current_file = None;
                self.last_disk_mtime = None;
                self.external_change_detected = false;
                self.dirty = false;
                self.recovery_dirty = false;
                self.history.clear();
                self.wysiwyg.active_block = Some(0);
                self.wysiwyg.request_focus = Some((0, CursorPlacement::Start));
            }
            PendingAction::OpenFile(path) => {
                self.load_file_now(path);
            }
            PendingAction::OpenFileDialog => {
                let mut dlg = rfd::FileDialog::new()
                    .add_filter("Markdown", &["md", "markdown", "mdown", "mkd", "txt"]);
                if let Some(dir) = self.base_dir() {
                    dlg = dlg.set_directory(dir);
                }
                if let Some(path) = dlg.pick_file() {
                    self.load_file_now(path);
                }
            }
        }
    }

    fn load_file_now(&mut self, path: PathBuf) {
        match read_markdown_file(&path) {
            Ok((content, mtime)) => {
                self.doc = Document::from_markdown(&content);
                self.source_buffer = content;
                self.last_disk_mtime = mtime;
                self.external_change_detected = false;
                self.dirty = false;
                self.recovery_dirty = false;
                self.history.clear();
                self.wysiwyg.active_block = Some(0);
                if self.workspace_root.is_none() {
                    if let Some(parent) = path.parent() {
                        self.set_workspace(parent.to_path_buf());
                    }
                }
                self.current_file = Some(path.clone());
                self.set_toast(format!("Opened {}", self.doc_title()), false);
            }
            Err(e) => {
                self.set_toast(e, true);
            }
        }
    }

    fn save_current(&mut self) -> bool {
        if let Some(path) = self.current_file.clone() {
            let content = self.current_markdown();
            match atomic_write(&path, &content) {
                Ok(mtime) => {
                    self.last_disk_mtime = mtime;
                    self.external_change_detected = false;
                    self.dirty = false;
                    self.recovery_dirty = false;
                    clear_recovery_backup(Some(&path));
                    self.set_toast(format!("Saved {}", self.doc_title()), false);
                    true
                }
                Err(e) => {
                    self.set_toast(e, true);
                    false
                }
            }
        } else {
            self.save_as()
        }
    }

    fn save_as(&mut self) -> bool {
        let mut dlg = rfd::FileDialog::new()
            .add_filter("Markdown", &["md", "markdown"])
            .set_file_name(self.doc_title());
        if let Some(dir) = self.base_dir() {
            dlg = dlg.set_directory(dir);
        }
        let Some(mut path) = dlg.save_file() else {
            return false;
        };
        if path.extension().is_none() {
            path.set_extension("md");
        }
        let content = self.current_markdown();
        match atomic_write(&path, &content) {
            Ok(mtime) => {
                clear_recovery_backup(self.current_file.as_deref());
                self.current_file = Some(path.clone());
                self.last_disk_mtime = mtime;
                self.external_change_detected = false;
                self.dirty = false;
                self.recovery_dirty = false;
                if self.workspace_root.is_none() {
                    if let Some(parent) = path.parent() {
                        self.set_workspace(parent.to_path_buf());
                    }
                } else {
                    self.refresh_workspace();
                }
                self.set_toast(format!("Saved {}", self.doc_title()), false);
                true
            }
            Err(e) => {
                self.set_toast(e, true);
                false
            }
        }
    }

    fn open_folder_dialog(&mut self) {
        let mut dlg = rfd::FileDialog::new();
        if let Some(dir) = self.base_dir() {
            dlg = dlg.set_directory(dir);
        }
        if let Some(folder) = dlg.pick_folder() {
            self.set_workspace(folder);
            self.sidebar_open = true;
            self.sidebar_tab = SidebarTab::Files;
        }
    }

    fn export_html_dialog(&mut self) {
        let stem = self
            .current_file
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("document");
        let mut dlg = rfd::FileDialog::new()
            .add_filter("HTML Document", &["html"])
            .set_file_name(format!("{stem}.html"));
        if let Some(dir) = self.base_dir() {
            dlg = dlg.set_directory(dir);
        }
        let Some(path) = dlg.save_file() else {
            return;
        };
        let md = self.current_markdown();
        match export_html_file(
            &path,
            &md,
            &self.doc_title(),
            &self.highlighter,
            &self.theme_watcher.palette,
        ) {
            Ok(()) => self.set_toast(format!("Exported HTML → {}", path.display()), false),
            Err(e) => self.set_toast(e, true),
        }
    }

    fn export_pdf_dialog(&mut self) {
        let stem = self
            .current_file
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("document");
        let mut dlg = rfd::FileDialog::new()
            .add_filter("PDF Document", &["pdf"])
            .set_file_name(format!("{stem}.pdf"));
        if let Some(dir) = self.base_dir() {
            dlg = dlg.set_directory(dir);
        }
        let Some(path) = dlg.save_file() else {
            return;
        };
        let md = self.current_markdown();
        let base_dir = self.base_dir();
        match export_pdf_file(
            &path,
            &md,
            &self.doc_title(),
            base_dir.as_deref(),
            &self.highlighter,
            &self.theme_watcher.palette,
        ) {
            Ok(()) => self.set_toast(format!("Exported PDF → {}", path.display()), false),
            Err(e) => self.set_toast(e, true),
        }
    }

    fn insert_image_dialog(&mut self, replace_block_idx: Option<usize>) {
        let mut dlg = rfd::FileDialog::new()
            .add_filter("Images", &["png", "jpg", "jpeg", "webp", "gif"]);
        if let Some(dir) = self.base_dir() {
            dlg = dlg.set_directory(dir);
        }
        let Some(chosen) = dlg.pick_file() else {
            return;
        };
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
                self.history.push_structural(&self.doc, self.wysiwyg.active_block);
                if let Some(BlockKind::Image { path, alt: a, .. }) =
                    self.doc.blocks.get_mut(idx).map(|b| &mut b.kind)
                {
                    *path = display_path;
                    if a.is_empty() {
                        *a = alt;
                    }
                }
                self.mark_dirty();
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
            self.mark_dirty();
        }
    }

    fn handle_global_shortcuts(&mut self, ctx: &egui::Context) {
        let cmd = Modifiers::COMMAND;
        let cmd_shift = Modifiers::COMMAND | Modifiers::SHIFT;

        if ctx.input_mut(|i| i.consume_key(cmd, Key::Slash)) {
            self.toggle_mode();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::S)) {
            self.save_current();
        }
        if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::S)) {
            self.save_as();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::O)) {
            self.request_or_run(PendingAction::OpenFileDialog);
        }
        if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::O)) {
            self.open_folder_dialog();
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::N)) {
            self.request_or_run(PendingAction::NewDocument);
        }
        if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::L)) {
            self.sidebar_open = !self.sidebar_open;
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::F)) {
            self.find_open = true;
            self.replace_open = false;
        }
        if ctx.input_mut(|i| i.consume_key(cmd, Key::H)) {
            self.find_open = true;
            self.replace_open = true;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F8)) {
            self.wysiwyg.focus_mode = !self.wysiwyg.focus_mode;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F1)) {
            self.show_shortcuts = !self.show_shortcuts;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if self.show_shortcuts {
                self.show_shortcuts = false;
            } else if self.find_open {
                self.find_open = false;
                self.wysiwyg.search_query.clear();
            } else if self.new_file_modal {
                self.new_file_modal = false;
            }
        }

        // WYSIWYG-specific shortcuts
        if self.mode == EditorMode::Wysiwyg {
            if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::Z))
                || ctx.input_mut(|i| i.consume_key(cmd, Key::Y))
            {
                if let Some(snap) = self.history.redo(&self.doc, self.wysiwyg.active_block) {
                    self.doc = snap.doc;
                    self.wysiwyg.active_block = snap.active_block;
                    self.mark_dirty();
                }
            } else if ctx.input_mut(|i| i.consume_key(cmd, Key::Z)) {
                if let Some(snap) = self.history.undo(&self.doc, self.wysiwyg.active_block) {
                    self.doc = snap.doc;
                    self.wysiwyg.active_block = snap.active_block;
                    self.mark_dirty();
                }
            }

            if ctx.input_mut(|i| i.consume_key(cmd, Key::B))
                && apply_inline_wrap(ctx, &mut self.doc, &mut self.wysiwyg, &mut self.history, "**", "**")
            {
                self.mark_dirty();
            }
            if ctx.input_mut(|i| i.consume_key(cmd, Key::I))
                && apply_inline_wrap(ctx, &mut self.doc, &mut self.wysiwyg, &mut self.history, "*", "*")
            {
                self.mark_dirty();
            }
            if ctx.input_mut(|i| i.consume_key(cmd, Key::E))
                && apply_inline_wrap(ctx, &mut self.doc, &mut self.wysiwyg, &mut self.history, "`", "`")
            {
                self.mark_dirty();
            }
            if ctx.input_mut(|i| i.consume_key(cmd, Key::K))
                && apply_inline_wrap(ctx, &mut self.doc, &mut self.wysiwyg, &mut self.history, "[", "](https://)")
            {
                self.mark_dirty();
            }
            if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::X))
                && apply_inline_wrap(ctx, &mut self.doc, &mut self.wysiwyg, &mut self.history, "~~", "~~")
            {
                self.mark_dirty();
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
                if ctx.input_mut(|i| i.consume_key(cmd, key))
                    && set_active_block_heading(&mut self.doc, &mut self.wysiwyg, &mut self.history, lvl)
                {
                    self.mark_dirty();
                }
            }

            if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::Q))
                && toggle_active_blockquote(&mut self.doc, &mut self.wysiwyg, &mut self.history)
            {
                self.mark_dirty();
            }
            if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::C)) {
                insert_block_after_active(
                    &mut self.doc,
                    &mut self.wysiwyg,
                    &mut self.history,
                    Block::new(BlockKind::CodeBlock {
                        lang: "rust".into(),
                        code: String::new(),
                    }),
                );
                self.mark_dirty();
            }
            if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::T)) {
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
                self.mark_dirty();
            }
        }
    }

    fn find_matching_blocks(&self) -> Vec<usize> {
        let q = self.find_query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        self.doc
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
            .collect()
    }

    fn jump_to_match(&mut self, delta: isize) {
        let matches = self.find_matching_blocks();
        if matches.is_empty() {
            return;
        }
        let len = matches.len() as isize;
        self.find_match_cursor = ((self.find_match_cursor as isize + delta).rem_euclid(len)) as usize;
        let block_idx = matches[self.find_match_cursor];
        let block_id = self.doc.blocks[block_idx].id;
        self.wysiwyg.active_block = Some(block_idx);
        self.wysiwyg.scroll_to_block = Some(block_id);
    }

    fn replace_all_matches(&mut self) {
        let q = self.find_query.clone();
        if q.is_empty() {
            return;
        }
        let rep = self.replace_text.clone();
        match self.mode {
            EditorMode::Wysiwyg => {
                self.history.push_structural(&self.doc, self.wysiwyg.active_block);
                let mut count = 0usize;
                for block in &mut self.doc.blocks {
                    match &mut block.kind {
                        BlockKind::Heading { text, .. }
                        | BlockKind::Paragraph { text }
                        | BlockKind::BlockQuote { text }
                        | BlockKind::ListItem { text, .. } => {
                            let c = text.matches(&q).count();
                            if c > 0 {
                                *text = text.replace(&q, &rep);
                                count += c;
                            }
                        }
                        BlockKind::CodeBlock { code, .. } => {
                            let c = code.matches(&q).count();
                            if c > 0 {
                                *code = code.replace(&q, &rep);
                                count += c;
                            }
                        }
                        BlockKind::Table { headers, rows, .. } => {
                            for h in headers.iter_mut() {
                                let c = h.matches(&q).count();
                                if c > 0 {
                                    *h = h.replace(&q, &rep);
                                    count += c;
                                }
                            }
                            for row in rows.iter_mut() {
                                for cell in row.iter_mut() {
                                    let c = cell.matches(&q).count();
                                    if c > 0 {
                                        *cell = cell.replace(&q, &rep);
                                        count += c;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if count > 0 {
                    self.mark_dirty();
                }
                self.set_toast(format!("Replaced {count} occurrence(s)"), false);
            }
            EditorMode::Source => {
                let count = self.source_buffer.matches(&q).count();
                if count > 0 {
                    self.source_buffer = self.source_buffer.replace(&q, &rep);
                    self.mark_dirty();
                }
                self.set_toast(format!("Replaced {count} occurrence(s)"), false);
            }
        }
    }

    fn poll_background_housekeeping(&mut self, ctx: &egui::Context) {
        // 1. Live Omarchy theme watcher
        if self.theme_watcher.poll_reload() {
            self.theme_watcher.apply_to_ctx(ctx);
        }

        // 2. External file modification check (~1.5s)
        if self.last_mtime_check.elapsed() >= Duration::from_millis(1500) {
            self.last_mtime_check = Instant::now();
            if let Some(path) = &self.current_file {
                let disk_mtime = file_mtime(path);
                if disk_mtime.is_some() && disk_mtime != self.last_disk_mtime {
                    self.external_change_detected = true;
                }
            }
        }

        // 3. Periodic local crash-recovery autosave (every 10s when dirty)
        if self.recovery_dirty && self.last_recovery_write.elapsed() >= Duration::from_secs(10) {
            self.last_recovery_write = Instant::now();
            self.recovery_dirty = false;
            let content = self.current_markdown();
            write_recovery_backup(self.current_file.as_deref(), &content);
        }

        // 4. Expire transient toasts
        if let Some(toast) = &self.toast {
            if Instant::now() >= toast.expires {
                self.toast = None;
            }
        }

        // Keep polling gently for Omarchy theme switches
        ctx.request_repaint_after(Duration::from_millis(750));
    }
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
            self.pending_unsaved = Some(PendingAction::CloseApp);
        }
        if self.allow_close_now {
            ctx.send_viewport_cmd(ViewportCommand::Close);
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
        let palette = self.theme_watcher.palette.clone();

        // 1. Top minimalist toolbar
        TopBottomPanel::top("vellum_top_bar")
            .exact_height(36.0)
            .frame(
                Frame::NONE
                    .fill(palette.bg_dark)
                    .inner_margin(Margin::symmetric(10, 4))
                    .stroke(Stroke::new(1.0_f32, palette.muted.gamma_multiply(0.35))),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    if ui
                        .selectable_label(self.sidebar_open, RichText::new("☰").size(15.0))
                        .on_hover_text("Toggle Sidebar (Ctrl+Shift+L)")
                        .clicked()
                    {
                        self.sidebar_open = !self.sidebar_open;
                    }

                    ui.separator();

                    ui.menu_button("File", |ui| {
                        if ui.button("New  (Ctrl+N)").clicked() {
                            ui.close_menu();
                            self.request_or_run(PendingAction::NewDocument);
                        }
                        if ui.button("Open File…  (Ctrl+O)").clicked() {
                            ui.close_menu();
                            self.request_or_run(PendingAction::OpenFileDialog);
                        }
                        if ui.button("Open Folder…  (Ctrl+Shift+O)").clicked() {
                            ui.close_menu();
                            self.open_folder_dialog();
                        }
                        ui.separator();
                        if ui.button("Save  (Ctrl+S)").clicked() {
                            ui.close_menu();
                            self.save_current();
                        }
                        if ui.button("Save As…  (Ctrl+Shift+S)").clicked() {
                            ui.close_menu();
                            self.save_as();
                        }
                        ui.separator();
                        if ui.button("Export HTML…").clicked() {
                            ui.close_menu();
                            self.export_html_dialog();
                        }
                        if ui.button("Export PDF…").clicked() {
                            ui.close_menu();
                            self.export_pdf_dialog();
                        }
                    });

                    ui.menu_button("Insert", |ui| {
                        for lvl in 1..=3 {
                            if ui.button(format!("Heading {lvl}  (Ctrl+{lvl})")).clicked() {
                                ui.close_menu();
                                if self.mode == EditorMode::Wysiwyg
                                    && set_active_block_heading(
                                        &mut self.doc,
                                        &mut self.wysiwyg,
                                        &mut self.history,
                                        lvl,
                                    )
                                {
                                    self.mark_dirty();
                                }
                            }
                        }
                        ui.separator();
                        if ui.button("Task Checkbox").clicked() {
                            ui.close_menu();
                            if self.mode == EditorMode::Wysiwyg {
                                insert_block_after_active(
                                    &mut self.doc,
                                    &mut self.wysiwyg,
                                    &mut self.history,
                                    Block::new(BlockKind::ListItem {
                                        kind: ListKind::Task(false),
                                        indent: 0,
                                        text: String::new(),
                                    }),
                                );
                                self.mark_dirty();
                            }
                        }
                        if ui.button("Code Block  (Ctrl+Shift+C)").clicked() {
                            ui.close_menu();
                            if self.mode == EditorMode::Wysiwyg {
                                insert_block_after_active(
                                    &mut self.doc,
                                    &mut self.wysiwyg,
                                    &mut self.history,
                                    Block::new(BlockKind::CodeBlock {
                                        lang: "rust".into(),
                                        code: String::new(),
                                    }),
                                );
                                self.mark_dirty();
                            }
                        }
                        if ui.button("Table  (Ctrl+Shift+T)").clicked() {
                            ui.close_menu();
                            if self.mode == EditorMode::Wysiwyg {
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
                                self.mark_dirty();
                            }
                        }
                        if ui.button("Blockquote  (Ctrl+Shift+Q)").clicked() {
                            ui.close_menu();
                            if self.mode == EditorMode::Wysiwyg
                                && toggle_active_blockquote(
                                    &mut self.doc,
                                    &mut self.wysiwyg,
                                    &mut self.history,
                                )
                            {
                                self.mark_dirty();
                            }
                        }
                        if ui.button("Local Image…").clicked() {
                            ui.close_menu();
                            if self.mode == EditorMode::Wysiwyg {
                                self.insert_image_dialog(None);
                            }
                        }
                        if ui.button("Horizontal Rule").clicked() {
                            ui.close_menu();
                            if self.mode == EditorMode::Wysiwyg {
                                insert_block_after_active(
                                    &mut self.doc,
                                    &mut self.wysiwyg,
                                    &mut self.history,
                                    Block::new(BlockKind::ThematicBreak),
                                );
                                self.mark_dirty();
                            }
                        }
                    });

                    ui.menu_button("View", |ui| {
                        let mode_label = if self.mode == EditorMode::Wysiwyg {
                            "Switch to Source Mode  (Ctrl+/)"
                        } else {
                            "Switch to WYSIWYG Mode  (Ctrl+/)"
                        };
                        if ui.button(mode_label).clicked() {
                            ui.close_menu();
                            self.toggle_mode();
                        }
                        if ui.checkbox(&mut self.wysiwyg.focus_mode, "Focus Mode  (F8)").clicked() {
                            ui.close_menu();
                        }
                        if ui.button("Find & Replace  (Ctrl+F)").clicked() {
                            ui.close_menu();
                            self.find_open = true;
                        }
                        ui.separator();
                        if ui.button("Keyboard Shortcuts  (F1)").clicked() {
                            ui.close_menu();
                            self.show_shortcuts = true;
                        }
                    });

                    // Quick inline formatting buttons in WYSIWYG
                    if self.mode == EditorMode::Wysiwyg {
                        ui.separator();
                        if ui
                            .add_enabled(self.history.can_undo(), egui::Button::new("Undo").small())
                            .on_hover_text("Undo (Ctrl+Z)")
                            .clicked()
                        {
                            if let Some(snap) =
                                self.history.undo(&self.doc, self.wysiwyg.active_block)
                            {
                                self.doc = snap.doc;
                                self.wysiwyg.active_block = snap.active_block;
                                self.mark_dirty();
                            }
                        }
                        if ui
                            .add_enabled(self.history.can_redo(), egui::Button::new("Redo").small())
                            .on_hover_text("Redo (Ctrl+Shift+Z)")
                            .clicked()
                        {
                            if let Some(snap) =
                                self.history.redo(&self.doc, self.wysiwyg.active_block)
                            {
                                self.doc = snap.doc;
                                self.wysiwyg.active_block = snap.active_block;
                                self.mark_dirty();
                            }
                        }
                        ui.separator();
                        if ui
                            .small_button(RichText::new("B").font(font_id(13.0, true, false, false)))
                            .on_hover_text("Bold (Ctrl+B)")
                            .clicked()
                            && apply_inline_wrap(ctx, &mut self.doc, &mut self.wysiwyg, &mut self.history, "**", "**")
                        {
                            self.mark_dirty();
                        }
                        if ui
                            .small_button(RichText::new("I").font(font_id(13.0, false, true, false)))
                            .on_hover_text("Italic (Ctrl+I)")
                            .clicked()
                            && apply_inline_wrap(ctx, &mut self.doc, &mut self.wysiwyg, &mut self.history, "*", "*")
                        {
                            self.mark_dirty();
                        }
                        if ui
                            .small_button(RichText::new("<>").font(font_id(12.0, false, false, true)))
                            .on_hover_text("Inline Code (Ctrl+E)")
                            .clicked()
                            && apply_inline_wrap(ctx, &mut self.doc, &mut self.wysiwyg, &mut self.history, "`", "`")
                        {
                            self.mark_dirty();
                        }
                        if ui
                            .small_button("Link")
                            .on_hover_text("Insert Link (Ctrl+K)")
                            .clicked()
                            && apply_inline_wrap(ctx, &mut self.doc, &mut self.wysiwyg, &mut self.history, "[", "](https://)")
                        {
                            self.mark_dirty();
                        }
                    }

                    // Right side: active filename + mode toggle + shortcuts
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .small_button("?")
                            .on_hover_text("Keyboard Shortcuts (F1)")
                            .clicked()
                        {
                            self.show_shortcuts = !self.show_shortcuts;
                        }

                        let mode_pill = match self.mode {
                            EditorMode::Wysiwyg => "WYSIWYG",
                            EditorMode::Source => "Source",
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(mode_pill)
                                        .font(font_id(12.0, true, false, true))
                                        .color(palette.accent),
                                )
                                .corner_radius(CornerRadius::same(
                                    palette.corner_radius.min(4.0) as u8,
                                )),
                            )
                            .on_hover_text("Toggle WYSIWYG / Source Mode (Ctrl+/)")
                            .clicked()
                        {
                            self.toggle_mode();
                        }

                        ui.add_space(6.0);
                        let title_text = if self.dirty {
                            format!("● {}", self.doc_title())
                        } else {
                            self.doc_title()
                        };
                        let base_title_color = if self.dirty {
                            palette.yellow
                        } else {
                            palette.fg_dim
                        };
                        if let Some(file_path) = self.current_file.clone() {
                            let resp = ui.add(
                                egui::Label::new(
                                    RichText::new(title_text)
                                        .size(13.0)
                                        .color(base_title_color),
                                )
                                .selectable(false)
                                .sense(Sense::click()),
                            );
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                let r = resp.rect;
                                ui.painter().line_segment(
                                    [
                                        egui::pos2(r.left(), r.bottom()),
                                        egui::pos2(r.right(), r.bottom()),
                                    ],
                                    Stroke::new(1.0_f32, palette.accent.gamma_multiply(0.8)),
                                );
                            }
                            let resp = resp.on_hover_text(format!(
                                "Open in file manager\n{}",
                                file_path.display()
                            ));
                            if resp.clicked() {
                                reveal_in_file_manager(&file_path);
                            }
                        } else {
                            ui.label(RichText::new(title_text).size(13.0).color(base_title_color));
                        }
                    });
                });
            });

        // 2. Bottom status bar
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

        TopBottomPanel::bottom("vellum_status_bar")
            .exact_height(26.0)
            .frame(
                Frame::NONE
                    .fill(palette.bg_dark)
                    .inner_margin(Margin::symmetric(12, 3))
                    .stroke(Stroke::new(1.0_f32, palette.muted.gamma_multiply(0.35))),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(
                        RichText::new("Local • Offline-Safe")
                            .size(11.5)
                            .color(palette.green.gamma_multiply(0.9)),
                    );

                    if self.wysiwyg.focus_mode {
                        ui.separator();
                        ui.label(
                            RichText::new("Focus Mode")
                                .size(11.5)
                                .color(palette.accent),
                        );
                    }

                    if let Some(toast) = &self.toast {
                        ui.separator();
                        ui.label(
                            RichText::new(toast.message.as_str())
                                .size(12.0)
                                .color(if toast.is_error {
                                    palette.red
                                } else {
                                    palette.fg_bright
                                }),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} words  ·  {} chars  ·  {} min read",
                                stats.words, stats.chars, stats.reading_minutes
                            ))
                            .size(11.5)
                            .color(palette.fg_dim),
                        );
                    });
                });
            });

        // 3. Left Sidebar (Files & Outline)
        if self.sidebar_open {
            let outline = self.doc.outline();
            SidePanel::left("vellum_sidebar")
                .resizable(true)
                .default_width(240.0)
                .width_range(170.0..=380.0)
                .frame(
                    Frame::NONE
                        .fill(palette.bg_dark)
                        .stroke(Stroke::new(1.0_f32, palette.muted.gamma_multiply(0.35))),
                )
                .show(ctx, |ui| {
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
                                self.request_or_run(PendingAction::OpenFile(p));
                            }
                            SidebarAction::OpenFolderDialog => {
                                self.open_folder_dialog();
                            }
                            SidebarAction::NewFileInWorkspace => {
                                self.new_file_name = "untitled.md".to_string();
                                self.new_file_modal = true;
                            }
                            SidebarAction::RefreshWorkspace => {
                                self.refresh_workspace();
                            }
                            SidebarAction::JumpToBlock {
                                block_index,
                                block_id,
                            } => {
                                if self.mode == EditorMode::Source {
                                    self.toggle_mode();
                                }
                                self.wysiwyg.active_block = Some(block_index);
                                self.wysiwyg.scroll_to_block = Some(block_id);
                                self.wysiwyg.request_focus =
                                    Some((block_index, CursorPlacement::End));
                            }
                        }
                    }
                });
        }

        // 4. Main Editor Panel
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(palette.bg))
            .show(ctx, |ui| {
                // External disk modification warning banner
                if self.external_change_detected {
                    Frame::NONE
                        .fill(palette.yellow.gamma_multiply(0.18))
                        .inner_margin(Margin::symmetric(14, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("This file changed on disk outside Vellum.")
                                        .color(palette.yellow)
                                        .size(13.0),
                                );
                                if ui.small_button("Reload from disk").clicked() {
                                    if let Some(p) = self.current_file.clone() {
                                        self.load_file_now(p);
                                    }
                                }
                                if ui.small_button("Keep my version").clicked() {
                                    self.external_change_detected = false;
                                    if let Some(p) = &self.current_file {
                                        self.last_disk_mtime = file_mtime(p);
                                    }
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
                                ui.label(RichText::new("Find:").size(12.5).color(palette.fg_dim));
                                let resp = ui.add(
                                    TextEdit::singleline(&mut self.find_query)
                                        .desired_width(210.0)
                                        .hint_text("Search document…"),
                                );
                                if resp.changed() {
                                    self.wysiwyg.search_query = self.find_query.clone();
                                    self.find_match_cursor = 0;
                                }
                                let matches = self.find_matching_blocks();
                                ui.label(
                                    RichText::new(format!("{} block(s)", matches.len()))
                                        .size(12.0)
                                        .color(palette.fg_dim),
                                );
                                if ui.small_button("Prev").clicked() {
                                    self.jump_to_match(-1);
                                }
                                if ui.small_button("Next").clicked() {
                                    self.jump_to_match(1);
                                }
                                if ui
                                    .small_button(if self.replace_open { "Hide Replace" } else { "Replace" })
                                    .clicked()
                                {
                                    self.replace_open = !self.replace_open;
                                }
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("×").clicked() {
                                        self.find_open = false;
                                        self.wysiwyg.search_query.clear();
                                    }
                                });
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
                                    self.mark_dirty();
                                }
                                for action in res.actions {
                                    match action {
                                        EditorAction::OpenLocalMarkdown(p) => {
                                            self.request_or_run(PendingAction::OpenFile(p));
                                        }
                                        EditorAction::CopyToast(msg) => {
                                            self.set_toast(msg, false);
                                        }
                                        EditorAction::BrowseImageForBlock(idx) => {
                                            self.insert_image_dialog(Some(idx));
                                        }
                                    }
                                }
                            });
                    }
                    EditorMode::Source => {
                        let avail_w = ui.available_width();
                        let max_w = 860.0_f32;
                        let side_pad = ((avail_w - max_w) * 0.5).max(24.0);
                        let col_w = (avail_w - side_pad * 2.0).max(260.0);

                        ScrollArea::vertical()
                            .id_salt("vellum_source_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                Frame::NONE
                                    .inner_margin(Margin {
                                        left: 0,
                                        right: 0,
                                        top: 24,
                                        bottom: 80,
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
                                                        s, 14.5, wrap_width, &p_clone,
                                                    );
                                                    ui.fonts(|f| f.layout_job(job))
                                                };
                                            let resp = ui.add(
                                                TextEdit::multiline(&mut self.source_buffer)
                                                    .frame(false)
                                                    .code_editor()
                                                    .desired_width(col_w)
                                                    .desired_rows(36)
                                                    .layouter(&mut layouter),
                                            );
                                            if resp.changed() {
                                                self.mark_dirty();
                                            }
                                            ui.add_space(side_pad);
                                        });
                                    });
                            });
                    }
                }
            });

        // 5. Modals (Unsaved changes, New File, Shortcuts)
        self.render_modals(ctx, &palette);
    }
}

impl VellumApp {
    fn render_modals(&mut self, ctx: &egui::Context, palette: &crate::theme::ThemePalette) {
        if let Some(pending) = self.pending_unsaved.clone() {
            egui::Window::new("Unsaved Changes")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(format!(
                        "Save changes to \"{}\" before continuing?",
                        self.doc_title()
                    ));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() && self.save_current() {
                            self.pending_unsaved = None;
                            self.execute_pending_action(pending.clone());
                        }
                        if ui
                            .button(RichText::new("Discard").color(palette.red))
                            .clicked()
                        {
                            self.dirty = false;
                            self.pending_unsaved = None;
                            self.execute_pending_action(pending.clone());
                        }
                        if ui.button("Cancel").clicked() {
                            self.pending_unsaved = None;
                        }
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
                    let resp = ui.add(
                        TextEdit::singleline(&mut self.new_file_name).desired_width(240.0),
                    );
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Create").clicked() || enter {
                            if let Some(root) = self.workspace_root.clone() {
                                let mut name = self.new_file_name.trim().to_string();
                                if !name.is_empty() {
                                    if !name.contains('.') {
                                        name.push_str(".md");
                                    }
                                    let target = root.join(name);
                                    let title = target
                                        .file_stem()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or("Untitled");
                                    let initial = format!("# {title}\n\n");
                                    match atomic_write(&target, &initial) {
                                        Ok(_) => {
                                            self.refresh_workspace();
                                            self.load_file_now(target);
                                            self.new_file_modal = false;
                                        }
                                        Err(e) => self.set_toast(e, true),
                                    }
                                }
                            }
                        }
                        if ui.button("Cancel").clicked() {
                            self.new_file_modal = false;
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
                                ("Ctrl+/", "Toggle WYSIWYG / Source Mode"),
                                ("Ctrl+S / Ctrl+Shift+S", "Atomic Save / Save As"),
                                ("Ctrl+O / Ctrl+Shift+O", "Open File / Open Folder"),
                                ("Ctrl+N", "New Document"),
                                ("Ctrl+Shift+L", "Toggle Files & Outline Sidebar"),
                                ("Ctrl+F / Ctrl+H", "Find / Replace"),
                                ("F8", "Toggle Focus Mode"),
                                ("Ctrl+Z / Ctrl+Shift+Z", "Undo / Redo"),
                                ("Ctrl+B / Ctrl+I / Ctrl+E", "Bold / Italic / Inline Code"),
                                ("Ctrl+K / Ctrl+Shift+X", "Insert Link / Strikethrough"),
                                ("Ctrl+1..6 / Ctrl+0", "Heading 1–6 / Paragraph"),
                                ("Ctrl+Shift+C / Ctrl+Shift+T", "Insert Code Block / Table"),
                                ("Ctrl+Shift+Q", "Toggle Blockquote"),
                                ("Tab / Shift+Tab", "Indent / Outdent List Item"),
                                ("Ctrl+Enter", "Exit Code Block"),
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

        // -10.0 * 7.0 = -70.0, split into chunks each < 8.0 so egui won't smooth-lag them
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
}
