use crate::editor::history::UndoHistory;
use crate::editor::inline::{first_link_url, layout_inline_editing, layout_inline_rendered};
use crate::highlight::CodeHighlighter;
use crate::images::{ImageLoadState, LocalImageCache};
use crate::markdown::{
    try_enter_block_transform, try_typora_block_transform, Block, BlockKind, Document, ListKind,
    TableAlign,
};
use crate::theme::{font_id, ThemePalette};
use egui::text::{CCursor, CCursorRange};
use egui::{
    Align, Color32, CornerRadius, CursorIcon, Frame, Id, Key, Margin, Modifiers, RichText, Sense,
    Stroke, TextEdit, Ui, Vec2,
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
    pub scroll_to_block: Option<u64>,
    pub editing_image_block: Option<u64>,
    pub focus_mode: bool,
    pub search_query: String,
}

impl Default for WysiwygState {
    fn default() -> Self {
        Self {
            active_block: Some(0),
            request_focus: None,
            scroll_to_block: None,
            editing_image_block: None,
            focus_mode: false,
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
    history.push_structural(doc, Some(idx));
    let current_text = match &doc.blocks[idx].kind {
        BlockKind::Heading { text, .. }
        | BlockKind::Paragraph { text }
        | BlockKind::BlockQuote { text }
        | BlockKind::ListItem { text, .. } => text.clone(),
        _ => return false,
    };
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
    history.push_structural(doc, Some(idx));
    doc.blocks[idx].kind = match &doc.blocks[idx].kind {
        BlockKind::BlockQuote { text } => BlockKind::Paragraph { text: text.clone() },
        BlockKind::Paragraph { text }
        | BlockKind::Heading { text, .. }
        | BlockKind::ListItem { text, .. } => BlockKind::BlockQuote { text: text.clone() },
        _ => return false,
    };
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

    // Intercept structural keyboard events for the currently active text block BEFORE rendering TextEdit
    // so Enter / Backspace / Tab / Up / Down feel seamless like Typora.
    if let Some(idx) = state.active_block {
        if let Some(handled) =
            handle_active_block_keys(ui.ctx(), doc, state, history, idx)
        {
            if handled {
                modified = true;
            }
        }
    }

    // Centered Typora-like document column
    let avail_width = ui.available_width();
    let max_col_width = 780.0_f32;
    let side_pad = ((avail_width - max_col_width) * 0.5).max(28.0);
    let col_width = (avail_width - side_pad * 2.0).max(260.0);

    let mut deferred_delete: Option<usize> = None;
    let mut deferred_insert_para_after: Option<usize> = None;

    Frame::NONE
        .inner_margin(Margin {
            left: side_pad as i8,
            right: side_pad as i8,
            top: 28,
            bottom: 80,
        })
        .show(ui, |ui| {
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

                let block_resp = ui.push_id(block_id, |ui| {
                    let prev_snapshot = doc.clone();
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
        let plain_tab = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab));
        if plain_tab {
            history.push_structural(doc, Some(idx));
            if let BlockKind::ListItem { indent, .. } = &mut doc.blocks[idx].kind {
                *indent = (*indent + 1).min(6);
            }
            return Some(true);
        }
    }

    // 2. Plain Enter (without Shift) -> split block / continue list / trigger Enter transform
    let plain_enter = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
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
        let backspace = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Backspace));
        if backspace {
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

    // 4. ArrowUp at start of block -> jump to previous block
    if !has_selection && c_start == 0 && idx > 0 {
        let up = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp));
        if up {
            state.active_block = Some(idx - 1);
            state.request_focus = Some((idx - 1, CursorPlacement::End));
            return Some(false);
        }
    }

