use crate::io::TreeEntry;
use crate::markdown::OutlineEntry;
use crate::theme::{font_id, ThemePalette};
use egui::{CornerRadius, Margin, RichText, ScrollArea, Sense, TextEdit, Ui, Vec2};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarTab {
    Files,
    Outline,
}

pub enum SidebarAction {
    OpenFile(PathBuf),
    OpenFolderDialog,
    NewFileInWorkspace,
    RefreshWorkspace,
    JumpToBlock { block_index: usize, block_id: u64 },
}

pub fn render_sidebar(
    ui: &mut Ui,
    tab: &mut SidebarTab,
    filter: &mut String,
    workspace_root: Option<&Path>,
    tree: &[TreeEntry],
    active_file: Option<&Path>,
    outline: &[OutlineEntry],
    palette: &ThemePalette,
) -> Option<SidebarAction> {
    let mut action = None;

    // Top tab selector: Files | Outline (like Typora)
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        let tab_btn = |ui: &mut Ui, label: &str, selected: bool| {
            let text_col = if selected {
                palette.fg_bright
            } else {
                palette.fg_dim
            };
            let resp = ui.add(
                egui::Button::new(
                    RichText::new(label)
                        .font(font_id(13.0, selected, false, false))
                        .color(text_col),
                )
                .fill(if selected {
                    palette.selection
                } else {
                    egui::Color32::TRANSPARENT
                })
                .corner_radius(CornerRadius::same(palette.corner_radius.min(4.0) as u8)),
            );
            resp.clicked()
        };

        if tab_btn(ui, "Files", *tab == SidebarTab::Files) {
            *tab = SidebarTab::Files;
        }
        if tab_btn(ui, "Outline", *tab == SidebarTab::Outline) {
            *tab = SidebarTab::Outline;
        }
    });

    ui.add_space(4.0);
    ui.separator();

    match *tab {
        SidebarTab::Files => {
            ui.horizontal(|ui| {
                ui.add_space(6.0);
                let folder_name = workspace_root
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("No Folder");
                ui.label(
                    RichText::new(folder_name)
                        .font(font_id(12.5, true, false, false))
                        .color(palette.fg_bright),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(4.0);
                    if ui
                        .small_button("Folder…")
                        .on_hover_text("Open workspace folder (Ctrl+Shift+O)")
                        .clicked()
                    {
                        action = Some(SidebarAction::OpenFolderDialog);
                    }
                    if workspace_root.is_some() {
                        if ui
                            .small_button("+")
                            .on_hover_text("New Markdown file in folder")
                            .clicked()
                        {
                            action = Some(SidebarAction::NewFileInWorkspace);
                        }
                        if ui
                            .small_button("Sync")
                            .on_hover_text("Refresh file tree")
                            .clicked()
                        {
                            action = Some(SidebarAction::RefreshWorkspace);
                        }
                    }
                });
            });

            if workspace_root.is_some() {
                ui.add_space(4.0);
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.add(
                            TextEdit::singleline(filter)
                                .desired_width(ui.available_width())
                                .hint_text("Filter files…"),
                        );
                    });
            }

            ui.add_space(4.0);
            ScrollArea::vertical()
                .id_salt("vellum_files_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if workspace_root.is_none() {
                        ui.add_space(16.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("No folder open")
                                    .size(13.0)
                                    .color(palette.fg_dim),
                            );
                            ui.add_space(8.0);
                            if ui.button("Open Folder…").clicked() {
                                action = Some(SidebarAction::OpenFolderDialog);
                            }
                        });
                        return;
                    }

                    let q = filter.trim().to_lowercase();
                    if tree.is_empty() {
                        ui.add_space(12.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("No Markdown files found")
                                    .size(12.5)
                                    .color(palette.fg_dim),
                            );
                        });
                        return;
                    }

                    for entry in tree {
                        if !q.is_empty() && !entry.is_dir && !entry.name.to_lowercase().contains(&q)
                        {
                            continue;
                        }
                        let is_selected = active_file.is_some_and(|p| p == entry.path);
                        let indent = (entry.depth as f32) * 14.0 + 8.0;
                        let row_h = 24.0;
                        let (rect, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), row_h),
                            if entry.is_dir {
                                Sense::hover()
                            } else {
                                Sense::click()
                            },
                        );

                        if is_selected {
                            ui.painter().rect_filled(
                                rect,
                                CornerRadius::same(palette.corner_radius.min(3.0) as u8),
                                palette.selection,
                            );
                        } else if resp.hovered() && !entry.is_dir {
                            ui.painter().rect_filled(
                                rect,
                                CornerRadius::same(palette.corner_radius.min(3.0) as u8),
                                palette.bg_light,
                            );
                        }

                        let label_text = if entry.is_dir {
                            format!("▸ {}", entry.name)
                        } else {
                            entry.name.clone()
                        };
                        let text_color = if is_selected {
                            palette.accent
                        } else if entry.is_dir {
                            palette.fg_dim
                        } else {
                            palette.fg
                        };
                        ui.painter().text(
                            egui::pos2(rect.left() + indent, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            label_text,
                            font_id(13.0, is_selected || entry.is_dir, false, false),
                            text_color,
                        );

                        if !entry.is_dir && resp.clicked() {
                            action = Some(SidebarAction::OpenFile(entry.path.clone()));
                        }
                    }
                });
        }

        SidebarTab::Outline => {
            ScrollArea::vertical()
                .id_salt("vellum_outline_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(6.0);
                    if outline.is_empty() {
                        ui.add_space(14.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("No headings yet")
                                    .size(13.0)
                                    .color(palette.fg_dim),
                            );
                            ui.label(
                                RichText::new("Type # Title to build outline")
                                    .size(11.5)
                                    .color(palette.fg_dim.gamma_multiply(0.8)),
                            );
                        });
                        return;
                    }

                    let min_level = outline.iter().map(|e| e.level).min().unwrap_or(1);
                    for entry in outline {
                        let indent = ((entry.level.saturating_sub(min_level)) as f32) * 14.0 + 10.0;
                        let (rect, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 24.0),
                            Sense::click(),
                        );
                        if resp.hovered() {
                            ui.painter().rect_filled(
                                rect,
                                CornerRadius::same(palette.corner_radius.min(3.0) as u8),
                                palette.bg_light,
                            );
                        }
                        let color = if resp.hovered() {
                            palette.accent
                        } else if entry.level == 1 {
                            palette.fg_bright
                        } else {
                            palette.fg
                        };
                        let title = if entry.title.is_empty() {
                            "(Untitled heading)"
                        } else {
                            &entry.title
                        };
                        ui.painter().text(
                            egui::pos2(rect.left() + indent, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            title,
                            font_id(
                                if entry.level <= 2 { 13.5 } else { 12.5 },
                                entry.level == 1,
                                false,
                                false,
                            ),
                            color,
                        );
                        if resp.clicked() {
                            action = Some(SidebarAction::JumpToBlock {
                                block_index: entry.block_index,
                                block_id: entry.block_id,
                            });
                        }
                    }
                });
        }
    }

    action
}
