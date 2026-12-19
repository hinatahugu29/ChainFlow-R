//! バックグラウンド処理の実行器。
//!
//! 処理の性質ごとに実行先を分け、どれかが詰まっても他を巻き込まないようにする。
//! - **ローカル用プール**（`spawn_blocking`）: ローカルのフォルダ列挙・プレビュー・パス判定など短い処理
//! - **ネットワーク用プール**（`spawn_for_path` でネットワークパスの時）: SMB の列挙など。
//!   切断中の NAS で数十秒ブロックしても、ローカルの閲覧は止まらない
//! - **専用スレッド**（`spawn_long`）: コピー・移動・削除・圧縮・PDF 変換など、ユーザー操作起点の
//!   長時間処理。プールを占有して一覧更新を止めないよう、操作ごとに専用スレッドで実行する
//!
//! プールは固定スレッド数なので、多数のペインを一斉更新しても SMB サーバーへの同時接続は増えすぎない。
//! いずれの実行先でも処理中のパニックは捕捉し、ワーカースレッドが失われないようにする。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

type Job = Box<dyn FnOnce() + Send + 'static>;

/// 固定数のワーカースレッドを共有する軽量ブロッキング実行器
#[derive(Clone, Debug)]
pub struct Runtime {
    local_tx: Sender<Job>,
    network_tx: Sender<Job>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new().expect("failed to initialize worker pool")
    }
}

/// パニックを捕捉してジョブを実行する（捕捉できた場合は `false`）
pub fn run_catching(job: impl FnOnce()) -> bool {
    catch_unwind(AssertUnwindSafe(job)).is_ok()
}

fn start_pool(name: &str, count: usize) -> std::io::Result<Sender<Job>> {
    let count = count.max(1);
    let (tx, rx) = mpsc::channel::<Job>();
    let shared_rx = Arc::new(Mutex::new(rx));

    for idx in 0..count {
        let rx_clone = Arc::clone(&shared_rx);
        std::thread::Builder::new()
            .name(format!("chainflow-{}-{}", name, idx))
            .spawn(move || loop {
                let job = {
                    // ジョブ実行中はロックを持たないので poison はほぼ起きないが、起きても続行する
                    let guard = match rx_clone.lock() {
                        Ok(g) => g,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    guard.recv()
                };
                match job {
                    Ok(task) => {
                        if !run_catching(task) {
                            crate::applog::error(
                                "バックグラウンド処理でパニックが発生しました（スレッドは継続）",
                            );
                        }
                    }
                    Err(_) => break,
                }
            })?;
    }
    Ok(tx)
}

impl Runtime {
    pub fn new() -> std::io::Result<Self> {
        let worker_count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(4, 8);
        Self::with_workers(worker_count)
    }

    pub fn with_workers(worker_count: usize) -> std::io::Result<Self> {
        Ok(Self {
            local_tx: start_pool("worker", worker_count)?,
            // SMB サーバーへの同時接続を抑えつつ、1 つの切断ドライブで全滅しない程度の数
            network_tx: start_pool("net", 4)?,
        })
    }

    /// ローカル用プールへ短い処理を投入する（完了は呼び出し側がチャネル等で受け取る）
    pub fn spawn_blocking<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        if let Err(e) = self.local_tx.send(Box::new(f)) {
            crate::applog::error(&format!(
                "ワーカープールへジョブを投入できませんでした: {}",
                e
            ));
        }
    }

    /// 対象パスがネットワーク上ならネットワーク用プール、それ以外はローカル用プールで実行する
    pub fn spawn_for_path<F>(&self, path: &Path, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        if crate::file_ops::is_network_path(path) {
            if let Err(e) = self.network_tx.send(Box::new(f)) {
                crate::applog::error(&format!(
                    "ネットワーク用プールへジョブを投入できませんでした: {}",
                    e
                ));
            }
        } else {
            self.spawn_blocking(f);
        }
    }

    /// ユーザー操作起点の長時間処理を専用スレッドで実行する（プールを占有しない）。
    /// パニックは捕捉し、`on_panic` を呼んで UI に失敗を伝える。
    pub fn spawn_long<F, P>(&self, name: &str, f: F, on_panic: P)
    where
        F: FnOnce() + Send + 'static,
        P: FnOnce() + Send + 'static,
    {
        let job = move || {
            if !run_catching(f) {
                on_panic();
            }
        };
        if let Err(e) = std::thread::Builder::new()
            .name(format!("chainflow-op-{}", name))
            .spawn(job)
        {
            // OS がスレッドを作れないほど資源が枯渇している時のみ（ジョブは spawn に消費されて戻らない）
            crate::applog::error(&format!("操作用スレッドを作成できませんでした: {}", e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn worker_pool_executes_all_submitted_jobs() {
        let rt = Runtime::with_workers(2).expect("pool");
        let counter = Arc::new(AtomicUsize::new(0));
        let (done_tx, done_rx) = mpsc::channel();

        for _ in 0..16 {
            let c = Arc::clone(&counter);
            let tx = done_tx.clone();
            rt.spawn_blocking(move || {
                c.fetch_add(1, Ordering::SeqCst);
                let _ = tx.send(());
            });
        }
        drop(done_tx);

        let mut received = 0;
        while done_rx.recv().is_ok() {
            received += 1;
        }
        assert_eq!(received, 16);
        assert_eq!(counter.load(Ordering::SeqCst), 16);
    }

    #[test]
    fn panicking_job_does_not_kill_the_pool() {
        let rt = Runtime::with_workers(1).expect("pool");
        rt.spawn_blocking(|| panic!("boom"));
        let (tx, rx) = mpsc::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(42);
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(42));
    }

    #[test]
    fn long_job_panic_invokes_handler() {
        let rt = Runtime::with_workers(1).expect("pool");
        let (tx, rx) = mpsc::channel();
        rt.spawn_long(
            "test",
            || panic!("boom"),
            move || {
                let _ = tx.send("panicked");
            },
        );
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)),
            Ok("panicked")
        );
    }

    #[test]
    fn blocked_network_pool_does_not_block_local_pool() {
        let rt = Runtime::with_workers(1).expect("pool");
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        // ネットワーク用プールを全部塞ぐ
        for _ in 0..4 {
            let r = release_rx.clone();
            rt.spawn_for_path(Path::new(r"\\offline-nas\share"), move || {
                let _ = r
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5));
            });
        }
        let (tx, rx) = mpsc::channel();
        rt.spawn_for_path(Path::new(r"C:\local"), move || {
            let _ = tx.send(1);
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(2)), Ok(1));
        drop(release_tx);
    }
}
