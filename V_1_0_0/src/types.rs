use std::path::PathBuf;
use std::collections::HashMap;
use serde::{Serialize, Deserialize};

#[derive(Clone)]
pub struct DirEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct FileTheme {
    pub extension_colors: HashMap<String, String>,
}

impl Default for FileTheme {
    fn default() -> Self {
        let mut extension_colors = HashMap::new();
        extension_colors.insert("rs".to_string(), "#de6733".to_string());
        extension_colors.insert("toml".to_string(), "#9c4221".to_string());
        extension_colors.insert("py".to_string(), "#3572A5".to_string());
        extension_colors.insert("js".to_string(), "#f1e05a".to_string());
        extension_colors.insert("ts".to_string(), "#2b7489".to_string());
        extension_colors.insert("html".to_string(), "#e34c26".to_string());
        extension_colors.insert("css".to_string(), "#563d7c".to_string());
        extension_colors.insert("json".to_string(), "#29b6f6".to_string());
        extension_colors.insert("md".to_string(), "#083fa1".to_string());
        FileTheme { extension_colors }
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct QuickAccessItem {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct QuickAccessConfig {
    pub favorites: Vec<QuickAccessItem>,
}

impl QuickAccessConfig {
    pub fn save(&self) {
        if let Ok(j) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write("quick_access.json", j);
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
pub enum SortMode { Name, Extension, Date }

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
pub enum FilterMode { All, FoldersOnly, FilesOnly }

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
pub enum ViewMode { Compact, Detailed }

#[derive(Serialize, Deserialize, Clone)]
pub struct ColumnSession {
    pub section_paths: Vec<PathBuf>,
    pub width: f32,
    pub is_manual_width: bool,
    pub sort_mode: SortMode,
    pub sort_desc: bool,
    pub filter_mode: FilterMode,
    pub view_mode: ViewMode,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct LaneSession {
    pub path_input: String,
    pub columns: Vec<ColumnSession>,
    pub height: f32,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct TabSession {
    pub name: String,
    pub lanes: Vec<LaneSession>,
    pub scroll_offset: f32,
    pub last_active_lane_idx: usize,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct AppSession {
    pub tabs: Vec<TabSession>,
    pub active_tab_idx: usize,
}

#[derive(Clone, Copy, PartialEq)]
pub enum ClipboardAction { Copy, Move }

pub struct Clipboard {
    pub paths: Vec<PathBuf>,
    pub action: ClipboardAction,
}

pub enum AppMessage {
    DirectoryLoaded {
        lane_id: usize,
        path: PathBuf,
        entries: Vec<DirEntry>,
    },
    FileOperationFinished, // 操作完了通知
}
