use eframe::egui;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::app::FilerApp;
use crate::types::{ActiveFileOp, ClipboardAction, ConflictResolution};
use crate::ui::theme::format_size;

/// 同名衝突確認・完全削除確認・操作進捗・実行中終了ガードを描画する
pub fn show_dialogs(app: &mut FilerApp, ctx: &egui::Context) {
    show_conflict_dialog(app, ctx);
    show_permanent_delete_dialog(app, ctx);
    show_progress_overlay(app, ctx);
    show_low_space_dialog(app, ctx);
    show_close_guard_dialog(app, ctx);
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
                            ui.label(if conflict.src.is_dir {
                                "フォルダ"
                            } else {
                                "ファイル"
                            });
                            ui.label(if conflict.dst.is_dir {
                                "フォルダ"
                            } else {
                                "ファイル"
                            });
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
    let Some(prompt) = app.confirm_permanent_delete.clone() else {
        return;
    };
    let paths = prompt.paths;

    let mut confirm = false;
    let mut cancel = false;

    let title = if prompt.is_network {
        "⚠ ネットワーク上の項目を完全に削除"
    } else {
        "⚠ 完全削除の確認"
    };
    let headline = if prompt.is_network {
        format!(
            "ネットワーク上の {} 件の項目はゴミ箱に入らず、完全に削除されます。実行しますか？",
            paths.len()
        )
    } else {
        format!(
            "{} 件の項目をゴミ箱を経由せず完全に削除しますか？",
            paths.len()
        )
    };

    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .default_width(440.0)
        .show(ctx, |ui| {
            ui.label(
                egui::RichText::new(headline)
                    .strong()
                    .color(egui::Color32::LIGHT_RED),
            );
            ui.label("この操作は元に戻せません。");
            ui.add_space(6.0);

            // どのフォルダの項目かを必ず示す（同じ場所なら 1 行にまとめる）
            let first_parent = paths.first().and_then(|p| p.parent());
            let single_parent = paths.iter().all(|p| p.parent() == first_parent);
            if single_parent {
                if let Some(parent) = first_parent {
                    ui.label(egui::RichText::new(format!("場所: {}", parent.display())).weak());
                }
            }

            egui::ScrollArea::vertical()
                .max_height(140.0)
                .show(ui, |ui| {
                    for p in paths.iter().take(20) {
                        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("(不明)");
                        if single_parent {
                            ui.label(name);
                        } else {
                            ui.label(p.display().to_string());
                        }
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

fn show_low_space_dialog(app: &mut FilerApp, ctx: &egui::Context) {
    let Some(prompt) = app.low_space_prompts.front() else {
        return;
    };
    let mut answer = None;
    egui::Window::new("⚠ 空き容量が足りません")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .default_width(420.0)
        .show(ctx, |ui| {
            ui.label(format!("コピー先: {}", prompt.shortage.dir.display()));
            ui.label(format!(
                "必要: {}　空き: {}",
                format_size(prompt.shortage.needed),
                format_size(prompt.shortage.free)
            ));
            ui.weak("まだ何もコピーしていません。");
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("キャンセル").clicked()
                    || ctx.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    answer = Some(false);
                }
                if ui.button("それでも実行").clicked() {
                    answer = Some(true);
                }
            });
        });
    if let Some(proceed) = answer {
        app.answer_low_space(proceed);
    }
}

fn show_progress_overlay(app: &mut FilerApp, ctx: &egui::Context) {
    // すぐ終わる操作でちらつかないよう、少し続いたものだけを表示する
    const SHOW_AFTER: Duration = Duration::from_millis(300);

    if app.active_file_ops.is_empty() {
        return;
    }
    ctx.request_repaint_after(Duration::from_millis(100));
    let ops: Vec<&ActiveFileOp> = app
        .active_file_ops
        .iter()
        .filter(|op| op.started.elapsed() >= SHOW_AFTER)
        .collect();
    if ops.is_empty() {
        return;
    }

    let title = if ops.len() == 1 {
        format!("⏳ {}", ops[0].label)
    } else {
        format!("⏳ 実行中の操作 ({} 件)", ops.len())
    };
    let mut cancel_ids: Vec<u64> = Vec::new();

    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -32.0))
        .default_width(360.0)
        .show(ctx, |ui| {
            for (idx, op) in ops.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                if ops.len() > 1 {
                    ui.label(egui::RichText::new(&op.label).small().strong());
                }
                if op.total > 0 {
                    let ratio = (op.completed as f32 / op.total as f32).clamp(0.0, 1.0);
                    ui.add(
                        egui::ProgressBar::new(ratio)
                            .text(format!("{} / {}", op.completed, op.total))
                            .animate(true),
                    );
                } else {
                    ui.add(egui::Spinner::new());
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.weak(&op.current_item);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if op.cancel_flag.load(Ordering::Relaxed) {
                            ui.weak("中断しています...");
                        } else if op.cancellable && ui.button("中断").clicked() {
                            cancel_ids.push(op.id);
                        }
                    });
                });
            }
        });

    for id in cancel_ids {
        if let Some(active) = app.active_file_ops.iter().find(|o| o.id == id) {
            active.cancel_flag.store(true, Ordering::Relaxed);
        }
    }
}

fn show_close_guard_dialog(app: &mut FilerApp, ctx: &egui::Context) {
    if let Some(started) = app.closing_after_cancel {
        // 中断を指示済み：各操作が書きかけの出力を片付けて終わるのを待っている
        egui::Window::new("⏳ 操作を中断しています")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(400.0)
            .show(ctx, |ui| {
                ui.label("書きかけのファイルを片付けてから終了します...");
                ui.weak(format!(
                    "残り {} 件（最大 {} 秒で終了します）",
                    app.active_file_ops.len(),
                    crate::app::CLOSE_AFTER_CANCEL_TIMEOUT
                        .saturating_sub(started.elapsed())
                        .as_secs()
                        + 1
                ));
            });
        return;
    }
    if !app.confirm_close_during_op {
        return;
    }

    let mut abort_and_close = false;
    let mut keep_running = false;

    egui::Window::new("⚠ ファイル操作が実行中です")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .default_width(400.0)
        .show(ctx, |ui| {
            ui.label("ファイル操作が進行中です。操作を中断して終了しますか？");
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui
                    .button(egui::RichText::new("中断して終了").color(egui::Color32::LIGHT_RED))
                    .clicked()
                {
                    abort_and_close = true;
                }
                if ui.button("続行する").clicked()
                    || ctx.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    keep_running = true;
                }
            });
        });

    if abort_and_close {
        for op in &app.active_file_ops {
            op.cancel_flag.store(true, Ordering::Relaxed);
        }
        app.confirm_close_during_op = false;
        // すぐには閉じず、各操作がキャンセルを受けて後片付け（書きかけファイルの削除など）を
        // 終えるのを待ってから閉じる（app.rs の update で判定）
        app.closing_after_cancel = Some(std::time::Instant::now());
    } else if keep_running {
        app.confirm_close_during_op = false;
    }
}
