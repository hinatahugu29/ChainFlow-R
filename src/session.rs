use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::lane::{Column, Lane, Section, Tab};
use crate::types::{
    AppSession, ColumnSession, FileTheme, LaneSession, QuickAccessConfig, QuickAccessItem,
    TabSession,
};

/// 復元結果: (タブ群, アクティブタブ, 次のレーン ID, 最近使ったパス, プレビュー表示)
pub type RestoredSession = (Vec<Tab>, usize, usize, Vec<PathBuf>, bool);

pub const THEME_FILE: &str = "file_theme.json";
pub const QUICK_ACCESS_FILE: &str = "quick_access.json";
pub const SESSION_FILE: &str = "session.json";

const APP_DIR_NAME: &str = "ChainFlow-R";

/// 設定ファイルの保存先を返す（起動時のカレントディレクトリに依存しない）。
/// 1. exe と同じフォルダに既にファイルがあれば、ポータブル運用としてそれを使う
/// 2. それ以外は `%APPDATA%\ChainFlow-R\` に保存する。
///    旧バージョンがカレントディレクトリに作ったファイルがあれば初回だけ移行コピーする。
pub fn config_path(file_name: &str) -> PathBuf {
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        let portable = exe_dir.join(file_name);
        if portable.is_file() {
            return portable;
        }
    }
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return PathBuf::from(file_name);
    };
    let dir = PathBuf::from(appdata).join(APP_DIR_NAME);
    let target = dir.join(file_name);
    if !target.exists() {
        let _ = std::fs::create_dir_all(&dir);
        let legacy = PathBuf::from(file_name);
        if legacy.is_file() {
            let _ = std::fs::copy(&legacy, &target);
        }
    }
    target
}

/// 設定フォルダ（`%APPDATA%\ChainFlow-R`、ポータブル運用時は exe のフォルダ）
pub fn config_dir() -> PathBuf {
    config_path(SESSION_FILE)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// 一時ファイルへ書いてから置き換えることで、書き込み中に落ちても元ファイルを壊さない
pub fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}

/// JSON を読み込む。ファイルが無ければ `None`。
/// 壊れていた場合は `*.broken` へ退避してから `None` を返す（既定値での上書き保存で手掛かりを失わないため）。
pub fn read_json_file<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let content = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str(&content) {
        Ok(v) => Some(v),
        Err(_) => {
            let mut backup = path.as_os_str().to_owned();
            backup.push(".broken");
            let _ = std::fs::rename(path, PathBuf::from(backup));
            None
        }
    }
}

pub fn save_json_file<T: serde::Serialize>(path: &Path, value: &T) {
    if let Ok(j) = serde_json::to_string_pretty(value) {
        let _ = write_atomic(path, &j);
    }
}

pub fn load_or_create_theme(path: &Path) -> FileTheme {
    read_json_file(path).unwrap_or_else(|| {
        let t = FileTheme::default();
        save_json_file(path, &t);
        t
    })
}

pub fn load_or_create_quick_access(path: &Path) -> QuickAccessConfig {
    read_json_file(path).unwrap_or_else(|| {
        let q = QuickAccessConfig::default();
        save_json_file(path, &q);
        q
    })
}

pub fn collect_standard_folders() -> Vec<QuickAccessItem> {
    let mut standard_folders = Vec::new();
    if let Ok(home) = std::env::var("USERPROFILE") {
        let home_path = PathBuf::from(home);
        for (name, sub) in [
            ("Desktop", "Desktop"),
            ("Downloads", "Downloads"),
            ("Documents", "Documents"),
            ("Music", "Music"),
            ("Videos", "Videos"),
        ] {
            let p = home_path.join(sub);
            if p.exists() {
                standard_folders.push(QuickAccessItem {
                    name: name.to_string(),
                    path: p,
                });
            }
        }
    }
    standard_folders
}

/// 存在するドライブ文字のビットマスク（bit0 = A:）。
/// `GetLogicalDrives` は I/O を伴わないので、切断されたネットワークドライブがあっても待たされない。
pub fn logical_drive_mask() -> u32 {
    #[cfg(windows)]
    {
        unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() }
    }
    #[cfg(not(windows))]
    {
        0
    }
}

pub fn drives_from_mask(mask: u32) -> Vec<PathBuf> {
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| PathBuf::from(format!("{}:\\", (b'A' + i) as char)))
        .collect()
}

pub fn collect_drives() -> Vec<PathBuf> {
    drives_from_mask(logical_drive_mask())
}

