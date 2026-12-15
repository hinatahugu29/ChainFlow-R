use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct SearchEntry {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub mtime: i64,
    pub norm_name: String, // 検索用に正規化（小文字・NFKC）された名前
}

#[derive(Debug, Clone)]
pub enum SearchMessage {
    SnapshotProgress(usize),
    SnapshotFinished(Vec<SearchEntry>),
    SearchError(String),
}

pub struct SearchTab {
    pub title: String,
    pub root_path: PathBuf,
    pub query: String,
    pub snapshot: Vec<Arc<SearchEntry>>,
    pub filtered_results: Vec<Arc<SearchEntry>>,
    pub is_scanning: bool,
    pub scanned_count: usize,
    pub total_files_hint: Option<usize>,
    pub selected_indices: std::collections::HashSet<usize>,
    pub last_selected: Option<usize>,
}

impl SearchTab {
    pub fn new(root_path: PathBuf) -> Self {
        let title = root_path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(root_path.to_str().unwrap_or("Search"))
            .to_string();
            
        Self {
            title,
            root_path,
            query: "*".to_string(), // デフォルトでワイルドカード
            snapshot: Vec::new(),
            filtered_results: Vec::new(),
            is_scanning: true,
            scanned_count: 0,
            total_files_hint: None,
            selected_indices: std::collections::HashSet::new(),
            last_selected: None,
        }
    }
}
