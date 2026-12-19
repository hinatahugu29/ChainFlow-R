use eframe::egui;

use crate::app::FilerApp;

const MINIMAP_PANEL_WIDTH: f32 = 60.0;
/// 実測値がまだ無い（起動直後の1フレーム目など）ときに使う、レーン1本あたりの余白の概算値
const FALLBACK_LANE_EXTRA_HEIGHT: f32 = 20.0;

/// 中身全体をミニマップの高さに収めるための縮尺（中身が小さいときは拡大しない）
pub fn minimap_scale(map_height: f32, content_height: f32) -> f32 {
    (map_height / content_height.max(1.0)).min(1.0)
}

/// ミニマップ上のクリック/ドラッグ位置 `rel_y` を中心に表示するスクロールオフセットを、
/// 中央スクロール領域の有効範囲 `[0, content_height - viewport_height]` にクランプして返す
pub fn compute_minimap_scroll_offset(
    rel_y: f32,
    scale: f32,
    content_height: f32,
    viewport_height: f32,
) -> f32 {
    let max_scroll = (content_height - viewport_height).max(0.0);
    if scale <= 0.0 || max_scroll <= 0.0 {
        return 0.0;
    }
    let target = (rel_y / scale) - (viewport_height * 0.5);
    target.clamp(0.0, max_scroll)
}

/// ミニマップ上でのホイール入力から新しいスクロールオフセットを計算する
pub fn compute_minimap_wheel_scroll(
    current_offset: f32,
    wheel_y: f32,
    content_height: f32,
    viewport_height: f32,
) -> f32 {
    let max_scroll = (content_height - viewport_height).max(0.0);
    if max_scroll <= 0.0 {
        return 0.0;
    }
    // ホイール下（負）で下方向へ、ホイール上（正）で上方向へスクロール
    (current_offset - wheel_y * 2.5).clamp(0.0, max_scroll)
}

