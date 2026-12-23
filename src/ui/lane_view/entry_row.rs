use eframe::egui;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::archive;
use crate::drag_handler;
use crate::pdf_convert;
use crate::shortcuts::{format_paths_for_copy, FrameActions, PathCopyKind};
use crate::types::{ClipboardAction, DirEntry, FileOpAction, FileTheme, ViewMode};
use crate::ui::theme::{format_size, get_extension_color, paint_dir_icon, paint_file_icon};

pub struct EntryRowContext<'a> {
    pub active_tab_idx: usize,
    pub lane_id: usize,
    pub lane_idx: usize,
    pub col_idx: usize,
    pub column_width: f32,
    pub view_mode: ViewMode,
    pub theme: &'a FileTheme,
    pub bucket_snapshot: &'a HashSet<PathBuf>,
    pub selected_set: Option<&'a HashSet<PathBuf>>,
    pub display_indices: &'a [usize],
    pub section_entries: &'a [DirEntry],
    pub ext_cursor_pos: Option<egui::Pos2>,
}

pub struct EntryRowState<'a> {
    pub renaming_path: &'a mut Option<(PathBuf, String, bool)>,
    pub rename_unseen_frames: &'a mut u8,
    /// 「名前変更」が選ばれた（選択件数に応じて、その場の編集か一括変更になる）
    pub rename_selected: &'a mut Option<(usize, usize)>,
    pub dragging_paths: &'a mut Option<Vec<PathBuf>>,
    pub fav_drag_idx: Option<usize>,
    pub active_lane_idx: &'a mut Option<usize>,
    pub active_col_idx: &'a mut Option<usize>,
    pub last_selected_idx: &'a mut Option<usize>,
    pub next_selection: &'a mut Option<crate::types::PendingSelection>,
    pub next_path_change: &'a mut Option<(usize, PathBuf)>,
    pub bucket_toggle_path: &'a mut Option<PathBuf>,
    pub ext_drop_target: &'a mut Option<PathBuf>,
    pub actions: &'a mut FrameActions,
}

fn collect_target_paths(
    is_selected: bool,
    selected_set: Option<&HashSet<PathBuf>>,
    fallback: &Path,
) -> Vec<PathBuf> {
    if is_selected {
        let mut ps: Vec<PathBuf> = selected_set
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_else(|| vec![fallback.to_path_buf()]);
        ps.sort();
        ps
    } else {
        vec![fallback.to_path_buf()]
    }
}

