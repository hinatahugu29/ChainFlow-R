use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::types::EntryList;

const DEFAULT_CACHE_CAPACITY: usize = 256;

/// ディレクトリ一覧のインメモリ LRU キャッシュ（Stale-While-Revalidate 用）
pub struct DirCache {
    capacity: usize,
    entries: HashMap<PathBuf, EntryList>,
    order: VecDeque<PathBuf>,
}

impl Default for DirCache {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_CACHE_CAPACITY)
    }
}

impl DirCache {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// 一覧は `Arc` で共有しているため、取り出しは参照カウントの増加だけで済む
    pub fn get(&mut self, path: &Path) -> Option<EntryList> {
        let data = self.entries.get(path)?.clone();
        self.touch(path);
        Some(data)
    }

    pub fn insert(&mut self, path: PathBuf, entries: impl Into<EntryList>) {
        let entries = entries.into();
        if self.entries.contains_key(&path) {
            self.entries.insert(path.clone(), entries);
            self.touch(&path);
            return;
        }
        if self.entries.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.order.push_back(path.clone());
        self.entries.insert(path, entries);
    }

    pub fn invalidate(&mut self, path: &Path) {
        if self.entries.remove(path).is_some() {
            self.order.retain(|p| p.as_path() != path);
        }
    }

    pub fn invalidate_all(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    pub fn remove_paths(&mut self, removed: &HashSet<PathBuf>) {
        if removed.is_empty() {
            return;
        }
        for list in self.entries.values_mut() {
            if list.iter().any(|e| removed.contains(&e.path)) {
                Arc::make_mut(list).retain(|e| !removed.contains(&e.path));
            }
        }
    }

    pub fn apply_resolved_lnk_targets(&mut self, dir_path: &Path, resolved: &[(PathBuf, PathBuf)]) {
        if let Some(list) = self.entries.get_mut(dir_path) {
            let list = Arc::make_mut(list);
            for (lnk_path, target_dir) in resolved {
                if let Some(entry) = list.iter_mut().find(|e| &e.path == lnk_path) {
                    entry.resolved_dir_target = Some(target_dir.clone());
                }
            }
        }
    }

    fn touch(&mut self, path: &Path) {
        if let Some(pos) = self.order.iter().position(|p| p.as_path() == path) {
            if let Some(p) = self.order.remove(pos) {
                self.order.push_back(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DirEntry;

    fn dummy_entry(name: &str) -> DirEntry {
        DirEntry {
            name: name.to_string(),
            path: PathBuf::from(format!("C:\\test\\{}", name)),
            is_dir: false,
            size: 10,
            modified: "2026/01/01 00:00".to_string(),
            modified_ts: 1,
            resolved_dir_target: None,
        }
    }

    #[test]
    fn dir_cache_evicts_least_recently_used() {
        let mut cache = DirCache::with_capacity(2);
        let p1 = PathBuf::from("C:\\A");
        let p2 = PathBuf::from("C:\\B");
        let p3 = PathBuf::from("C:\\C");

        cache.insert(p1.clone(), vec![dummy_entry("a.txt")]);
        cache.insert(p2.clone(), vec![dummy_entry("b.txt")]);
        // p1 を参照して最新化 -> p2 が最も古くなる
        assert!(cache.get(&p1).is_some());
        cache.insert(p3.clone(), vec![dummy_entry("c.txt")]);

        assert!(cache.get(&p1).is_some());
        assert!(cache.get(&p2).is_none());
        assert!(cache.get(&p3).is_some());
    }
}
