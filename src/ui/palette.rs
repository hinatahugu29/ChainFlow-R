use eframe::egui;
use std::path::{Path, PathBuf};

use crate::app::FilerApp;
use crate::shortcuts::FrameActions;
use crate::tools;
use crate::types::{FileOpAction, PaletteMode};
use crate::undo::UndoDirection;

/// What the palette asks for once the window has been drawn.
#[derive(Default)]
struct PaletteOutcome {
    close: bool,
    op: Option<FileOpAction>,
}

pub fn show_palette(app: &mut FilerApp, ctx: &egui::Context, actions: &mut FrameActions) {
    if !app.palette_open {
        return;
    }

    let mut out = PaletteOutcome::default();

    egui::Window::new("Palette")
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 100.0))
        .default_width(500.0)
        .show(ctx, |ui| {
            ui.vertical(|ui| {
                let edit_resp = ui.add(
                    egui::TextEdit::singleline(&mut app.palette_input)
                        .hint_text("コマンドを入力...")
                        .desired_width(ui.available_width()),
                );
                edit_resp.request_focus();
                ui.separator();

                match app.palette_mode.clone() {
                    PaletteMode::Command => show_commands(ui, app, &mut out),
                    PaletteMode::Search => show_search(ui, app, actions, &mut out),
                    PaletteMode::InputFileName {
                        is_dir,
                        parent_path,
                    } => show_file_name_input(ui, app, is_dir, &parent_path, &mut out),
                }
            });
        });

    if out.close {
        app.palette_open = false;
    }
    if let Some(op) = out.op {
        actions.deferred_file_op = Some(op);
    }
}

/// Moves the highlighted row with the arrow keys, wrapping at both ends.
fn move_selection(ui: &egui::Ui, selected: &mut usize, len: usize) {
    if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
        *selected = (*selected + 1) % len.max(1);
    }
    if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
        *selected = if *selected == 0 {
            len.saturating_sub(1)
        } else {
            *selected - 1
        };
    }
    if *selected >= len && len > 0 {
        *selected = 0;
    }
}

/// A row was clicked, or it is highlighted and Enter was pressed.
fn row_activated(ui: &egui::Ui, resp: &egui::Response, is_selected: bool) -> bool {
    resp.clicked() || (is_selected && ui.input(|i| i.key_pressed(egui::Key::Enter)))
}

/// (label, command id) for every built-in command and external tool.
fn command_list(app: &FilerApp) -> Vec<(String, String)> {
    let mut commands: Vec<(String, String)> = [
        ("🔍 ChainFlow Search を開く", "launch_search"),
        ("💻 ターミナルで開く", "launch_terminal"),
        ("👁 プレビューペイン切替 (Alt+P)", "toggle_preview"),
        ("📄 新規ファイル作成", "create_file"),
        ("📁 新規フォルダ作成", "create_folder"),
        ("✏ 名前変更 (F2)", "rename"),
        ("🗑 ゴミ箱へ移動 (Del)", "delete"),
        ("↩ 取り消し (Ctrl+Z)", "undo"),
        ("↪ やり直し (Ctrl+Y)", "redo"),
        ("📏 選択した項目のサイズを計算", "measure_size"),
        ("📋 コピー (Ctrl+C)", "copy"),
        ("✂ 切り取り (Ctrl+X)", "cut"),
        ("⚙ 設定フォルダを開く", "open_config_dir"),
        (
            "🔄 外部ツール定義 (tools.json) を再読み込み",
            "reload_tools",
        ),
    ]
    .into_iter()
    .map(|(name, id)| (name.to_string(), id.to_string()))
    .collect();
    for (idx, tool) in app.external_tools.iter().enumerate() {
        commands.push((format!("🛠 {}", tool.name), format!("ext_tool:{}", idx)));
    }
    commands
}

fn show_commands(ui: &mut egui::Ui, app: &mut FilerApp, out: &mut PaletteOutcome) {
    let query_lower = app.palette_input.to_lowercase();
    let filtered: Vec<_> = command_list(app)
        .into_iter()
        .filter(|(n, _)| n.to_lowercase().contains(&query_lower))
        .collect();

    move_selection(ui, &mut app.palette_selected_idx, filtered.len());

    for (i, (name, id)) in filtered.iter().enumerate() {
        let is_selected = i == app.palette_selected_idx;
        let resp = ui.selectable_label(is_selected, name);
        if row_activated(ui, &resp, is_selected) {
            run_command(app, id, out);
        }
    }

    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        out.close = true;
    }
}

/// The column the palette was opened from, else the hovered one, else the active one.
fn target_column(app: &FilerApp) -> Option<(usize, usize)> {
    app.palette_target_col
        .or_else(|| app.hovered_lane_idx.zip(app.hovered_col_idx))
        .or_else(|| app.active_lane_idx.zip(app.active_col_idx))
}

