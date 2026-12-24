use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;

use crate::types::{DirEntry, EntryList, FilterMode, SortMode, ViewMode};

/// カラム内絞り込み用マッチング（大文字小文字無視・NFKC正規化・スペース区切り AND）
pub fn matches_filter_query(name: &str, query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    let norm_name: String = name.nfkc().collect::<String>().to_lowercase();
    trimmed.split_whitespace().all(|term| {
        let norm_term: String = term.nfkc().collect::<String>().to_lowercase();
        norm_name.contains(&norm_term)
    })
}

/// 全角英数記号（U+FF01〜U+FF5E）を半角へ寄せる（`資料１０` と `資料10` を同じ並びにするため）
fn fold_width(c: char) -> char {
    match c as u32 {
        0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        0x3000 => ' ',
        _ => c,
    }
}

/// 大文字・小文字・全角／半角を区別しない自然順比較（例: `file2` < `file10`、`資料２` < `資料１０`）
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().map(fold_width).peekable();
    let mut bi = b.chars().map(fold_width).peekable();

    loop {
        match (ai.peek(), bi.peek()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&ac), Some(&bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let mut a_num = String::new();
                while let Some(&c) = ai.peek() {
                    if c.is_ascii_digit() {
                        a_num.push(c);
                        ai.next();
                    } else {
                        break;
                    }
                }
                let mut b_num = String::new();
                while let Some(&c) = bi.peek() {
                    if c.is_ascii_digit() {
                        b_num.push(c);
                        bi.next();
                    } else {
                        break;
                    }
                }

                let a_trim = a_num.trim_start_matches('0');
                let b_trim = b_num.trim_start_matches('0');
                let num_ord = a_trim
                    .len()
                    .cmp(&b_trim.len())
                    .then_with(|| a_trim.cmp(b_trim))
                    .then_with(|| a_num.len().cmp(&b_num.len()));
                if num_ord != Ordering::Equal {
                    return num_ord;
                }
            }
            (Some(_), Some(_)) => {
                let ac = ai.next().unwrap();
                let bc = bi.next().unwrap();
                let ord = ac.to_lowercase().cmp(bc.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// `.lnk` の解決結果を一覧へ反映する（変化が無ければ一覧を複製しない）。変化したら true
pub fn apply_lnk_resolution(
    entries: &mut EntryList,
    resolved: &[(PathBuf, PathBuf)],
    unresolved: &[PathBuf],
) -> bool {
    let wanted = |e: &DirEntry| -> Option<Option<PathBuf>> {
        if let Some((_, target)) = resolved.iter().find(|(p, _)| p == &e.path) {
            return Some(Some(target.clone()));
        }
        unresolved.contains(&e.path).then_some(None)
    };
    if !entries
        .iter()
        .any(|e| wanted(e).is_some_and(|w| w != e.resolved_dir_target))
    {
        return false;
    }
    for e in Arc::make_mut(entries).iter_mut() {
        if let Some(w) = wanted(e) {
            e.resolved_dir_target = w;
        }
    }
    true
}

pub struct Section {
    pub path: PathBuf,
    /// ディレクトリキャッシュと共有する一覧（複製せずに参照カウントで共有する）
    pub entries: EntryList,
    pub is_loading: bool,
    /// 直近の列挙に失敗した理由（アクセス拒否・ネットワーク切断など）
    pub load_error: Option<String>,
    cached_indices: Vec<usize>,
    cache_key: Option<(SortMode, bool, FilterMode, String)>,
    entries_dirty: bool,
}

impl Section {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            entries: EntryList::default(),
            is_loading: true,
            load_error: None,
            cached_indices: Vec::new(),
            cache_key: None,
            entries_dirty: true,
        }
    }

    pub fn set_entries(&mut self, entries: impl Into<EntryList>) {
        self.entries = entries.into();
        self.is_loading = false;
        self.load_error = None;
        self.entries_dirty = true;
    }

    /// 列挙失敗を記録する（表示中の一覧は残し、空フォルダと区別できるようにする）
    pub fn set_load_error(&mut self, error: String) {
        self.is_loading = false;
        self.load_error = Some(error);
    }

    /// 後追い非同期で解決された `.lnk` ターゲットを反映する。
    /// `unresolved` はフォルダを指していなかったショートカットで、引き継いだ解決結果を取り消す
    pub fn apply_resolved_lnk_targets(
        &mut self,
        resolved: &[(PathBuf, PathBuf)],
        unresolved: &[PathBuf],
    ) {
        if apply_lnk_resolution(&mut self.entries, resolved, unresolved) {
            self.entries_dirty = true;
        }
    }

    /// 移動・削除されたパスを即座に一覧から伏せる（SMB等でのゴースト対策）
    pub fn remove_paths(&mut self, removed: &HashSet<PathBuf>) {
        if self.entries.iter().any(|e| removed.contains(&e.path)) {
            Arc::make_mut(&mut self.entries).retain(|e| !removed.contains(&e.path));
            self.entries_dirty = true;
        }
    }

    pub fn clear_for_reload(&mut self, new_path: Option<PathBuf>) {
        if let Some(p) = new_path {
            self.path = p;
        }
        self.entries = EntryList::default();
        self.cached_indices.clear();
        self.is_loading = true;
        self.entries_dirty = true;
    }

    /// フィルタ・ソート条件またはエントリが変化した場合のみキャッシュを再構築し、
    /// 表示順のインデックススライスを返す。
    pub fn display_indices(
        &mut self,
        sort_mode: SortMode,
        sort_desc: bool,
        filter_mode: FilterMode,
        filter_query: &str,
    ) -> &[usize] {
        let trimmed_query = filter_query.trim();
        let cache_hit = !self.entries_dirty
            && self.cache_key.as_ref().is_some_and(|(sm, sd, fm, q)| {
                *sm == sort_mode
                    && *sd == sort_desc
                    && *fm == filter_mode
                    && q.as_str() == trimmed_query
            });
        if cache_hit {
            return &self.cached_indices;
        }

        let mut indices: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                let kind_ok = match filter_mode {
                    FilterMode::All => true,
                    FilterMode::FoldersOnly => e.is_dir_like(),
                    FilterMode::FilesOnly => !e.is_dir_like(),
                };
                kind_ok && matches_filter_query(&e.name, trimmed_query)
            })
            .map(|(i, _)| i)
            .collect();

        let entries = &self.entries;
        indices.sort_by(|&ai, &bi| {
            let a = &entries[ai];
            let b = &entries[bi];
            if a.is_dir_like() != b.is_dir_like() {
                return if a.is_dir_like() {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            let res = match sort_mode {
                SortMode::Name => natural_cmp(&a.name, &b.name),
                SortMode::Extension => {
                    let a_ext = a.path.extension().and_then(|e| e.to_str()).unwrap_or("");
                    let b_ext = b.path.extension().and_then(|e| e.to_str()).unwrap_or("");
                    natural_cmp(a_ext, b_ext).then_with(|| natural_cmp(&a.name, &b.name))
                }
                SortMode::Size => a
                    .size
                    .cmp(&b.size)
                    .then_with(|| natural_cmp(&a.name, &b.name)),
                SortMode::Date => a
                    .modified_ts
                    .cmp(&b.modified_ts)
                    .then_with(|| a.modified.cmp(&b.modified))
                    .then_with(|| natural_cmp(&a.name, &b.name)),
            };
            if sort_desc {
                res.reverse()
            } else {
                res
            }
        });

        self.cached_indices = indices;
        self.cache_key = Some((sort_mode, sort_desc, filter_mode, trimmed_query.to_string()));
        self.entries_dirty = false;
        &self.cached_indices
    }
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
    pub filter_query: String,
    pub filter_open: bool,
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
            filter_query: String::new(),
            filter_open: false,
        }
    }

    /// 絞り込み・並べ替えを適用した、画面に並んでいる順の項目
    pub fn entries_in_display_order(&mut self) -> impl Iterator<Item = &DirEntry> {
        let (mode, desc, filter) = (self.sort_mode, self.sort_desc, self.filter_mode);
        let query = &self.filter_query;
        self.sections.iter_mut().flat_map(move |sec| {
            sec.display_indices(mode, desc, filter, query);
            let entries = &sec.entries;
            sec.cached_indices.iter().filter_map(|&i| entries.get(i))
        })
    }
}

