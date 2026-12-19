use crate::runtime::Runtime;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::types::AppMessage;

/// ZIP の日時（タイムゾーンなし・ローカル時刻として記録される）を SystemTime に変換する
fn zip_time_to_system(dt: zip::DateTime) -> Option<std::time::SystemTime> {
    use chrono::TimeZone;
    chrono::Local
        .with_ymd_and_hms(
            dt.year() as i32,
            dt.month() as u32,
            dt.day() as u32,
            dt.hour() as u32,
            dt.minute() as u32,
            dt.second() as u32,
        )
        .earliest()
        .map(std::time::SystemTime::from)
}

/// ファイルの更新日時を ZIP の日時（ローカル時刻）に変換する。ZIP で表せない 1980 年より前などは None
fn system_time_to_zip(t: std::time::SystemTime) -> Option<zip::DateTime> {
    use chrono::{Datelike, Timelike};
    let local: chrono::DateTime<chrono::Local> = t.into();
    zip::DateTime::from_date_and_time(
        u16::try_from(local.year()).ok()?,
        local.month() as u8,
        local.day() as u8,
        local.hour() as u8,
        local.minute() as u8,
        local.second() as u8,
    )
    .ok()
}

/// 展開したファイル／フォルダの更新日時を設定する（失敗しても展開自体は成功扱い）
fn set_path_modified(path: &Path, time: std::time::SystemTime, is_dir: bool) {
    let mut opts = std::fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        opts.access_mode(FILE_WRITE_ATTRIBUTES);
        if is_dir {
            opts.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = is_dir;
        opts.write(true);
    }
    if let Ok(f) = opts.open(path) {
        let _ = f.set_modified(time);
    }
}

/// 拡張子で先に絞り込み、該当する時だけフォルダか確認する
/// （右クリックメニュー表示中は毎フレーム呼ばれるため、無関係な項目で stat しない）
pub fn is_zip_file(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
        && !path.is_dir()
}

pub fn filter_zip_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths.iter().filter(|p| is_zip_file(p)).cloned().collect()
}

/// 選択パス群に対する既定の ZIP 出力パスを決定する（既存ファイルがあれば `_1.zip` 等で回避）
pub fn default_zip_output_path(paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    let parent = first.parent().unwrap_or_else(|| Path::new("."));
    let base_name = if paths.len() == 1 {
        if first.is_dir() {
            first
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("Archive")
        } else {
            first
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Archive")
        }
    } else {
        parent
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Archive")
    };

    let candidate = parent.join(format!("{}.zip", base_name));
    if !candidate.exists() {
        return Some(candidate);
    }
    for idx in 1..=9999 {
        let numbered = parent.join(format!("{}_{}.zip", base_name, idx));
        if !numbered.exists() {
            return Some(numbered);
        }
    }
    Some(parent.join(format!("{}_archive.zip", base_name)))
}

fn generate_unique_dir_path(base: &Path) -> PathBuf {
    if !base.exists() {
        return base.to_path_buf();
    }
    let parent = base.parent().unwrap_or_else(|| Path::new("."));
    let name = base
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("extracted");
    for idx in 1..=9999 {
        let candidate = parent.join(format!("{}_{}", name, idx));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{}_extracted", name))
}

/// ZIP エントリの生バイト列を UTF-8 優先・失敗時は Shift_JIS (CP932) でデコードする
pub fn decode_zip_entry_name(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    let (decoded, _, _) = encoding_rs::SHIFT_JIS.decode(raw);
    decoded.into_owned()
}

/// Zip Slip 対策：安全な相対パスへ正規化する（`..` やドライブ指定を含む場合は `None`）
pub fn sanitize_zip_rel_path(name: &str) -> Option<PathBuf> {
    let normalized = name.replace('\\', "/");
    let mut rel = PathBuf::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return None;
        }
        let safe = sanitize_windows_component(part);
        if safe.is_empty() {
            continue;
        }
        rel.push(safe);
    }
    if rel.as_os_str().is_empty() {
        None
    } else {
        Some(rel)
    }
}

