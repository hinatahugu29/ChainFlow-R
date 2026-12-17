use jwalk::WalkDir;
use rayon::prelude::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use unicode_normalization::UnicodeNormalization;

use crate::search::types::{SearchEntry, SearchMessage};

/// 指定フォルダ以下を走査してスナップショットを作る。`cancel` が立ったら途中で打ち切り、結果は送らない。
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

        let mut results = Vec::new();
        let mut count = 0;
        let batch_size = 1000;

        for entry in WalkDir::new(&root_path)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if entry.file_type().is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let norm_name = name.nfkc().collect::<String>().to_lowercase();
                let path = entry.path();

                let mut size = 0;
                let mut mtime = 0;

                if let Ok(meta) = entry.metadata() {
                    size = meta.len();
                    if let Ok(modified) = meta.modified() {
                        if let Ok(duration) = modified.duration_since(UNIX_EPOCH) {
                            mtime = duration.as_secs() as i64;
                        }
                    }
                }

                results.push(SearchEntry {
                    name,
                    path,
                    size,
                    mtime,
                    norm_name,
                });

                count += 1;
                if count % batch_size == 0 {
                    let _ = tx.send(SearchMessage::SnapshotProgress { tab_id, count });
                    repaint();
                }
            }
        }

        if cancel.load(Ordering::Relaxed) {
            return;
        }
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
