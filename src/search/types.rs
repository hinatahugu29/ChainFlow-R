use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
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
    SnapshotProgress {
        tab_id: usize,
        count: usize,
    },
    SnapshotFinished {
        tab_id: usize,
        entries: Vec<SearchEntry>,
    },
    SearchError {
        tab_id: usize,
        error: String,
    },
}

pub struct SearchTab {
    pub id: usize,
    pub title: String,
    pub root_path: PathBuf,
    pub query: String,
    /// キー入力ごとの絞り込みスレッドへ複製せずに渡せるよう Arc で共有する
    pub snapshot: Arc<Vec<Arc<SearchEntry>>>,
    pub filtered_results: Vec<Arc<SearchEntry>>,
    pub is_scanning: bool,
    pub scanned_count: usize,
    pub total_files_hint: Option<usize>,
    pub selected_indices: HashSet<usize>,
    pub last_selected: Option<usize>,
    pub last_error: Option<String>,
    /// 実行中のスキャンを止めるためのフラグ（タブを閉じた時・再スキャン時に立てる）
    pub cancel: Arc<AtomicBool>,
}

impl SearchTab {
    pub fn new(id: usize, root_path: PathBuf) -> Self {
        let title = root_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(root_path.to_str().unwrap_or("Search"))
            .to_string();

        Self {
            id,
            title,
            root_path,
            query: "*".to_string(),
            snapshot: Arc::new(Vec::new()),
            filtered_results: Vec::new(),
            is_scanning: true,
            scanned_count: 0,
            total_files_hint: None,
            selected_indices: HashSet::new(),
            last_selected: None,
            last_error: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}
