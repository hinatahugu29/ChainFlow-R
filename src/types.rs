use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::file_ops::{DiskSpace, PlannedTransfer, SpaceShortage};
use crate::folder_size::FolderSize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: String,
    pub modified_ts: i64,
    /// `.lnk` ショートカットが実在フォルダを指す場合の解決先パス
    pub resolved_dir_target: Option<PathBuf>,
}

/// 次フレームで適用する選択変更: (タブ, レーン, カラム, 対象パス群, 複数選択フラグ, 末尾フラグ)
pub type PendingSelection = (usize, usize, usize, Vec<PathBuf>, bool, bool);

/// ディレクトリ一覧。キャッシュと各ペインで複製せずに共有する
pub type EntryList = std::sync::Arc<Vec<DirEntry>>;

impl DirEntry {
    pub fn is_dir_like(&self) -> bool {
        self.is_dir || self.resolved_dir_target.is_some()
    }

    pub fn browse_path(&self) -> &std::path::Path {
        self.resolved_dir_target.as_deref().unwrap_or(&self.path)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FileTheme {
    pub extension_colors: HashMap<String, String>,
}

impl Default for FileTheme {
    fn default() -> Self {
        let pairs: &[(&[&str], &str)] = &[
            // PDF
            (&["pdf"], "#EE6B6E"),
            // Excel（マクロ付きも含めて統一）
            (&["xlsx", "xlsm", "xls", "xlsb", "ods"], "#63C784"),
            // 表データ
            (&["csv", "tsv"], "#5FD3B3"),
            // Word・文書
            (&["docx", "doc", "rtf", "odt"], "#6FA8F5"),
            // PowerPoint
            (&["pptx", "ppt", "odp"], "#F09B65"),
            // Markdown / テキスト・ログ
            (&["md"], "#6BD8E6"),
            (&["txt", "log"], "#A8B0BC"),
            // 画像（完成品 / 編集元・作図）
            (
                &[
                    "png", "jpg", "jpeg", "gif", "webp", "bmp", "heic", "avif", "ico", "svg",
                ],
                "#D98DF2",
            ),
            (&["xcf", "psd", "ai", "drawio"], "#B197F5"),
            // Web・URL
            (&["html", "htm", "url"], "#E68A6E"),
            (&["css", "scss"], "#7AB8F5"),
            // 設定・構造化データ / DB
            (
                &["json", "yaml", "yml", "toml", "xml", "ini", "cfg"],
                "#E5C585",
            ),
            (&["db", "sqlite", "sql"], "#56B8B2"),
            // 自動化スクリプト
            (&["ahk", "bat", "cmd", "ps1", "vbs", "sh"], "#EED070"),
            // プログラミング言語
            (&["py"], "#76B5EC"),
            (&["rs"], "#E28E64"),
            (&["js"], "#E8D474"),
            (&["ts"], "#68B2DF"),
            (&["c", "cpp", "h", "hpp"], "#8CB0DB"),
            // アーカイブ
            (&["zip", "7z", "rar", "tar", "gz", "bz2", "xz"], "#C9AE7A"),
            // 実行・インストーラ / ショートカット / システム・バイナリ
            (&["exe", "msi"], "#E06582"),
            (&["lnk"], "#8AD4F5"),
            (&["dll", "sys", "bin", "dat", "pdb", "lock"], "#737C8C"),
            // 動画 / 音声
            (&["mp4", "mov", "mkv", "avi", "webm"], "#EE8AA6"),
            (&["mp3", "wav", "flac", "m4a", "ogg"], "#7CE0B8"),
        ];

        let mut extension_colors = HashMap::new();
        for (exts, color) in pairs {
            for ext in *exts {
                extension_colors.insert((*ext).to_string(), (*color).to_string());
            }
        }
        FileTheme { extension_colors }
    }
}

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq, Eq)]
pub struct QuickAccessItem {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct QuickAccessConfig {
    pub favorites: Vec<QuickAccessItem>,
}

impl QuickAccessConfig {
    pub fn save(&self) {
        let path = crate::session::config_path(crate::session::QUICK_ACCESS_FILE);
        crate::session::save_json_file(&path, self);
    }

