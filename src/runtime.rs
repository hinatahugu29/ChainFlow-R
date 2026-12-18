//! バックグラウンド処理の実行器。
//!
//! 標準スレッドによる固定サイズワーカープールでブロッキング処理（ディレクトリ列挙・
//! ファイル操作・圧縮・プレビュー生成など）を実行する。
//! 呼び出しごとに無制限に OS スレッドを増やさないことで、多数のペインを一斉更新した際の
//! SMB サーバーへの同時接続爆発を防ぐ。

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

type Job = Box<dyn FnOnce() + Send + 'static>;

/// 固定数のワーカースレッドを共有する軽量ブロッキング実行器
#[derive(Clone, Debug)]
pub struct Runtime {
    tx: Sender<Job>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new().expect("failed to initialize worker pool")
    }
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
        let count = worker_count.max(1);
        let (tx, rx) = mpsc::channel::<Job>();
        let shared_rx = Arc::new(Mutex::new(rx));

        for idx in 0..count {
            let rx_clone = Arc::clone(&shared_rx);
            std::thread::Builder::new()
                .name(format!("chainflow-worker-{}", idx))
                .spawn(move || loop {
                    let job = {
                        let Ok(guard) = rx_clone.lock() else {
                            break;
                        };
                        guard.recv()
                    };
                    match job {
                        Ok(task) => task(),
                        Err(_) => break,
                    }
                })?;
        }

        Ok(Self { tx })
    }

    /// クロージャをワーカープールのキューへ投入する（完了は呼び出し側がチャネル等で受け取る）
    pub fn spawn_blocking<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        if let Err(e) = self.tx.send(Box::new(f)) {
            eprintln!("ワーカープールへジョブを投入できませんでした: {}", e);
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
}
