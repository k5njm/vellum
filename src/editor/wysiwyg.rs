use crate::editor::history::UndoHistory;
use crate::editor::inline::{first_link_url, layout_inline_editing, layout_inline_rendered};
use crate::highlight::CodeHighlighter;
use crate::images::{ImageLoadState, LocalImageCache};
use crate::markdown::{
    parse_inline_spans, try_enter_block_transform, try_typora_block_transform, Block, BlockKind,
    Document, ListKind, TableAlign,
};
use crate::theme::{font_id, ThemePalette};
use egui::text::{CCursor, CCursorRange};
use egui::{
    pos2, Align, Color32, CornerRadius, CursorIcon, Frame, Id, Key, Layout, Margin, Modifiers,
    Rect, RichText, ScrollArea, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, Vec2,
};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorPlacement {
    Start,
    End,
    AtChar(usize),
}

pub enum EditorAction {
    OpenLocalMarkdown(PathBuf),
    CopyToast(String),
    BrowseImageForBlock(usize),
}

pub struct WysiwygState {
    pub active_block: Option<usize>,
    pub request_focus: Option<(usize, CursorPlacement)>,
    pub active_table_cell: Option<(u64, usize, usize)>,
    pub request_table_cell_focus: Option<(u64, usize, usize)>,
    pub scroll_to_block: Option<u64>,
    pub editing_image_block: Option<u64>,
    pub focus_mode: bool,
    pub all_selected: bool,
    pub search_query: String,
}

impl Default for WysiwygState {
    fn default() -> Self {
        Self {
            active_block: Some(0),
            request_focus: None,
            active_table_cell: None,
            request_table_cell_focus: None,
            scroll_to_block: None,
            editing_image_block: None,
            focus_mode: false,
            all_selected: false,
            search_query: String::new(),
        }
    }
}

pub struct RenderResult {
    pub modified: bool,
    pub actions: Vec<EditorAction>,
}

fn block_edit_id(block_id: u64) -> Id {
    Id::new(("vellum_block_edit", block_id))
}

fn table_cell_edit_id(block_id: u64, row: usize, col: usize) -> Id {
    Id::new(("vellum_table_cell_edit", block_id, row, col))
}

/// Consumes a key only when the pressed modifiers match `expected` exactly
/// (avoiding egui's `matches_logically` behavior where `Modifiers::NONE` matches `Shift+Enter`).
pub fn consume_exact_key(ctx: &egui::Context, expected: Modifiers, key: Key) -> bool {
    ctx.input_mut(|i| {
        if i.modifiers.matches_exact(expected) {
            i.consume_key(expected, key)
        } else {
            false
        }
    })
}

/// Returns `true` when the currently focused widget is a WYSIWYG block `TextEdit`
/// (and not Find/Replace, Sidebar Filter, Image metadata, or a modal input).
pub fn is_wysiwyg_block_focused(
    ctx: &egui::Context,
    doc: &Document,
    state: &WysiwygState,
) -> bool {
    let Some(idx) = state.active_block else {
        return false;
    };
    let Some(block) = doc.blocks.get(idx) else {
        return false;
    };
    let edit_id = block_edit_id(block.id);
    if ctx.memory(|m| m.has_focus(edit_id)) {
        return true;
    }
    if let Some((bid, r, c)) = state.active_table_cell {
        if bid == block.id && ctx.memory(|m| m.has_focus(table_cell_edit_id(bid, r, c))) {
            return true;
        }
    }
    false
}

fn heading_font_size(level: u8) -> f32 {
    match level {
        1 => 30.0,
        2 => 24.0,
        3 => 20.0,
        4 => 17.5,
        5 => 15.5,
        _ => 14.5,
    }
}

/// Applies inline Markdown wrapper (e.g. `**`, `*`, `` ` ``, `~~`, or link) to the
/// currently focused block's selection (or inserts at cursor).
pub fn apply_inline_wrap(
    ctx: &egui::Context,
    doc: &mut Document,
    state: &mut WysiwygState,
    history: &mut UndoHistory,
    prefix: &str,
    suffix: &str,
) -> bool {
    let Some(idx) = state.active_block else {
        return false;
    };
    let Some(block) = doc.blocks.get(idx) else {
        return false;
    };
    // Never wrap raw source code inside a CodeBlock with Markdown markers like `**`.
    if matches!(block.kind, BlockKind::CodeBlock { .. }) {
        return false;
    }
    let block_id = block.id;
    let edit_id = block_edit_id(block_id);
    let cursor_range = TextEdit::load_state(ctx, edit_id).and_then(|s| s.cursor.char_range());

    let snapshot_doc = doc.clone();
    let Some(text) = doc.blocks[idx].text_mut() else {
        return false;
    };

    let char_len = text.chars().count();
    let (c_start, c_end) = match cursor_range {
        Some(range) => {
            let a = range.primary.index.min(range.secondary.index).min(char_len);
            let b = range.primary.index.max(range.secondary.index).min(char_len);
            (a, b)
        }
        None => (char_len, char_len),
    };

    let b_start = char_to_byte_idx(text, c_start);
    let b_end = char_to_byte_idx(text, c_end);

    history.push_structural(&snapshot_doc, Some(idx));

    let selected = text[b_start..b_end].to_string();
    let replacement = format!("{prefix}{selected}{suffix}");
    text.replace_range(b_start..b_end, &replacement);

    let new_cursor = if c_start == c_end {
        c_start + prefix.chars().count()
    } else {
        c_end + prefix.chars().count() + suffix.chars().count()
    };
    state.request_focus = Some((idx, CursorPlacement::AtChar(new_cursor)));
    true
}

/// Converts the currently active block into a heading (`1..=6`), paragraph (`0`),
/// blockquote, or inserts a code block / table below.
pub fn set_active_block_heading(
    doc: &mut Document,
    state: &mut WysiwygState,
    history: &mut UndoHistory,
    level: u8,
) -> bool {
    let Some(idx) = state.active_block else {
        return false;
    };
    if idx >= doc.blocks.len() {
        return false;
    }
    let current_text = match &doc.blocks[idx].kind {
        BlockKind::Heading { text, .. }
        | BlockKind::Paragraph { text }
        | BlockKind::BlockQuote { text }
        | BlockKind::ListItem { text, .. } => text.clone(),
        _ => return false,
    };
    history.push_structural(doc, Some(idx));
    doc.blocks[idx].kind = if level == 0 {
        BlockKind::Paragraph { text: current_text }
    } else {
        BlockKind::Heading {
            level: level.clamp(1, 6),
            text: current_text,
        }
    };
    state.request_focus = Some((idx, CursorPlacement::End));
    true
}

pub fn toggle_active_blockquote(
    doc: &mut Document,
    state: &mut WysiwygState,
    history: &mut UndoHistory,
) -> bool {
    let Some(idx) = state.active_block else {
        return false;
    };
    if idx >= doc.blocks.len() {
        return false;
    }
    let next_kind = match &doc.blocks[idx].kind {
        BlockKind::BlockQuote { text } => BlockKind::Paragraph { text: text.clone() },
        BlockKind::Paragraph { text }
        | BlockKind::Heading { text, .. }
        | BlockKind::ListItem { text, .. } => BlockKind::BlockQuote { text: text.clone() },
        _ => return false,
    };
    history.push_structural(doc, Some(idx));
    doc.blocks[idx].kind = next_kind;
    state.request_focus = Some((idx, CursorPlacement::End));
    true
}

pub fn insert_block_after_active(
    doc: &mut Document,
    state: &mut WysiwygState,
    history: &mut UndoHistory,
    new_block: Block,
) {
    history.push_structural(doc, state.active_block);
    let insert_idx = state
        .active_block
        .map(|i| (i + 1).min(doc.blocks.len()))
        .unwrap_or(doc.blocks.len());
    doc.blocks.insert(insert_idx, new_block);
    state.active_block = Some(insert_idx);
    state.request_focus = Some((insert_idx, CursorPlacement::Start));
}

