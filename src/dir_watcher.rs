use eframe::egui;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

const DEBOUNCE_DURATION: Duration = Duration::from_millis(300);
/// イベントが途切れなくても（大量コピー中など）この間隔で一度は反映する
const MAX_DEBOUNCE_WAIT: Duration = Duration::from_secs(2);

/// 現在開いているフォルダのみを非再帰で監視し、300ms デバウンス付きで変更通知を返すウォッチャー
pub struct DirWatcher {
    watcher: Option<RecommendedWatcher>,
    rx: Receiver<PathBuf>,
    watched: HashSet<PathBuf>,
    failed: HashSet<PathBuf>,
    /// 変更待ちのフォルダ → (最初のイベント時刻, 最後のイベント時刻)
    pending: HashMap<PathBuf, (Instant, Instant)>,
}

impl DirWatcher {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = channel();
        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                let mut sent = false;
                for path in event.paths {
                    // イベントパス自身、またはその親ディレクトリを通知対象とする
                    let _ = tx.send(path.clone());
                    if let Some(parent) = path.parent() {
                        let _ = tx.send(parent.to_path_buf());
                    }
                    sent = true;
                }
                if sent {
                    ctx.request_repaint();
                }
            }
        })
        .ok();

        Self {
            watcher,
            rx,
            watched: HashSet::new(),
            failed: HashSet::new(),
            pending: HashMap::new(),
        }
    }

    pub fn clear_failed(&mut self) {
        self.failed.clear();
    }

    /// 監視対象ディレクトリ集合を差分更新する（開いていないフォルダは即座に解除）
    pub fn sync_watched_dirs(&mut self, desired: &HashSet<PathBuf>) {
        let Some(watcher) = &mut self.watcher else {
            return;
        };

        // 既に全要素が watched/failed に揃っていて削除対象もなければ何もしない（毎フレームの負荷ゼロ）
        let needs_remove = self.watched.iter().any(|p| !desired.contains(p));
        let needs_add = desired
            .iter()
            .any(|p| !self.watched.contains(p) && !self.failed.contains(p));
        if !needs_remove && !needs_add {
            return;
        }

        if needs_remove {
            let to_remove: Vec<PathBuf> = self
                .watched
                .iter()
                .filter(|p| !desired.contains(*p))
                .cloned()
                .collect();
            for dir in to_remove {
                let _ = watcher.unwatch(&dir);
                self.watched.remove(&dir);
                self.pending.remove(&dir);
            }
            self.failed.retain(|p| desired.contains(p));
        }

        if needs_add {
            for dir in desired {
                if !self.watched.contains(dir) && !self.failed.contains(dir) {
                    if dir.is_dir() && watcher.watch(dir, RecursiveMode::NonRecursive).is_ok() {
                        self.watched.insert(dir.clone());
                    } else {
                        self.failed.insert(dir.clone());
                    }
                }
            }
        }
    }

    /// デバウンス期間を過ぎた変更ディレクトリ一覧を返す。待機中イベントがあれば `has_pending = true`。
    pub fn poll_changed_dirs(&mut self) -> (Vec<PathBuf>, bool) {
        let now = Instant::now();
        while let Ok(p) = self.rx.try_recv() {
            if let Some(matched) = self.match_watched_dir(&p) {
                self.pending
                    .entry(matched)
                    .and_modify(|(_, last)| *last = now)
                    .or_insert((now, now));
            }
        }

        let ready: Vec<PathBuf> = self
            .pending
            .iter()
            .filter(|(_, (first, last))| is_ready(now, *first, *last))
            .map(|(p, _)| p.clone())
            .collect();

        for dir in &ready {
            self.pending.remove(dir);
        }

        (ready, !self.pending.is_empty())
    }

    #[cfg(test)]
    fn push_event_at(&mut self, dir: PathBuf, at: Instant) {
        self.pending
            .entry(dir)
            .and_modify(|(_, last)| *last = at)
            .or_insert((at, at));
    }

    fn match_watched_dir(&self, candidate: &Path) -> Option<PathBuf> {
        if self.watched.contains(candidate) {
            return Some(candidate.to_path_buf());
        }
        // Windows の大文字小文字揺れ吸収
        #[cfg(windows)]
        {
            let cand_lower = candidate.to_string_lossy().to_lowercase();
            for w in &self.watched {
                if w.to_string_lossy().to_lowercase() == cand_lower {
                    return Some(w.clone());
                }
            }
        }
        None
    }
}

/// 最後のイベントから一定時間静かになったか、最初のイベントから最大待ち時間が経ったら反映する
fn is_ready(now: Instant, first: Instant, last: Instant) -> bool {
    now.duration_since(last) >= DEBOUNCE_DURATION || now.duration_since(first) >= MAX_DEBOUNCE_WAIT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_watched_dir_matches_exact_and_case_insensitive_on_windows() {
        let (_tx, rx) = channel();
        let mut dw = DirWatcher {
            watcher: None,
            rx,
            watched: HashSet::from([PathBuf::from(r"C:\Users\Test\Desktop")]),
            failed: HashSet::new(),
            pending: HashMap::new(),
        };
        assert_eq!(
            dw.match_watched_dir(Path::new(r"C:\Users\Test\Desktop")),
            Some(PathBuf::from(r"C:\Users\Test\Desktop"))
        );
        #[cfg(windows)]
        assert_eq!(
            dw.match_watched_dir(Path::new(r"c:\users\test\desktop")),
            Some(PathBuf::from(r"C:\Users\Test\Desktop"))
        );
        assert!(dw.match_watched_dir(Path::new(r"C:\Other")).is_none());

        // デバウンス待機ロジックの基本確認
        let (ready, pending) = dw.poll_changed_dirs();
        assert!(ready.is_empty());
        assert!(!pending);
    }

    #[test]
    fn continuous_events_still_flush_after_max_wait() {
        let start = Instant::now();
        // 最後のイベント直後なので通常は待つ
        assert!(!is_ready(start + Duration::from_millis(100), start, start + Duration::from_millis(50)));
        // イベントが続いていても最大待ち時間を過ぎれば反映する
        assert!(is_ready(
            start + MAX_DEBOUNCE_WAIT,
            start,
            start + MAX_DEBOUNCE_WAIT - Duration::from_millis(10)
        ));
        // 静かになれば通常のデバウンスで反映する
        assert!(is_ready(start + Duration::from_millis(400), start, start + Duration::from_millis(50)));

        let (_tx, rx) = channel();
        let mut dw = DirWatcher {
            watcher: None,
            rx,
            watched: HashSet::new(),
            failed: HashSet::new(),
            pending: HashMap::new(),
        };
        let old = Instant::now() - Duration::from_secs(3);
        dw.push_event_at(PathBuf::from(r"C:\busy"), old);
        dw.push_event_at(PathBuf::from(r"C:\busy"), Instant::now());
        let (ready, _) = dw.poll_changed_dirs();
        assert_eq!(ready, vec![PathBuf::from(r"C:\busy")]);
    }
}
