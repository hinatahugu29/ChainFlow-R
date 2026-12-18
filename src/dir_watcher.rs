use eframe::egui;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const DEBOUNCE_DURATION: Duration = Duration::from_millis(300);
/// イベントが途切れなくても（大量コピー中など）この間隔で一度は反映する
const MAX_DEBOUNCE_WAIT: Duration = Duration::from_secs(2);

enum WatcherCmd {
    Sync(HashSet<PathBuf>),
    ClearFailed,
}

/// 現在開いているフォルダのみを非再帰で監視し、300ms デバウンス付きで変更通知を返すウォッチャー。
/// `watch()` / `unwatch()` / `is_dir()` は専用バックグラウンドスレッドで実行し、
/// SMB 遅延や切断中 NAS でも UI スレッドを一切ブロックしない。
pub struct DirWatcher {
    cmd_tx: Option<Sender<WatcherCmd>>,
    rx: Receiver<PathBuf>,
    desired: HashSet<PathBuf>,
    /// 変更待ちのフォルダ → (最初のイベント時刻, 最後のイベント時刻)
    pending: HashMap<PathBuf, (Instant, Instant)>,
}

impl DirWatcher {
    pub fn new(ctx: egui::Context) -> Self {
        let (event_tx, event_rx) = channel();
        let (cmd_tx, cmd_rx) = channel::<WatcherCmd>();

        let spawned = std::thread::Builder::new()
            .name("chainflow-dir-watcher".to_string())
            .spawn(move || {
                let mut watcher: Option<RecommendedWatcher> =
                    notify::recommended_watcher(move |res: notify::Result<Event>| {
                        if let Ok(event) = res {
                            let mut sent = false;
                            for path in event.paths {
                                let _ = event_tx.send(path.clone());
                                if let Some(parent) = path.parent() {
                                    let _ = event_tx.send(parent.to_path_buf());
                                }
                                sent = true;
                            }
                            if sent {
                                ctx.request_repaint();
                            }
                        }
                    })
                    .ok();

                let mut watched: HashSet<PathBuf> = HashSet::new();
                let mut failed: HashSet<PathBuf> = HashSet::new();

                while let Ok(cmd) = cmd_rx.recv() {
                    let Some(w) = watcher.as_mut() else {
                        continue;
                    };
                    match cmd {
                        WatcherCmd::ClearFailed => {
                            failed.clear();
                        }
                        WatcherCmd::Sync(mut latest_desired) => {
                            // キューに後続の Sync が溜まっていれば最新だけ処理する
                            while let Ok(next_cmd) = cmd_rx.try_recv() {
                                match next_cmd {
                                    WatcherCmd::Sync(d) => latest_desired = d,
                                    WatcherCmd::ClearFailed => failed.clear(),
                                }
                            }

                            let to_remove: Vec<PathBuf> = watched
                                .iter()
                                .filter(|p| !latest_desired.contains(*p))
                                .cloned()
                                .collect();
                            for dir in to_remove {
                                let _ = w.unwatch(&dir);
                                watched.remove(&dir);
                            }
                            failed.retain(|p| latest_desired.contains(p));

                            for dir in &latest_desired {
                                if !watched.contains(dir) && !failed.contains(dir) {
                                    if dir.is_dir()
                                        && w.watch(dir, RecursiveMode::NonRecursive).is_ok()
                                    {
                                        watched.insert(dir.clone());
                                    } else {
                                        failed.insert(dir.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            })
            .is_ok();

        Self {
            cmd_tx: spawned.then_some(cmd_tx),
            rx: event_rx,
            desired: HashSet::new(),
            pending: HashMap::new(),
        }
    }

    pub fn clear_failed(&mut self) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WatcherCmd::ClearFailed);
            if !self.desired.is_empty() {
                let _ = tx.send(WatcherCmd::Sync(self.desired.clone()));
            }
        }
    }

    /// 監視対象ディレクトリ集合を差分更新する（UI スレッドでは集合比較とチャネル送信のみ）
    pub fn sync_watched_dirs(&mut self, desired: &HashSet<PathBuf>) {
        if self.desired == *desired {
            return;
        }
        self.desired = desired.clone();
        self.pending.retain(|p, _| self.desired.contains(p));
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WatcherCmd::Sync(self.desired.clone()));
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
        if self.desired.contains(candidate) {
            return Some(candidate.to_path_buf());
        }
        // Windows の大文字小文字揺れ吸収
        #[cfg(windows)]
        {
            let cand_lower = candidate.to_string_lossy().to_lowercase();
            for w in &self.desired {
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
            cmd_tx: None,
            rx,
            desired: HashSet::from([PathBuf::from(r"C:\Users\Test\Desktop")]),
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

        let (ready, pending) = dw.poll_changed_dirs();
        assert!(ready.is_empty());
        assert!(!pending);
    }

    #[test]
    fn continuous_events_still_flush_after_max_wait() {
        let start = Instant::now();
        assert!(!is_ready(
            start + Duration::from_millis(100),
            start,
            start + Duration::from_millis(50)
        ));
        assert!(is_ready(
            start + MAX_DEBOUNCE_WAIT,
            start,
            start + MAX_DEBOUNCE_WAIT - Duration::from_millis(10)
        ));
        assert!(is_ready(
            start + Duration::from_millis(400),
            start,
            start + Duration::from_millis(50)
        ));

        let (_tx, rx) = channel();
        let mut dw = DirWatcher {
            cmd_tx: None,
            rx,
            desired: HashSet::new(),
            pending: HashMap::new(),
        };
        let old = Instant::now() - Duration::from_secs(3);
        dw.push_event_at(PathBuf::from(r"C:\busy"), old);
        dw.push_event_at(PathBuf::from(r"C:\busy"), Instant::now());
        let (ready, _) = dw.poll_changed_dirs();
        assert_eq!(ready, vec![PathBuf::from(r"C:\busy")]);
    }
}