/// 1 行分のファイル／フォルダエントリ（アイコン・リネーム・ラベル・D&D・詳細情報・右クリックメニュー）を描画する
pub fn show_entry_row(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    row_i: usize,
    entry: &DirEntry,
    rctx: &EntryRowContext<'_>,
    state: &mut EntryRowState<'_>,
) {
    let is_selected = rctx
        .selected_set
        .is_some_and(|set| set.contains(&entry.path));

    ui.horizontal(|ui| {
        let (icon_rect, _) = ui.allocate_at_least(egui::vec2(16.0, 16.0), egui::Sense::hover());
        let icon_color = if entry.is_dir {
            egui::Color32::from_rgb(200, 200, 100)
        } else if entry.resolved_dir_target.is_some() {
            egui::Color32::from_rgb(100, 210, 255)
        } else {
            get_extension_color(rctx.theme, &entry.name)
        };
        if entry.is_dir_like() {
            paint_dir_icon(ui, icon_rect, icon_color);
        } else {
            paint_file_icon(ui, icon_rect, icon_color);
        }

        if show_inline_rename(ui, ctx, entry, rctx, state) {
            return;
        }

        let in_bucket = rctx.bucket_snapshot.contains(&entry.path);
        let display_label = match (in_bucket, entry.resolved_dir_target.is_some()) {
            (true, true) => format!("🧺🔗 {}", entry.name),
            (true, false) => format!("🧺 {}", entry.name),
            (false, true) => format!("🔗 {}", entry.name),
            (false, false) => entry.name.clone(),
        };

        let show_detailed_meta = rctx.view_mode == ViewMode::Detailed && rctx.column_width >= 260.0;
        let meta_w = if show_detailed_meta { 168.0 } else { 0.0 };
        let name_max_w = (ui.available_width() - meta_w - 6.0).max(40.0);
        let (name_rect, mut resp) =
            ui.allocate_exact_size(egui::vec2(name_max_w, 20.0), egui::Sense::click_and_drag());

        if is_selected {
            ui.painter()
                .rect_filled(name_rect, 2.0_f32, ui.visuals().selection.bg_fill);
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(name_rect, 2.0_f32, ui.visuals().widgets.hovered.bg_fill);
        }

        ui.scope_builder(
            egui::UiBuilder::new().max_rect(name_rect.shrink2(egui::vec2(4.0, 0.0))),
            |ui| {
                let text_color = if is_selected {
                    egui::Color32::WHITE
                } else {
                    ui.visuals().text_color()
                };
                ui.add(
                    egui::Label::new(egui::RichText::new(&display_label).color(text_color))
                        .truncate()
                        .selectable(false),
                );
            },
        );
        resp = resp.on_hover_text(&entry.name);

        if resp.clicked() {
            handle_row_click(ui, row_i, entry, rctx, state);
        }

        if resp.double_clicked() {
            if let Some(target_dir) = &entry.resolved_dir_target {
                *state.next_path_change = Some((rctx.lane_idx, target_dir.clone()));
            } else if !entry.is_dir {
                state.actions.deferred_file_op = Some(FileOpAction::Open(entry.path.clone()));
            }
        }

        show_entry_context_menu(&resp, ctx, entry, is_selected, in_bucket, rctx, state);

        // 外部ファイルドロップ先（フォルダ行：Win32 実カーソル座標で正確に判定）
        if let Some(ext_pos) = rctx.ext_cursor_pos {
            if entry.is_dir && resp.rect.contains(ext_pos) {
                ui.painter().rect_stroke(
                    resp.rect,
                    2.0_f32,
                    egui::Stroke::new(2.5_f32, egui::Color32::from_rgb(0, 200, 255)),
                    egui::StrokeKind::Middle,
                );
                *state.ext_drop_target = Some(entry.path.clone());
            }
        }

        // アプリ内ドロップ先（フォルダ行：ドラッグ中は座標と矩形の包含で判定）
        if let Some(src_paths) = state.dragging_paths.clone() {
            let ptr_over_row = ctx
                .pointer_latest_pos()
                .is_some_and(|p| resp.rect.contains(p));
            if entry.is_dir && ptr_over_row && !src_paths.contains(&entry.path) {
                ui.painter().rect_stroke(
                    resp.rect,
                    2.0_f32,
                    egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(80, 180, 255)),
                    egui::StrokeKind::Middle,
                );
                if !ctx.input(|inp| inp.pointer.any_down()) {
                    let dest = entry.path.clone();
                    let action = if ctx.input(|inp| inp.modifiers.shift) {
                        ClipboardAction::Move
                    } else {
                        ClipboardAction::Copy
                    };
                    state.actions.deferred_file_op = match action {
                        ClipboardAction::Copy => Some(FileOpAction::CopyTo(src_paths, dest)),
                        ClipboardAction::Move => Some(FileOpAction::MoveTo(src_paths, dest)),
                    };
                    *state.dragging_paths = None;
                }
            }
        }

        if resp.drag_started() {
            let paths = collect_target_paths(is_selected, rctx.selected_set, &entry.path);
            if ctx.input(|inp| inp.modifiers.alt) {
                let allow_move = ctx.input(|inp| inp.modifiers.shift);
                drag_handler::start_drag_out(paths, allow_move);
            } else if state.dragging_paths.is_none() && state.fav_drag_idx.is_none() {
                *state.dragging_paths = Some(paths);
            }
        }

        if let Some(paths) = &*state.dragging_paths {
            if paths.contains(&entry.path) {
                ctx.set_cursor_icon(egui::CursorIcon::Grab);
            }
        }

        if show_detailed_meta {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(&entry.modified).small().weak());
                if !entry.is_dir {
                    ui.label(egui::RichText::new(format_size(entry.size)).small().weak());
                }
            });
        }
    });
}

