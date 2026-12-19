use crate::runtime::Runtime;
use calamine::{open_workbook_auto, Data, Reader};
use eframe::egui;
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;
use zip::ZipArchive;

use crate::archive::decode_zip_entry_name;

/// テキストプレビューの最大読み込みバイト数（512 KB）
pub const MAX_TEXT_PREVIEW_BYTES: usize = 512 * 1024;
const MAX_TABLE_ROWS: usize = 120;
const MAX_TABLE_COLS: usize = 30;
const MAX_EXCEL_SHEETS: usize = 12;
const MAX_ZIP_ENTRIES: usize = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipPreviewEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetPreview {
    pub name: String,
    pub rows: Vec<Vec<String>>,
    pub total_rows: usize,
    pub total_cols: usize,
    /// false のシートは名前だけ分かっている状態（タブを選んだ時に読み込む）
    pub loaded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewContent {
    Empty,
    Loading,
    Directory,
    Thumbnail {
        width: usize,
        height: usize,
        rgba: Vec<u8>,
        ext: String,
        /// 画像ファイルを縮小表示している場合の元サイズ（Shell サムネイルの場合は None）
        original_size: Option<(u32, u32)>,
    },
    Text {
        content: String,
        truncated: bool,
    },
    Table {
        sheets: Vec<SheetPreview>,
        active_sheet: usize,
    },
    Zip {
        entries: Vec<ZipPreviewEntry>,
        total_entries: usize,
        total_size: u64,
    },
    Unsupported {
        ext: String,
    },
    Error(String),
}

enum PreviewResult {
    Content {
        generation: u64,
        content: PreviewContent,
    },
    /// Excel の 2 枚目以降のシートを選んだ時に追加で読み込んだ結果
    Sheet {
        generation: u64,
        index: usize,
        sheet: Result<SheetPreview, String>,
    },
}

pub struct PreviewCache {
    current_path: Option<PathBuf>,
    /// 毎フレームの描画で大きな RGBA や表データを複製しないよう Arc で共有する
    content: Arc<PreviewContent>,
    generation: u64,
    tx: Sender<PreviewResult>,
    rx: Receiver<PreviewResult>,
    thumb_texture: Option<(u64, egui::TextureHandle)>,
    /// 読み込み中のシート番号（同じシートを何度もクリックしても二重に読まないため）
    loading_sheets: HashSet<usize>,
    /// バックグラウンド側から最新世代を参照し、追い越された読み込みを始める前に打ち切るための共有値
    latest_generation: Arc<AtomicU64>,
}

impl Default for PreviewCache {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            current_path: None,
            content: Arc::new(PreviewContent::Empty),
            generation: 0,
            tx,
            rx,
            thumb_texture: None,
            loading_sheets: HashSet::new(),
            latest_generation: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl PreviewCache {
    pub fn content(&self) -> Arc<PreviewContent> {
        self.content.clone()
    }

    /// 表示するシートを切り替える。まだ読み込んでいない Excel シートならバックグラウンドで読み込む
    pub fn set_active_sheet(&mut self, idx: usize, rt: &Runtime, ctx: &egui::Context) {
        let mut needs_load: Option<String> = None;
        if let PreviewContent::Table {
            sheets,
            active_sheet,
        } = Arc::make_mut(&mut self.content)
        {
            if let Some(sheet) = sheets.get(idx) {
                *active_sheet = idx;
                if !sheet.loaded && !self.loading_sheets.contains(&idx) {
                    needs_load = Some(sheet.name.clone());
                }
            }
        }
        let (Some(sheet_name), Some(path)) = (needs_load, self.current_path.clone()) else {
            return;
        };
        self.loading_sheets.insert(idx);
        let gen = self.generation;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        rt.spawn_for_path(&path.clone(), move || {
            let sheet = read_excel_sheet(&path, &sheet_name);
            let _ = tx.send(PreviewResult::Sheet {
                generation: gen,
                index: idx,
                sheet,
            });
            ctx.request_repaint();
        });
    }

    pub fn thumbnail_texture(&mut self, ctx: &egui::Context) -> Option<&egui::TextureHandle> {
        let gen = self.generation;
        if let PreviewContent::Thumbnail {
            width,
            height,
            rgba,
            ..
        } = &*self.content
        {
            let needs_upload = self
                .thumb_texture
                .as_ref()
                .is_none_or(|(cached_gen, _)| *cached_gen != gen);
            if needs_upload {
                let image = egui::ColorImage::from_rgba_unmultiplied([*width, *height], rgba);
                let handle = ctx.load_texture(
                    format!("shell_thumb_{}", gen),
                    image,
                    egui::TextureOptions::LINEAR,
                );
                self.thumb_texture = Some((gen, handle));
            }
            self.thumb_texture.as_ref().map(|(_, h)| h)
        } else {
            None
        }
    }

    pub fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.latest_generation
            .store(self.generation, Ordering::Relaxed);
        self.current_path = None;
        self.content = Arc::new(PreviewContent::Empty);
        self.thumb_texture = None;
        self.loading_sheets.clear();
    }

    /// バックグラウンドで完了したプレビュー読み込み結果を反映する
    pub fn poll(&mut self) {
        while let Ok(res) = self.rx.try_recv() {
            match res {
                PreviewResult::Content {
                    generation,
                    content,
                } if generation == self.generation => {
                    self.content = Arc::new(content);
                    self.thumb_texture = None;
                }
                PreviewResult::Sheet {
                    generation,
                    index,
                    sheet,
                } if generation == self.generation => {
                    self.loading_sheets.remove(&index);
                    if let PreviewContent::Table { sheets, .. } = Arc::make_mut(&mut self.content) {
                        if let Some(slot) = sheets.get_mut(index) {
                            match sheet {
                                Ok(s) => *slot = s,
                                Err(e) => {
                                    // 失敗したシートはエラー内容を 1 行の表として見せ、再読込を繰り返さない
                                    slot.rows = vec![vec![e]];
                                    slot.loaded = true;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// 対象パスが変わった時だけバックグラウンドで非同期読み込みを開始する
    pub fn request_update(&mut self, path: Option<&Path>, rt: &Runtime, ctx: &egui::Context) {
        self.poll();

        let same = match (&self.current_path, path) {
            (Some(a), Some(b)) => a.as_path() == b,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }

        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;
        self.latest_generation.store(gen, Ordering::Relaxed);
        self.current_path = path.map(Path::to_path_buf);
        self.thumb_texture = None;
        self.loading_sheets.clear();

        match path {
            None => {
                self.content = Arc::new(PreviewContent::Empty);
            }
            Some(p) => {
                let path_buf = p.to_path_buf();
                self.content = Arc::new(PreviewContent::Loading);
                let tx = self.tx.clone();
                let ctx_clone = ctx.clone();
                let latest = self.latest_generation.clone();
                rt.spawn_for_path(&path_buf.clone(), move || {
                    // カーソルを素早く動かした時に、途中の項目まで重い読み込み（ネットワーク越し等）をしないよう
                    // 少し待ってからまだ最新の要求かを確認する
                    std::thread::sleep(Duration::from_millis(80));
                    if latest.load(Ordering::Relaxed) != gen {
                        return;
                    }
                    let content = load_preview_content(&path_buf);
                    let _ = tx.send(PreviewResult::Content {
                        generation: gen,
                        content,
                    });
                    ctx_clone.request_repaint();
                });
            }
        }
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
            | "sql"
    )
}

pub fn is_excel_ext(ext: &str) -> bool {
    matches!(ext, "xlsx" | "xls" | "xlsm" | "xlsb" | "ods")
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
        if let Some(content) = load_image_preview(path, &ext) {
            return content;
        }
        // デコードできない画像（破損・特殊形式）は下の Shell サムネイルへフォールバックする
    }

    if ext == "zip" {
        return read_zip_preview(path);
    }

    if ext == "csv" || ext == "tsv" {
        let sep = if ext == "tsv" { '\t' } else { ',' };
        return read_delimited_table_preview(path, sep);
    }

    if is_excel_ext(&ext) {
        return read_excel_preview(path);
    }

    if ext == "docx" {
        return read_docx_preview(path);
    }

    if is_text_ext(&ext) {
        return read_text_preview(path, MAX_TEXT_PREVIEW_BYTES);
    }

    // PDF / PowerPoint / 動画などは Windows Shell サムネイルを試みる
    #[cfg(windows)]
    if let Some((width, height, rgba)) = load_windows_shell_thumbnail(path, 512) {
        return PreviewContent::Thumbnail {
            width,
            height,
            rgba,
            ext,
            original_size: None,
        };
    }

    PreviewContent::Unsupported { ext }
}

fn decode_text_bytes(buf: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(buf) {
        return s.strip_prefix('\u{FEFF}').unwrap_or(s).to_string();
    }
    let (decoded, _, _) = encoding_rs::SHIFT_JIS.decode(buf);
    decoded.into_owned()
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

    let content = decode_text_bytes(&buf);
    PreviewContent::Text { content, truncated }
}

pub fn read_zip_preview(path: &Path) -> PreviewContent {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) => return PreviewContent::Error(format!("ZIP 読み込み失敗: {}", e)),
    };
    let mut archive = match ZipArchive::new(file) {
        Ok(a) => a,
        Err(e) => return PreviewContent::Error(format!("無効な ZIP です: {}", e)),
    };

    let total_entries = archive.len();
    let mut entries = Vec::with_capacity(total_entries.min(MAX_ZIP_ENTRIES));
    let mut total_size = 0u64;

    for i in 0..total_entries {
        if let Ok(entry) = archive.by_index(i) {
            total_size = total_size.saturating_add(entry.size());
            if entries.len() < MAX_ZIP_ENTRIES {
                entries.push(ZipPreviewEntry {
                    name: decode_zip_entry_name(entry.name_raw()),
                    is_dir: entry.is_dir(),
                    size: entry.size(),
                });
            }
        }
    }

    PreviewContent::Zip {
        entries,
        total_entries,
        total_size,
    }
}

/// 引用符対応のシンプルな CSV / TSV 行パーサ
pub fn parse_delimited_line(line: &str, sep: char) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(c);
            }
        } else if c == '"' && current.is_empty() {
            in_quotes = true;
        } else if c == sep {
            fields.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    fields.push(current);
    fields
}

pub fn read_delimited_table_preview(path: &Path, sep: char) -> PreviewContent {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) => return PreviewContent::Error(format!("読み込み失敗: {}", e)),
    };
    let mut buf = Vec::with_capacity(64 * 1024);
    if let Err(e) = file
        .by_ref()
        .take(MAX_TEXT_PREVIEW_BYTES as u64)
        .read_to_end(&mut buf)
    {
        return PreviewContent::Error(format!("読み込み失敗: {}", e));
    }

    let text = decode_text_bytes(&buf);
    let mut rows = Vec::new();
    let mut total_rows = 0usize;
    let mut max_cols = 0usize;

    for raw_line in text.lines() {
        total_rows += 1;
        if rows.len() < MAX_TABLE_ROWS {
            let mut cols = parse_delimited_line(raw_line, sep);
            max_cols = max_cols.max(cols.len());
            if cols.len() > MAX_TABLE_COLS {
                cols.truncate(MAX_TABLE_COLS);
            }
            rows.push(cols);
        }
    }

    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Table")
        .to_string();

    PreviewContent::Table {
        sheets: vec![SheetPreview {
            name,
            rows,
            total_rows,
            total_cols: max_cols,
            loaded: true,
        }],
        active_sheet: 0,
    }
}

fn format_excel_cell(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => {
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{:.0}", f)
            } else {
                format!("{}", f)
            }
        }
        Data::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
        Data::DateTime(dt) => format!("{}", dt),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(e) => format!("#{:?}", e),
    }
}

