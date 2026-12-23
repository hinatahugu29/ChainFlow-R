//! 一括リネームの画面（規則の入力と、変更前後の一覧）

use eframe::egui;
use std::path::PathBuf;

use crate::app::FilerApp;
use crate::batch_rename::{plan, RenameItem, RenameRule};
use crate::types::DirEntry;

pub struct BatchRenameDialog {
    items: Vec<RenameItem>,
    /// 同じ一覧にある項目（同名になる変更を実行前に見つけるため）
    siblings: Vec<PathBuf>,
    use_template: bool,
    find: String,
    replace: String,
    match_case: bool,
    include_ext: bool,
    pattern: String,
    start: u32,
    digits: usize,
    needs_focus: bool,
}

impl BatchRenameDialog {
    pub fn new(entries: Vec<DirEntry>, siblings: Vec<PathBuf>) -> Self {
        let digits = entries.len().to_string().len().max(2);
        Self {
            items: entries
                .into_iter()
                .map(|e| RenameItem {
                    path: e.path,
                    is_dir: e.is_dir,
                })
                .collect(),
            siblings,
            use_template: false,
            find: String::new(),
            replace: String::new(),
            match_case: false,
            include_ext: false,
            pattern: "{name}_{n}".to_string(),
            start: 1,
            digits,
            needs_focus: true,
        }
    }

    fn rule(&self) -> RenameRule {
        if self.use_template {
            RenameRule::Template {
                pattern: self.pattern.clone(),
                start: self.start,
                digits: self.digits,
            }
        } else {
            RenameRule::Replace {
                find: self.find.clone(),
                replace: self.replace.clone(),
                match_case: self.match_case,
                include_ext: self.include_ext,
            }
        }
    }

    fn show_rule(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let mut changed = false;
            changed |= ui
                .selectable_value(&mut self.use_template, false, "文字の置換")
                .changed();
            changed |= ui
                .selectable_value(&mut self.use_template, true, "連番・ひな形")
                .changed();
            self.needs_focus |= changed;
        });
        ui.add_space(6.0);
        let first_input = if self.use_template {
            let resp = ui
                .horizontal(|ui| {
                    ui.label("ひな形");
                    ui.add(egui::TextEdit::singleline(&mut self.pattern).desired_width(280.0))
                })
                .inner;
            ui.weak("{name} = 元の名前、{n} = 連番。拡張子はそのまま残ります。");
            ui.horizontal(|ui| {
                ui.label("開始番号");
                ui.add(egui::DragValue::new(&mut self.start));
                ui.label("桁数");
                ui.add(egui::DragValue::new(&mut self.digits).range(1..=8));
            });
            resp
        } else {
            let resp = ui
                .horizontal(|ui| {
                    ui.label("検索する文字");
                    ui.add(egui::TextEdit::singleline(&mut self.find).desired_width(240.0))
                })
                .inner;
            ui.horizontal(|ui| {
                ui.label("置換後の文字");
                ui.add(
                    egui::TextEdit::singleline(&mut self.replace)
                        .desired_width(240.0)
                        .hint_text("空なら削除"),
                );
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.match_case, "大文字と小文字を区別");
                ui.checkbox(&mut self.include_ext, "拡張子も対象");
            });
            resp
        };
        if std::mem::take(&mut self.needs_focus) {
            first_input.request_focus();
        }
    }
}

pub fn show_batch_rename(app: &mut FilerApp, ctx: &egui::Context) {
    let Some(dialog) = app.batch_rename.as_mut() else {
        return;
    };
    let mut close = false;
    let mut run: Option<Vec<(PathBuf, PathBuf)>> = None;

    egui::Window::new(format!("✏ {} 件の名前を一括変更", dialog.items.len()))
        .collapsible(false)
        .resizable(true)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .default_width(620.0)
        .show(ctx, |ui| {
            dialog.show_rule(ui);
            ui.separator();

            let planned = plan(
                &dialog.items,
                &dialog.rule(),
                dialog.siblings.iter().map(PathBuf::as_path),
            );
            let changed = planned.iter().filter(|p| p.is_changed()).count();
            let errors = planned.iter().filter(|p| p.error.is_some()).count();

            egui::ScrollArea::vertical()
                .max_height(280.0)
                .auto_shrink([false, true])
                .show_rows(ui, 18.0, planned.len(), |ui, rows| {
                    for p in &planned[rows] {
                        ui.horizontal(|ui| {
                            ui.set_height(18.0);
                            let half = (ui.available_width() / 2.0 - 16.0).max(80.0);
                            ui.allocate_ui_with_layout(
                                egui::vec2(half, 18.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.set_min_width(half);
                                    let old = egui::RichText::new(&p.old_name).weak();
                                    ui.add(egui::Label::new(old).truncate());
                                },
                            );
                            ui.label("→");
                            let (text, color) = match &p.error {
                                Some(e) => {
                                    (format!("{}  ⚠ {}", p.new_name, e), egui::Color32::LIGHT_RED)
                                }
                                None if p.is_changed() => {
                                    (p.new_name.clone(), egui::Color32::LIGHT_GREEN)
                                }
                                None => (p.new_name.clone(), egui::Color32::GRAY),
                            };
                            ui.add(
                                egui::Label::new(egui::RichText::new(text).color(color)).truncate(),
                            );
                        });
                    }
                });

            ui.separator();
            ui.horizontal(|ui| {
                let can_run = changed > 0 && errors == 0;
                let button = egui::Button::new(format!("{} 件を変更", changed));
                let enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.add_enabled(can_run, button).clicked() || (can_run && enter)) && !close {
                    run = Some(
                        planned
                            .iter()
                            .filter(|p| p.is_changed())
                            .map(|p| (p.from.clone(), p.from.with_file_name(&p.new_name)))
                            .collect(),
                    );
                }
                if ui.button("キャンセル").clicked()
                    || ctx.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    close = true;
                }
                if errors > 0 {
                    ui.colored_label(
                        egui::Color32::LIGHT_RED,
                        format!("{} 件に問題があるため実行できません", errors),
                    );
                }
            });
        });

    if let Some(pairs) = run {
        app.batch_rename = None;
        app.start_batch_rename(pairs);
    } else if close {
        app.batch_rename = None;
    }
}