pub fn build_app_session(
    tabs: &[Tab],
    active_tab_idx: usize,
    recent_paths: &[PathBuf],
    show_preview: bool,
) -> AppSession {
    AppSession {
        active_tab_idx,
        recent_paths: recent_paths.to_vec(),
        show_preview,
        tabs: tabs
            .iter()
            .map(|t| TabSession {
                name: t.name.clone(),
                scroll_offset: t.scroll_offset,
                last_active_lane_idx: t.last_active_lane_idx,
                bucket: t.bucket.clone(),
                lanes: t
                    .lanes
                    .iter()
                    .map(|l| LaneSession {
                        path_input: l.root_path().to_string_lossy().to_string(),
                        height: l.height,
                        columns: l
                            .columns
                            .iter()
                            .map(|c| ColumnSession {
                                section_paths: c.sections.iter().map(|s| s.path.clone()).collect(),
                                width: c.width,
                                is_manual_width: c.is_manual_width,
                                sort_mode: c.sort_mode,
                                sort_desc: c.sort_desc,
                                filter_mode: c.filter_mode,
                                view_mode: c.view_mode,
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

pub fn restore_tabs_from_session(
    session: AppSession,
) -> Option<RestoredSession> {
    let tab_count = session.tabs.len();
    let recent_paths = session.recent_paths;
    let show_preview = session.show_preview;
    let mut next_lane_id = 0;
    let mut tabs = Vec::new();

    for ts in session.tabs {
        let mut lanes = Vec::new();
        for ls in ts.lanes {
            let mut lane = Lane::new(next_lane_id, PathBuf::from(&ls.path_input));
            next_lane_id += 1;
            lane.height = ls.height;
            for cs in ls.columns {
                let mut col = Column::new(cs.section_paths.into_iter().map(Section::new).collect());
                col.width = cs.width;
                col.is_manual_width = cs.is_manual_width;
                col.sort_mode = cs.sort_mode;
                col.sort_desc = cs.sort_desc;
                col.filter_mode = cs.filter_mode;
                col.view_mode = cs.view_mode;
                lane.columns.push(col);
                lane.selected_paths.push(HashSet::new());
            }
            if lane.columns.is_empty() {
                lane.columns
                    .push(Column::new(vec![Section::new(PathBuf::from(&ls.path_input))]));
                lane.selected_paths.push(HashSet::new());
            }
            lanes.push(lane);
        }
        if !lanes.is_empty() {
            let last_active = ts.last_active_lane_idx.min(lanes.len() - 1);
            tabs.push(Tab {
                name: ts.name,
                lanes,
                scroll_offset: ts.scroll_offset,
                content_height: 0.0,
                viewport_height: 0.0,
                last_active_lane_idx: last_active,
                bucket: ts.bucket,
            });
        }
    }

    if tabs.is_empty() {
        None
    } else {
        let active = session.active_tab_idx.min(tab_count.saturating_sub(1)).min(tabs.len() - 1);
        Some((tabs, active, next_lane_id, recent_paths, show_preview))
    }
}

pub fn load_tabs_or_default(
    session_path: &Path,
    default_root: PathBuf,
) -> RestoredSession {
    if let Some(session) = read_json_file::<AppSession>(session_path) {
        if let Some(restored) = restore_tabs_from_session(session) {
            return restored;
        }
    }

    let mut next_lane_id = 0;
    let tabs = vec![Tab::new("Home".to_string(), default_root, &mut next_lane_id)];
    (tabs, 0, next_lane_id, Vec::new(), true)
}

pub fn save_session_file(
    tabs: &[Tab],
    active_tab_idx: usize,
    recent_paths: &[PathBuf],
    show_preview: bool,
    path: &Path,
) {
    let session = build_app_session(tabs, active_tab_idx, recent_paths, show_preview);
    save_json_file(path, &session);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_roundtrip_preserves_tabs_and_lanes() {
        let mut next_id = 0;
        let mut tab = Tab::new("Work".to_string(), PathBuf::from("C:\\Work"), &mut next_id);
        tab.toggle_bucket(PathBuf::from("C:\\Work\\item.txt"));
        let recent = vec![PathBuf::from("C:\\Recent")];
        let session = build_app_session(&[tab], 0, &recent, false);
        let json = serde_json::to_string(&session).expect("serialize");
        let parsed: AppSession = serde_json::from_str(&json).expect("deserialize");

        let (restored_tabs, active, restored_next_id, restored_recent, restored_preview) =
            restore_tabs_from_session(parsed).expect("restore");
        assert_eq!(restored_tabs.len(), 1);
        assert_eq!(active, 0);
        assert_eq!(restored_next_id, 1);
        assert_eq!(restored_tabs[0].name, "Work");
        assert_eq!(restored_tabs[0].lanes[0].path_input, "C:\\Work");
        assert_eq!(restored_tabs[0].lanes[0].columns.len(), 1);
        assert_eq!(restored_tabs[0].bucket, vec![PathBuf::from("C:\\Work\\item.txt")]);
        assert_eq!(restored_recent, recent);
        assert!(!restored_preview);
    }

    #[test]
    fn write_atomic_and_broken_file_backup() {
        let dir = std::env::temp_dir().join(format!("chainflow_r_cfg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("session.json");

        write_atomic(&path, "{\"a\":1}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"a\":1}");
        assert!(!dir.join("session.json.tmp").exists());

        // 壊れた JSON は *.broken へ退避され、None が返る
        std::fs::write(&path, "{ broken").unwrap();
        let parsed: Option<serde_json::Value> = read_json_file(&path);
        assert!(parsed.is_none());
        assert!(!path.exists());
        assert!(dir.join("session.json.broken").exists());

        // 存在しない場合も None
        assert!(read_json_file::<serde_json::Value>(&dir.join("none.json")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
