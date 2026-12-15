use std::path::PathBuf;
use std::sync::mpsc::Sender;
use jwalk::WalkDir;
use unicode_normalization::UnicodeNormalization;
use crate::search::types::{SearchEntry, SearchMessage};
use std::time::UNIX_EPOCH;

pub fn spawn_snapshot_worker(root_path: PathBuf, tx: Sender<SearchMessage>) {
    std::thread::spawn(move || {
        let mut results = Vec::new();
        let mut count = 0;
        let batch_size = 1000;

        // jwalk による高速並列スキャン
        for entry in WalkDir::new(&root_path)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok()) 
        {
            if entry.file_type().is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                // 検索用に正規化 (NFKC + 小文字)
                let norm_name = name.nfkc().collect::<String>().to_lowercase();
                
                let path = entry.path();
                
                // metadata() は Result<Metadata, &Error> を返す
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
                    let _ = tx.send(SearchMessage::SnapshotProgress(count));
                }
            }
        }

        let _ = tx.send(SearchMessage::SnapshotFinished(results));
    });
}

/// メモリ内のキャッシュを並列フィルタリングする
pub fn filter_snapshot(
    snapshot: &[std::sync::Arc<SearchEntry>],
    query: &str,
) -> Vec<std::sync::Arc<SearchEntry>> {
    use rayon::prelude::*;
    use unicode_normalization::UnicodeNormalization;

    if query == "*" || query.is_empty() {
        return snapshot.to_vec();
    }

    // クエリの解析 (AND/OR/NOT 簡易版)
    let or_groups: Vec<Vec<String>> = query.split('|')
        .map(|group| {
            group.split_whitespace()
                .filter(|&t| t != "*") // '*' はトリガー記号なので検索語からは除外
                .map(|t| t.nfkc().collect::<String>().to_lowercase())
                .collect()
        })
        .collect();

    snapshot.par_iter()
        .filter(|entry| {
            // OR Logic
            for and_group in &or_groups {
                let mut group_match = true;
                // AND Logic
                for term in and_group {
                    let is_negative = term.starts_with('-') && term.len() > 1;
                    let search_term = if is_negative { &term[1..] } else { term };
                    
                    let is_hit = entry.norm_name.contains(search_term);
                    
                    if is_negative {
                        if is_hit { group_match = false; break; }
                    } else {
                        if !is_hit { group_match = false; break; }
                    }
                }
                if group_match { return true; }
            }
            false
        })
        .cloned()
        .collect()
}
