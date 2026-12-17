//! バックグラウンド処理の実行器。
//!
//! 以前は tokio を使っていたが、実際に使っていたのは「ブロッキング処理を別スレッドで動かす」ことだけだったため、
//! 依存とバイナリサイズを減らすために標準スレッドだけの軽量な実装へ置き換えた。

/// ブロッキング処理（ファイル I/O・圧縮・プレビュー生成など）を専用スレッドで実行する
#[derive(Clone, Copy, Debug, Default)]
pub struct Runtime;

impl Runtime {
    pub fn new() -> std::io::Result<Self> {
        Ok(Self)
    }

    /// クロージャを新しいワーカースレッドで実行する（完了は呼び出し側がチャネル等で受け取る）
    pub fn spawn_blocking<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        if let Err(e) = std::thread::Builder::new()
            .name("chainflow-worker".to_string())
            .spawn(f)
        {
            eprintln!("ワーカースレッドを起動できませんでした: {}", e);
        }
    }
}
