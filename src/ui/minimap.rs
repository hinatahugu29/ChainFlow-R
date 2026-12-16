use eframe::egui;

use crate::app::FilerApp;

pub fn show_minimap(app: &mut FilerApp, ctx: &egui::Context, prev_hovered_lane: Option<usize>) {
    let active_tab_idx = app.active_tab_idx;

    egui::SidePanel::right("minimap")
        .resizable(false)
        .default_width(60.0)
        .show(ctx, |ui| {
            if let Some(active_tab) = app.tabs.get(active_tab_idx) {
                let total_h: f32 = active_tab.lanes.iter().map(|l| l.height + 8.0).sum();
                let (map_rect, map_resp) = ui.allocate_at_least(
                    egui::vec2(ui.available_width(), ui.available_height()),
                    egui::Sense::click_and_drag(),
                );
                ui.painter()
                    .rect_filled(map_rect, 0.0_f32, egui::Color32::from_gray(20));

                let scale = (map_rect.height() / total_h.max(1.0)).min(1.0);
                let mut current_y = map_rect.min.y;
                for (lane_idx, lane) in active_tab.lanes.iter().enumerate() {
                    let lane_h = (lane.height + 8.0) * scale;
                    let color = if prev_hovered_lane == Some(lane_idx) {
                        egui::Color32::from_rgb(0, 140, 230)
                    } else if active_tab.last_active_lane_idx == lane_idx {
                        egui::Color32::from_rgb(0, 85, 150)
                    } else {
                        egui::Color32::from_gray(60)
                    };
                    ui.painter().rect_filled(
                        egui::Rect::from_min_size(
                            egui::pos2(map_rect.min.x + 4.0, current_y),
                            egui::vec2(map_rect.width() - 8.0, (lane_h - 1.0).max(1.0)),
                        ),
                        0.0_f32,
                        color,
                    );
                    current_y += lane_h;
                }

                let view_y = map_rect.min.y + (active_tab.scroll_offset * scale);
                ui.painter().rect_stroke(
                    egui::Rect::from_min_size(
                        egui::pos2(map_rect.min.x, view_y),
                        egui::vec2(
                            map_rect.width(),
                            (map_rect.height() * scale).min(map_rect.height()),
                        ),
                    ),
                    0.0_f32,
                    egui::Stroke::new(1.0_f32, egui::Color32::WHITE),
                );

                if map_resp.clicked() || map_resp.dragged() {
                    if let Some(pos) = ctx.pointer_latest_pos() {
                        let rel_y = (pos.y - map_rect.min.y).clamp(0.0, map_rect.height());
                        if let Some(t) = app.tabs.get_mut(active_tab_idx) {
                            t.scroll_offset = ((rel_y / scale) - (map_rect.height() / 2.0)).max(0.0);
                        }
                    }
                }
            }
        });
}