/// The folder a command acts on and the selection in that column.
fn command_target(app: &FilerApp) -> (PathBuf, Vec<PathBuf>) {
    let tab = app.tabs.get(app.active_tab_idx);
    let target_col = target_column(app);

    let current_path = target_col
        .and_then(|(l_idx, c_idx)| {
            tab?.lanes
                .get(l_idx)?
                .columns
                .get(c_idx)?
                .sections
                .first()
                .map(|s| s.path.clone())
        })
        .or_else(|| tab?.lanes.last().map(|l| PathBuf::from(&l.path_input)))
        .unwrap_or_default();

    let selected_paths: Vec<PathBuf> = target_col
        .and_then(|(l_idx, c_idx)| {
            tab?.lanes
                .get(l_idx)?
                .selected_paths
                .get(c_idx)
                .map(|s| s.iter().cloned().collect())
        })
        .unwrap_or_default();

    (current_path, selected_paths)
}

fn run_command(app: &mut FilerApp, id: &str, out: &mut PaletteOutcome) {
    let (current_path, selected_paths) = command_target(app);

    match id {
        "launch_search" => {
            if let Err(e) = tools::launch_search_tool(&current_path) {
                app.last_errors = vec![e];
            }
            out.close = true;
        }
        "launch_terminal" => {
            if let Err(e) = tools::launch_terminal(&current_path) {
                app.last_errors = vec![e];
            }
            out.close = true;
        }
        "reload_tools" => {
            app.external_tools =
                tools::load_external_tools(&crate::session::config_path(tools::TOOLS_FILE));
            out.close = true;
        }
        "open_config_dir" => {
            let dir = crate::session::config_dir();
            let _ = std::fs::create_dir_all(&dir);
            if let Err(e) = open::that(&dir) {
                app.last_errors = vec![format!(
                    "設定フォルダを開けませんでした ({}): {}",
                    dir.display(),
                    e
                )];
            }
            out.close = true;
        }
        "toggle_preview" => {
            app.toggle_preview();
            out.close = true;
        }
        "create_file" | "create_folder" => {
            app.palette_mode = PaletteMode::InputFileName {
                is_dir: id == "create_folder",
                parent_path: current_path,
            };
            app.palette_input.clear();
        }
        "rename" => {
            if let Some((l_idx, c_idx)) = target_column(app) {
                app.begin_rename(l_idx, c_idx);
            }
            out.close = true;
        }
        "undo" | "redo" => {
            app.trigger_undo(if id == "undo" {
                UndoDirection::Undo
            } else {
                UndoDirection::Redo
            });
            out.close = true;
        }
        "delete" | "copy" | "cut" | "measure_size" => {
            if !selected_paths.is_empty() {
                out.op = Some(match id {
                    "delete" => FileOpAction::DeleteToTrash(selected_paths),
                    "copy" => FileOpAction::Copy(selected_paths),
                    "measure_size" => FileOpAction::MeasureSize(selected_paths),
                    _ => FileOpAction::Cut(selected_paths),
                });
            }
            out.close = true;
        }
        other if other.starts_with("ext_tool:") => {
            if let Ok(idx) = other["ext_tool:".len()..].parse::<usize>() {
                if let Some(tool) = app.external_tools.get(idx) {
                    if let Err(e) = tools::launch_external_tool(tool, &current_path) {
                        app.last_errors = vec![e];
                    }
                }
            }
            out.close = true;
        }
        _ => {}
    }
}

/// Jump to any entry shown in the current tab's lanes.
fn show_search(
    ui: &mut egui::Ui,
    app: &mut FilerApp,
    actions: &mut FrameActions,
    out: &mut PaletteOutcome,
) {
    let query = app.palette_input.to_lowercase();
    let filtered: Vec<_> = app
        .tabs
        .get(app.active_tab_idx)
        .into_iter()
        .flat_map(|tab| &tab.lanes)
        .flat_map(|lane| &lane.columns)
        .flat_map(|col| &col.sections)
        .flat_map(|sec| sec.entries.iter())
        .filter(|e| e.name.to_lowercase().contains(&query))
        .cloned()
        .collect();

    move_selection(ui, &mut app.palette_selected_idx, filtered.len());

    egui::ScrollArea::vertical()
        .max_height(300.0)
        .show(ui, |ui| {
            for (i, entry) in filtered.iter().enumerate() {
                let is_selected = i == app.palette_selected_idx;
                let resp = ui.selectable_label(is_selected, &entry.name);
                if !row_activated(ui, &resp, is_selected) {
                    continue;
                }
                if entry.is_dir {
                    let target_lane = app
                        .tabs
                        .get(app.active_tab_idx)
                        .map(|t| t.last_active_lane_idx)
                        .unwrap_or(0);
                    app.next_path_change = Some((target_lane, entry.path.clone()));
                } else {
                    actions.deferred_file_op = Some(FileOpAction::Open(entry.path.clone()));
                }
                out.close = true;
            }
        });

    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        out.close = true;
    }
}

/// Name prompt for "新規ファイル作成" / "新規フォルダ作成".
fn show_file_name_input(
    ui: &mut egui::Ui,
    app: &mut FilerApp,
    is_dir: bool,
    parent_path: &Path,
    out: &mut PaletteOutcome,
) {
    ui.label(if is_dir {
        "新しいフォルダ名を入力:"
    } else {
        "新しいファイル名を入力:"
    });
    if ui.input(|i| i.key_pressed(egui::Key::Enter)) && !app.palette_input.trim().is_empty() {
        let target = parent_path.join(app.palette_input.trim());
        out.op = Some(FileOpAction::CreateEntry { is_dir, target });
        out.close = true;
    }
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.palette_mode = PaletteMode::Command;
        app.palette_input.clear();
    }
}