fn sheet_from_range(name: String, range: &calamine::Range<Data>) -> SheetPreview {
    let (total_rows, total_cols) = range.get_size();
    let rows = range
        .rows()
        .take(MAX_TABLE_ROWS)
        .map(|row| {
            row.iter()
                .take(MAX_TABLE_COLS)
                .map(format_excel_cell)
                .collect()
        })
        .collect();
    SheetPreview {
        name,
        rows,
        total_rows,
        total_cols,
        loaded: true,
    }
}

/// 行単位で読めない形式（xls / xlsb / ods）はシート全体をメモリへ展開するため、この大きさを超えたら読まない
const MAX_NON_STREAMING_EXCEL_BYTES: u64 = 40 * 1024 * 1024;

type Workbook = calamine::Sheets<std::io::BufReader<std::fs::File>>;

/// ブックを開く。行単位で読めない形式で大きすぎる場合は、読み込まずにエラーを返す
fn open_excel_workbook(path: &Path) -> Result<Workbook, String> {
    let streamable = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("xlsx") || e.eq_ignore_ascii_case("xlsm"));
    if !streamable {
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.len() > MAX_NON_STREAMING_EXCEL_BYTES {
                return Err(format!(
                    "ファイルが大きいためプレビューを省略しました（{:.0} MB）。",
                    meta.len() as f64 / 1024.0 / 1024.0
                ));
            }
        }
    }
    open_workbook_auto(path).map_err(|e| format!("Excel 読み込み失敗: {}", e))
}