pub fn render_wysiwyg(
    ui: &mut Ui,
    doc: &mut Document,
    state: &mut WysiwygState,
    history: &mut UndoHistory,
    highlighter: &CodeHighlighter,
    images: &mut LocalImageCache,
    palette: &ThemePalette,
    base_dir: Option<&Path>,
) -> RenderResult {
    let mut modified = false;
    let mut actions = Vec::new();

    if doc.blocks.is_empty() {
        doc.blocks.push(Block::paragraph(""));
    }

    if let Some(active) = state.active_block {
        if active >= doc.blocks.len() {
            state.active_block = Some(doc.blocks.len() - 1);
        }
    }

    // If a widget regained focus, clear whole-document selection so normal per-block editing resumes.
    if state.all_selected && ui.ctx().memory(|m| m.focused()).is_some() {
        state.all_selected = false;
    }

    // Intercept structural keyboard events for the currently active text block BEFORE rendering TextEdit
    // so Enter / Backspace / Tab / Up / Down feel seamless like Typora.
    if !state.all_selected {
        if let Some(idx) = state.active_block {
            if let Some(handled) =
                handle_active_block_keys(ui.ctx(), doc, state, history, idx)
            {
                if handled {
                    modified = true;
                }
            }
        }
    }

    // Centered Omawrite-proportioned document column
    let avail_width = ui.available_width();
    let max_col_width = 760.0_f32;
    let side_pad = ((avail_width - max_col_width) * 0.5).max(32.0);
    let col_width = (avail_width - side_pad * 2.0).max(260.0);

    let mut deferred_delete: Option<usize> = None;
    let mut deferred_insert_para_after: Option<usize> = None;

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
                let col_resp = ui.vertical(|ui| {
                    ui.set_width(col_width);

                    let total_blocks = doc.blocks.len();
                    let mut idx = 0;
                    while idx < doc.blocks.len() {
                        let block_id = doc.blocks[idx].id;
                        let is_active = state.active_block == Some(idx);
                        let dim_for_focus = state.focus_mode && !is_active;

                        // Vertical spacing between blocks
                        let top_space = match &doc.blocks[idx].kind {
                            BlockKind::Heading { level: 1, .. } if idx > 0 => 22.0,
                            BlockKind::Heading { level: 2, .. } if idx > 0 => 18.0,
                            BlockKind::Heading { .. } if idx > 0 => 14.0,
                            BlockKind::ListItem { .. } if idx > 0 => {
                                if matches!(doc.blocks[idx - 1].kind, BlockKind::ListItem { .. }) {
                                    3.0
                                } else {
                                    10.0
                                }
                            }
                            BlockKind::ThematicBreak => 14.0,
                            _ if idx > 0 => 10.0,
                            _ => 0.0,
                        };
                        if top_space > 0.0 {
                            ui.add_space(top_space);
                        }

                        // Only clone the single block when it can actually mutate this frame;
                        // avoids O(N^2) full-document cloning on every scroll frame.
                        let may_mutate = is_active
                            || matches!(
                                doc.blocks[idx].kind,
                                BlockKind::ListItem {
                                    kind: ListKind::Task(_),
                                    ..
                                } | BlockKind::CodeBlock { .. }
                                    | BlockKind::Image { .. }
                            );
                        let prev_block = if may_mutate {
                            Some(doc.blocks[idx].clone())
                        } else {
                            None
                        };

                        let block_resp = ui.push_id(block_id, |ui| {
                            let block_changed = render_single_block(
                                ui,
                                &mut doc.blocks[idx],
                                idx,
                                is_active,
                                dim_for_focus,
                                col_width,
                                state,
                                highlighter,
                                images,
                                palette,
                                base_dir,
                                &mut actions,
                                &mut deferred_delete,
                                &mut deferred_insert_para_after,
                            );

                            if block_changed {
                                let prev_snapshot = if let Some(mut old_block) = prev_block {
                                    std::mem::swap(&mut doc.blocks[idx], &mut old_block);
                                    let snap = doc.clone();
                                    std::mem::swap(&mut doc.blocks[idx], &mut old_block);
                                    snap
                                } else {
                                    doc.clone()
                                };
                                history.push_typing(&prev_snapshot, Some(idx));
                                modified = true;

                                // Check live Typora auto-transforms when editing a Paragraph!
                                if let BlockKind::Paragraph { text } = &doc.blocks[idx].kind {
                                    if let Some(transformed) = try_typora_block_transform(text) {
                                        let is_hr = matches!(transformed, BlockKind::ThematicBreak);
                                        history.push_structural(&prev_snapshot, Some(idx));
                                        doc.blocks[idx].kind = transformed;
                                        if is_hr {
                                            deferred_insert_para_after = Some(idx);
                                        } else {
                                            state.request_focus = Some((idx, CursorPlacement::End));
                                        }
                                    }
                                }
                            }
                        });

                        if state.all_selected {
                            let sel_rect = block_resp.response.rect.expand2(Vec2::new(6.0, 2.0));
                            let tint = Color32::from_rgba_unmultiplied(
                                palette.accent.r(),
                                palette.accent.g(),
                                palette.accent.b(),
                                if palette.is_dark { 52 } else { 42 },
                            );
                            ui.painter()
                                .rect_filled(sel_rect, CornerRadius::same(4), tint);
                        }

                        if state.scroll_to_block == Some(block_id) {
                            block_resp.response.scroll_to_me(Some(Align::TOP));
                            state.scroll_to_block = None;
                        }

                        idx += 1;
                    }

                    let _ = total_blocks;

                    // Clickable canvas tail below the last block (just like Typora!)
                    ui.add_space(16.0);
                    let tail_height = ui.available_height().max(160.0);
                    let (tail_rect, tail_resp) =
                        ui.allocate_exact_size(Vec2::new(col_width, tail_height), Sense::click());
                    let _ = tail_rect;
                    if tail_resp.clicked() {
                        state.all_selected = false;
                        state.active_table_cell = None;
                        let last_idx = doc.blocks.len() - 1;
                        if matches!(doc.blocks[last_idx].kind, BlockKind::Paragraph { .. }) {
                            state.active_block = Some(last_idx);
                            state.request_focus = Some((last_idx, CursorPlacement::End));
                        } else {
                            history.push_structural(doc, state.active_block);
                            doc.blocks.push(Block::paragraph(""));
                            let new_idx = doc.blocks.len() - 1;
                            state.active_block = Some(new_idx);
                            state.request_focus = Some((new_idx, CursorPlacement::Start));
                            modified = true;
                        }
                    }
                });
                if state.all_selected {
                    let clicked_in_col = ui.input(|i| {
                        i.pointer.primary_pressed()
                            && i.pointer
                                .interact_pos()
                                .is_some_and(|p| col_resp.response.rect.contains(p))
                    });
                    if clicked_in_col
                        || state.request_focus.is_some()
                        || state.request_table_cell_focus.is_some()
                        || ui.ctx().memory(|m| m.focused()).is_some()
                    {
                        state.all_selected = false;
                    }
                }
                ui.add_space(side_pad);
            });
        });

    if let Some(del_idx) = deferred_delete {
        if del_idx < doc.blocks.len() {
            history.push_structural(doc, state.active_block);
            doc.blocks.remove(del_idx);
            if doc.blocks.is_empty() {
                doc.blocks.push(Block::paragraph(""));
            }
            let next_focus = del_idx.min(doc.blocks.len() - 1);
            state.active_block = Some(next_focus);
            state.request_focus = Some((next_focus, CursorPlacement::End));
            modified = true;
        }
    }

    if let Some(after_idx) = deferred_insert_para_after {
        history.push_structural(doc, state.active_block);
        let ins = (after_idx + 1).min(doc.blocks.len());
        doc.blocks.insert(ins, Block::paragraph(""));
        state.active_block = Some(ins);
        state.request_focus = Some((ins, CursorPlacement::Start));
        modified = true;
    }

    RenderResult { modified, actions }
}