pub fn show_minimap(
    app: &mut FilerApp,
    ctx: &egui::Context,
    root: &mut egui::Ui,
    prev_hovered_lane: Option<usize>,
) {
    let active_tab_idx = app.active_tab_idx;

    let panel_frame = egui::Frame::side_top_panel(&ctx.global_style())
        .inner_margin(egui::Margin::symmetric(4, 4));

    egui::Panel::right("minimap")
        .resizable(false)
        .exact_size(MINIMAP_PANEL_WIDTH)
        .frame(panel_frame)
        .show(root, |ui| {
            let Some(active_tab) = app.tabs.get(active_tab_idx) else {
                return;
            };

            let avail_w = ui.available_width().max(16.0);
            let avail_h = ui.available_height().max(16.0);

            let (map_rect, map_resp) =
                ui.allocate_at_least(egui::vec2(avail_w, avail_h), egui::Sense::click_and_drag());

            // 中央スクロール領域の実測値（直前フレーム）を使う。
            // 未計測、またはレーン追加直後で実測値がレーン高さの合計に満たない場合は概算値で代用する。
            let lane_count = active_tab.lanes.len().max(1) as f32;
            let lanes_sum: f32 = active_tab.lanes.iter().map(|l| l.height).sum();
            let (content_h, lane_extra) =
                if active_tab.content_height >= lanes_sum && active_tab.content_height > 0.0 {
                    (
                        active_tab.content_height,
                        (active_tab.content_height - lanes_sum) / lane_count,
                    )
                } else {
                    (
                        lanes_sum + FALLBACK_LANE_EXTRA_HEIGHT * lane_count,
                        FALLBACK_LANE_EXTRA_HEIGHT,
                    )
                };
            let viewport_h = if active_tab.viewport_height > 0.0 {
                active_tab.viewport_height
            } else {
                map_rect.height()
            };

            if map_resp.hovered() || map_resp.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }

            ui.painter()
                .rect_filled(map_rect, 2.0_f32, egui::Color32::from_gray(20));

            let scale = minimap_scale(map_rect.height(), content_h);
            let mut current_y = map_rect.min.y;
            let bar_w = (map_rect.width() - 6.0).max(4.0);

            for (lane_idx, lane) in active_tab.lanes.iter().enumerate() {
                let lane_h = (lane.height + lane_extra) * scale;
                let color = if prev_hovered_lane == Some(lane_idx) {
                    egui::Color32::from_rgb(0, 140, 230)
                } else if active_tab.last_active_lane_idx == lane_idx {
                    egui::Color32::from_rgb(0, 85, 150)
                } else {
                    egui::Color32::from_gray(60)
                };
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(map_rect.min.x + 3.0, current_y),
                        egui::vec2(bar_w, (lane_h - 1.0).max(2.0)),
                    ),
                    1.0_f32,
                    color,
                );
                current_y += lane_h;
            }

            // 現在表示中ビューポート枠の描画（ミニマップ下端を超えないようクランプ）
            let view_h = (viewport_h * scale).clamp(12.0, map_rect.height());
            let max_view_y = (map_rect.max.y - view_h).max(map_rect.min.y);
            let view_y = (map_rect.min.y + active_tab.scroll_offset * scale)
                .clamp(map_rect.min.y, max_view_y);
            ui.painter().rect_stroke(
                egui::Rect::from_min_size(
                    egui::pos2(map_rect.min.x, view_y),
                    egui::vec2(map_rect.width(), view_h),
                ),
                1.0_f32,
                egui::Stroke::new(1.0_f32, egui::Color32::WHITE),
                egui::StrokeKind::Middle,
            );

            if map_resp.clicked() || map_resp.dragged() {
                if let Some(pos) = ctx.pointer_latest_pos() {
                    let rel_y = (pos.y - map_rect.min.y).clamp(0.0, map_rect.height());
                    let new_offset =
                        compute_minimap_scroll_offset(rel_y, scale, content_h, viewport_h);
                    if let Some(t) = app.tabs.get_mut(active_tab_idx) {
                        t.scroll_offset = new_offset;
                    }
                }
            } else if map_resp.hovered() {
                let wheel_y = ctx.input(|i| {
                    if i.smooth_scroll_delta.y != 0.0 {
                        i.smooth_scroll_delta.y
                    } else {
                        crate::shortcuts::raw_wheel_delta(i).y
                    }
                });
                if wheel_y != 0.0 {
                    if let Some(t) = app.tabs.get_mut(active_tab_idx) {
                        t.scroll_offset = compute_minimap_wheel_scroll(
                            t.scroll_offset,
                            wheel_y,
                            content_h,
                            viewport_h,
                        );
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimap_scale_does_not_enlarge_small_content() {
        assert_eq!(minimap_scale(600.0, 300.0), 1.0);
        assert!((minimap_scale(500.0, 1500.0) - (1.0 / 3.0)).abs() < 1e-6);
    }

    #[test]
    fn minimap_scroll_offset_clamps_to_valid_range() {
        // 中身が表示領域に収まる場合は常に 0
        let s = minimap_scale(600.0, 500.0);
        assert_eq!(compute_minimap_scroll_offset(100.0, s, 500.0, 550.0), 0.0);

        // 中身1500・表示領域600・ミニマップ500 → 有効範囲は [0, 900]
        let s = minimap_scale(500.0, 1500.0);
        assert_eq!(compute_minimap_scroll_offset(0.0, s, 1500.0, 600.0), 0.0);
        assert_eq!(
            compute_minimap_scroll_offset(500.0, s, 1500.0, 600.0),
            900.0
        );
        // 中央付近クリック: 750 を中心に表示 → 750 - 300 = 450
        let mid = compute_minimap_scroll_offset(250.0, s, 1500.0, 600.0);
        assert!((mid - 450.0).abs() < 0.01);
    }

    #[test]
    fn minimap_wheel_scroll_moves_and_clamps() {
        // 下スクロール（wheel_y < 0）でオフセット増加
        assert_eq!(
            compute_minimap_wheel_scroll(0.0, -40.0, 1500.0, 600.0),
            100.0
        );
        // 上スクロール（wheel_y > 0）で 0 未満にならない
        assert_eq!(compute_minimap_wheel_scroll(50.0, 40.0, 1500.0, 600.0), 0.0);
        // 上限（900）を超えない
        assert_eq!(
            compute_minimap_wheel_scroll(850.0, -100.0, 1500.0, 600.0),
            900.0
        );
    }
}