/// 1 シート分のプレビューを作る。xlsx / xlsm はセルを先頭から順に読み、表示する行数に達したら
/// 打ち切る（巨大なシートでも全体をメモリへ展開しない）。それ以外の形式はシート全体を読む。
fn load_sheet_preview(workbook: &mut Workbook, name: &str) -> Result<SheetPreview, String> {
    if let calamine::Sheets::Xlsx(xlsx) = workbook {
        let mut reader = xlsx
            .worksheet_cells_reader(name)
            .map_err(|e| format!("シート「{}」を読み込めません: {}", name, e))?;
        let dims = reader.dimensions();
        let mut grid = StreamingGrid::new(dims.start, dims.end);
        while let Some(cell) = reader
            .next_cell()
            .map_err(|e| format!("シート「{}」を読み込めません: {}", name, e))?
        {
            let value: Data = cell.get_value().clone().into();
            if !grid.push(cell.get_position(), &value) {
                break;
            }
        }
        return Ok(grid.into_sheet(name.to_string()));
    }
    let range = workbook
        .worksheet_range(name)
        .map_err(|e| format!("シート「{}」を読み込めません: {}", name, e))?;
    Ok(sheet_from_range(name.to_string(), &range))
}

/// 行順に届くセルから、先頭 `MAX_TABLE_ROWS` 行 × `MAX_TABLE_COLS` 列の表を組み立てる
struct StreamingGrid {
    /// シートの使用範囲（`<dimension>` 要素。書き出したアプリによっては無い）
    declared: Option<((u32, u32), (u32, u32))>,
    origin: Option<(u32, u32)>,
    rows: Vec<Vec<String>>,
    max_row_seen: u32,
    max_col_seen: u32,
}

