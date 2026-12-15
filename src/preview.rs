use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// テキストプレビューの最大読み込みバイト数（512 KB）
pub const MAX_TEXT_PREVIEW_BYTES: usize = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewContent {
    Empty,
    Directory,
    Image { uri: String },
    Text { content: String, truncated: bool },
    Unsupported { ext: String },
    Error(String),
}

pub struct PreviewCache {
    current_path: Option<PathBuf>,
    content: PreviewContent,
}

impl Default for PreviewCache {
    fn default() -> Self {
        Self {
            current_path: None,
            content: PreviewContent::Empty,
        }
    }
}

impl PreviewCache {
    pub fn content(&self) -> &PreviewContent {
        &self.content
    }

    pub fn invalidate(&mut self) {
        self.current_path = None;
        self.content = PreviewContent::Empty;
    }

    /// 対象パスが変わった時だけファイルを読み込み、キャッシュを更新する。
    pub fn update(&mut self, path: Option<&Path>) {
        let same = match (&self.current_path, path) {
            (Some(a), Some(b)) => a.as_path() == b,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }

        self.current_path = path.map(Path::to_path_buf);
        self.content = match path {
            None => PreviewContent::Empty,
            Some(p) => load_preview_content(p),
        };
    }
}

pub fn is_image_ext(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
}

pub fn is_text_ext(ext: &str) -> bool {
    matches!(
        ext,
        "txt"
            | "rs"
            | "toml"
            | "py"
            | "js"
            | "ts"
            | "tsx"
            | "jsx"
            | "json"
            | "md"
            | "c"
            | "cpp"
            | "h"
            | "hpp"
            | "sh"
            | "bat"
            | "ps1"
            | "yaml"
            | "yml"
            | "xml"
            | "html"
            | "css"
            | "ini"
            | "cfg"
            | "log"
    )
}

pub fn load_preview_content(path: &Path) -> PreviewContent {
    if path.is_dir() {
        return PreviewContent::Directory;
    }
    if !path.is_file() {
        return PreviewContent::Error("ファイルが見つかりません。".to_string());
    }

    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();

    if is_image_ext(&ext) {
        let uri = format!("file:///{}", path.to_string_lossy().replace('\\', "/"));
        return PreviewContent::Image { uri };
    }

    if is_text_ext(&ext) {
        return read_text_preview(path, MAX_TEXT_PREVIEW_BYTES);
    }

    PreviewContent::Unsupported { ext }
}

pub fn read_text_preview(path: &Path, max_bytes: usize) -> PreviewContent {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) => return PreviewContent::Error(format!("読み込み失敗: {}", e)),
    };

    let mut buf = Vec::with_capacity(max_bytes.min(64 * 1024));
    let mut handle = file.by_ref().take((max_bytes + 1) as u64);
    if let Err(e) = handle.read_to_end(&mut buf) {
        return PreviewContent::Error(format!("読み込み失敗: {}", e));
    }

    let truncated = buf.len() > max_bytes;
    if truncated {
        buf.truncate(max_bytes);
    }

    // NULバイトを含む場合はバイナリ扱い
    if buf.iter().take(8192).any(|&b| b == 0) {
        return PreviewContent::Error("バイナリファイルのためプレビューできません。".to_string());
    }

    let content = String::from_utf8_lossy(&buf).into_owned();
    PreviewContent::Text { content, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_preview_truncates_large_files() {
        let tmp = std::env::temp_dir().join("chainflow_r_preview_test.txt");
        let data = "a".repeat(2048);
        std::fs::write(&tmp, &data).expect("write temp file");

        let res = read_text_preview(&tmp, 1024);
        let _ = std::fs::remove_file(&tmp);

        match res {
            PreviewContent::Text { content, truncated } => {
                assert!(truncated);
                assert_eq!(content.len(), 1024);
            }
            other => panic!("unexpected preview content: {:?}", other),
        }
    }

    #[test]
    fn preview_cache_reuses_loaded_content() {
        let mut cache = PreviewCache::default();
        assert_eq!(cache.content(), &PreviewContent::Empty);
        cache.update(None);
        assert_eq!(cache.content(), &PreviewContent::Empty);
    }
}