/// Windows で作成できない名前を安全な名前へ置き換える
/// （`CON` / `NUL` / `COM1` 等の予約名、禁止文字、末尾のドット・空白）
fn sanitize_windows_component(part: &str) -> String {
    let replaced: String = part
        .chars()
        .map(|c| match c {
            '<' | '>' | '"' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    let trimmed = replaced.trim_end_matches(['.', ' ']).to_string();
    let stem = trimmed.split('.').next().unwrap_or("").to_ascii_uppercase();
    let is_reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if is_reserved {
        format!("_{}", trimmed)
    } else {
        trimmed
    }
}

fn collect_zip_items(src: &Path, base_prefix: &Path, out: &mut Vec<(PathBuf, String, bool)>) {
    let rel = src.strip_prefix(base_prefix).unwrap_or(src);
    let zip_name = rel.to_string_lossy().replace('\\', "/");

    // ジャンクション／ディレクトリリンクは辿らない（自己参照リンクでの無限再帰を防ぐ）
    let is_link = std::fs::symlink_metadata(src)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    if is_link && src.is_dir() {
        return;
    }

    if src.is_dir() {
        if !zip_name.is_empty() {
            out.push((
                src.to_path_buf(),
                format!("{}/", zip_name.trim_end_matches('/')),
                true,
            ));
        }
        if let Ok(rd) = std::fs::read_dir(src) {
            for entry in rd.flatten() {
                collect_zip_items(&entry.path(), base_prefix, out);
            }
        }
    } else if !zip_name.is_empty() {
        out.push((src.to_path_buf(), zip_name, false));
    }
}

/// 選択されたファイル／フォルダ群を 1 つの ZIP ファイルへ圧縮する
pub fn compress_paths_to_zip<F>(
    paths: &[PathBuf],
    dest_zip: &Path,
    cancel_flag: &AtomicBool,
    on_progress: F,
) -> Result<(), String>
where
    F: FnMut(usize, usize, &str),
{
    let result = compress_paths_to_zip_inner(paths, dest_zip, cancel_flag, on_progress);
    if result.is_err() {
        // 中断・エラー時に壊れた ZIP を残さない
        let _ = std::fs::remove_file(dest_zip);
    }
    result
}

fn compress_paths_to_zip_inner<F>(
    paths: &[PathBuf],
    dest_zip: &Path,
    cancel_flag: &AtomicBool,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(usize, usize, &str),
{
    let mut items: Vec<(PathBuf, String, bool)> = Vec::new();
    for p in paths {
        let base_prefix = p.parent().unwrap_or_else(|| Path::new(""));
        collect_zip_items(p, base_prefix, &mut items);
    }

    let total = items.len().max(1);
    let file = File::create(dest_zip).map_err(|e| {
        format!(
            "ZIP ファイルの作成に失敗しました ({}): {}",
            dest_zip.display(),
            e
        )
    })?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    for (idx, (src, zip_name, is_dir)) in items.iter().enumerate() {
        if cancel_flag.load(Ordering::Relaxed) {
            drop(writer);
            let _ = std::fs::remove_file(dest_zip);
            return Err("ZIP 圧縮が中断されました。".to_string());
        }

        let display_name = src
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(zip_name.as_str());
        on_progress(idx, total, display_name);

        let mut options = options;
        let meta = std::fs::metadata(src).ok();
        if let Some(dt) = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(system_time_to_zip)
        {
            options = options.last_modified_time(dt);
        }
        // 4 GiB 以上のファイルは ZIP64 が必要（指定しないと zip クレートが書き込み途中でエラーにする）
        if meta.as_ref().is_some_and(|m| needs_zip64(m.len())) {
            options = options.large_file(true);
        }
        if *is_dir {
            writer
                .add_directory(zip_name, options)
                .map_err(|e| format!("ディレクトリ追加失敗 ({}): {}", zip_name, e))?;
        } else {
            writer
                .start_file(zip_name, options)
                .map_err(|e| format!("ファイル追加失敗 ({}): {}", zip_name, e))?;
            let mut src_file =
                File::open(src).map_err(|e| format!("読み込み失敗 ({}): {}", src.display(), e))?;
            io::copy(&mut src_file, &mut writer)
                .map_err(|e| format!("書き込み失敗 ({}): {}", src.display(), e))?;
        }

        on_progress(idx + 1, total, display_name);
    }

    writer
        .finish()
        .map_err(|e| format!("ZIP の完了処理に失敗しました: {}", e))?;
    Ok(())
}

/// ZIP64 拡張が必要なサイズか（ZIP の 32bit サイズ欄に収まらない）
fn needs_zip64(len: u64) -> bool {
    len >= u32::MAX as u64
}

/// ZIP をスマート展開する：
/// - 直下が単一フォルダのみなら二重フォルダ化を防いで展開（既存フォルダと衝突する場合は `_1` へ展開）
/// - それ以外は `<ZIP名>` フォルダ（既存時は `_1`）を作成してその中へ展開
pub fn extract_zip_smart<F>(
    zip_path: &Path,
    cancel_flag: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(usize, usize, &str),
{
    let parent = zip_path.parent().unwrap_or_else(|| Path::new("."));
    let zip_stem = zip_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("extracted");

    let file = File::open(zip_path)
        .map_err(|e| format!("ZIP を開けませんでした ({}): {}", zip_path.display(), e))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| format!("無効な ZIP ファイルです ({}): {}", zip_path.display(), e))?;

    let entry_count = archive.len();
    let mut top_levels: HashSet<OsString> = HashSet::new();
    let mut has_nested_or_dir = false;

    for i in 0..entry_count {
        // by_index_raw は復号しないため、パスワード付きの項目でもエラーにならず中身を確認できる
        let entry = archive
            .by_index_raw(i)
            .map_err(|e| format!("ZIP エントリ読み込み失敗: {}", e))?;
        if entry.encrypted() {
            return Err(format!(
                "パスワード付きの ZIP には対応していません。エクスプローラーや 7-Zip などで展開してください: {}",
                zip_path.display()
            ));
        }
        let decoded = decode_zip_entry_name(entry.name_raw());
        let Some(rel) = sanitize_zip_rel_path(&decoded) else {
            continue;
        };
        let mut comps = rel.components();
        if let Some(first) = comps.next() {
            top_levels.insert(first.as_os_str().to_os_string());
            if comps.next().is_some() || entry.is_dir() {
                has_nested_or_dir = true;
            }
        }
    }

    let single_root_dir: Option<OsString> = if top_levels.len() == 1 && has_nested_or_dir {
        top_levels.into_iter().next()
    } else {
        None
    };

    // created_dir: 今回新しく作るフォルダ（中止・失敗時はこれを丸ごと削除して半端な状態を残さない）
    let (extract_root, strip_prefix, created_dir): (PathBuf, Option<OsString>, PathBuf) =
        match single_root_dir {
            Some(top_name) => {
                let direct_target = parent.join(&top_name);
                if !direct_target.exists() {
                    (parent.to_path_buf(), None, direct_target)
                } else {
                    let unique = generate_unique_dir_path(&direct_target);
                    (unique.clone(), Some(top_name), unique)
                }
            }
            None => {
                let unique = generate_unique_dir_path(&parent.join(zip_stem));
                (unique.clone(), None, unique)
            }
        };

    std::fs::create_dir_all(&extract_root).map_err(|e| {
        format!(
            "展開先フォルダの作成失敗 ({}): {}",
            extract_root.display(),
            e
        )
    })?;

    let result = extract_entries(
        &mut archive,
        &extract_root,
        strip_prefix.as_ref(),
        cancel_flag,
        &mut on_progress,
    );
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&created_dir);
    }
    result.map(|_| extract_root)
}

fn extract_entries<F>(
    archive: &mut ZipArchive<File>,
    extract_root: &Path,
    strip_prefix: Option<&OsString>,
    cancel_flag: &AtomicBool,
    on_progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(usize, usize, &str),
{
    let entry_count = archive.len();
    let total = entry_count.max(1);
    // フォルダの日時は中身を書き込むと更新されてしまうため、最後にまとめて設定する
    let mut dir_times: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    for i in 0..entry_count {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err("ZIP 展開が中断されました。".to_string());
        }

        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("ZIP エントリ読み込み失敗: {}", e))?;
        let decoded = decode_zip_entry_name(entry.name_raw());
        let Some(rel) = sanitize_zip_rel_path(&decoded) else {
            continue;
        };

        let effective_rel = if let Some(prefix) = strip_prefix {
            match rel.strip_prefix(Path::new(prefix)) {
                Ok(stripped) if !stripped.as_os_str().is_empty() => stripped.to_path_buf(),
                Ok(_) => continue,
                Err(_) => rel,
            }
        } else {
            rel
        };

        let out_path = extract_root.join(&effective_rel);
        let item_label = effective_rel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&decoded);
        on_progress(i, total, item_label);
        let modified = entry.last_modified().and_then(zip_time_to_system);

        if entry.is_dir() {
            std::fs::create_dir_all(&out_path)
                .map_err(|e| format!("フォルダ作成失敗 ({}): {}", out_path.display(), e))?;
            if let Some(t) = modified {
                dir_times.push((out_path.clone(), t));
            }
        } else {
            if let Some(p) = out_path.parent() {
                std::fs::create_dir_all(p)
                    .map_err(|e| format!("フォルダ作成失敗 ({}): {}", p.display(), e))?;
            }
            // 展開先は今回新しく作ったフォルダなので、既にある物は同じ ZIP 内の別項目。
            // 禁止文字の置換や大文字小文字違いで同名になった項目を上書きせず、別名で残す
            let out_path = if std::fs::symlink_metadata(&out_path).is_ok() {
                crate::file_ops::generate_unique_path(&out_path)
            } else {
                out_path
            };
            let mut out_file = File::create(&out_path)
                .map_err(|e| format!("ファイル作成失敗 ({}): {}", out_path.display(), e))?;
            io::copy(&mut entry, &mut out_file)
                .map_err(|e| format!("展開書き込み失敗 ({}): {}", out_path.display(), e))?;
            if let Some(t) = modified {
                let _ = out_file.set_modified(t);
            }
        }

        on_progress(i + 1, total, item_label);
    }

    // 深い階層から順に設定する（親より先に子を処理しても親の日時が書き換わらないように）
    dir_times.sort_by_key(|(p, _)| std::cmp::Reverse(p.components().count()));
    for (dir, t) in dir_times {
        set_path_modified(&dir, t, true);
    }
    Ok(())
}