impl StreamingGrid {
    fn new(start: (u32, u32), end: (u32, u32)) -> Self {
        let declared =
            (end.0 > start.0 || end.1 > start.1 || start != (0, 0)).then_some((start, end));
        Self {
            declared,
            origin: declared.map(|(s, _)| s),
            rows: Vec::new(),
            max_row_seen: 0,
            max_col_seen: 0,
        }
    }

    /// セルを追加する。表示行数を超えたら `false`（読み込み終了）
    fn push(&mut self, (row, col): (u32, u32), value: &Data) -> bool {
        if matches!(value, Data::Empty) {
            return true;
        }
        // 使用範囲が不明な時は、最初の値の行と列 0 を起点にする
        let origin = *self.origin.get_or_insert((row, 0));
        if row < origin.0 || col < origin.1 {
            return true;
        }
        let r = (row - origin.0) as usize;
        let c = (col - origin.1) as usize;
        if r >= MAX_TABLE_ROWS {
            return false;
        }
        self.max_row_seen = self.max_row_seen.max(row);
        self.max_col_seen = self.max_col_seen.max(col);
        if c >= MAX_TABLE_COLS {
            return true;
        }
        while self.rows.len() <= r {
            self.rows.push(Vec::new());
        }
        let line = &mut self.rows[r];
        while line.len() < c {
            line.push(String::new());
        }
        line.push(format_excel_cell(value));
        true
    }

