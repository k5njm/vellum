use crate::theme::ThemePalette;
use egui::{pos2, vec2, Color32, CornerRadius, CursorIcon, Rect, Response, Sense, Stroke, StrokeKind, Ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Save,
    Open,
    Font,
    Sidebar,
    ModeWysiwyg,
    ModeCode,
    More,
}

/// Renders a quiet Omawrite-style vector icon button directly on the canvas background.
pub fn quiet_icon_button(
    ui: &mut Ui,
    icon: Icon,
    active: bool,
    dirty_dot: bool,
    tooltip: &str,
    palette: &ThemePalette,
) -> Response {
    let size = vec2(26.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());

    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(palette.corner_radius.clamp(2.0, 5.0) as u8),
            palette.bg_light.gamma_multiply(0.65),
        );
    } else if active {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(palette.corner_radius.clamp(2.0, 5.0) as u8),
            palette.selection.gamma_multiply(0.55),
        );
    }

    let color = if resp.hovered() {
        palette.fg_bright
    } else if active {
        palette.accent
    } else if dirty_dot {
        palette.yellow
    } else {
        palette.fg_dim
    };

    let icon_rect = Rect::from_center_size(rect.center(), vec2(14.0, 14.0));
    paint_icon(ui, icon_rect, icon, color);

    if dirty_dot {
        ui.painter()
            .circle_filled(pos2(rect.right() - 4.0, rect.top() + 4.0), 2.3, palette.yellow);
    }

    resp.on_hover_text(tooltip)
}

fn paint_icon(ui: &mut Ui, r: Rect, icon: Icon, color: Color32) {
    let p = ui.painter();
    let stroke = Stroke::new(1.25_f32, color);
    let thin = Stroke::new(1.1_f32, color);

    match icon {
        Icon::Save => {
            // Floppy disk outline (matches Omawrite's leftmost icon)
            let x0 = r.left() + 1.0;
            let y0 = r.top() + 1.0;
            let x1 = r.right() - 1.0;
            let y1 = r.bottom() - 1.0;
            let cut = 3.0;
            p.line_segment([pos2(x0, y0), pos2(x1 - cut, y0)], stroke);
            p.line_segment([pos2(x1 - cut, y0), pos2(x1, y0 + cut)], stroke);
            p.line_segment([pos2(x1, y0 + cut), pos2(x1, y1)], stroke);
            p.line_segment([pos2(x1, y1), pos2(x0, y1)], stroke);
            p.line_segment([pos2(x0, y1), pos2(x0, y0)], stroke);
            // Top shutter
            p.rect_stroke(
                Rect::from_min_max(pos2(x0 + 2.8, y0), pos2(x1 - 4.2, y0 + 4.2)),
                CornerRadius::ZERO,
                thin,
                StrokeKind::Inside,
            );
            // Bottom label
            p.rect_stroke(
                Rect::from_min_max(pos2(x0 + 2.8, y1 - 4.5), pos2(x1 - 2.8, y1)),
                CornerRadius::ZERO,
                thin,
                StrokeKind::Inside,
            );
        }
        Icon::Open => {
            // Minimal folder outline (matches Omawrite's second icon)
            let x0 = r.left() + 0.5;
            let y0 = r.top() + 2.0;
            let x1 = r.right() - 0.5;
            let y1 = r.bottom() - 1.5;
            let tab_w = 5.0;
            let tab_h = 2.0;
            p.line_segment([pos2(x0, y0), pos2(x0 + tab_w, y0)], stroke);
            p.line_segment([pos2(x0 + tab_w, y0), pos2(x0 + tab_w + 1.5, y0 + tab_h)], stroke);
            p.line_segment([pos2(x0 + tab_w + 1.5, y0 + tab_h), pos2(x1, y0 + tab_h)], stroke);
            p.line_segment([pos2(x1, y0 + tab_h), pos2(x1, y1)], stroke);
            p.line_segment([pos2(x1, y1), pos2(x0, y1)], stroke);
            p.line_segment([pos2(x0, y1), pos2(x0, y0)], stroke);
        }
        Icon::Font => {
            // Crisp geometric "A" (matches Omawrite's third icon)
            let cx = r.center().x;
            let top = r.top() + 1.5;
            let bot = r.bottom() - 1.5;
            let half_w = 4.6;
            p.line_segment([pos2(cx - half_w, bot), pos2(cx, top)], stroke);
            p.line_segment([pos2(cx, top), pos2(cx + half_w, bot)], stroke);
            let bar_y = top + (bot - top) * 0.65;
            p.line_segment([pos2(cx - half_w * 0.62, bar_y), pos2(cx + half_w * 0.62, bar_y)], thin);
        }
        Icon::Sidebar => {
            // Clean panel-left / outline toggle icon
            let box_r = r.shrink(1.0);
            p.rect_stroke(box_r, CornerRadius::same(1), stroke, StrokeKind::Inside);
            let div_x = box_r.left() + 4.3;
            p.line_segment([pos2(div_x, box_r.top()), pos2(div_x, box_r.bottom())], thin);
            // Tiny outline ticks in left pane
            for dy in [3.5, 6.2, 8.9] {
                p.line_segment(
                    [pos2(box_r.left() + 1.5, box_r.top() + dy), pos2(div_x - 1.1, box_r.top() + dy)],
                    Stroke::new(1.0_f32, color),
                );
            }
        }
        Icon::ModeWysiwyg => {
            // Rendered page / reading lines icon
            let box_r = r.shrink2(vec2(1.5, 0.8));
            p.rect_stroke(box_r, CornerRadius::same(1), stroke, StrokeKind::Inside);
            let x0 = box_r.left() + 2.5;
            let x1 = box_r.right() - 2.5;
            let y0 = box_r.top() + 3.4;
            p.line_segment([pos2(x0, y0), pos2(x1 - 2.0, y0)], Stroke::new(1.4_f32, color));
            p.line_segment([pos2(x0, y0 + 3.0), pos2(x1, y0 + 3.0)], thin);
            p.line_segment([pos2(x0, y0 + 5.8), pos2(x1 - 1.2, y0 + 5.8)], thin);
        }
        Icon::ModeCode => {
            // Styled-markdown / code `</>` chevrons
            let cy = r.center().y;
            let lx = r.left() + 1.5;
            let rx = r.right() - 1.5;
            // `<`
            p.line_segment([pos2(lx + 3.2, cy - 3.3), pos2(lx, cy)], stroke);
            p.line_segment([pos2(lx, cy), pos2(lx + 3.2, cy + 3.3)], stroke);
            // `>`
            p.line_segment([pos2(rx - 3.2, cy - 3.3), pos2(rx, cy)], stroke);
            p.line_segment([pos2(rx, cy), pos2(rx - 3.2, cy + 3.3)], stroke);
            // `/`
            p.line_segment(
                [pos2(r.center().x + 1.3, cy - 4.0), pos2(r.center().x - 1.3, cy + 4.0)],
                thin,
            );
        }
        Icon::More => {
            let cy = r.center().y;
            for dx in [-4.0, 0.0, 4.0] {
                p.circle_filled(pos2(r.center().x + dx, cy), 1.15, color);
            }
        }
    }
}
