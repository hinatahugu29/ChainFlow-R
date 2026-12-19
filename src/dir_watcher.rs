use eframe::egui;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const DEBOUNCE_DURATION: Duration = Duration::from_millis(300);
/// イベントが途切れなくても（大量コピー中など）この間隔で一度は反映する
const MAX_DEBOUNCE_WAIT: Duration = Duration::from_secs(2);

enum WatcherCmd {
    Sync(HashSet<PathBuf>),
    ClearFailed,
    /// 一時停止状態が変わったので監視を張り直す／外す
    Wake,
}

/// 一時停止の解除待ちを打ち切る時間（切断中 NAS の判定で監視スレッドが詰まっていても操作を止めない）
const PAUSE_ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// ファイル操作中の監視一時停止を管理する共有状態。
///
/// Windows では子フォルダを監視（ハンドルを保持）していると親フォルダのリネーム・移動が
/// 「アクセス拒否」で失敗する。アプリ内でリネーム・移動・削除する間は全監視を外してから実行する。
struct PauseShared {
    state: Mutex<PauseState>,
    cv: Condvar,
    cmd_tx: Sender<WatcherCmd>,
}

#[derive(Default)]
struct PauseState {
    /// 実行中の一時停止要求数
    count: usize,
    /// 監視スレッドが全ハンドルを解放済みか
    released: bool,
}

static PAUSE: Mutex<Option<Arc<PauseShared>>> = Mutex::new(None);

/// 監視の一時停止を解除するガード（drop で再開）
pub struct PauseGuard {
    shared: Option<Arc<PauseShared>>,
}

impl Drop for PauseGuard {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.take() {
            if let Ok(mut st) = shared.state.lock() {
                st.count = st.count.saturating_sub(1);
            }
            let _ = shared.cmd_tx.send(WatcherCmd::Wake);
        }
    }
}

/// フォルダ監視を一時停止し、監視ハンドルが解放されるまで（最大 2 秒）待つ。
/// 戻り値のガードを drop すると監視が再開される。ワーカースレッドから呼ぶこと。
pub fn pause_watching() -> PauseGuard {
    let shared = PAUSE.lock().ok().and_then(|g| g.clone());
    let Some(shared) = shared else {
        return PauseGuard { shared: None };
    };
    {
        let Ok(mut st) = shared.state.lock() else {
            return PauseGuard { shared: None };
        };
        st.count += 1;
        let _ = shared.cmd_tx.send(WatcherCmd::Wake);
        let deadline = Instant::now() + PAUSE_ACK_TIMEOUT;
        while !st.released {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match shared.cv.wait_timeout(st, deadline - now) {
                Ok((g, _)) => st = g,
                Err(_) => break,
            }
        }
    }
    PauseGuard {
        shared: Some(shared),
    }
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
        let pause_shared = Arc::new(PauseShared {
            state: Mutex::new(PauseState::default()),
            cv: Condvar::new(),
            cmd_tx: cmd_tx.clone(),
        });
        let thread_pause = pause_shared.clone();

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
                let mut latest_desired: HashSet<PathBuf> = HashSet::new();
                let is_paused = |shared: &PauseShared| {
                    shared.state.lock().map(|st| st.count > 0).unwrap_or(false)
                };

                while let Ok(cmd) = cmd_rx.recv() {
                    // キューに溜まったコマンドはまとめて処理し、最新の監視対象だけを反映する
                    let mut cmds = vec![cmd];
                    while let Ok(next_cmd) = cmd_rx.try_recv() {
                        cmds.push(next_cmd);
                    }
                    for c in cmds {
                        match c {
                            WatcherCmd::ClearFailed => failed.clear(),
                            WatcherCmd::Sync(d) => latest_desired = d,
                            WatcherCmd::Wake => {}
                        }
                    }

                    if is_paused(&thread_pause) || watcher.is_none() {
                        if let Some(w) = watcher.as_mut() {
                            for dir in watched.drain() {
                                let _ = w.unwatch(&dir);
                            }
                        }
                        watched.clear();
                        if let Ok(mut st) = thread_pause.state.lock() {
                            st.released = true;
                        }
                        thread_pause.cv.notify_all();
                        continue;
                    }
                    if let Ok(mut st) = thread_pause.state.lock() {
                        st.released = false;
                    }
                    let Some(w) = watcher.as_mut() else {
                        continue;
                    };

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
                        // 張り直し中に一時停止要求が来たら、ハンドルを増やさず次のループで解放する
                        if is_paused(&thread_pause) {
                            let _ = thread_pause.cmd_tx.send(WatcherCmd::Wake);
                            break;
                        }
                        if !watched.contains(dir) && !failed.contains(dir) {
                            if dir.is_dir() && w.watch(dir, RecursiveMode::NonRecursive).is_ok() {
                                watched.insert(dir.clone());
                            } else {
                                failed.insert(dir.clone());
                            }
                        }
                    }
                }
            })
            .is_ok();

        if spawned {
            if let Ok(mut g) = PAUSE.lock() {
                *g = Some(pause_shared);
            }
        }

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

    /// 子フォルダの監視中は親フォルダをリネームできず、一時停止すればできることを確認する
    #[cfg(windows)]
    #[test]
    fn pause_releases_handles_so_parent_can_be_renamed() {
        let root = std::env::temp_dir().join(format!("chainflow_r_watch_pause_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let parent = root.join("A");
        let child = parent.join("B");
        std::fs::create_dir_all(&child).unwrap();

        let mut dw = DirWatcher::new(egui::Context::default());
        dw.sync_watched_dirs(&HashSet::from([child.clone()]));

        // 監視が張られるまで待つ（張られていれば親のリネームが拒否される）
        let renamed = root.join("A2");
        let mut blocked = false;
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(50));
            if std::fs::rename(&parent, &renamed).is_err() {
                blocked = true;
                break;
            }
            std::fs::rename(&renamed, &parent).unwrap();
        }
        assert!(blocked, "watching the child should block renaming the parent");

        {
            let _guard = pause_watching();
            std::fs::rename(&parent, &renamed).expect("rename while paused");
            std::fs::rename(&renamed, &parent).unwrap();
        }

        // 再開後は再び監視される
        let mut blocked_again = false;
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(50));
            if std::fs::rename(&parent, &renamed).is_err() {
                blocked_again = true;
                break;
            }
            std::fs::rename(&renamed, &parent).unwrap();
        }
        assert!(blocked_again, "watching should resume after the guard is dropped");

        dw.sync_watched_dirs(&HashSet::new());
        drop(dw);
        let _guard = pause_watching();
        let _ = std::fs::remove_dir_all(&root);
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