    fn into_sheet(self, name: String) -> SheetPreview {
        let (total_rows, total_cols) = match (self.declared, self.origin) {
            (Some((start, end)), _) => (
                (end.0 - start.0) as usize + 1,
                (end.1 - start.1) as usize + 1,
            ),
            // 使用範囲が不明で途中で打ち切った場合、総数は分からないので読めた範囲を示す
            (None, Some(origin)) if !self.rows.is_empty() => (
                (self.max_row_seen - origin.0) as usize + 1,
                (self.max_col_seen - origin.1) as usize + 1,
            ),
            _ => (0, 0),
        };
        // 列数を揃える（表描画が行ごとの長さ違いで崩れないように）
        let width = self.rows.iter().map(Vec::len).max().unwrap_or(0);
        let rows = self
            .rows
            .into_iter()
            .map(|mut r| {
                r.resize(width, String::new());
                r
            })
            .collect();
        SheetPreview {
            name,
            rows,
            total_rows,
            total_cols,
            loaded: true,
        }
    }
}

/// Excel のプレビュー。シートを丸ごと読むと巨大なブックでメモリと時間を使うため、
/// 最初に読めたシートだけを読み込み、残りは名前だけ持っておいてタブ選択時に読み込む。
pub fn read_excel_preview(path: &Path) -> PreviewContent {
    let mut workbook = match open_excel_workbook(path) {
        Ok(wb) => wb,
        Err(e) => return PreviewContent::Error(e),
    };

    let sheet_names: Vec<String> = workbook
        .sheet_names()
        .into_iter()
        .take(MAX_EXCEL_SHEETS)
        .collect();

    let mut sheets = Vec::new();
    let mut active_sheet = None;
    for name in sheet_names {
        if active_sheet.is_none() {
            // 先頭から順に、実際に読めた最初のシートを表示対象にする（グラフシート等は読めない）
            if let Ok(sheet) = load_sheet_preview(&mut workbook, &name) {
                active_sheet = Some(sheets.len());
                sheets.push(sheet);
                continue;
            }
        }
        sheets.push(SheetPreview {
            name,
            rows: Vec::new(),
            total_rows: 0,
            total_cols: 0,
            loaded: false,
        });
    }

    match active_sheet {
        Some(active_sheet) => PreviewContent::Table {
            sheets,
            active_sheet,
        },
        None => PreviewContent::Error("表示可能なシートが見つかりません。".to_string()),
    }
}

/// 指定した 1 シートだけを読み込む（タブ切り替え時の遅延読み込み用）
pub fn read_excel_sheet(path: &Path, name: &str) -> Result<SheetPreview, String> {
    let mut workbook = open_excel_workbook(path)?;
    load_sheet_preview(&mut workbook, name)
}