fn show_inline_rename(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    entry: &DirEntry,
    rctx: &EntryRowContext<'_>,
    state: &mut EntryRowState<'_>,
) -> bool {
    let mut is_renaming = false;
    let mut rename_action: Option<(PathBuf, String)> = None;
    let mut rename_cancel = false;

    if let Some((p, input, needs_focus)) = state.renaming_path.as_mut() {
        if p == &entry.path {
            is_renaming = true;
            *state.rename_unseen_frames = 0;
            let rename_id =
                ui.make_persistent_id(("inline_rename", rctx.lane_id, rctx.col_idx, &entry.path));
            let edit_resp = ui.add(
                egui::TextEdit::singleline(input)
                    .id(rename_id)
                    .desired_width(ui.available_width()),
            );
            if *needs_focus {
                *needs_focus = false;
                edit_resp.request_focus();
                let select_end = if entry.is_dir {
                    input.chars().count()
                } else {
                    p.file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| s.chars().count())
                        .filter(|&len| len > 0)
                        .unwrap_or_else(|| input.chars().count())
                };
                let mut edit_state = egui::TextEdit::load_state(ctx, rename_id).unwrap_or_default();
                edit_state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(select_end),
                    )));
                edit_state.store(ctx, rename_id);
            } else if ui.input(|inp| inp.key_pressed(egui::Key::Escape)) {
                edit_resp.surrender_focus();
                rename_cancel = true;
            } else if edit_resp.lost_focus() {
                if !input.trim().is_empty() {
                    rename_action = Some((p.clone(), input.clone()));
                } else {
                    rename_cancel = true;
                }
            }
        }
    }

    if let Some((path, new_name)) = rename_action {
        state.actions.deferred_file_op = Some(FileOpAction::Rename(path, new_name));
        *state.renaming_path = None;
    }
    if rename_cancel {
        *state.renaming_path = None;
    }

    is_renaming
}

fn handle_row_click(
    ui: &egui::Ui,
    row_i: usize,
    entry: &DirEntry,
    rctx: &EntryRowContext<'_>,
    state: &mut EntryRowState<'_>,
) {
    if ui.input(|inp| inp.modifiers.alt) {
        *state.bucket_toggle_path = Some(entry.path.clone());
        return;
    }

    *state.active_lane_idx = Some(rctx.lane_idx);
    *state.active_col_idx = Some(rctx.col_idx);
    let multi = ui.input(|inp| inp.modifiers.command || inp.modifiers.ctrl);
    let shift = ui.input(|inp| inp.modifiers.shift);

    if shift {
        if let Some(start) = *state.last_selected_idx {
            let range = if start < row_i {
                start..=row_i
            } else {
                row_i..=start
            };
            let paths: Vec<_> = range
                .filter_map(|idx| {
                    rctx.display_indices
                        .get(idx)
                        .and_then(|&ei| rctx.section_entries.get(ei))
                        .map(|e| e.path.clone())
                })
                .collect();
            *state.next_selection = Some((
                rctx.active_tab_idx,
                rctx.lane_idx,
                rctx.col_idx,
                paths,
                multi,
                false,
            ));
        } else {
            *state.next_selection = Some((
                rctx.active_tab_idx,
                rctx.lane_idx,
                rctx.col_idx,
                vec![entry.path.clone()],
                multi,
                true,
            ));
        }
    } else {
        *state.next_selection = Some((
            rctx.active_tab_idx,
            rctx.lane_idx,
            rctx.col_idx,
            vec![entry.path.clone()],
            multi,
            true,
        ));
    }
    *state.last_selected_idx = Some(row_i);
}