    pub fn is_favorite(&self, path: &std::path::Path) -> bool {
        self.favorites.iter().any(|f| f.path.as_path() == path)
    }

    /// お気に入りに追加または解除する。追加時は `true`、解除時は `false` を返す。
    pub fn toggle_favorite(&mut self, path: PathBuf) -> bool {
        if let Some(pos) = self.favorites.iter().position(|f| f.path == path) {
            self.favorites.remove(pos);
            false
        } else {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            self.favorites.push(QuickAccessItem { name, path });
            true
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortMode {
    Name,
    Extension,
    Date,
    Size,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum FilterMode {
    All,
    FoldersOnly,
    FilesOnly,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    Compact,
    Detailed,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ColumnSession {
    pub section_paths: Vec<PathBuf>,
    pub width: f32,
    pub is_manual_width: bool,
    pub sort_mode: SortMode,
    pub sort_desc: bool,
    pub filter_mode: FilterMode,
    pub view_mode: ViewMode,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LaneSession {
    pub path_input: String,
    pub columns: Vec<ColumnSession>,
    pub height: f32,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TabSession {
    pub name: String,
    pub lanes: Vec<LaneSession>,
    pub scroll_offset: f32,
    pub last_active_lane_idx: usize,
    #[serde(default)]
    pub bucket: Vec<PathBuf>,
}

fn default_show_preview() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AppSession {
    pub tabs: Vec<TabSession>,
    pub active_tab_idx: usize,
    #[serde(default)]
    pub recent_paths: Vec<PathBuf>,
    #[serde(default = "default_show_preview")]
    pub show_preview: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClipboardAction {
    Copy,
    Move,
}

#[derive(Clone, Debug)]
pub struct Clipboard {
    pub paths: Vec<PathBuf>,
    pub action: ClipboardAction,
}

#[derive(PartialEq, Eq, Clone, Debug)]
pub enum PaletteMode {
    Command,
    InputFileName { is_dir: bool, parent_path: PathBuf },
    Search,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConflictResolution {
    Overwrite,
    OverwriteIfNewer,
    Skip,
    Rename,
    CancelAll,
}

#[derive(Clone, Debug)]
pub struct FileMetaSummary {
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: String,
    pub modified_ts: i64,
}

#[derive(Clone, Debug)]
pub struct ConflictPrompt {
    pub src: FileMetaSummary,
    pub dst: FileMetaSummary,
    /// 「別名で保存」選択時に使う事前計算済みパス（UI スレッドで I/O しないため）
    pub rename_target: PathBuf,
    pub apply_to_all: bool,
}

#[derive(Clone, Debug)]
pub enum PreparedTransferItem {
    Ready {
        src: PathBuf,
        target: PathBuf,
    },
    Conflict {
        src: FileMetaSummary,
        dst: FileMetaSummary,
        rename_target: PathBuf,
    },
}

#[derive(Clone, Debug)]
pub struct PendingTransfer {
    /// 転送要求の識別番号（`start_transfer` が返す値）
    pub request_id: u64,
    pub remaining: std::collections::VecDeque<PreparedTransferItem>,
    pub dest_dir: PathBuf,
    pub action: ClipboardAction,
    pub apply_all: Option<ConflictResolution>,
    pub planned_pairs: Vec<(PathBuf, PathBuf)>,
    pub active_conflict: Option<ConflictPrompt>,
}

/// 空き容量不足の確認
#[derive(Clone, Debug)]
pub struct LowSpacePrompt {
    pub op_id: u64,
    pub plan: PlannedTransfer,
    pub shortage: SpaceShortage,
}

#[derive(Clone, Debug)]
pub struct PermanentDeletePrompt {
    pub paths: Vec<PathBuf>,
    pub is_network: bool,
}

#[derive(Clone, Debug)]
pub enum FileOpAction {
    Copy(Vec<PathBuf>),
    Cut(Vec<PathBuf>),
    Paste(PathBuf),
    Rename(PathBuf, String),
    DeleteToTrash(Vec<PathBuf>),
    DeletePermanently(Vec<PathBuf>),
    MoveTo(Vec<PathBuf>, PathBuf),
    CopyTo(Vec<PathBuf>, PathBuf),
    CreateEntry {
        is_dir: bool,
        target: PathBuf,
    },
    Open(PathBuf),
    OpenMany(Vec<PathBuf>),
    /// `(現在のパス, 新しいパス)` の組をまとめて変更する
    BatchRename(Vec<(PathBuf, PathBuf)>),
    /// 選択中のフォルダを含む合計サイズを数える
    MeasureSize(Vec<PathBuf>),
    Reveal(PathBuf),
    ConvertToPdf(Vec<PathBuf>),
    CompressToZip(Vec<PathBuf>),
    ExtractZip(Vec<PathBuf>),
}

use crate::undo::{UndoDirection, UndoRecord};

#[derive(Clone, Debug)]
pub struct ActiveFileOp {
    pub id: u64,
    pub label: String,
    pub completed: usize,
    pub total: usize,
    pub current_item: String,
    pub cancel_flag: Arc<AtomicBool>,
    /// 途中で止められる操作か（ゴミ箱への移動など、OS に任せる処理は止められない）
    pub cancellable: bool,
    pub started: std::time::Instant,
}

#[derive(Debug)]
pub enum AppMessage {
    DirectoryLoaded {
        lane_id: usize,
        path: PathBuf,
        entries: Vec<DirEntry>,
        /// 列挙に失敗した場合の理由（アクセス拒否・ネットワーク切断など）。空フォルダとは区別する
        error: Option<String>,
        /// 依頼した順の通し番号。並行して走った列挙の結果が前後して届いても、古い方で上書きしないために使う
        seq: u64,
    },
    /// 取り消し・やり直しの完了通知（`FileOperationFinished` の直後に送られる）
    UndoCompleted {
        direction: UndoDirection,
        /// 失敗した分だけの記録（もう一度試せるように履歴へ戻す）
        retry: Option<UndoRecord>,
        /// 今行ったことを逆向きに行う記録
        inverse: Option<UndoRecord>,
    },
    /// 空き容量が足りないため、転送を始めずに確認を求める
    TransferNeedsSpace {
        op_id: u64,
        plan: PlannedTransfer,
        shortage: SpaceShortage,
    },
    SizeMeasured {
        job_id: u64,
        size: FolderSize,
        done: bool,
    },
    DriveSpace {
        drive: PathBuf,
        space: Option<DiskSpace>,
    },
    /// 他のプロセス（search.exe）から「この場所を開いて」と頼まれた
    OpenRequested { path: PathBuf },
    LnkTargetsResolved {
        dir_path: PathBuf,
        resolved: Vec<(PathBuf, PathBuf)>,
        /// 解決を試みたが、フォルダを指していなかった（または解決できなかった）ショートカット。
        /// 前回の一覧から引き継いだ解決結果を取り消すために使う
        unresolved: Vec<PathBuf>,
        /// 元になった列挙の通し番号。1 件だけを個別に解決した時は `None`（常に反映する）
        seq: Option<u64>,
    },
    PathKindResolved {
        path: PathBuf,
        is_dir: bool,
        /// 依頼した時点の `path_kind_generation`
        generation: u64,
    },
    TransferPrepared {
        request_id: u64,
        items: Vec<PreparedTransferItem>,
        dest_dir: PathBuf,
        action: ClipboardAction,
    },
    FileOperationProgress {
        op_id: u64,
        completed: usize,
        total: usize,
        current_item: String,
    },
    FileOperationFinished {
        op_id: Option<u64>,
        affected_dirs: Vec<PathBuf>,
        removed_paths: Vec<PathBuf>,
        restored_paths: Vec<PathBuf>,
        errors: Vec<String>,
        undo_record: Option<UndoRecord>,
    },
}