/// `.docx` の `word/document.xml` から段落テキストを抜粋する
pub fn extract_docx_text_from_xml(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;

    while let Some(lt) = rest.find('<') {
        rest = &rest[lt + 1..];
        let Some(gt) = rest.find('>') else {
            break;
        };
        let tag = &rest[..gt];
        rest = &rest[gt + 1..];

        if tag == "/w:p" || tag.starts_with("w:br") {
            out.push('\n');
        } else if tag.starts_with("w:tab") {
            out.push('\t');
        } else if tag == "w:t" || tag.starts_with("w:t ") {
            if let Some(end) = rest.find("</w:t>") {
                let text = &rest[..end];
                out.push_str(&unescape_xml_entities(text));
                rest = &rest[end + 6..];
            }
        }
    }

    out.trim().to_string()
}

fn unescape_xml_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

pub fn read_docx_preview(path: &Path) -> PreviewContent {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) => return PreviewContent::Error(format!("Word 読み込み失敗: {}", e)),
    };
    let mut archive = match ZipArchive::new(file) {
        Ok(a) => a,
        Err(e) => return PreviewContent::Error(format!("無効な docx です: {}", e)),
    };
    let mut doc_xml = match archive.by_name("word/document.xml") {
        Ok(f) => f,
        Err(_) => return PreviewContent::Error("word/document.xml が見つかりません。".to_string()),
    };

    let mut xml_str = String::new();
    if let Err(e) = doc_xml
        .by_ref()
        .take((MAX_TEXT_PREVIEW_BYTES * 2) as u64)
        .read_to_string(&mut xml_str)
    {
        return PreviewContent::Error(format!("Word XML 読み込み失敗: {}", e));
    }

    let content = extract_docx_text_from_xml(&xml_str);
    if content.is_empty() {
        PreviewContent::Text {
            content: "(テキスト内容が空です)".to_string(),
            truncated: false,
        }
    } else {
        PreviewContent::Text {
            content,
            truncated: false,
        }
    }
}

/// 画像プレビューの最大辺（これより大きい画像は縮小してからテクスチャ化する）
const MAX_IMAGE_PREVIEW_DIM: u32 = 2048;