pub fn spawn_compress_to_zip(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    op_id: u64,
    cancel_flag: Arc<AtomicBool>,
    paths: Vec<PathBuf>,
) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "zip",
        move || {
            let mut errors = Vec::new();
            let mut affected = HashSet::new();

            if let Some(dest_zip) = default_zip_output_path(&paths) {
                if let Some(parent) = dest_zip.parent() {
                    affected.insert(parent.to_path_buf());
                }
                if let Err(e) = compress_paths_to_zip(
                    &paths,
                    &dest_zip,
                    &cancel_flag,
                    |completed, total, item| {
                        let _ = tx.send(AppMessage::FileOperationProgress {
                            op_id,
                            completed,
                            total,
                            current_item: item.to_string(),
                        });
                    },
                ) {
                    errors.push(e);
                }
            }

            let _ = tx.send(AppMessage::FileOperationFinished {
                op_id: Some(op_id),
                affected_dirs: affected.into_iter().collect(),
                removed_paths: Vec::new(),
                restored_paths: Vec::new(),
                errors,
                undo_record: None,
            });
        },
        crate::file_ops::finish_on_panic(tx_panic, Some(op_id)),
    );
}

pub fn spawn_extract_zips(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    op_id: u64,
    cancel_flag: Arc<AtomicBool>,
    zip_paths: Vec<PathBuf>,
) {
    let tx_panic = tx.clone();
    rt.spawn_long(
        "unzip",
        move || {
            let mut errors = Vec::new();
            let mut affected = HashSet::new();
            let total_zips = zip_paths.len().max(1);

            for (z_idx, zip_path) in zip_paths.iter().enumerate() {
                if cancel_flag.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(parent) = zip_path.parent() {
                    affected.insert(parent.to_path_buf());
                }

                let zip_name = zip_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("archive.zip")
                    .to_string();

                if let Err(e) =
                    extract_zip_smart(zip_path, &cancel_flag, |completed, total, item| {
                        let label = if total_zips > 1 {
                            format!("[{}/{}] {} - {}", z_idx + 1, total_zips, zip_name, item)
                        } else {
                            item.to_string()
                        };
                        let _ = tx.send(AppMessage::FileOperationProgress {
                            op_id,
                            completed,
                            total,
                            current_item: label,
                        });
                    })
                {
                    errors.push(e);
                }
            }

            let _ = tx.send(AppMessage::FileOperationFinished {
                op_id: Some(op_id),
                affected_dirs: affected.into_iter().collect(),
                removed_paths: Vec::new(),
                restored_paths: Vec::new(),
                errors,
                undo_record: None,
            });
        },
        crate::file_ops::finish_on_panic(tx_panic, Some(op_id)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "chainflow_archive_{}_{}",
            label,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sanitize_rejects_zip_slip_paths() {
        assert!(sanitize_zip_rel_path("../evil.txt").is_none());
        assert!(sanitize_zip_rel_path("a/../../evil.txt").is_none());
        assert!(sanitize_zip_rel_path("C:\\Windows\\evil.txt").is_none());
        assert_eq!(
            sanitize_zip_rel_path("folder\\sub/file.txt"),
            Some(PathBuf::from("folder").join("sub").join("file.txt"))
        );
    }

    #[test]
    fn decode_zip_entry_name_handles_utf8_and_cp932() {
        assert_eq!(decode_zip_entry_name("テスト.txt".as_bytes()), "テスト.txt");
        let (sjis_bytes, _, _) = encoding_rs::SHIFT_JIS.encode("見積書.xlsx");
        assert_eq!(decode_zip_entry_name(&sjis_bytes), "見積書.xlsx");
    }

    #[test]
    fn compress_and_smart_extract_avoids_double_folder() {
        let root = make_temp_dir("smart");
        let folder = root.join("proj");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("hello.txt"), b"world").unwrap();

        let zip_path = root.join("proj.zip");
        let cancel = AtomicBool::new(false);
        compress_paths_to_zip(
            std::slice::from_ref(&folder),
            &zip_path,
            &cancel,
            |_, _, _| {},
        )
        .unwrap();
        assert!(zip_path.exists());

        // 元フォルダを削除してから展開 -> 二重フォルダ(proj/proj)にならず proj/hello.txt に展開されること
        std::fs::remove_dir_all(&folder).unwrap();
        extract_zip_smart(&zip_path, &cancel, |_, _, _| {}).unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.join("hello.txt")).unwrap(),
            "world"
        );

        // 既に proj/ がある状態で再展開 -> proj_1/hello.txt に衝突回避されること
        extract_zip_smart(&zip_path, &cancel, |_, _, _| {}).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("proj_1").join("hello.txt")).unwrap(),
            "world"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn smart_extract_creates_folder_for_multiple_loose_files() {
        let root = make_temp_dir("loose");
        let f1 = root.join("a.txt");
        let f2 = root.join("b.txt");
        std::fs::write(&f1, b"1").unwrap();
        std::fs::write(&f2, b"2").unwrap();

        let zip_path = root.join("bundle.zip");
        let cancel = AtomicBool::new(false);
        compress_paths_to_zip(&[f1, f2], &zip_path, &cancel, |_, _, _| {}).unwrap();

        extract_zip_smart(&zip_path, &cancel, |_, _, _| {}).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("bundle").join("a.txt")).unwrap(),
            "1"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("bundle").join("b.txt")).unwrap(),
            "2"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_roundtrip_preserves_modified_times() {
        let root = make_temp_dir("mtime");
        let folder = root.join("keep");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        let file = folder.join("sub").join("old.txt");
        std::fs::write(&file, b"x").unwrap();
        // 2015-06-15 12:34:56 頃（ローカル時刻）。ZIP の日時は 2 秒単位なので偶数秒にする
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_434_371_696);
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();
        set_path_modified(&folder.join("sub"), old, true);

        let zip_path = root.join("keep.zip");
        let cancel = AtomicBool::new(false);
        compress_paths_to_zip(
            std::slice::from_ref(&folder),
            &zip_path,
            &cancel,
            |_, _, _| {},
        )
        .unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        extract_zip_smart(&zip_path, &cancel, |_, _, _| {}).unwrap();

        let diff = |p: &Path| {
            let m = std::fs::metadata(p).unwrap().modified().unwrap();
            m.duration_since(old)
                .unwrap_or_else(|e| e.duration())
                .as_secs()
        };
        assert!(diff(&file) <= 2, "file mtime off by {}s", diff(&file));
        assert!(
            diff(&folder.join("sub")) <= 2,
            "dir mtime off by {}s",
            diff(&folder.join("sub"))
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancelled_extract_removes_partial_folder() {
        let root = make_temp_dir("cancel_extract");
        let f1 = root.join("a.txt");
        let f2 = root.join("b.txt");
        std::fs::write(&f1, b"1").unwrap();
        std::fs::write(&f2, b"2").unwrap();
        let zip_path = root.join("bundle.zip");
        let cancel = AtomicBool::new(false);
        compress_paths_to_zip(&[f1, f2], &zip_path, &cancel, |_, _, _| {}).unwrap();

        // 1 件目を展開した直後に中止する
        let cancel = AtomicBool::new(false);
        let result = extract_zip_smart(&zip_path, &cancel, |done, _, _| {
            if done >= 1 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(result.is_err());
        assert!(
            !root.join("bundle").exists(),
            "partial folder should be removed"
        );
        assert!(zip_path.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn encrypted_zip_reports_friendly_error_without_creating_folder() {
        use std::io::Write;
        use zip::unstable::write::FileOptionsExt;
        let root = make_temp_dir("encrypted");
        let zip_path = root.join("secret.zip");
        let mut zw = ZipWriter::new(File::create(&zip_path).unwrap());
        zw.start_file(
            "a.txt",
            SimpleFileOptions::default()
                .with_deprecated_encryption(b"pw")
                .unwrap(),
        )
        .unwrap();
        zw.write_all(b"hidden").unwrap();
        zw.finish().unwrap();

        let err = extract_zip_smart(&zip_path, &AtomicBool::new(false), |_, _, _| {}).unwrap_err();
        assert!(err.contains("パスワード付き"), "{}", err);
        assert!(!root.join("secret").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn extract_keeps_entries_that_collide_after_sanitizing() {
        use std::io::Write;
        let root = make_temp_dir("collide");
        let zip_path = root.join("dup.zip");
        let mut zw = ZipWriter::new(File::create(&zip_path).unwrap());
        for (name, body) in [
            ("a?.txt", "q"),
            ("a*.txt", "s"),
            ("Readme.txt", "1"),
            ("README.txt", "2"),
        ] {
            zw.start_file(name, SimpleFileOptions::default()).unwrap();
            zw.write_all(body.as_bytes()).unwrap();
        }
        zw.finish().unwrap();

        let out = extract_zip_smart(&zip_path, &AtomicBool::new(false), |_, _, _| {}).unwrap();
        let mut contents: Vec<String> = std::fs::read_dir(&out)
            .unwrap()
            .flatten()
            .map(|e| std::fs::read_to_string(e.path()).unwrap())
            .collect();
        contents.sort();
        assert_eq!(
            contents,
            vec!["1", "2", "q", "s"],
            "no entry may be overwritten"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn zip64_threshold() {
        assert!(!needs_zip64(0));
        assert!(!needs_zip64(u32::MAX as u64 - 1));
        assert!(needs_zip64(u32::MAX as u64));
        assert!(needs_zip64(5 * 1024 * 1024 * 1024));
    }

    /// 実際に 4 GiB 超のファイルを圧縮・展開する（時間がかかるため既定では実行しない）。
    /// `cargo test --release -- --ignored compress_file_larger_than_4gib` で実行する。
    #[test]
    #[ignore]
    fn compress_file_larger_than_4gib() {
        let root = make_temp_dir("zip64");
        let big = root.join("big.bin");
        let f = File::create(&big).unwrap();
        f.set_len(u32::MAX as u64 + 1024).unwrap();
        drop(f);
        let zip_path = root.join("big.zip");
        compress_paths_to_zip(
            std::slice::from_ref(&big),
            &zip_path,
            &AtomicBool::new(false),
            |_, _, _| {},
        )
        .expect("zip64 compress");
        std::fs::remove_file(&big).unwrap();
        extract_zip_smart(&zip_path, &AtomicBool::new(false), |_, _, _| {}).expect("zip64 extract");
        assert_eq!(
            std::fs::metadata(root.join("big").join("big.bin"))
                .unwrap()
                .len(),
            u32::MAX as u64 + 1024
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitize_replaces_windows_reserved_names() {
        assert_eq!(
            sanitize_zip_rel_path("dir/CON.txt"),
            Some(PathBuf::from("dir").join("_CON.txt"))
        );
        assert_eq!(sanitize_zip_rel_path("nul"), Some(PathBuf::from("_nul")));
        assert_eq!(
            sanitize_zip_rel_path("a?b*.txt"),
            Some(PathBuf::from("a_b_.txt"))
        );
        assert_eq!(
            sanitize_zip_rel_path("trail. "),
            Some(PathBuf::from("trail"))
        );
        assert_eq!(
            sanitize_zip_rel_path("COM10.txt"),
            Some(PathBuf::from("COM10.txt"))
        );
        assert_eq!(sanitize_zip_rel_path("../evil"), None);
    }
}
