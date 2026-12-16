use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::lane::{Column, Lane, Section, Tab};
use crate::types::{
    AppSession, ColumnSession, FileTheme, LaneSession, QuickAccessConfig, QuickAccessItem,
    TabSession,
};

pub const THEME_FILE: &str = "file_theme.json";
pub const QUICK_ACCESS_FILE: &str = "quick_access.json";
pub const SESSION_FILE: &str = "session.json";

pub fn load_or_create_theme(path: &Path) -> FileTheme {
    match std::fs::read_to_string(path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
        Err(_) => {
            let t = FileTheme::default();
            if let Ok(j) = serde_json::to_string_pretty(&t) {
                let _ = std::fs::write(path, j);
            }
            t
        }
    }
}

pub fn load_or_create_quick_access(path: &Path) -> QuickAccessConfig {
    match std::fs::read_to_string(path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
        Err(_) => {
            let q = QuickAccessConfig::default();
            if let Ok(j) = serde_json::to_string_pretty(&q) {
                let _ = std::fs::write(path, j);
            }
            q
        }
    }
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

pub fn collect_drives() -> Vec<PathBuf> {
    let mut drives = Vec::new();
    for letter in b'A'..=b'Z' {
        let p = PathBuf::from(format!("{}:\\", letter as char));
        if p.exists() {
            drives.push(p);
        }
    }
    drives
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
) -> Option<(Vec<Tab>, usize, usize, Vec<PathBuf>, bool)> {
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
) -> (Vec<Tab>, usize, usize, Vec<PathBuf>, bool) {
    if let Ok(content) = std::fs::read_to_string(session_path) {
        if let Ok(session) = serde_json::from_str::<AppSession>(&content) {
            if let Some(restored) = restore_tabs_from_session(session) {
                return restored;
            }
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
    if let Ok(j) = serde_json::to_string_pretty(&session) {
        let _ = std::fs::write(path, j);
    }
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
}