/// 画像をバックグラウンドスレッドでデコードし、表示用に縮小した RGBA を返す。
/// UI スレッドでのフル解像度デコード（巨大写真でのフリーズ・メモリ肥大）を避けるため。
fn load_image_preview(path: &Path, ext: &str) -> Option<PreviewContent> {
    let img = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let (orig_w, orig_h) = (img.width(), img.height());
    let img = if orig_w > MAX_IMAGE_PREVIEW_DIM || orig_h > MAX_IMAGE_PREVIEW_DIM {
        img.thumbnail(MAX_IMAGE_PREVIEW_DIM, MAX_IMAGE_PREVIEW_DIM)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Some(PreviewContent::Thumbnail {
        width: rgba.width() as usize,
        height: rgba.height() as usize,
        rgba: rgba.into_raw(),
        ext: ext.to_string(),
        original_size: Some((orig_w, orig_h)),
    })
}

/// Windows Shell (`IShellItemImageFactory`) で PDF / 動画 / Office 等のサムネイルを RGBA 取得する
#[cfg(windows)]
fn load_windows_shell_thumbnail(path: &Path, max_size: i32) -> Option<(usize, usize, Vec<u8>)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
        SIIGBF_THUMBNAILONLY,
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let hbitmap = factory
            .GetImage(
                SIZE {
                    cx: max_size,
                    cy: max_size,
                },
                SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;

        let mut bmp = BITMAP::default();
        let got = GetObjectW(
            hbitmap.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&mut bmp as *mut BITMAP).cast()),
        );
        if got == 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 {
            let _ = DeleteObject(hbitmap.into());
            return None;
        }

        let w = bmp.bmWidth as usize;
        let h = bmp.bmHeight as usize;
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bmp.bmWidth,
                biHeight: -bmp.bmHeight, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut pixels = vec![0u8; w * h * 4];
        let hdc = CreateCompatibleDC(None);
        let lines = GetDIBits(
            hdc,
            hbitmap,
            0,
            h as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut bi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);
        let _ = DeleteObject(hbitmap.into());

        if lines == 0 {
            return None;
        }

        // BGRA -> RGBA（一部サムネイルは alpha=0 のため不透明補正）
        let all_alpha_zero = pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 0);
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            if all_alpha_zero {
                px[3] = 255;
            }
        }

        Some((w, h, pixels))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// インライン文字列だけを使った最小構成の .xlsx を作る
    fn write_test_xlsx(path: &Path, sheets: &[(&str, &[&str])]) {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let mut zw = zip::ZipWriter::new(File::create(path).unwrap());
        let opt = SimpleFileOptions::default();
        let mut put = |name: &str, body: String| {
            zw.start_file(name, opt).unwrap();
            zw.write_all(body.as_bytes()).unwrap();
        };
        let mut ct = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>"#,
        );
        let mut wb = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>"#,
        );
        let mut rels = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        );
        for (i, (name, cells)) in sheets.iter().enumerate() {
            let n = i + 1;
            ct.push_str(&format!(r#"<Override PartName="/xl/worksheets/sheet{n}.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#));
            wb.push_str(&format!(
                r#"<sheet name="{name}" sheetId="{n}" r:id="rId{n}"/>"#
            ));
            rels.push_str(&format!(r#"<Relationship Id="rId{n}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet{n}.xml"/>"#));
            let rows: String = cells
                .iter()
                .enumerate()
                .map(|(r, v)| {
                    format!(
                        r#"<row r="{0}"><c r="A{0}" t="inlineStr"><is><t>{1}</t></is></c></row>"#,
                        r + 1,
                        v
                    )
                })
                .collect();
            put(
                &format!("xl/worksheets/sheet{n}.xml"),
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows}</sheetData></worksheet>"#
                ),
            );
        }
        ct.push_str("</Types>");
        wb.push_str("</sheets></workbook>");
        rels.push_str("</Relationships>");
        put("[Content_Types].xml", ct);
        put("_rels/.rels", r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#.to_string());
        put("xl/workbook.xml", wb);
        put("xl/_rels/workbook.xml.rels", rels);
        zw.finish().unwrap();
    }

    #[test]
    fn huge_xlsx_sheet_is_read_only_up_to_the_preview_rows() {
        let dir = std::env::temp_dir().join(format!("chainflow_r_xlsx_big_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.xlsx");
        let values: Vec<String> = (0..60_000).map(|i| format!("v{}", i)).collect();
        let refs: Vec<&str> = values.iter().map(String::as_str).collect();
        write_test_xlsx(&path, &[("data", &refs)]);

        match read_excel_preview(&path) {
            PreviewContent::Table { sheets, .. } => {
                assert_eq!(sheets[0].rows.len(), MAX_TABLE_ROWS);
                assert_eq!(sheets[0].rows[0], vec!["v0".to_string()]);
                assert_eq!(
                    sheets[0].rows[MAX_TABLE_ROWS - 1],
                    vec![format!("v{}", MAX_TABLE_ROWS - 1)]
                );
            }
            other => panic!("unexpected: {:?}", other),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn streaming_grid_uses_declared_range_and_pads_gaps() {
        // <dimension ref="B2:F100000"> 相当
        let mut g = StreamingGrid::new((1, 1), (99_999, 5));
        assert!(g.push((1, 1), &Data::String("h1".into())));
        assert!(g.push((1, 3), &Data::String("h3".into())));
        assert!(g.push((3, 2), &Data::Int(7)));
        assert!(
            !g.push((1 + MAX_TABLE_ROWS as u32, 1), &Data::Int(1)),
            "stops past preview rows"
        );
        let sheet = g.into_sheet("s".into());
        assert_eq!(sheet.total_rows, 99_999);
        assert_eq!(sheet.total_cols, 5);
        assert_eq!(
            sheet.rows[0],
            vec!["h1".to_string(), String::new(), "h3".to_string()]
        );
        assert_eq!(sheet.rows[1], vec![String::new(); 3]);
        assert_eq!(
            sheet.rows[2],
            vec![String::new(), "7".to_string(), String::new()]
        );
    }

    #[test]
    fn oversized_non_streaming_workbook_is_skipped() {
        let dir = std::env::temp_dir().join(format!("chainflow_r_xls_big_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("huge.xls");
        File::create(&path)
            .unwrap()
            .set_len(MAX_NON_STREAMING_EXCEL_BYTES + 1)
            .unwrap();
        match read_excel_preview(&path) {
            PreviewContent::Error(msg) => assert!(msg.contains("大きい"), "{}", msg),
            other => panic!("unexpected: {:?}", other),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn excel_preview_loads_other_sheets_on_demand() {
        let dir = std::env::temp_dir().join(format!("chainflow_r_xlsx_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("book.xlsx");
        write_test_xlsx(
            &path,
            &[("一枚目", &["a1", "a2"]), ("二枚目", &["b1", "b2", "b3"])],
        );

        // 最初のシートだけが読み込まれ、2 枚目は名前だけ
        match read_excel_preview(&path) {
            PreviewContent::Table {
                sheets,
                active_sheet,
            } => {
                assert_eq!(active_sheet, 0);
                assert_eq!(sheets.len(), 2);
                assert!(sheets[0].loaded);
                assert_eq!(
                    sheets[0].rows,
                    vec![vec!["a1".to_string()], vec!["a2".to_string()]]
                );
                assert_eq!(sheets[1].name, "二枚目");
                assert!(!sheets[1].loaded);
                assert!(sheets[1].rows.is_empty());
            }
            other => panic!("unexpected: {:?}", other),
        }

        // タブを選ぶとバックグラウンドで読み込まれる
        let rt = Runtime::new().unwrap();
        let ctx = egui::Context::default();
        let mut cache = PreviewCache::default();
        cache.request_update(Some(&path), &rt, &ctx);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while matches!(*cache.content(), PreviewContent::Loading) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
            cache.poll();
        }
        cache.set_active_sheet(1, &rt, &ctx);
        loop {
            cache.poll();
            if let PreviewContent::Table {
                sheets,
                active_sheet,
            } = &*cache.content()
            {
                assert_eq!(*active_sheet, 1);
                if sheets[1].loaded {
                    assert_eq!(sheets[1].total_rows, 3);
                    assert_eq!(sheets[1].rows[2], vec!["b3".to_string()]);
                    break;
                }
            }
            assert!(std::time::Instant::now() < deadline, "sheet was not loaded");
            std::thread::sleep(Duration::from_millis(20));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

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
    fn parse_delimited_line_handles_quotes_and_commas() {
        let fields = parse_delimited_line("\"Hello, World\",123,\"He said \"\"Hi\"\"\"", ',');
        assert_eq!(fields, vec!["Hello, World", "123", "He said \"Hi\""]);
    }

    #[test]
    fn extract_docx_text_parses_paragraphs_and_entities() {
        let xml = r#"<w:document><w:body><w:p><w:r><w:t>Hello &amp; World</w:t></w:r></w:p><w:p><w:r><w:t>2行目</w:t></w:r></w:p></w:body></w:document>"#;
        assert_eq!(extract_docx_text_from_xml(xml), "Hello & World\n2行目");
    }

    #[test]
    fn preview_cache_starts_empty() {
        let cache = PreviewCache::default();
        assert_eq!(*cache.content(), PreviewContent::Empty);
    }

    #[test]
    fn large_images_are_downscaled_in_background_loader() {
        let dir = std::env::temp_dir().join(format!("chainflow_r_img_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wide.png");
        image::RgbaImage::new(4000, 100).save(&path).unwrap();

        match load_preview_content(&path) {
            PreviewContent::Thumbnail {
                width,
                height,
                rgba,
                original_size,
                ..
            } => {
                assert!(width <= MAX_IMAGE_PREVIEW_DIM as usize);
                assert_eq!(rgba.len(), width * height * 4);
                assert_eq!(original_size, Some((4000, 100)));
            }
            other => panic!("unexpected preview: {:?}", other),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
