use eframe::egui;
use std::path::PathBuf;

use crate::lane::{Column, Lane, Section};
use crate::shortcuts::normalize_address_input;
use crate::types::{QuickAccessConfig, SortMode};

pub struct LaneHeaderEvents {
    pub history_nav: Option<(usize, bool)>,
    pub refresh_lane: bool,
    pub next_path_change: Option<PathBuf>,
    pub error: Option<String>,
}

/// レーン上部のヘッダ（戻る/進む/更新/アドレスバー/お気に入り星ボタン）を描画する
#[allow(clippy::too_many_arguments)]
pub fn show_lane_header(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    lane: &mut Lane,
    lane_idx: usize,
    prev_hovered_lane: Option<usize>,
    prev_hovered_col: Option<usize>,
    active_lane_idx: Option<usize>,
    active_col_idx: Option<usize>,
    focus_address_bar_lane_idx: &mut Option<usize>,
    quick_access: &mut QuickAccessConfig,
) -> LaneHeaderEvents {
    let mut events = LaneHeaderEvents {
        history_nav: None,
        refresh_lane: false,
        next_path_change: None,
        error: None,
    };

    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(format!("Lane #{}", lane.id + 1)).weak());
        if ui
            .add_enabled(
                !lane.history_back.is_empty(),
                egui::Button::new("◀").small(),
            )
            .on_hover_text("戻る (Alt+←)")
            .clicked()
        {
            events.history_nav = Some((lane_idx, true));
        }
        if ui
            .add_enabled(
                !lane.history_forward.is_empty(),
                egui::Button::new("▶").small(),
            )
            .on_hover_text("進む (Alt+→)")
            .clicked()
        {
            events.history_nav = Some((lane_idx, false));
        }
        if ui
            .small_button("🔄")
            .on_hover_text("このレーンを更新")
            .clicked()
        {
            events.refresh_lane = true;
        }

        let addr_id = ui.make_persistent_id(("lane_addr", lane.id));
        if prev_hovered_lane == Some(lane_idx) {
            if let Some(hc) = prev_hovered_col.filter(|&c| c < lane.columns.len()) {
                lane.last_hovered_col_idx = Some(hc);
            }
        }
        let target_col_for_addr = if prev_hovered_lane == Some(lane_idx) {
            prev_hovered_col
                .filter(|&c| c < lane.columns.len())
                .or_else(|| {
                    lane.last_hovered_col_idx
                        .filter(|&c| c < lane.columns.len())
                })
        } else {
            lane.last_hovered_col_idx
                .filter(|&c| c < lane.columns.len())
                .or_else(|| {
                    if active_lane_idx == Some(lane_idx) {
                        active_col_idx.filter(|&c| c < lane.columns.len())
                    } else {
                        None
                    }
                })
        };

        let canonical_path = lane.display_path(target_col_for_addr);
        let canonical_addr = canonical_path.to_string_lossy().to_string();
        let had_focus = ctx.memory(|m| m.has_focus(addr_id));
        let want_focus_now = *focus_address_bar_lane_idx == Some(lane_idx);
        if !had_focus || want_focus_now {
            lane.path_input = canonical_addr.clone();
        }

        let is_fav = quick_access.is_favorite(&canonical_path);
        let star_text = if is_fav {
            egui::RichText::new("★").color(egui::Color32::from_rgb(245, 200, 60))
        } else {
            egui::RichText::new("☆").weak()
        };

        // アドレス欄の幅は「残り幅 − 星ボタン幅 − 間隔 − TextEdit の内側余白」で求める。
        // 概算で多めに取るとレーンが右へはみ出し、その分が後続レーンに累積してミニマップを覆ってしまう。
        let addr_margin = egui::Margin::symmetric(4, 2);
        let star_galley_w = egui::WidgetText::from(star_text.clone())
            .into_galley(
                ui,
                Some(egui::TextWrapMode::Extend),
                f32::INFINITY,
                egui::TextStyle::Button,
            )
            .size()
            .x;
        let star_w = star_galley_w + ui.spacing().button_padding.x * 2.0;
        let addr_w = (ui.available_width()
            - star_w
            - ui.spacing().item_spacing.x
            - addr_margin.sum().x
            - 1.0)
            .max(80.0);
        let p_resp = ui.add(
            egui::TextEdit::singleline(&mut lane.path_input)
                .id(addr_id)
                .margin(addr_margin)
                .desired_width(addr_w)
                .hint_text("パスを入力 (Alt+D)"),
        );
        let star_tip = if is_fav {
            "お気に入りから削除 (F)"
        } else {
            "お気に入りに追加 (F)"
        };
        if ui.small_button(star_text).on_hover_text(star_tip).clicked() {
            quick_access.toggle_favorite(canonical_path);
            quick_access.save();
        }

        if want_focus_now {
            *focus_address_bar_lane_idx = None;
            p_resp.request_focus();
            let char_len = lane.path_input.chars().count();
            let mut state = egui::TextEdit::load_state(ctx, addr_id).unwrap_or_default();
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(char_len),
                )));
            state.store(ctx, addr_id);
        }

        if p_resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            lane.path_input = canonical_addr;
            p_resp.surrender_focus();
        } else if p_resp.lost_focus() {
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let p = normalize_address_input(&lane.path_input);
                if p.exists() {
                    events.next_path_change = Some(p);
                } else {
                    if !lane.path_input.trim().is_empty() {
                        events.error = Some(format!("パスが見つかりません: {}", p.display()));
                    }
                    lane.path_input = canonical_addr;
                }
            } else {
                lane.path_input = canonical_addr;
            }
        }
    });

    events
}

