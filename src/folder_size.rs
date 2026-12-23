//! フォルダを含む項目の合計サイズを数える

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::runtime::Runtime;
use crate::types::AppMessage;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderSize {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    /// アクセス拒否などで中を数えられなかったフォルダの数
    pub unreadable: u64,
}

/// 画面に表示中のサイズ計算
#[derive(Clone, Debug)]
pub struct FolderSizeJob {
    pub id: u64,
    pub paths: HashSet<PathBuf>,
    pub cancel: Arc<AtomicBool>,
    pub size: FolderSize,
    pub done: bool,
}

struct Counter<'a> {
    size: FolderSize,
    cancel: &'a AtomicBool,
    on_progress: &'a mut dyn FnMut(FolderSize),
}

impl Counter<'_> {
    fn add_dir(&mut self, dir: &Path) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            self.size.unreadable += 1;
            return;
        };
        for entry in rd.flatten() {
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                self.size.dirs += 1;
                self.add_dir(&entry.path());
            } else if ft.is_file() {
                self.size.files += 1;
                self.size.bytes += entry.metadata().map_or(0, |m| m.len());
            }
            // リンク・ジャンクションは辿らない（同じ中身の二重計上と無限再帰を防ぐ）
        }
        (self.on_progress)(self.size);
    }
}

pub fn measure(
    paths: &[PathBuf],
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(FolderSize),
) -> FolderSize {
    let mut counter = Counter {
        size: FolderSize::default(),
        cancel,
        on_progress,
    };
    for path in paths {
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => {
                counter.size.dirs += 1;
                counter.add_dir(path);
            }
            Ok(m) if m.is_file() => {
                counter.size.files += 1;
                counter.size.bytes += m.len();
            }
            Ok(_) => {}
            Err(_) => counter.size.unreadable += 1,
        }
    }
    counter.size
}

pub fn spawn_measure(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    job_id: u64,
    cancel: Arc<AtomicBool>,
    paths: Vec<PathBuf>,
) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "size",
        move || {
            let mut last_sent = Instant::now();
            let size = measure(&paths, &cancel, &mut |size| {
                if last_sent.elapsed() >= Duration::from_millis(200) {
                    last_sent = Instant::now();
                    let _ = tx.send(AppMessage::SizeMeasured {
                        job_id,
                        size,
                        done: false,
                    });
                }
            });
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx.send(AppMessage::SizeMeasured {
                    job_id,
                    size,
                    done: true,
                });
            }
        },
        move || {
            let _ = tx_panic.send(AppMessage::SizeMeasured {
                job_id,
                size: FolderSize::default(),
                done: true,
            });
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_nested_folders_and_stops_when_cancelled() {
        let root = std::env::temp_dir().join(format!("chainflow_size_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::write(root.join("1.bin"), [0u8; 10]).unwrap();
        std::fs::write(root.join("a").join("b").join("2.bin"), [0u8; 32]).unwrap();

        let paths = [root.clone()];
        let size = measure(&paths, &AtomicBool::new(false), &mut |_| {});
        assert_eq!(
            size,
            FolderSize {
                bytes: 42,
                files: 2,
                dirs: 3,
                unreadable: 0
            }
        );
        assert_eq!(
            measure(&paths, &AtomicBool::new(true), &mut |_| {}).files,
            0
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