pub struct Lane {
    pub id: usize,
    pub path_input: String,
    pub columns: Vec<Column>,
    pub selected_paths: Vec<HashSet<PathBuf>>,
    pub height: f32,
    pub history_back: Vec<PathBuf>,
    pub history_forward: Vec<PathBuf>,
    pub last_hovered_col_idx: Option<usize>,
    pub h_scroll_offset: f32,
    pub h_max_scroll: f32,
}

impl Lane {
    pub fn new(id: usize, path_input: PathBuf) -> Self {
        Self {
            id,
            path_input: path_input.to_string_lossy().to_string(),
            columns: Vec::new(),
            selected_paths: Vec::new(),
            height: 300.0,
            history_back: Vec::new(),
            history_forward: Vec::new(),
            last_hovered_col_idx: None,
            h_scroll_offset: 0.0,
            h_max_scroll: 0.0,
        }
    }

    pub fn new_with_root(id: usize, root_path: PathBuf) -> Self {
        let mut lane = Self::new(id, root_path.clone());
        lane.columns
            .push(Column::new(vec![Section::new(root_path)]));
        lane.selected_paths.push(HashSet::new());
        lane
    }

    pub fn reset_to_path(&mut self, path: PathBuf) {
        self.path_input = path.to_string_lossy().to_string();
        self.selected_paths.clear();
        self.columns.clear();
        self.columns.push(Column::new(vec![Section::new(path)]));
        self.selected_paths.push(HashSet::new());
        self.last_hovered_col_idx = None;
        self.h_scroll_offset = 0.0;
        self.h_max_scroll = 0.0;
    }

