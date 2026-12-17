use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use unicode_normalization::UnicodeNormalization;

use crate::search::types::{SearchEntry, SearchMessage};

/// 指定フォルダ以下を走査してスナップショットを作る。`cancel` が立ったら途中で打ち切り、結果は送らない。
fn make_entry(path: PathBuf, meta: &std::fs::Metadata) -> SearchEntry {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let norm_name = name.nfkc().collect::<String>().to_lowercase();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    SearchEntry {
        name,
        path,
        size: meta.len(),
        mtime,
        norm_name,
    }
}

/// `root` 以下のファイルを並列に列挙する。中止された場合は None。
///
/// Windows の `std::fs::DirEntry::metadata()` は列挙（FindNextFile）で得た情報をそのまま使うため、
/// ファイル 1 件ごとに追加の問い合わせが発生しない（jwalk の `metadata()` は毎回 stat していた）。
/// シンボリックリンク・ジャンクションは辿らない。
pub fn collect_entries(
    root: &Path,
    cancel: &AtomicBool,
    on_progress: &(dyn Fn(usize) + Sync),
) -> Option<Vec<SearchEntry>> {
    let count = AtomicUsize::new(0);
    let entries = walk_dir(root, cancel, &count, on_progress);
    if cancel.load(Ordering::Relaxed) {
        None
    } else {
        Some(entries)
    }
}

const PROGRESS_STEP: usize = 1000;

fn walk_dir(
    dir: &Path,
    cancel: &AtomicBool,
    count: &AtomicUsize,
    on_progress: &(dyn Fn(usize) + Sync),
) -> Vec<SearchEntry> {
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    for entry in read.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            subdirs.push(entry.path());
        } else if ft.is_file() {
            if let Ok(meta) = entry.metadata() {
                files.push(make_entry(entry.path(), &meta));
                let n = count.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_multiple_of(PROGRESS_STEP) {
                    on_progress(n);
                }
            }
        }
        // シンボリックリンク・ジャンクションは is_dir/is_file のどちらでもないため辿らない
    }
    let nested: Vec<Vec<SearchEntry>> = subdirs
        .par_iter()
        .map(|d| walk_dir(d, cancel, count, on_progress))
        .collect();
    for mut v in nested {
        files.append(&mut v);
    }
    files
}

pub fn spawn_snapshot_worker(
    tab_id: usize,
    root_path: PathBuf,
    tx: Sender<SearchMessage>,
    cancel: Arc<AtomicBool>,
    ctx: Option<egui::Context>,
) {
    std::thread::spawn(move || {
        let repaint = || {
            if let Some(c) = &ctx {
                c.request_repaint();
            }
        };
        if !root_path.exists() {
            let _ = tx.send(SearchMessage::SearchError {
                tab_id,
                error: format!("パスが存在しません: {}", root_path.display()),
            });
            repaint();
            return;
        }

        let progress_tx = std::sync::Mutex::new(tx.clone());
        let on_progress = |count: usize| {
            if let Ok(t) = progress_tx.lock() {
                let _ = t.send(SearchMessage::SnapshotProgress { tab_id, count });
            }
            repaint();
        };
        let Some(results) = collect_entries(&root_path, &cancel, &on_progress) else {
            return;
        };
        let _ = tx.send(SearchMessage::SnapshotFinished {
            tab_id,
            entries: results,
        });
        repaint();
    });
}

/// メモリ内のキャッシュを並列フィルタリングする
pub fn filter_snapshot(snapshot: &[Arc<SearchEntry>], query: &str) -> Vec<Arc<SearchEntry>> {
    let trimmed = query.trim();
    if trimmed == "*" || trimmed.is_empty() {
        return snapshot.to_vec();
    }

    // クエリの解析 (AND/OR/NOT)
    let or_groups: Vec<Vec<String>> = trimmed
        .split('|')
        .map(|group| {
            group
                .split_whitespace()
                .filter(|&t| t != "*")
                .map(|t| t.nfkc().collect::<String>().to_lowercase())
                .collect::<Vec<_>>()
        })
        .filter(|group| !group.is_empty())
        .collect();

    if or_groups.is_empty() {
        return snapshot.to_vec();
    }

    snapshot
        .par_iter()
        .filter(|entry| {
            for and_group in &or_groups {
                let mut group_match = true;
                for term in and_group {
                    let is_negative = term.starts_with('-') && term.len() > 1;
                    let search_term = if is_negative { &term[1..] } else { term };

                    let is_hit = entry.norm_name.contains(search_term);
                    if is_negative {
                        if is_hit {
                            group_match = false;
                            break;
                        }
                    } else if !is_hit {
                        group_match = false;
                        break;
                    }
                }
                if group_match {
                    return true;
                }
            }
            false
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> Arc<SearchEntry> {
        Arc::new(SearchEntry {
            name: name.to_string(),
            path: PathBuf::from(format!("C:\\test\\{}", name)),
            size: 10,
            mtime: 0,
            norm_name: name.nfkc().collect::<String>().to_lowercase(),
        })
    }

    #[test]
    fn filter_supports_and_or_not_and_nfkc() {
        let snap = vec![
            entry("Report_2026_Final.pdf"),
            entry("Report_2026_Draft.pdf"),
            entry("見積書_ＡＢＣ.xlsx"),
            entry("notes.txt"),
        ];

        // Wildcard
        assert_eq!(filter_snapshot(&snap, "*").len(), 4);

        // AND + NOT
        let res = filter_snapshot(&snap, "report -draft");
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].name, "Report_2026_Final.pdf");

        // OR + NFKC
        let res_or = filter_snapshot(&snap, "notes | abc");
        assert_eq!(res_or.len(), 2);

        // Trailing pipe should not match everything
        let res_pipe = filter_snapshot(&snap, "notes |");
        assert_eq!(res_pipe.len(), 1);
        assert_eq!(res_pipe[0].name, "notes.txt");
    }

    #[test]
    fn collect_entries_lists_nested_files_with_metadata() {
        let root = std::env::temp_dir().join(format!("chainflow_r_walk_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::write(root.join("top.txt"), b"12345").unwrap();
        std::fs::write(root.join("a").join("b").join("Deep.TXT"), b"1").unwrap();

        let mut got = collect_entries(&root, &AtomicBool::new(false), &|_| {}).unwrap();
        got.sort_by(|x, y| x.name.cmp(&y.name));
        let names: Vec<&str> = got.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["Deep.TXT", "top.txt"]);
        assert_eq!(got[1].size, 5);
        assert_eq!(got[0].norm_name, "deep.txt");
        assert!(got[1].mtime > 0);

        assert!(collect_entries(&root, &AtomicBool::new(true), &|_| {}).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancelled_snapshot_sends_no_result() {
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(true));
        spawn_snapshot_worker(0, std::env::temp_dir(), tx, cancel, None);
        let got = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert!(
            !matches!(got, Ok(SearchMessage::SnapshotFinished { .. })),
            "cancelled scan must not deliver a snapshot"
        );
    }
}