fn handle_active_block_keys(
    ctx: &egui::Context,
    doc: &mut Document,
    state: &mut WysiwygState,
    history: &mut UndoHistory,
    idx: usize,
) -> Option<bool> {
    let block = doc.blocks.get(idx)?;
    let edit_id = block_edit_id(block.id);

    // Only intercept keys when the block's TextEdit actually has keyboard focus.
    if !ctx.memory(|m| m.has_focus(edit_id)) {
        return None;
    }

    // CodeBlock handles Enter/Tab natively; Ctrl+Enter exits to a new paragraph below.
    if matches!(block.kind, BlockKind::CodeBlock { .. }) {
        let ctrl_enter = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
        if ctrl_enter {
            history.push_structural(doc, Some(idx));
            let ins = idx + 1;
            doc.blocks.insert(ins, Block::paragraph(""));
            state.active_block = Some(ins);
            state.request_focus = Some((ins, CursorPlacement::Start));
            return Some(true);
        }
        return Some(false);
    }

    let is_inline_text_block = matches!(
        block.kind,
        BlockKind::Paragraph { .. }
            | BlockKind::Heading { .. }
            | BlockKind::ListItem { .. }
            | BlockKind::BlockQuote { .. }
    );
    if !is_inline_text_block {
        return None;
    }

    let cursor_range = TextEdit::load_state(ctx, edit_id).and_then(|s| s.cursor.char_range());
    let (c_start, c_end) = match cursor_range {
        Some(r) => (
            r.primary.index.min(r.secondary.index),
            r.primary.index.max(r.secondary.index),
        ),
        None => (0, 0),
    };
    let has_selection = c_start != c_end;

    // 1. Tab / Shift+Tab in ListItem -> indent / outdent
    if matches!(doc.blocks[idx].kind, BlockKind::ListItem { .. }) {
        let shift_tab = ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Tab));
        if shift_tab {
            history.push_structural(doc, Some(idx));
            if let BlockKind::ListItem { indent, .. } = &mut doc.blocks[idx].kind {
                *indent = indent.saturating_sub(1);
            }
            return Some(true);
        }
        let plain_tab = consume_exact_key(ctx, Modifiers::NONE, Key::Tab);
        if plain_tab {
            history.push_structural(doc, Some(idx));
            if let BlockKind::ListItem { indent, .. } = &mut doc.blocks[idx].kind {
                *indent = (*indent + 1).min(6);
            }
            return Some(true);
        }
    }

    // 2. Plain Enter (strictly without Shift/Alt/Cmd) -> split block / continue list / transform
    let plain_enter = consume_exact_key(ctx, Modifiers::NONE, Key::Enter);
    if plain_enter {
        history.push_structural(doc, Some(idx));

        // Paragraph Enter-triggered transforms: `---`, ```lang, `| a | b |`
        if let BlockKind::Paragraph { text } = &doc.blocks[idx].kind {
            if let Some(transformed) = try_enter_block_transform(text) {
                let is_hr = matches!(transformed, BlockKind::ThematicBreak);
                doc.blocks[idx].kind = transformed;
                if is_hr {
                    doc.blocks.insert(idx + 1, Block::paragraph(""));
                    state.active_block = Some(idx + 1);
                    state.request_focus = Some((idx + 1, CursorPlacement::Start));
                } else {
                    state.request_focus = Some((idx, CursorPlacement::Start));
                }
                return Some(true);
            }
        }

        // Empty ListItem or BlockQuote -> exit back to Paragraph
        match &doc.blocks[idx].kind {
            BlockKind::ListItem { text, .. } if text.trim().is_empty() => {
                doc.blocks[idx].kind = BlockKind::Paragraph {
                    text: String::new(),
                };
                state.request_focus = Some((idx, CursorPlacement::Start));
                return Some(true);
            }
            BlockKind::BlockQuote { text } if text.trim().is_empty() => {
                doc.blocks[idx].kind = BlockKind::Paragraph {
                    text: String::new(),
                };
                state.request_focus = Some((idx, CursorPlacement::Start));
                return Some(true);
            }
            _ => {}
        }

        // Split text at cursor
        let (before, after) = {
            let text = doc.blocks[idx].text_mut()?;
            let b_start = char_to_byte_idx(text, c_start);
            let b_end = char_to_byte_idx(text, c_end);
            let before = text[..b_start].to_string();
            let after = text[b_end..].to_string();
            *text = before.clone();
            (before, after)
        };
        let _ = before;

        let next_block = match &doc.blocks[idx].kind {
            BlockKind::ListItem { kind, indent, .. } => {
                let next_kind = match *kind {
                    ListKind::Bullet => ListKind::Bullet,
                    ListKind::Ordered(n) => ListKind::Ordered(n + 1),
                    ListKind::Task(_) => ListKind::Task(false),
                };
                Block::new(BlockKind::ListItem {
                    kind: next_kind,
                    indent: *indent,
                    text: after,
                })
            }
            BlockKind::Heading { .. }
            | BlockKind::Paragraph { .. }
            | BlockKind::BlockQuote { .. } => Block::paragraph(after),
            _ => Block::paragraph(after),
        };

        doc.blocks.insert(idx + 1, next_block);
        state.active_block = Some(idx + 1);
        state.request_focus = Some((idx + 1, CursorPlacement::Start));
        return Some(true);
    }

    // 3. Backspace at index 0 -> unwrap formatted block to Paragraph, or merge with previous block
    if !has_selection && c_start == 0 {
        let can_unwrap_or_merge = match &doc.blocks[idx].kind {
            BlockKind::Heading { .. }
            | BlockKind::ListItem { .. }
            | BlockKind::BlockQuote { .. } => true,
            BlockKind::Paragraph { .. } if idx > 0 => matches!(
                doc.blocks[idx - 1].kind,
                BlockKind::Paragraph { .. }
                    | BlockKind::Heading { .. }
                    | BlockKind::ListItem { .. }
                    | BlockKind::BlockQuote { .. }
                    | BlockKind::ThematicBreak
            ),
            _ => false,
        };
        if can_unwrap_or_merge && consume_exact_key(ctx, Modifiers::NONE, Key::Backspace) {
            history.push_structural(doc, Some(idx));
            match &doc.blocks[idx].kind {
                BlockKind::Heading { text, .. }
                | BlockKind::ListItem { text, .. }
                | BlockKind::BlockQuote { text } => {
                    let t = text.clone();
                    doc.blocks[idx].kind = BlockKind::Paragraph { text: t };
                    state.request_focus = Some((idx, CursorPlacement::Start));
                    return Some(true);
                }
                BlockKind::Paragraph { text } if idx > 0 => {
                    let cur_text = text.clone();
                    match &mut doc.blocks[idx - 1].kind {
                        BlockKind::Paragraph { text: prev }
                        | BlockKind::Heading { text: prev, .. }
                        | BlockKind::ListItem { text: prev, .. }
                        | BlockKind::BlockQuote { text: prev } => {
                            let join_char_pos = prev.chars().count();
                            prev.push_str(&cur_text);
                            doc.blocks.remove(idx);
                            state.active_block = Some(idx - 1);
                            state.request_focus =
                                Some((idx - 1, CursorPlacement::AtChar(join_char_pos)));
                            return Some(true);
                        }
                        BlockKind::ThematicBreak => {
                            doc.blocks.remove(idx - 1);
                            state.active_block = Some(idx - 1);
                            state.request_focus = Some((idx - 1, CursorPlacement::Start));
                            return Some(true);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    // 4. Plain ArrowUp at start of block -> jump to previous block (Shift+Arrow extends selection)
    if !has_selection && c_start == 0 && idx > 0 {
        if consume_exact_key(ctx, Modifiers::NONE, Key::ArrowUp) {
            state.active_block = Some(idx - 1);
            state.request_focus = Some((idx - 1, CursorPlacement::End));
            return Some(false);
        }
    }

    // 5. Plain ArrowDown at end of block -> jump to next block
    let text_char_len = doc.blocks[idx]
        .text_mut()
        .map(|s| s.chars().count())
        .unwrap_or(0);
    if !has_selection && c_end >= text_char_len && idx + 1 < doc.blocks.len() {
        if consume_exact_key(ctx, Modifiers::NONE, Key::ArrowDown) {
            state.active_block = Some(idx + 1);
            state.request_focus = Some((idx + 1, CursorPlacement::Start));
            return Some(false);
        }
    }

    Some(false)
}

#[allow(clippy::too_many_arguments)]
fn render_single_block(
    ui: &mut Ui,
    block: &mut Block,
    idx: usize,
    is_active: bool,
    dim_for_focus: bool,
    col_width: f32,
    state: &mut WysiwygState,
    highlighter: &CodeHighlighter,
    images: &mut LocalImageCache,
    palette: &ThemePalette,
    base_dir: Option<&Path>,
    actions: &mut Vec<EditorAction>,
    deferred_delete: &mut Option<usize>,
    deferred_insert_para_after: &mut Option<usize>,
) -> bool {
    let block_id = block.id;
    let edit_id = block_edit_id(block_id);
    let dim_mul = if dim_for_focus { 0.42 } else { 1.0 };

    match &mut block.kind {
        BlockKind::Heading { level, text } => {
            let lvl = *level;
            let size = heading_font_size(lvl);
            let color = if lvl == 6 {
                palette.fg_dim
            } else {
                palette.fg_bright
            }
            .gamma_multiply(dim_mul);

            let mut changed = false;
            if is_active {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("H{lvl}"))
                                .font(font_id(11.0, true, false, true))
                                .color(palette.accent.gamma_multiply(0.8)),
                        )
                        .selectable(false),
                    );
                    let p_clone = palette.clone();
                    let mut layouter = move |ui: &Ui, s: &str, wrap_width: f32| {
                        let job = layout_inline_editing(
                            s,
                            size,
                            true,
                            false,
                            color,
                            wrap_width,
                            &p_clone,
                        );
                        ui.fonts(|f| f.layout_job(job))
                    };
                    let resp = ui.add(
                        TextEdit::multiline(text)
                            .id(edit_id)
                            .frame(false)
                            .font(font_id(size, true, false, false))
                            .desired_rows(1)
                            .desired_width(col_width - 28.0)
                            .hint_text(
                                RichText::new(format!("Heading {lvl}"))
                                    .font(font_id(size, true, false, false))
                                    .color(palette.fg_dim.gamma_multiply(0.5)),
                            )
                            .layouter(&mut layouter),
                    );
                    apply_requested_focus(ui.ctx(), edit_id, idx, text, state);
                    if resp.changed() {
                        changed = true;
                    }
                });
            } else {
                let job = if text.is_empty() {
                    let mut j = egui::text::LayoutJob::default();
                    j.append(
                        &format!("Heading {lvl}"),
                        0.0,
                        egui::text::TextFormat {
                            font_id: font_id(size, true, false, false),
                            color: palette.fg_dim.gamma_multiply(0.4),
                            ..Default::default()
                        },
                    );
                    j
                } else {
                    layout_inline_rendered(
                        text,
                        size,
                        true,
                        false,
                        color,
                        false,
                        col_width,
                        palette,
                        &state.search_query,
                    )
                };
                let resp = ui.add(
                    egui::Label::new(job)
                        .wrap()
                        .sense(Sense::click()),
                );
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::Text);
                }
                if resp.clicked() {
                    state.active_block = Some(idx);
                    state.request_focus = Some((idx, CursorPlacement::End));
                }
            }

            if lvl <= 2 {
                ui.add_space(4.0);
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(col_width, 1.0), Sense::hover());
                ui.painter().line_segment(
                    [rect.left_center(), rect.right_center()],
                    Stroke::new(1.0_f32, palette.muted.gamma_multiply(0.45 * dim_mul)),
                );
            }
            changed
        }

        BlockKind::Paragraph { text } => {
            let size = 16.0;
            let color = palette.fg.gamma_multiply(dim_mul);
            if is_active {
                let p_clone = palette.clone();
                let mut layouter = move |ui: &Ui, s: &str, wrap_width: f32| {
                    let job = layout_inline_editing(
                        s,
                        size,
                        false,
                        false,
                        color,
                        wrap_width,
                        &p_clone,
                    );
                    ui.fonts(|f| f.layout_job(job))
                };
                let hint = if idx == 0 {
                    "Start writing Markdown…  (# Heading, - List, - [ ] Task, ```code, ---)"
                } else {
                    ""
                };
                let resp = ui.add(
                    TextEdit::multiline(text)
                        .id(edit_id)
                        .frame(false)
                        .font(font_id(size, false, false, false))
                        .desired_rows(1)
                        .desired_width(col_width)
                        .hint_text(
                            RichText::new(hint)
                                .font(font_id(size, false, false, false))
                                .color(palette.fg_dim.gamma_multiply(0.5)),
                        )
                        .layouter(&mut layouter),
                );
                apply_requested_focus(ui.ctx(), edit_id, idx, text, state);
                resp.changed()
            } else {
                let job = if text.is_empty() {
                    let mut j = egui::text::LayoutJob::default();
                    j.append(
                        " ",
                        0.0,
                        egui::text::TextFormat {
                            font_id: font_id(size, false, false, false),
                            color: Color32::TRANSPARENT,
                            ..Default::default()
                        },
                    );
                    j
                } else {
                    layout_inline_rendered(
                        text,
                        size,
                        false,
                        false,
                        color,
                        false,
                        col_width,
                        palette,
                        &state.search_query,
                    )
                };
                let resp = if text.is_empty() {
                    let (_, r) = ui.allocate_exact_size(
                        Vec2::new(col_width, size * 1.4),
                        Sense::click(),
                    );
                    r
                } else {
                    ui.add(egui::Label::new(job).wrap().sense(Sense::click()))
                };
                let link_url = first_link_url(text);
                if resp.hovered() {
                    if ui.input(|i| i.modifiers.command) && link_url.is_some() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    } else {
                        ui.ctx().set_cursor_icon(CursorIcon::Text);
                    }
                }
                if let Some(url) = &link_url {
                    if resp.hovered() {
                        resp.clone().on_hover_text(format!("Ctrl+Click to open: {url}"));
                    }
                }
                if resp.clicked() {
                    if ui.input(|i| i.modifiers.command) {
                        if let Some(url) = link_url {
                            open_safe_link(&url, base_dir, actions);
                            return false;
                        }
                    }
                    state.active_block = Some(idx);
                    state.request_focus = Some((idx, CursorPlacement::End));
                }
                false
            }
        }

        BlockKind::BlockQuote { text } => {
            let size = 15.5;
            let color = palette.fg.gamma_multiply(0.9 * dim_mul);
            let mut changed = false;

            let bg = if palette.is_dark {
                palette.bg_light.gamma_multiply(0.45)
            } else {
                palette.bg_dark.gamma_multiply(0.75)
            };
            let frame_resp = Frame::NONE
                .fill(bg)
                .inner_margin(Margin {
                    left: 16,
                    right: 14,
                    top: 10,
                    bottom: 10,
                })
                .corner_radius(CornerRadius::same(palette.corner_radius.min(4.0) as u8))
                .show(ui, |ui| {
                    ui.set_width((col_width - 30.0).max(160.0));
                    if is_active {
                        let p_clone = palette.clone();
                        let mut layouter = move |ui: &Ui, s: &str, wrap_width: f32| {
                            let job = layout_inline_editing(
                                s,
                                size,
                                false,
                                true,
                                color,
                                wrap_width,
                                &p_clone,
                            );
                            ui.fonts(|f| f.layout_job(job))
                        };
                        let resp = ui.add(
                            TextEdit::multiline(text)
                                .id(edit_id)
                                .frame(false)
                                .font(font_id(size, false, true, false))
                                .desired_rows(1)
                                .desired_width(col_width - 30.0)
                                .layouter(&mut layouter),
                        );
                        apply_requested_focus(ui.ctx(), edit_id, idx, text, state);
                        if resp.changed() {
                            changed = true;
                        }
                    } else {
                        let job = layout_inline_rendered(
                            text,
                            size,
                            false,
                            true,
                            color,
                            false,
                            col_width - 30.0,
                            palette,
                            &state.search_query,
                        );
                        let resp = if text.is_empty() {
                            let (_, r) = ui.allocate_exact_size(
                                Vec2::new((col_width - 30.0).max(160.0), size * 1.4),
                                Sense::click(),
                            );
                            r
                        } else {
                            ui.add(egui::Label::new(job).wrap().sense(Sense::click()))
                        };
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::Text);
                        }
                        if resp.clicked() {
                            state.active_block = Some(idx);
                            state.request_focus = Some((idx, CursorPlacement::End));
                        }
                    }
                });

            // Draw crisp left accent bar
            let r = frame_resp.response.rect;
            ui.painter().rect_filled(
                egui::Rect::from_min_max(r.left_top(), egui::pos2(r.left() + 3.5, r.bottom())),
                CornerRadius::ZERO,
                palette.accent.gamma_multiply(dim_mul),
            );
            changed
        }

        BlockKind::ListItem { kind, indent, text } => {
            let size = 16.0;
            let indent_px = (*indent as f32) * 24.0;
            let mut changed = false;

            ui.horizontal_top(|ui| {
                if indent_px > 0.0 {
                    ui.add_space(indent_px);
                }

                // Bullet / Number / Interactive Task Checkbox
                let mut is_checked_task = false;
                match kind {
                    ListKind::Bullet => {
                        let glyph = match *indent % 3 {
                            0 => "•",
                            1 => "◦",
                            _ => "▪",
                        };
                        ui.add_sized(
                            [20.0, 22.0],
                            egui::Label::new(
                                RichText::new(glyph)
                                    .size(16.0)
                                    .color(palette.accent.gamma_multiply(dim_mul)),
                            )
                            .selectable(false),
                        );
                    }
                    ListKind::Ordered(n) => {
                        ui.add_sized(
                            [26.0, 22.0],
                            egui::Label::new(
                                RichText::new(format!("{n}."))
                                    .font(font_id(15.0, true, false, false))
                                    .color(palette.accent.gamma_multiply(dim_mul)),
                            )
                            .selectable(false),
                        );
                    }
                    ListKind::Task(checked) => {
                        is_checked_task = *checked;
                        let (cb_rect, cb_resp) =
                            ui.allocate_exact_size(Vec2::new(22.0, 22.0), Sense::click());
                        let box_rect =
                            egui::Rect::from_center_size(cb_rect.center(), Vec2::splat(15.0));
                        let radius = CornerRadius::same(palette.corner_radius.min(3.0) as u8);
                        if *checked {
                            ui.painter().rect_filled(
                                box_rect,
                                radius,
                                palette.accent.gamma_multiply(dim_mul),
                            );
                            // Checkmark
                            let c = box_rect.center();
                            let check_col = palette.accent_foreground();
                            ui.painter().line_segment(
                                [c + Vec2::new(-4.0, 0.0), c + Vec2::new(-1.0, 3.0)],
                                Stroke::new(2.0_f32, check_col),
                            );
                            ui.painter().line_segment(
                                [c + Vec2::new(-1.0, 3.0), c + Vec2::new(4.5, -3.5)],
                                Stroke::new(2.0_f32, check_col),
                            );
                        } else {
                            ui.painter().rect_stroke(
                                box_rect,
                                radius,
                                Stroke::new(1.5_f32, palette.muted),
                                egui::StrokeKind::Inside,
                            );
                        }
                        if cb_resp.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if cb_resp.clicked() {
                            *checked = !*checked;
                            changed = true;
                        }
                    }
                }

                let inner_w = (col_width - indent_px - 32.0).max(140.0);
                let color = if is_checked_task {
                    palette.fg_dim
                } else {
                    palette.fg
                }
                .gamma_multiply(dim_mul);

                if is_active {
                    let p_clone = palette.clone();
                    let mut layouter = move |ui: &Ui, s: &str, wrap_width: f32| {
                        let job = layout_inline_editing(
                            s,
                            size,
                            false,
                            false,
                            color,
                            wrap_width,
                            &p_clone,
                        );
                        ui.fonts(|f| f.layout_job(job))
                    };
                    let resp = ui.add(
                        TextEdit::multiline(text)
                            .id(edit_id)
                            .frame(false)
                            .font(font_id(size, false, false, false))
                            .desired_rows(1)
                            .desired_width(inner_w)
                            .layouter(&mut layouter),
                    );
                    apply_requested_focus(ui.ctx(), edit_id, idx, text, state);
                    if resp.changed() {
                        changed = true;
                    }
                } else {
                    let job = layout_inline_rendered(
                        text,
                        size,
                        false,
                        false,
                        color,
                        is_checked_task,
                        inner_w,
                        palette,
                        &state.search_query,
                    );
                    let resp = if text.is_empty() {
                        let (_, r) = ui.allocate_exact_size(
                            Vec2::new(inner_w, size * 1.4),
                            Sense::click(),
                        );
                        r
                    } else {
                        ui.add(egui::Label::new(job).wrap().sense(Sense::click()))
                    };
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::Text);
                    }
                    if resp.clicked() {
                        state.active_block = Some(idx);
                        state.request_focus = Some((idx, CursorPlacement::End));
                    }
                }
            });
            changed
        }

        BlockKind::CodeBlock { lang, code } => {
            let mut changed = false;
            let radius = CornerRadius::same(palette.corner_radius.min(6.0) as u8);
            Frame::NONE
                .fill(palette.bg_dark)
                .stroke(Stroke::new(1.0_f32,
                    if is_active {
                        palette.accent.gamma_multiply(0.7)
                    } else {
                        palette.muted.gamma_multiply(0.45)
                    },
                ))
                .corner_radius(radius)
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width((col_width - 24.0).max(180.0));

                    // Top bar: language selector + Copy + Delete
                    ui.horizontal(|ui| {
                        let lang_resp = ui.add(
                            TextEdit::singleline(lang)
                                .desired_width(96.0)
                                .frame(false)
                                .font(font_id(12.0, false, false, true))
                                .text_color(palette.cyan)
                                .hint_text(
                                    RichText::new("plain text")
                                        .font(font_id(12.0, false, false, true))
                                        .color(palette.fg_dim),
                                ),
                        );
                        if lang_resp.changed() {
                            changed = true;
                        }
                        if lang_resp.gained_focus() {
                            state.active_block = Some(idx);
                        }

                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .small_button(RichText::new("×").color(palette.fg_dim))
                                .on_hover_text("Delete code block")
                                .clicked()
                            {
                                *deferred_delete = Some(idx);
                            }
                            if ui
                                .small_button(RichText::new("Copy").size(11.5))
                                .on_hover_text("Copy code to clipboard")
                                .clicked()
                            {
                                ui.ctx().copy_text(code.clone());
                                actions.push(EditorAction::CopyToast("Copied code block".into()));
                            }
                            if is_active {
                                ui.label(
                                    RichText::new("Ctrl+Enter to exit")
                                        .size(11.0)
                                        .color(palette.fg_dim),
                                );
                            }
                        });
                    });

                    ui.add_space(4.0);
                    let (div, _) = ui.allocate_exact_size(
                        Vec2::new((col_width - 24.0).max(180.0), 1.0),
                        Sense::hover(),
                    );
                    ui.painter().line_segment(
                        [div.left_center(), div.right_center()],
                        Stroke::new(1.0_f32, palette.muted.gamma_multiply(0.35)),
                    );
                    ui.add_space(6.0);

                    let lang_clone = lang.clone();
                    let p_clone = palette.clone();
                    let mut layouter = move |ui: &Ui, s: &str, wrap_width: f32| {
                        let job = highlighter.layout_code(s, &lang_clone, 13.5, wrap_width, &p_clone);
                        ui.fonts(|f| f.layout_job(job))
                    };
                    let resp = ui.add(
                        TextEdit::multiline(code)
                            .id(edit_id)
                            .frame(false)
                            .code_editor()
                            .desired_rows(2)
                            .desired_width((col_width - 24.0).max(180.0))
                            .layouter(&mut layouter),
                    );
                    apply_requested_focus(ui.ctx(), edit_id, idx, code, state);
                    if resp.gained_focus() {
                        state.active_block = Some(idx);
                    }
                    if resp.changed() {
                        changed = true;
                    }
                });
            changed
        }

        BlockKind::Table {
            alignments,
            headers,
            rows,
        } => {
            let mut changed = false;
            if headers.is_empty() {
                headers.push(String::new());
            }
            let cols = headers.len();
            alignments.resize(cols, TableAlign::None);
            for row in rows.iter_mut() {
                row.resize(cols, String::new());
            }

            let total_rows = 1 + rows.len();

            // Clamp or clear active table cell if this table isn't active or dimensions shrank
            if !is_active {
                if let Some((bid, _, _)) = state.active_table_cell {
                    if bid == block_id {
                        state.active_table_cell = None;
                    }
                }
            } else if let Some((bid, r, c)) = state.active_table_cell {
                if bid == block_id && (r >= total_rows || c >= cols) {
                    state.active_table_cell = None;
                }
            }

            // Keyboard navigation while editing a table cell (Tab / Shift+Tab / Enter / Escape)
            if is_active {
                if let Some((bid, r, c)) = state.active_table_cell {
                    if bid == block_id {
                        let cell_id = table_cell_edit_id(block_id, r, c);
                        if ui.ctx().memory(|m| m.has_focus(cell_id)) {
                            if consume_exact_key(ui.ctx(), Modifiers::NONE, Key::Escape) {
                                ui.ctx().memory_mut(|m| m.surrender_focus(cell_id));
                                state.active_table_cell = None;
                            } else if consume_exact_key(ui.ctx(), Modifiers::SHIFT, Key::Tab) {
                                let flat = r * cols + c;
                                if flat > 0 {
                                    let prev = flat - 1;
                                    let next_cell = (block_id, prev / cols, prev % cols);
                                    state.active_table_cell = Some(next_cell);
                                    state.request_table_cell_focus = Some(next_cell);
                                }
                            } else if consume_exact_key(ui.ctx(), Modifiers::NONE, Key::Tab) {
                                let flat = r * cols + c + 1;
                                if flat < total_rows * cols {
                                    let next_cell = (block_id, flat / cols, flat % cols);
                                    state.active_table_cell = Some(next_cell);
                                    state.request_table_cell_focus = Some(next_cell);
                                } else {
                                    // Tab past last cell adds a new row
                                    rows.push(vec![String::new(); cols]);
                                    let next_cell = (block_id, total_rows, 0);
                                    state.active_table_cell = Some(next_cell);
                                    state.request_table_cell_focus = Some(next_cell);
                                    changed = true;
                                }
                            } else if consume_exact_key(ui.ctx(), Modifiers::NONE, Key::Enter) {
                                if r + 1 < total_rows {
                                    let next_cell = (block_id, r + 1, c);
                                    state.active_table_cell = Some(next_cell);
                                    state.request_table_cell_focus = Some(next_cell);
                                } else {
                                    ui.ctx().memory_mut(|m| m.surrender_focus(cell_id));
                                    state.active_table_cell = None;
                                }
                            }
                        }
                    }
                }
            }

            let col_widths = compute_table_column_widths(headers, rows, col_width);
            let total_table_w: f32 = col_widths.iter().sum();
            let needs_hscroll = total_table_w > col_width + 1.0;

            let mut render_table_body = |ui: &mut Ui, changed: &mut bool| {
                let border_color = if is_active {
                    palette.accent.gamma_multiply(0.7)
                } else {
                    palette.muted.gamma_multiply(0.55)
                };
                let grid_line_color = palette.muted.gamma_multiply(0.38);
                let header_divider_color = palette.muted.gamma_multiply(0.65);
                let stripe_bg = if palette.is_dark {
                    palette.bg_light.gamma_multiply(0.32)
                } else {
                    palette.bg_dark.gamma_multiply(0.45)
                };
                let radius = CornerRadius::same(palette.corner_radius.min(4.0) as u8);
                let pad_x = 10.0_f32;
                let pad_y = 7.0_f32;
                let total_rows_now = 1 + rows.len();

                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    let table_top_left = ui.cursor().min;

                    for row_idx in 0..total_rows_now {
                        let is_header = row_idx == 0;
                        let font_size = if is_header { 14.5 } else { 14.0 };
                        let min_text_h = if is_header { 20.0 } else { 19.0 };
                        let base_color = if is_header {
                            palette.fg_bright
                        } else {
                            palette.fg
                        }
                        .gamma_multiply(dim_mul);

                        let row_origin = ui.cursor().min;
                        let bg_shape_idx = ui.painter().add(Shape::Noop);
                        let active_cell_bg_idx = ui.painter().add(Shape::Noop);

                        let mut row_content_h = min_text_h;
                        let mut active_cell_rect: Option<Rect> = None;
                        let mut cell_links: Vec<Option<String>> = vec![None; cols];

                        let mut col_x = 0.0_f32;
                        for c in 0..cols {
                            let cw = col_widths[c];
                            let inner_w = (cw - pad_x * 2.0).max(24.0);
                            let align = table_align_to_egui(alignments[c]);
                            let is_editing_cell = is_active
                                && state.active_table_cell == Some((block_id, row_idx, c));

                            let cell_text: &mut String = if is_header {
                                &mut headers[c]
                            } else {
                                &mut rows[row_idx - 1][c]
                            };

                            let cell_inner_origin = pos2(row_origin.x + col_x + pad_x, row_origin.y + pad_y);
                            let cell_max_rect = Rect::from_min_size(
                                cell_inner_origin,
                                Vec2::new(inner_w, 10_000.0),
                            );

                            let mut child_ui = ui.new_child(
                                UiBuilder::new()
                                    .id_salt(("vellum_tcell", block_id, row_idx, c))
                                    .max_rect(cell_max_rect)
                                    .layout(Layout::top_down(align)),
                            );
                            let clip = child_ui.clip_rect().intersect(Rect::from_min_max(
                                pos2(row_origin.x + col_x + 1.0, -1e6),
                                pos2(row_origin.x + col_x + cw - 1.0, 1e6),
                            ));
                            child_ui.set_clip_rect(clip);

                            if is_editing_cell {
                                let cell_id = table_cell_edit_id(block_id, row_idx, c);
                                let p_clone = palette.clone();
                                let mut layouter = move |ui: &Ui, s: &str, wrap_width: f32| {
                                    let job = layout_inline_editing(
                                        s,
                                        font_size,
                                        is_header,
                                        false,
                                        base_color,
                                        wrap_width,
                                        &p_clone,
                                    );
                                    ui.fonts(|f| f.layout_job(job))
                                };
                                let resp = child_ui.add(
                                    TextEdit::multiline(cell_text)
                                        .id(cell_id)
                                        .frame(false)
                                        .font(font_id(font_size, is_header, false, false))
                                        .horizontal_align(align)
                                        .desired_rows(1)
                                        .desired_width(inner_w)
                                        .layouter(&mut layouter),
                                );
                                if state.request_table_cell_focus == Some((block_id, row_idx, c)) {
                                    child_ui.ctx().memory_mut(|m| m.request_focus(cell_id));
                                    let char_len = cell_text.chars().count();
                                    if let Some(mut te_state) =
                                        TextEdit::load_state(child_ui.ctx(), cell_id)
                                    {
                                        te_state.cursor.set_char_range(Some(CCursorRange::one(
                                            CCursor::new(char_len),
                                        )));
                                        te_state.store(child_ui.ctx(), cell_id);
                                    }
                                    state.request_table_cell_focus = None;
                                }
                                if resp.changed() {
                                    *changed = true;
                                }
                            } else {
                                cell_links[c] = first_link_url(cell_text);
                                let mut job = if cell_text.is_empty() {
                                    let mut j = egui::text::LayoutJob::default();
                                    j.append(
                                        " ",
                                        0.0,
                                        egui::text::TextFormat {
                                            font_id: font_id(font_size, is_header, false, false),
                                            color: Color32::TRANSPARENT,
                                            ..Default::default()
                                        },
                                    );
                                    j
                                } else {
                                    layout_inline_rendered(
                                        cell_text,
                                        font_size,
                                        is_header,
                                        false,
                                        base_color,
                                        false,
                                        inner_w,
                                        palette,
                                        &state.search_query,
                                    )
                                };
                                job.halign = align;
                                child_ui.add(egui::Label::new(job).wrap().selectable(false));
                            }

                            let used_h = child_ui.min_rect().height().max(min_text_h);
                            row_content_h = row_content_h.max(used_h);
                            col_x += cw;
                        }

                        let row_h = (row_content_h + pad_y * 2.0).ceil();
                        let (row_rect, _) = ui.allocate_exact_size(
                            Vec2::new(total_table_w, row_h),
                            Sense::hover(),
                        );

                        // Row background
                        let row_bg = if is_header {
                            Some(palette.bg_dark)
                        } else if row_idx % 2 == 0 {
                            Some(stripe_bg)
                        } else {
                            None
                        };
                        if let Some(fill) = row_bg {
                            ui.painter().set(
                                bg_shape_idx,
                                Shape::rect_filled(row_rect, CornerRadius::ZERO, fill),
                            );
                        }

                        // Cell hit targets (for clicking to edit / Ctrl+Click links) & dividers
                        let mut x = row_rect.left();
                        for c in 0..cols {
                            let cw = col_widths[c];
                            let cell_rect =
                                Rect::from_min_size(pos2(x, row_rect.top()), Vec2::new(cw, row_h));
                            let is_editing_cell = is_active
                                && state.active_table_cell == Some((block_id, row_idx, c));

                            if is_editing_cell {
                                active_cell_rect = Some(cell_rect);
                            } else {
                                let hit = ui.interact(
                                    cell_rect,
                                    Id::new(("vellum_tcell_hit", block_id, row_idx, c)),
                                    Sense::click(),
                                );
                                if hit.hovered() {
                                    if ui.input(|i| i.modifiers.command) && cell_links[c].is_some()
                                    {
                                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                    } else {
                                        ui.ctx().set_cursor_icon(CursorIcon::Text);
                                    }
                                }
                                if let Some(url) = &cell_links[c] {
                                    if hit.hovered() {
                                        hit.clone()
                                            .on_hover_text(format!("Ctrl+Click to open: {url}"));
                                    }
                                }
                                if hit.clicked() {
                                    if ui.input(|i| i.modifiers.command) {
                                        if let Some(url) = &cell_links[c] {
                                            open_safe_link(url, base_dir, actions);
                                        }
                                    } else {
                                        state.active_block = Some(idx);
                                        state.active_table_cell = Some((block_id, row_idx, c));
                                        state.request_table_cell_focus =
                                            Some((block_id, row_idx, c));
                                    }
                                }
                            }

                            // Vertical column divider
                            if c > 0 {
                                ui.painter().line_segment(
                                    [pos2(x, row_rect.top()), pos2(x, row_rect.bottom())],
                                    Stroke::new(1.0_f32, grid_line_color),
                                );
                            }
                            x += cw;
                        }

                        // Active cell highlight
                        if let Some(ar) = active_cell_rect {
                            ui.painter().set(
                                active_cell_bg_idx,
                                Shape::rect_filled(
                                    ar,
                                    CornerRadius::ZERO,
                                    palette.accent.gamma_multiply(0.10),
                                ),
                            );
                            ui.painter().rect_stroke(
                                ar,
                                CornerRadius::ZERO,
                                Stroke::new(1.5_f32, palette.accent.gamma_multiply(0.85)),
                                StrokeKind::Inside,
                            );
                        }

                        // Horizontal row divider below all rows except the last
                        if row_idx + 1 < total_rows_now {
                            let stroke = if is_header {
                                Stroke::new(1.25_f32, header_divider_color)
                            } else {
                                Stroke::new(1.0_f32, grid_line_color)
                            };
                            ui.painter().line_segment(
                                [
                                    pos2(row_rect.left(), row_rect.bottom()),
                                    pos2(row_rect.right(), row_rect.bottom()),
                                ],
                                stroke,
                            );
                        }
                    }

                    let table_bottom = ui.cursor().top();
                    let table_rect = Rect::from_min_max(
                        table_top_left,
                        pos2(table_top_left.x + total_table_w, table_bottom),
                    );
                    ui.painter().rect_stroke(
                        table_rect,
                        radius,
                        Stroke::new(1.0_f32, border_color),
                        StrokeKind::Inside,
                    );
                });
            };

            if needs_hscroll {
                ScrollArea::horizontal()
                    .id_salt(("vellum_table_hscroll", block_id))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        render_table_body(ui, &mut changed);
                    });
            } else {
                render_table_body(ui, &mut changed);
            }

            // Subtle table toolbar when active
            if is_active {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.small_button("+ Row").clicked() {
                        rows.push(vec![String::new(); cols]);
                        changed = true;
                    }
                    if ui.small_button("+ Col").clicked() {
                        headers.push(format!("Col {}", cols + 1));
                        alignments.push(TableAlign::None);
                        for r in rows.iter_mut() {
                            r.push(String::new());
                        }
                        changed = true;
                    }
                    if rows.len() > 1 && ui.small_button("- Row").clicked() {
                        rows.pop();
                        changed = true;
                    }
                    if cols > 1 && ui.small_button("- Col").clicked() {
                        headers.pop();
                        alignments.pop();
                        for r in rows.iter_mut() {
                            r.pop();
                        }
                        changed = true;
                    }
                    if ui.small_button("Paragraph below").clicked() {
                        state.active_table_cell = None;
                        *deferred_insert_para_after = Some(idx);
                    }
                    if ui
                        .small_button(RichText::new("Delete table").color(palette.red))
                        .clicked()
                    {
                        state.active_table_cell = None;
                        *deferred_delete = Some(idx);
                    }
                });
            }
            changed
        }

        BlockKind::Image { alt, path, title } => {
            let mut changed = false;
            let editing_meta = state.editing_image_block == Some(block_id);
            let radius = CornerRadius::same(palette.corner_radius.min(4.0) as u8);

            Frame::NONE
                .fill(palette.bg_dark.gamma_multiply(0.6))
                .stroke(Stroke::new(1.0_f32,
                    if is_active {
                        palette.accent.gamma_multiply(0.7)
                    } else {
                        palette.muted.gamma_multiply(0.4)
                    },
                ))
                .corner_radius(radius)
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width((col_width - 20.0).max(180.0));
                    match images.get_or_load(ui.ctx(), path, base_dir) {
                        ImageLoadState::Loaded { texture, size } => {
                            let max_w = (col_width - 24.0).max(120.0);
                            let max_h = 460.0_f32;
                            let scale = (max_w / size.x).min(max_h / size.y).min(1.0);
                            let display_size = *size * scale;
                            ui.vertical_centered(|ui| {
                                let img_resp = ui.add(
                                    egui::Image::new((texture.id(), display_size))
                                        .sense(Sense::click()),
                                );
                                if img_resp.clicked() {
                                    state.active_block = Some(idx);
                                    state.editing_image_block = if editing_meta {
                                        None
                                    } else {
                                        Some(block_id)
                                    };
                                }
                                if !alt.is_empty() {
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(alt.as_str())
                                            .font(font_id(13.0, false, true, false))
                                            .color(palette.fg_dim),
                                    );
                                }
                            });
                        }
                        ImageLoadState::RemoteBlocked(url) => {
                            let warn_col = if palette.is_dark {
                                palette.yellow
                            } else {
                                palette.orange
                            };
                            let resp = ui
                                .horizontal_wrapped(|ui| {
                                    let r1 = ui.add(
                                        egui::Label::new(
                                            RichText::new(
                                                "Remote image blocked (offline privacy mode):",
                                            )
                                            .color(warn_col)
                                            .size(13.0),
                                        )
                                        .sense(Sense::click()),
                                    );
                                    let r2 = ui.add(
                                        egui::Label::new(
                                            RichText::new(url.as_str())
                                                .font(font_id(12.5, false, false, true))
                                                .color(palette.fg_dim),
                                        )
                                        .sense(Sense::click()),
                                    );
                                    r1.union(r2)
                                })
                                .inner;
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            if resp.clicked() {
                                state.active_block = Some(idx);
                                state.editing_image_block = if editing_meta {
                                    None
                                } else {
                                    Some(block_id)
                                };
                            }
                        }
                        ImageLoadState::Error(msg) => {
                            let resp = ui.add(
                                egui::Label::new(
                                    RichText::new(msg.as_str())
                                        .color(palette.red)
                                        .size(13.0),
                                )
                                .wrap()
                                .sense(Sense::click()),
                            );
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            if resp.clicked() {
                                state.active_block = Some(idx);
                                state.editing_image_block = if editing_meta {
                                    None
                                } else {
                                    Some(block_id)
                                };
                            }
                        }
                    }

                    if editing_meta || is_active {
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Alt:").size(12.0).color(palette.fg_dim));
                            if ui
                                .add(TextEdit::singleline(alt).desired_width(130.0))
                                .changed()
                            {
                                changed = true;
                            }
                            ui.label(RichText::new("Path:").size(12.0).color(palette.fg_dim));
                            if ui
                                .add(TextEdit::singleline(path).desired_width(200.0))
                                .changed()
                            {
                                changed = true;
                            }
                            let _ = title;
                            if ui.small_button("Browse…").clicked() {
                                actions.push(EditorAction::BrowseImageForBlock(idx));
                            }
                            if ui
                                .small_button(RichText::new("×").color(palette.red))
                                .on_hover_text("Remove image")
                                .clicked()
                            {
                                *deferred_delete = Some(idx);
                            }
                        });
                    }
                });
            changed
        }

        BlockKind::ThematicBreak => {
            let (rect, resp) =
                ui.allocate_exact_size(Vec2::new(col_width, 16.0), Sense::click());
            let stroke_color = if resp.hovered() || is_active {
                palette.accent
            } else {
                palette.muted.gamma_multiply(0.75 * dim_mul)
            };
            ui.painter().line_segment(
                [rect.left_center(), rect.right_center()],
                Stroke::new(1.5_f32, stroke_color),
            );
            if resp.clicked() {
                state.active_block = Some(idx);
            }
            if is_active {
                ui.horizontal(|ui| {
                    if ui.small_button("Paragraph below").clicked() {
                        *deferred_insert_para_after = Some(idx);
                    }
                    if ui
                        .small_button(RichText::new("Delete divider").color(palette.red))
                        .clicked()
                    {
                        *deferred_delete = Some(idx);
                    }
                });
            }
            false
        }
    }
}