/// セクションヘッダ（フォルダ名・スピナー・絞り込みボタン・ソート表示・オンデマンド絞り込み窓）を描画する
#[allow(clippy::too_many_arguments)]
pub fn show_section_header(
    ui: &mut egui::Ui,
    lane_id: usize,
    lane_idx: usize,
    col_idx: usize,
    sec_idx: usize,
    section: &Section,
    column_width: f32,
    sort_mode: SortMode,
    sort_desc: bool,
    display_count: usize,
    filter_open: &mut bool,
    filter_query: &mut String,
    focus_col_filter: &mut Option<(usize, usize)>,
    active_lane_idx: &mut Option<usize>,
    active_col_idx: &mut Option<usize>,
) {
    ui.horizontal(|ui| {
        let show_sort_label = column_width >= 150.0;
        let right_reserve = if sec_idx == 0 {
            if show_sort_label {
                84.0
            } else {
                28.0
            }
        } else if show_sort_label {
            58.0
        } else {
            0.0
        };
        let title_w = (ui.available_width() - right_reserve - 4.0).max(24.0);
        let title_str = section
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("/");
        ui.add_sized(
            [title_w, 18.0],
            egui::Label::new(
                egui::RichText::new(title_str)
                    .strong()
                    .color(egui::Color32::LIGHT_BLUE),
            )
            .truncate(),
        )
        .on_hover_text(title_str);

        if section.is_loading {
            ui.spinner();
        } else if let Some(err) = &section.load_error {
            ui.label(egui::RichText::new("⚠").color(egui::Color32::from_rgb(240, 180, 60)))
                .on_hover_text(format!("このフォルダを読み込めませんでした:\n{}", err));
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if sec_idx == 0 {
                let filter_active = *filter_open || !filter_query.is_empty();
                if ui
                    .selectable_label(filter_active, "🔍")
                    .on_hover_text("このペインを絞り込む (/)")
                    .clicked()
                {
                    if *filter_open {
                        *filter_open = false;
                        filter_query.clear();
                    } else {
                        *filter_open = true;
                        *focus_col_filter = Some((lane_idx, col_idx));
                    }
                }
            }
            if show_sort_label {
                let sort_icon = if sort_desc { "🔽" } else { "🔼" };
                let mode_text = match sort_mode {
                    SortMode::Name => "Name",
                    SortMode::Extension => "Ext",
                    SortMode::Date => "Date",
                    SortMode::Size => "Size",
                };
                ui.label(
                    egui::RichText::new(format!("{} {}", sort_icon, mode_text))
                        .small()
                        .weak(),
                );
            }
        });
    });

    if sec_idx == 0 && (*filter_open || !filter_query.is_empty()) {
        ui.horizontal(|ui| {
            let filter_id = ui.make_persistent_id(("col_filter", lane_id, col_idx));
            let edit_w = (ui.available_width() - 62.0).max(60.0);
            let f_resp = ui.add(
                egui::TextEdit::singleline(filter_query)
                    .id(filter_id)
                    .desired_width(edit_w)
                    .hint_text("絞り込み... (Esc)"),
            );
            if *focus_col_filter == Some((lane_idx, col_idx)) {
                *focus_col_filter = None;
                f_resp.request_focus();
            }
            if f_resp.has_focus() {
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    filter_query.clear();
                    *filter_open = false;
                    f_resp.surrender_focus();
                } else if ui.input(|i| {
                    i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::ArrowDown)
                }) {
                    f_resp.surrender_focus();
                    *active_lane_idx = Some(lane_idx);
                    *active_col_idx = Some(col_idx);
                }
            }
            ui.label(
                egui::RichText::new(format!("{}/{}", display_count, section.entries.len()))
                    .small()
                    .weak(),
            );
            if ui
                .small_button("×")
                .on_hover_text("絞り込みを解除 (Esc)")
                .clicked()
            {
                filter_query.clear();
                *filter_open = false;
            }
        });
    }
    ui.separator();
}

/// カラム余白の右クリックメニュー（貼り付け・フォルダパスコピー）
pub fn show_column_context_menu(
    col_resp: &egui::Response,
    ctx: &egui::Context,
    column: &Column,
    clipboard_present: bool,
    actions: &mut crate::shortcuts::FrameActions,
) {
    use crate::shortcuts::{format_paths_for_copy, PathCopyKind};
    use crate::types::FileOpAction;

    col_resp.context_menu(|ui| {
        if ui
            .add_enabled(clipboard_present, egui::Button::new("📋 貼り付け (Ctrl+V)"))
            .clicked()
        {
            if let Some(sec) = column.sections.first() {
                actions.deferred_file_op = Some(FileOpAction::Paste(sec.path.clone()));
            }
            ui.close();
        }
        if let Some(sec) = column.sections.first() {
            ui.separator();
            if ui.button("📋 このフォルダのパスをコピー").clicked() {
                ctx.copy_text(format_paths_for_copy(
                    std::slice::from_ref(&sec.path),
                    PathCopyKind::Full,
                ));
                ui.close();
            }
        }
    });
}