    // 5. ArrowDown at end of block -> jump to next block
    let text_char_len = doc.blocks[idx]
        .text_mut()
        .map(|s| s.chars().count())
        .unwrap_or(0);
    if !has_selection && c_end >= text_char_len && idx + 1 < doc.blocks.len() {
        let down = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown));
        if down {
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
                            .desired_rows(1)
                            .desired_width(col_width - 28.0)
                            .hint_text(
                                RichText::new(format!("Heading {lvl}"))
                                    .size(size)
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
                        .desired_rows(1)
                        .desired_width(col_width)
                        .hint_text(
                            RichText::new(hint)
                                .size(size)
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
                let resp = ui.add(egui::Label::new(job).wrap().sense(Sense::click()));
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
                        let resp = ui.add(egui::Label::new(job).wrap().sense(Sense::click()));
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
                            ui.painter().line_segment(
                                [c + Vec2::new(-4.0, 0.0), c + Vec2::new(-1.0, 3.0)],
                                Stroke::new(2.0_f32, palette.bg_darker),
                            );
                            ui.painter().line_segment(
                                [c + Vec2::new(-1.0, 3.0), c + Vec2::new(4.5, -3.5)],
                                Stroke::new(2.0_f32, palette.bg_darker),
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
                    let resp = ui.add(egui::Label::new(job).wrap().sense(Sense::click()));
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
            let cols = headers.len().max(1);
            alignments.resize(cols, TableAlign::None);
            let cell_w = ((col_width - 16.0) / cols as f32).max(90.0);

            let radius = CornerRadius::same(palette.corner_radius.min(4.0) as u8);
            Frame::NONE
                .stroke(Stroke::new(1.0_f32,
                    if is_active {
                        palette.accent.gamma_multiply(0.7)
                    } else {
                        palette.muted.gamma_multiply(0.6)
                    },
                ))
                .corner_radius(radius)
                .show(ui, |ui| {
                    egui::Grid::new(("vellum_table", block_id))
                        .striped(true)
                        .spacing(Vec2::new(1.0, 1.0))
                        .show(ui, |ui| {
                            // Header row
                            for c in 0..cols {
                                let cell = &mut headers[c];
                                Frame::NONE
                                    .fill(palette.bg_dark)
                                    .inner_margin(Margin::symmetric(8, 6))
                                    .show(ui, |ui| {
                                        let r = ui.add(
                                            TextEdit::singleline(cell)
                                                .frame(false)
                                                .desired_width(cell_w - 16.0)
                                                .font(font_id(14.5, true, false, false))
                                                .text_color(palette.fg_bright),
                                        );
                                        if r.gained_focus() {
                                            state.active_block = Some(idx);
                                        }
                                        if r.changed() {
                                            changed = true;
                                        }
                                    });
                            }
                            ui.end_row();

                            // Body rows
                            for row in rows.iter_mut() {
                                row.resize(cols, String::new());
                                for c in 0..cols {
                                    let cell = &mut row[c];
                                    Frame::NONE
                                        .inner_margin(Margin::symmetric(8, 5))
                                        .show(ui, |ui| {
                                            let r = ui.add(
                                                TextEdit::singleline(cell)
                                                    .frame(false)
                                                    .desired_width(cell_w - 16.0)
                                                    .font(font_id(14.0, false, false, false))
                                                    .text_color(palette.fg),
                                            );
                                            if r.gained_focus() {
                                                state.active_block = Some(idx);
                                            }
                                            if r.changed() {
                                                changed = true;
                                            }
                                        });
                                }
                                ui.end_row();
                            }
                        });
                });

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
                        *deferred_insert_para_after = Some(idx);
                    }
                    if ui
                        .small_button(RichText::new("Delete table").color(palette.red))
                        .clicked()
                    {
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
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new("Remote image blocked (offline privacy mode):")
                                        .color(palette.yellow)
                                        .size(13.0),
                                );
                                ui.label(
                                    RichText::new(url.as_str())
                                        .font(font_id(12.5, false, false, true))
                                        .color(palette.fg_dim),
                                );
                            });
                        }
                        ImageLoadState::Error(msg) => {
                            ui.label(
                                RichText::new(msg.as_str())
                                    .color(palette.red)
                                    .size(13.0),
                            );
                        }
                    }

                    if editing_meta || is_active {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Alt:").size(12.0).color(palette.fg_dim));
                            if ui
                                .add(TextEdit::singleline(alt).desired_width(140.0))
                                .changed()
                            {
                                changed = true;
                            }
                            ui.label(RichText::new("Path:").size(12.0).color(palette.fg_dim));
                            if ui
                                .add(TextEdit::singleline(path).desired_width(220.0))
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