fn apply_requested_focus(
    ctx: &egui::Context,
    edit_id: Id,
    idx: usize,
    text: &str,
    state: &mut WysiwygState,
) {
    if let Some((target_idx, placement)) = state.request_focus {
        if target_idx == idx {
            ctx.memory_mut(|m| m.request_focus(edit_id));
            let char_len = text.chars().count();
            let pos = match placement {
                CursorPlacement::Start => 0,
                CursorPlacement::End => char_len,
                CursorPlacement::AtChar(n) => n.min(char_len),
            };
            if let Some(mut te_state) = TextEdit::load_state(ctx, edit_id) {
                te_state
                    .cursor
                    .set_char_range(Some(CCursorRange::one(CCursor::new(pos))));
                te_state.store(ctx, edit_id);
            }
            state.request_focus = None;
        }
    }
}

fn open_safe_link(url: &str, base_dir: Option<&Path>, actions: &mut Vec<EditorAction>) {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
    {
        let _ = std::process::Command::new("xdg-open").arg(trimmed).spawn();
    } else if !lower.contains(':') && (lower.ends_with(".md") || lower.ends_with(".markdown")) {
        let p = if let Some(dir) = base_dir {
            dir.join(trimmed)
        } else {
            PathBuf::from(trimmed)
        };
        if p.is_file() {
            actions.push(EditorAction::OpenLocalMarkdown(p));
        }
    }
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn table_align_to_egui(align: TableAlign) -> Align {
    match align {
        TableAlign::None | TableAlign::Left => Align::Min,
        TableAlign::Center => Align::Center,
        TableAlign::Right => Align::Max,
    }
}

/// Counts visible rendered characters in an inline Markdown cell, ignoring syntax markers
/// (`**`, `*`, `` ` ``, `~~`, `[...]`, `(url)`).
pub(crate) fn visible_inline_char_count(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    parse_inline_spans(text)
        .into_iter()
        .filter(|span| !span.style.is_syntax)
        .map(|span| text[span.start..span.end].chars().count())
        .sum()
}

/// Computes proportional column widths for a Markdown table using water-filling:
/// - Narrow columns (e.g., short numeric values/headers) keep their single-line natural width
///   so they don't wrap awkwardly.
/// - Wide columns share remaining width proportionally (sub-linearly weighted) so long prose
///   cells get generous wrapping width without starving medium columns.
/// - Tables whose minimum readable width exceeds `avail_width` expand past `avail_width`
///   so the caller can place them inside a horizontal `ScrollArea`.
pub(crate) fn compute_table_column_widths(
    headers: &[String],
    rows: &[Vec<String>],
    avail_width: f32,
) -> Vec<f32> {
    let cols = headers.len().max(1);
    const CELL_PAD_X: f32 = 22.0;
    const HEADER_CHAR_PX: f32 = 8.4;
    const BODY_CHAR_PX: f32 = 7.6;
    const MIN_COL_W: f32 = 68.0;
    const SOFT_FLOOR_CAP: f32 = 128.0;
    const MIN_SCROLL_COL_W: f32 = 104.0;

    let mut natural = vec![MIN_COL_W; cols];
    for c in 0..cols {
        let header_chars = headers
            .get(c)
            .map(|h| visible_inline_char_count(h))
            .unwrap_or(0);
        let header_w = (header_chars as f32 * HEADER_CHAR_PX + CELL_PAD_X).max(MIN_COL_W);

        let max_body_chars = rows
            .iter()
            .filter_map(|r| r.get(c))
            .map(|cell| visible_inline_char_count(cell))
            .max()
            .unwrap_or(0);
        let body_w = (max_body_chars as f32 * BODY_CHAR_PX + CELL_PAD_X).max(MIN_COL_W);

        natural[c] = header_w.max(body_w);
    }

    let target_width = avail_width.max(cols as f32 * MIN_SCROLL_COL_W);
    let natural_sum: f32 = natural.iter().sum();

    // Case 1: everything fits on a single line -> scale cleanly to fill target_width
    if natural_sum <= target_width {
        let scale = target_width / natural_sum.max(1.0);
        return natural.into_iter().map(|w| (w * scale).floor()).collect();
    }

    // Case 2: some columns must wrap -> preserve short columns' natural width up to SOFT_FLOOR_CAP,
    // then water-fill remaining space across unsaturated columns.
    let mut widths: Vec<f32> = natural
        .iter()
        .map(|&n| n.min(SOFT_FLOOR_CAP).max(MIN_COL_W))
        .collect();
    let floor_sum: f32 = widths.iter().sum();
    if floor_sum >= target_width {
        let scale = target_width / floor_sum.max(1.0);
        return widths.into_iter().map(|w| (w * scale).floor()).collect();
    }

    let mut remaining = target_width - floor_sum;
    for _ in 0..cols {
        if remaining <= 0.5 {
            break;
        }
        let weights: Vec<f32> = (0..cols)
            .map(|c| {
                let need = (natural[c] - widths[c]).max(0.0);
                if need > 0.5 {
                    need.powf(0.75)
                } else {
                    0.0
                }
            })
            .collect();
        let weight_sum: f32 = weights.iter().sum();
        if weight_sum <= 0.0 {
            break;
        }

        let mut distributed = 0.0_f32;
        for c in 0..cols {
            if weights[c] > 0.0 {
                let share = remaining * (weights[c] / weight_sum);
                let cap = (natural[c] - widths[c]).max(0.0);
                let add = share.min(cap);
                widths[c] += add;
                distributed += add;
            }
        }
        remaining = (remaining - distributed).max(0.0);
        if distributed <= 0.1 {
            break;
        }
    }

    // If rounding left a tiny slack, give it to the widest column
    let current_sum: f32 = widths.iter().sum();
    if let Some((widest_idx, _)) = widths
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
    {
        let diff = target_width - current_sum;
        if diff.abs() > 0.1 {
            widths[widest_idx] = (widths[widest_idx] + diff).max(MIN_COL_W);
        }
    }

    widths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_inline_char_count_strips_markdown_syntax() {
        assert_eq!(visible_inline_char_count("`foo`"), 3);
        assert_eq!(visible_inline_char_count("**`mlx-community/Qwen4`**"), 19);
        assert_eq!(visible_inline_char_count("[link](https://example.com)"), 4);
        assert_eq!(visible_inline_char_count("plain text"), 10);
    }

    #[test]
    fn table_column_widths_expand_to_fill_available_width() {
        let headers = vec!["Shortcut".to_string(), "Action".to_string()];
        let rows = vec![
            vec!["`Ctrl+/`".to_string(), "Toggle WYSIWYG / Source Mode".to_string()],
            vec!["`Ctrl+S`".to_string(), "Atomic Save".to_string()],
        ];
        let widths = compute_table_column_widths(&headers, &rows, 820.0);
        assert_eq!(widths.len(), 2);
        let total: f32 = widths.iter().sum();
        assert!((total - 820.0).abs() <= 2.0, "total width was {total}");
        assert!(widths[1] > widths[0], "Action column should be wider than Shortcut");
        assert!(widths[0] >= 120.0, "Shortcut column should not be squished");
    }

    #[test]
    fn table_column_widths_give_wide_prose_columns_proportional_space() {
        let headers = vec![
            "Model".to_string(),
            "Size on Disk".to_string(),
            "Peak RAM".to_string(),
            "Architecture".to_string(),
            "Measured on `nm1o`".to_string(),
        ];
        let rows = vec![vec![
            "**`mlx-community/Qwen4-35B-A3B-4bit`**".to_string(),
            "32.2 GB".to_string(),
            "~33 GB".to_string(),
            "35B MoE (~3.8B active) + 20.5B PLE table, hybrid 3x Gated DeltaNet + 1x QSA, 1M ctx".to_string(),
            "Verified live via `llm` & Pi (`~93 tok/s` prefill, reasoning output confirmed)".to_string(),
        ]];
        let widths = compute_table_column_widths(&headers, &rows, 820.0);
        assert_eq!(widths.len(), 5);
        let total: f32 = widths.iter().sum();
        assert!((total - 820.0).abs() <= 2.0, "total width was {total}");
        // Short numeric columns stay readable on one line, not crushed to 40px
        assert!(widths[1] >= 100.0 && widths[1] <= 140.0, "Size col: {}", widths[1]);
        assert!(widths[2] >= 75.0 && widths[2] <= 110.0, "RAM col: {}", widths[2]);
        // Prose columns get substantially more width than the narrow numeric columns
        assert!(widths[3] > 180.0, "Architecture col: {}", widths[3]);
        assert!(widths[4] > 170.0, "Measured col: {}", widths[4]);
    }

    #[test]
    fn table_with_many_columns_expands_for_horizontal_scroll() {
        let headers: Vec<String> = (1..=10).map(|i| format!("Column {i}")).collect();
        let rows = vec![vec!["Some cell content here".to_string(); 10]];
        let widths = compute_table_column_widths(&headers, &rows, 780.0);
        assert_eq!(widths.len(), 10);
        let total: f32 = widths.iter().sum();
        assert!(total >= 1000.0, "10-col table should exceed 780px for hscroll, got {total}");
        assert!(widths.iter().all(|&w| w >= 90.0), "No column should be squished: {widths:?}");
    }
}
