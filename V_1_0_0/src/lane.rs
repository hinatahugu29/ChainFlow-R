use std::collections::HashSet;
use std::path::PathBuf;
use crate::types::{DirEntry, SortMode, FilterMode, ViewMode};

pub struct Section {
    pub path: PathBuf,
    pub entries: Vec<DirEntry>,
    pub is_loading: bool,
}

pub struct Column {
    pub sections: Vec<Section>,
    pub width: f32,
    pub is_manual_width: bool,
    pub sort_mode: SortMode,
    pub sort_desc: bool,
    pub filter_mode: FilterMode,
    pub view_mode: ViewMode,
    pub last_selected_idx: Option<usize>,
}

impl Column {
    pub fn new(sections: Vec<Section>) -> Self {
        Self {
            sections,
            width: 250.0,
            is_manual_width: false,
            sort_mode: SortMode::Name,
            sort_desc: false,
            filter_mode: FilterMode::All,
            view_mode: ViewMode::Detailed,
            last_selected_idx: None,
        }
    }
}

pub struct Lane {
    pub id: usize,
    pub path_input: String,
    pub columns: Vec<Column>,
    pub selected_paths: Vec<HashSet<PathBuf>>,
    pub height: f32,
}

impl Lane {
    pub fn new(id: usize, path_input: PathBuf) -> Self {
        Self {
            id,
            path_input: path_input.to_string_lossy().to_string(),
            columns: Vec::new(),
            selected_paths: Vec::new(),
            height: 300.0,
        }
    }
}