    pub fn root_path(&self) -> PathBuf {
        self.columns
            .first()
            .and_then(|c| c.sections.first())
            .map(|s| s.path.clone())
            .unwrap_or_else(|| PathBuf::from(&self.path_input))
    }

    /// アドレスバーに表示する現在パス（アクティブカラム優先、未指定時は最右カラム）
    pub fn display_path(&self, active_col_idx: Option<usize>) -> PathBuf {
        active_col_idx
            .and_then(|c_idx| self.columns.get(c_idx))
            .and_then(|c| c.sections.first())
            .map(|s| s.path.clone())
            .or_else(|| {
                self.columns
                    .last()
                    .and_then(|c| c.sections.first())
                    .map(|s| s.path.clone())
            })
            .unwrap_or_else(|| self.root_path())
    }

    pub fn navigate_to(&mut self, path: PathBuf) {
        let current = self.root_path();
        if current != path && !current.as_os_str().is_empty() {
            self.history_back.push(current);
            if self.history_back.len() > 50 {
                self.history_back.remove(0);
            }
            self.history_forward.clear();
        }
        self.reset_to_path(path);
    }

    pub fn go_back(&mut self) -> Option<PathBuf> {
        let prev = self.history_back.pop()?;
        let current = self.root_path();
        if !current.as_os_str().is_empty() {
            self.history_forward.push(current);
        }
        self.reset_to_path(prev.clone());
        Some(prev)
    }

    pub fn go_forward(&mut self) -> Option<PathBuf> {
        let next = self.history_forward.pop()?;
        let current = self.root_path();
        if !current.as_os_str().is_empty() {
            self.history_back.push(current);
        }
        self.reset_to_path(next.clone());
        Some(next)
    }
}

/// 1つの作業スペース（タブ）を表す構造体
pub struct Tab {
    pub name: String,
    pub lanes: Vec<Lane>,
    pub scroll_offset: f32,
    /// 直前フレームで実測した中央スクロール領域の中身の高さ（ミニマップ用・セッション非保存）
    pub content_height: f32,
    /// 直前フレームで実測した中央スクロール領域の表示高さ（ミニマップ用・セッション非保存）
    pub viewport_height: f32,
    pub last_active_lane_idx: usize,
    pub bucket: Vec<PathBuf>,
}

impl Tab {
    pub fn new(name: String, root_path: PathBuf, next_id: &mut usize) -> Self {
        let lane_id = *next_id;
        *next_id += 1;
        let lane = Lane::new_with_root(lane_id, root_path);

        Self {
            name,
            lanes: vec![lane],
            scroll_offset: 0.0,
            content_height: 0.0,
            viewport_height: 0.0,
            last_active_lane_idx: 0,
            bucket: Vec::new(),
        }
    }

