use eframe::egui;

use crate::app::FilerApp;
use crate::types::{ClipboardAction, ConflictResolution};
use crate::ui::theme::format_size;

/// 同名衝突時の確認ダイアログと完全削除確認ダイアログを描画する
pub fn show_dialogs(app: &mut FilerApp, ctx: &egui::Context) {
    show_conflict_dialog(app, ctx);
    show_permanent_delete_dialog(app, ctx);
}

fn show_conflict_dialog(app: &mut FilerApp, ctx: &egui::Context) {
    let mut chosen: Option<(ConflictResolution, bool)> = None;

    if let Some(pending) = &mut app.pending_transfer {
        if let Some(conflict) = &mut pending.active_conflict {
            let op_label = match pending.action {
                ClipboardAction::Copy => "コピー",
                ClipboardAction::Move => "移動",
            };
            let file_name = conflict
                .dst
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("(不明)");

            egui::Window::new(format!("⚠ 同名の項目が存在します（{}）", op_label))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .default_width(520.0)
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "出力先に同名の項目が既に存在します: {}",
                            file_name
                        ))
                        .strong(),
                    );
                    ui.add_space(8.0);

                    egui::Grid::new("conflict_meta_grid")
                        .num_columns(3)
                        .spacing([16.0, 6.0])
                        .striped(true)
                        .show(ui, |ui| {
                            ui.strong("項目");
                            ui.strong("貼り付け側（元）");
                            ui.strong("既存側（先）");
                            ui.end_row();

                            ui.label("種類");
                            ui.label(if conflict.src.is_dir { "フォルダ" } else { "ファイル" });
                            ui.label(if conflict.dst.is_dir { "フォルダ" } else { "ファイル" });
                            ui.end_row();

                            ui.label("サイズ");
                            ui.label(if conflict.src.is_dir {
                                "-".to_string()
                            } else {
                                format_size(conflict.src.size)
                            });
                            ui.label(if conflict.dst.is_dir {
                                "-".to_string()
                            } else {
                                format_size(conflict.dst.size)
                            });
                            ui.end_row();

                            ui.label("更新日時");
                            ui.label(&conflict.src.modified);
                            ui.label(&conflict.dst.modified);
                            ui.end_row();
                        });

                    ui.add_space(10.0);
                    ui.checkbox(
                        &mut conflict.apply_to_all,
                        "残りの衝突にも同じ選択を適用する",
                    );
                    ui.add_space(8.0);

                    ui.horizontal_wrapped(|ui| {
                        let apply_all = conflict.apply_to_all;
                        if ui.button("上書き").clicked() {
                            chosen = Some((ConflictResolution::Overwrite, apply_all));
                        }
                        if ui.button("新しければ上書き").clicked() {
                            chosen = Some((ConflictResolution::OverwriteIfNewer, apply_all));
                        }
                        if ui.button("スキップ").clicked() {
                            chosen = Some((ConflictResolution::Skip, apply_all));
                        }
                        if ui.button("別名で保存").clicked() {
                            chosen = Some((ConflictResolution::Rename, apply_all));
                        }
                        if ui.button("操作を中止").clicked() {
                            chosen = Some((ConflictResolution::CancelAll, true));
                        }
                    });
                });
        }
    }

    if let Some((resolution, apply_all)) = chosen {
        app.resolve_active_conflict(resolution, apply_all);
    }
}

fn show_permanent_delete_dialog(app: &mut FilerApp, ctx: &egui::Context) {
    let Some(paths) = app.confirm_permanent_delete.clone() else {
        return;
    };

    let mut confirm = false;
    let mut cancel = false;

    egui::Window::new("⚠ 完全削除の確認")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .default_width(420.0)
        .show(ctx, |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{} 件の項目をゴミ箱を経由せず完全に削除しますか？",
                    paths.len()
                ))
                .strong()
                .color(egui::Color32::LIGHT_RED),
            );
            ui.label("この操作は元に戻せません。");
            ui.add_space(6.0);

            egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                for p in paths.iter().take(20) {
                    ui.label(
                        p.file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("(不明)"),
                    );
                }
                if paths.len() > 20 {
                    ui.weak(format!("... 他 {} 件", paths.len() - 20));
                }
            });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui
                    .button(egui::RichText::new("完全に削除").color(egui::Color32::LIGHT_RED))
                    .clicked()
                {
                    confirm = true;
                }
                if ui.button("キャンセル").clicked()
                    || ctx.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    cancel = true;
                }
            });
        });

    if confirm {
        app.confirm_permanent_delete = None;
        app.execute_permanent_delete(paths);
    } else if cancel {
        app.confirm_permanent_delete = None;
    }
}
