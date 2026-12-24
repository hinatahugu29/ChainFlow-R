use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct SearchEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
    pub norm_name: String, // 検索用に正規化（小文字・NFKC）された名前
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KindFilter {
    #[default]
    All,
    Files,
    Folders,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Folder,
    Size,
    Date,
}

/// 検索語・種類・並び順（結果の一覧を決める条件一式）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchView {
    pub query: String,
    pub kind: KindFilter,
    /// `None` は見つかった順。`(キー, 降順か)`
    pub sort: Option<(SortKey, bool)>,
}

#[derive(Debug, Clone)]
/// `scan` はどの走査の結果か（再スキャンの前に始めた走査の結果を捨てるため）
pub enum SearchMessage {
    SnapshotProgress {
        tab_id: usize,
        scan: u64,
        count: usize,
    },
    SnapshotFinished {
        tab_id: usize,
        scan: u64,
        entries: Vec<SearchEntry>,
    },
    SearchError {
        tab_id: usize,
        scan: u64,
        error: String,
    },
}

pub struct SearchTab {
    pub id: usize,
    pub title: String,
    pub root_path: PathBuf,
    pub view: SearchView,
    /// 最後に依頼した絞り込みの番号（これより古い結果は捨てる）
    pub filter_gen: u64,
    /// キー入力ごとの絞り込みスレッドへ複製せずに渡せるよう Arc で共有する
    pub snapshot: Arc<Vec<Arc<SearchEntry>>>,
    pub filtered_results: Vec<Arc<SearchEntry>>,
    pub is_scanning: bool,
    /// 最後に始めた走査の番号
    pub scan_gen: u64,
    pub scanned_count: usize,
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
            view: SearchView {
                query: "*".to_string(),
                kind: KindFilter::default(),
                sort: None,
            },
            filter_gen: 0,
            snapshot: Arc::new(Vec::new()),
            filtered_results: Vec::new(),
            is_scanning: true,
            scan_gen: 0,
            scanned_count: 0,
            selected_indices: HashSet::new(),
            last_selected: None,
            last_error: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}