    /// BUCKET にパスを追加または解除する。追加時は `true`、解除時は `false` を返す。
    pub fn toggle_bucket(&mut self, path: PathBuf) -> bool {
        if let Some(pos) = self.bucket.iter().position(|p| p == &path) {
            self.bucket.remove(pos);
            false
        } else {
            self.bucket.push(path);
            true
        }
    }

    pub fn is_in_bucket(&self, path: &std::path::Path) -> bool {
        self.bucket.iter().any(|p| p.as_path() == path)
    }

    pub fn update_name(&mut self) {
        if let Some(lane) = self.lanes.get(self.last_active_lane_idx) {
            let root = lane.root_path();
            let root_name = root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("/")
                .to_string();
            let tip_name = lane
                .columns
                .last()
                .and_then(|col| col.sections.first())
                .and_then(|sec| sec.path.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or(&root_name)
                .to_string();
            self.name = if root_name == tip_name {
                root_name
            } else {
                format!("{} > {}", root_name, tip_name)
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DirEntry;

    #[test]
    fn size_sort_orders_files_by_size_with_folders_first() {
        let mut sec = Section::new(PathBuf::from("C:\\test"));
        let mut big = make_entry("big.bin", false, 1);
        big.size = 900;
        let mut small = make_entry("small.bin", false, 1);
        small.size = 10;
        sec.set_entries(vec![big, make_entry("dir", true, 1), small]);
        let idxs = sec
            .display_indices(SortMode::Size, false, FilterMode::All, "")
            .to_vec();
        let names: Vec<&str> = idxs.iter().map(|&i| sec.entries[i].name.as_str()).collect();
        assert_eq!(names, vec!["dir", "small.bin", "big.bin"]);
    }

    #[test]
    fn natural_cmp_handles_full_width_digits() {
        assert_eq!(natural_cmp("資料２", "資料１０"), Ordering::Less);
        assert_eq!(natural_cmp("資料2", "資料１０"), Ordering::Less);
        assert_eq!(natural_cmp("ＡＢＣ", "abc"), Ordering::Equal);
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
    }

    fn make_entry(name: &str, is_dir: bool, ts: i64) -> DirEntry {
        DirEntry {
            name: name.to_string(),
            path: PathBuf::from(format!("C:\\test\\{}", name)),
            is_dir,
            size: 100,
            modified: "2026/01/01 00:00".to_string(),
            modified_ts: ts,
            resolved_dir_target: None,
        }
    }

    #[test]
    fn section_sorts_dirs_first_and_caches() {
        let mut sec = Section::new(PathBuf::from("C:\\test"));
        sec.set_entries(vec![
            make_entry("b.txt", false, 200),
            make_entry("z_dir", true, 100),
            make_entry("a.rs", false, 300),
            make_entry("a_dir", true, 50),
        ]);

        let idxs = sec
            .display_indices(SortMode::Name, false, FilterMode::All, "")
            .to_vec();
        let names: Vec<&str> = idxs.iter().map(|&i| sec.entries[i].name.as_str()).collect();
        assert_eq!(names, vec!["a_dir", "z_dir", "a.rs", "b.txt"]);

        let idxs_desc = sec
            .display_indices(SortMode::Date, true, FilterMode::FilesOnly, "")
            .to_vec();
        let names_desc: Vec<&str> = idxs_desc
            .iter()
            .map(|&i| sec.entries[i].name.as_str())
            .collect();
        assert_eq!(names_desc, vec!["a.rs", "b.txt"]);

        // テキスト絞り込み（AND + NFKC + 大文字小文字無視）
        sec.set_entries(vec![
            make_entry("見積書_ＡＢＣ_2026.xlsx", false, 100),
            make_entry("見積書_XYZ_2025.xlsx", false, 200),
            make_entry("notes.txt", false, 300),
        ]);
        let filtered = sec
            .display_indices(SortMode::Name, false, FilterMode::All, "見積書 abc")
            .to_vec();
        assert_eq!(filtered.len(), 1);
        assert_eq!(sec.entries[filtered[0]].name, "見積書_ＡＢＣ_2026.xlsx");
    }

    #[test]
    fn natural_sort_orders_numeric_segments_naturally() {
        let mut names = vec![
            "file10.txt",
            "file2.txt",
            "File1.txt",
            "file20.txt",
            "file03.txt",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec![
                "File1.txt",
                "file2.txt",
                "file03.txt",
                "file10.txt",
                "file20.txt"
            ]
        );
    }

    #[test]
    fn lane_history_back_and_forward() {
        let mut lane = Lane::new_with_root(0, PathBuf::from("C:\\A"));
        lane.navigate_to(PathBuf::from("C:\\B"));
        lane.navigate_to(PathBuf::from("C:\\C"));
        assert_eq!(lane.path_input, "C:\\C");

        assert_eq!(lane.go_back(), Some(PathBuf::from("C:\\B")));
        assert_eq!(lane.go_back(), Some(PathBuf::from("C:\\A")));
        assert_eq!(lane.go_back(), None);
        assert_eq!(lane.go_forward(), Some(PathBuf::from("C:\\B")));
        assert_eq!(lane.path_input, "C:\\B");
    }

    #[test]
    fn tab_bucket_toggle_adds_and_removes() {
        let mut next_id = 0;
        let mut tab = Tab::new("Work".to_string(), PathBuf::from("C:\\Work"), &mut next_id);
        let p = PathBuf::from("C:\\Work\\a.txt");

        assert!(tab.toggle_bucket(p.clone()));
        assert!(tab.is_in_bucket(&p));
        assert_eq!(tab.bucket.len(), 1);

        assert!(!tab.toggle_bucket(p.clone()));
        assert!(!tab.is_in_bucket(&p));
        assert!(tab.bucket.is_empty());
    }

    #[test]
    fn tab_update_name_reflects_root_and_tip() {
        let mut next_id = 0;
        let mut tab = Tab::new("Home".to_string(), PathBuf::from("C:\\Root"), &mut next_id);
        tab.update_name();
        assert_eq!(tab.name, "Root");

        tab.lanes[0]
            .columns
            .push(Column::new(vec![Section::new(PathBuf::from(
                "C:\\Root\\Sub",
            ))]));
        tab.update_name();
        assert_eq!(tab.name, "Root > Sub");
    }

    #[test]
    fn lane_display_path_tracks_active_or_rightmost_column() {
        let mut lane = Lane::new_with_root(0, PathBuf::from("C:\\Root"));
        lane.columns
            .push(Column::new(vec![Section::new(PathBuf::from(
                "C:\\Root\\Sub",
            ))]));
        lane.path_input.clear();

        assert_eq!(lane.root_path(), PathBuf::from("C:\\Root"));
        assert_eq!(lane.display_path(Some(0)), PathBuf::from("C:\\Root"));
        assert_eq!(lane.display_path(Some(1)), PathBuf::from("C:\\Root\\Sub"));
        assert_eq!(lane.display_path(None), PathBuf::from("C:\\Root\\Sub"));
    }

    #[test]
    fn lnk_resolution_sets_and_clears_targets() {
        let mut sec = Section::new(PathBuf::from("C:\\test"));
        let mut stale = make_entry("old.lnk", false, 1);
        stale.resolved_dir_target = Some(PathBuf::from("C:\\gone"));
        sec.set_entries(vec![
            make_entry("dir.lnk", false, 1),
            stale,
            make_entry("a", true, 1),
        ]);
        let dir_lnk = PathBuf::from("C:\\test\\dir.lnk");
        let old_lnk = PathBuf::from("C:\\test\\old.lnk");

        sec.apply_resolved_lnk_targets(
            &[(dir_lnk.clone(), PathBuf::from("C:\\target"))],
            std::slice::from_ref(&old_lnk),
        );
        let names: Vec<&str> = sec
            .display_indices(SortMode::Name, false, FilterMode::All, "")
            .to_vec()
            .into_iter()
            .map(|i| sec.entries[i].name.as_str())
            .collect();
        assert_eq!(names, vec!["a", "dir.lnk", "old.lnk"]);
        assert!(sec
            .entries
            .iter()
            .all(|e| e.path != old_lnk || e.resolved_dir_target.is_none()));

        // 変化が無ければ一覧を複製しない
        let before = sec.entries.clone();
        sec.apply_resolved_lnk_targets(&[(dir_lnk, PathBuf::from("C:\\target"))], &[old_lnk]);
        assert!(Arc::ptr_eq(&before, &sec.entries));
    }
}