fn show_entry_context_menu(
    resp: &egui::Response,
    ctx: &egui::Context,
    entry: &DirEntry,
    is_selected: bool,
    in_bucket: bool,
    rctx: &EntryRowContext<'_>,
    state: &mut EntryRowState<'_>,
) {
    resp.context_menu(|ui| {
        let target_paths = collect_target_paths(is_selected, rctx.selected_set, &entry.path);
        let office_targets = pdf_convert::filter_convertible_files(&target_paths);
        let zip_targets = archive::filter_zip_files(&target_paths);

        if !entry.is_dir_like() && ui.button("🚀 開く (Enter)").clicked() {
            state.actions.deferred_file_op = Some(FileOpAction::Open(entry.path.clone()));
            ui.close();
        }

        if !office_targets.is_empty() {
            let label = if office_targets.len() > 1 {
                format!("📄 選択した {} 件を PDF に変換", office_targets.len())
            } else {
                "📄 PDF に変換".to_string()
            };
            if ui.button(label).clicked() {
                state.actions.deferred_file_op = Some(FileOpAction::ConvertToPdf(office_targets));
                ui.close();
            }
        }

        let compress_label = if target_paths.len() > 1 {
            format!("📦 選択した {} 件を ZIP に圧縮", target_paths.len())
        } else {
            "📦 ZIP に圧縮".to_string()
        };
        if ui.button(compress_label).clicked() {
            state.actions.deferred_file_op =
                Some(FileOpAction::CompressToZip(target_paths.clone()));
            ui.close();
        }

        if !zip_targets.is_empty() {
            let extract_label = if zip_targets.len() > 1 {
                format!("📂 選択した {} 件の ZIP を展開", zip_targets.len())
            } else {
                "📂 ここに展開（スマート展開）".to_string()
            };
            if ui.button(extract_label).clicked() {
                state.actions.deferred_file_op = Some(FileOpAction::ExtractZip(zip_targets));
                ui.close();
            }
        }

        if let Some(target_dir) = &entry.resolved_dir_target {
            if ui.button("🔗 リンク先フォルダへ移動").clicked() {
                *state.next_path_change = Some((rctx.lane_idx, target_dir.clone()));
                ui.close();
            }
        }

        let bucket_label = if in_bucket {
            "🧺 BUCKET から外す (Alt+Click)"
        } else {
            "🧺 BUCKET に追加 (Alt+Click)"
        };
        if ui.button(bucket_label).clicked() {
            *state.bucket_toggle_path = Some(entry.path.clone());
            ui.close();
        }

        if ui.button("🔍 エクスプローラーで表示").clicked() {
            state.actions.deferred_file_op = Some(FileOpAction::Reveal(entry.path.clone()));
            ui.close();
        }

        // 計算結果は選択中の項目としてステータスバーに出すので、選択済みの時だけ示す
        if is_selected && ui.button("📏 サイズを計算").clicked() {
            state.actions.deferred_file_op = Some(FileOpAction::MeasureSize(target_paths.clone()));
            ui.close();
        }

        ui.separator();

        if ui.button("✂ 切り取り (Ctrl+X)").clicked() {
            state.actions.deferred_file_op = Some(FileOpAction::Cut(target_paths.clone()));
            ui.close();
        }
        if ui.button("📋 コピー (Ctrl+C)").clicked() {
            state.actions.deferred_file_op = Some(FileOpAction::Copy(target_paths.clone()));
            ui.close();
        }

        ui.menu_button("📋 パスをコピー", |ui| {
            if ui.button("フルパスをコピー (Ctrl+Shift+C)").clicked() {
                ctx.copy_text(format_paths_for_copy(&target_paths, PathCopyKind::Full));
                ui.close();
            }
            if ui.button("引用符付きでコピー (\"...\")").clicked() {
                ctx.copy_text(format_paths_for_copy(&target_paths, PathCopyKind::Quoted));
                ui.close();
            }
            if ui.button("ファイル名 / フォルダ名をコピー").clicked() {
                ctx.copy_text(format_paths_for_copy(&target_paths, PathCopyKind::FileName));
                ui.close();
            }
            if ui.button("親フォルダのパスをコピー").clicked() {
                ctx.copy_text(format_paths_for_copy(
                    &target_paths,
                    PathCopyKind::ParentDir,
                ));
                ui.close();
            }
            if ui.button("POSIX 形式 (/) でコピー").clicked() {
                ctx.copy_text(format_paths_for_copy(&target_paths, PathCopyKind::Posix));
                ui.close();
            }
        });

        ui.separator();

        let rename_label = if target_paths.len() > 1 {
            format!("✏ 選択した {} 件の名前を一括変更 (F2)", target_paths.len())
        } else {
            "✏ 名前変更 (F2)".to_string()
        };
        if ui.button(rename_label).clicked() {
            if target_paths.len() > 1 {
                *state.rename_selected = Some((rctx.lane_idx, rctx.col_idx));
            } else {
                *state.rename_unseen_frames = 0;
                *state.renaming_path = Some((entry.path.clone(), entry.name.clone(), true));
            }
            ui.close();
        }
        if ui.button("🗑 ゴミ箱へ移動 (Del)").clicked() {
            state.actions.deferred_file_op =
                Some(FileOpAction::DeleteToTrash(target_paths.clone()));
            ui.close();
        }
        if ui.button("⚠ 完全に削除 (Shift+Del)").clicked() {
            state.actions.deferred_file_op = Some(FileOpAction::DeletePermanently(target_paths));
            ui.close();
        }
    });
}
