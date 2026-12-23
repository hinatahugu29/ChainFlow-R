//! コピーと移動
//!
//! 既存項目を置き換える時は、同じフォルダの一時的な名前で書き終えてから、元の項目をゴミ箱へ
//! 退避して入れ替える。途中で失敗・中断しても、元の項目は必ず元の場所に残る。
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::runtime::Runtime;
use crate::types::ClipboardAction;
use crate::undo::UndoRecord;

/// コピー・移動で実際に行われたこと（途中で失敗した場合も、それまでの分が残る）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransferLog {
    /// `(元, 出力先)`。フォルダ同士のマージでは、新しく置いた項目ごとに記録する
    pub done: Vec<(PathBuf, PathBuf)>,
    /// 置き換えのためゴミ箱へ退避した既存項目（取り消し時に戻せる）
    pub overwritten: Vec<PathBuf>,
    /// 置き換えたが、ゴミ箱の無い場所（ネットワーク）なので戻せない項目
    pub replaced_for_good: Vec<PathBuf>,
}

/// 一時的な名前で用意が済み、入れ替えを待っている項目
struct Swap {
    src: PathBuf,
    temp: PathBuf,
    dst: PathBuf,
    /// `src` を一時名へリネームした（＝取りやめる時は `src` へ戻す必要がある）
    renamed: bool,
}

struct Job<'a> {
    action: ClipboardAction,
    cancel: &'a AtomicBool,
    on_item: &'a mut dyn FnMut(CopyEvent),
    log: &'a mut TransferLog,
    swaps: Vec<Swap>,
    /// 中身を移し終えたら片付ける移動元フォルダ（子が先）
    merged_dirs: Vec<PathBuf>,
}

/// 出力先と同じフォルダに作る一時的な名前
pub(crate) fn temp_sibling(target: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let n = NEXT.fetch_add(1, AtomicOrdering::Relaxed);
        let temp = target.with_file_name(format!("~cf{}-{}.tmp", std::process::id(), n));
        if !path_entry_exists(&temp) {
            return temp;
        }
    }
}

impl Job<'_> {
    fn place(&mut self, src: &Path, dst: &Path) -> Result<(), String> {
        if self.cancel.load(AtomicOrdering::Relaxed) {
            return Err(CANCELLED_MSG.to_string());
        }
        if !path_entry_exists(dst) {
            return self.put_new(src, dst);
        }
        if is_real_dir(src) && is_real_dir(dst) {
            return self.merge(src, dst);
        }
        let temp = temp_sibling(dst);
        let renamed = self.write_to(src, &temp).inspect_err(|_| {
            if path_entry_exists(&temp) && path_entry_exists(src) {
                let _ = delete_entry_permanently(&temp);
            }
        })?;
        self.swaps.push(Swap {
            src: src.to_path_buf(),
            temp,
            dst: dst.to_path_buf(),
            renamed,
        });
        Ok(())
    }

    /// `src` の内容を、まだ何も無い `out` へ用意する。リネームで済んだ場合は `true`
    /// （別ドライブへの移動では、元の削除は呼び出し側が行う）
    fn write_to(&mut self, src: &Path, out: &Path) -> Result<bool, String> {
        if self.action == ClipboardAction::Move {
            match std::fs::rename(src, out) {
                Ok(()) => {
                    (self.on_item)(CopyEvent::FileDone(src));
                    return Ok(true);
                }
                // 別ドライブ以外の失敗（使用中・アクセス拒否など）は、コピー＋削除で無理に進めずそのまま伝える
                Err(e) if e.raw_os_error() != Some(ERROR_NOT_SAME_DEVICE) => {
                    return Err(format!("移動失敗 ({}): {}", src.display(), e));
                }
                Err(_) => {}
            }
            // 別ドライブ：コピーしてから元を削除する。コピーはジャンクションを辿らない（＝複製されない）ので、
            // 含まれている場合は元を消すとリンクが失われる。何も変更せずに中止する。
            if is_real_dir(src) && contains_dir_links(src) {
                return Err(format!(
                    "ジャンクション／シンボリックリンクを含むフォルダは別ドライブへ移動できません（リンクが失われるため）。コピー後に手動で削除してください: {}",
                    src.display()
                ));
            }
        }
        if src.is_dir() {
            copy_dir_recursive_with_progress(src, out, self.cancel, self.on_item)?;
        } else {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("出力先フォルダ作成失敗 ({}): {}", parent.display(), e))?;
            }
            copy_single_file(src, out, self.cancel, self.on_item)?;
        }
        Ok(false)
    }

    /// 出力先に何も無い場合
    fn put_new(&mut self, src: &Path, dst: &Path) -> Result<(), String> {
        match self.write_to(src, dst) {
            Ok(renamed) => {
                if self.action == ClipboardAction::Move && !renamed {
                    remove_moved_source(src)?;
                }
                self.log.done.push((src.to_path_buf(), dst.to_path_buf()));
                Ok(())
            }
            Err(e) => {
                if path_entry_exists(dst) && path_entry_exists(src) {
                    if self.action == ClipboardAction::Copy && is_real_dir(dst) {
                        // フォルダのコピーが途中で止まった：コピー済みの分は残し、取り消せるように記録する
                        self.log.done.push((src.to_path_buf(), dst.to_path_buf()));
                        return Err(format!(
                            "{}（途中までコピーしたフォルダは Ctrl+Z で取り消せます: {}）",
                            e,
                            dst.display()
                        ));
                    }
                    // 出力先には元々何も無かったので、ここにある物は今回作った物だけ
                    let _ = delete_entry_permanently(dst);
                }
                Err(e)
            }
        }
    }

    /// フォルダ同士は、エクスプローラーと同様に中身を合流させる
    fn merge(&mut self, src: &Path, dst: &Path) -> Result<(), String> {
        let read_dir = std::fs::read_dir(src)
            .map_err(|e| format!("フォルダ読み込み失敗 ({}): {}", src.display(), e))?;
        for entry in read_dir {
            let entry = entry.map_err(|e| format!("エントリ取得失敗: {}", e))?;
            let child = entry.path();
            // コピーではジャンクション／ディレクトリリンクを辿らない（無限再帰を防ぐ）
            let is_dir_link = entry.file_type().is_ok_and(|ft| ft.is_symlink()) && child.is_dir();
            if self.action == ClipboardAction::Copy && is_dir_link {
                continue;
            }
            self.place(&child, &dst.join(entry.file_name()))?;
        }
        if self.action == ClipboardAction::Move {
            self.merged_dirs.push(src.to_path_buf());
        }
        Ok(())
    }

    /// 用意が済んだ項目を、既存項目と入れ替える
    fn commit(&mut self) -> Result<(), String> {
        let swaps = std::mem::take(&mut self.swaps);
        let mut first_err: Option<String> = None;
        if !swaps.is_empty() {
            // 退避対象の配下を監視していると退避（＝移動）が拒否されるため、監視を外してから行う
            let _pause = crate::dir_watcher::pause_watching();
            let network = is_network_path(&swaps[0].dst);
            let mut trash_err = None;
            if !network {
                let targets: Vec<PathBuf> = swaps.iter().map(|s| s.dst.clone()).collect();
                trash_err = trash_tracked(&targets).1;
            }
            for swap in swaps {
                if let Err(e) = self.commit_one(&swap, network, trash_err.as_deref()) {
                    let e = match self.discard(&swap) {
                        Ok(()) => e,
                        Err(e2) => format!("{} / {}", e, e2),
                    };
                    first_err.get_or_insert(e);
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        for dir in std::mem::take(&mut self.merged_dirs) {
            std::fs::remove_dir(&dir)
                .map_err(|e| format!("移動元フォルダの削除に失敗 ({}): {}", dir.display(), e))?;
        }
        Ok(())
    }

    fn commit_one(
        &mut self,
        swap: &Swap,
        network: bool,
        trash_err: Option<&str>,
    ) -> Result<(), String> {
        if network {
            // ファイル同士は次の rename がそのまま置き換える
            if is_real_dir(&swap.dst) || is_real_dir(&swap.temp) {
                delete_entry_permanently(&swap.dst)?;
            }
        } else if path_entry_exists(&swap.dst) {
            return Err(format!(
                "上書き対象をゴミ箱へ退避できなかったため、元のまま残しました ({}): {}",
                swap.dst.display(),
                trash_err.unwrap_or("使用中の可能性があります")
            ));
        }
        if let Err(e) = std::fs::rename(&swap.temp, &swap.dst) {
            let restored = network || crate::recycle_bin::restore(&swap.dst).is_ok();
            return Err(format!(
                "置き換えに失敗しました ({}): {}{}",
                swap.dst.display(),
                e,
                if restored {
                    ""
                } else {
                    "（元の項目はゴミ箱にあります）"
                }
            ));
        }
        if network {
            self.log.replaced_for_good.push(swap.dst.clone());
        } else {
            self.log.overwritten.push(swap.dst.clone());
        }
        // 戻せない置き換えコピーを取り消すと何も残らなくなるため、記録しない
        if !(network && self.action == ClipboardAction::Copy) {
            self.log.done.push((swap.src.clone(), swap.dst.clone()));
        }
        if self.action == ClipboardAction::Move && !swap.renamed {
            // 入れ替えは済んでいるので、失敗しても一時ファイルの後始末は要らない（存在しない）
            remove_moved_source(&swap.src)?;
        }
        Ok(())
    }

    /// 入れ替えをやめ、用意した物を片付ける
    fn discard(&mut self, swap: &Swap) -> Result<(), String> {
        if !path_entry_exists(&swap.temp) {
            return Ok(());
        }
        if swap.renamed {
            // 移動元そのものなので、消さずに元の名前へ戻す
            return std::fs::rename(&swap.temp, &swap.src).map_err(|e| {
                format!(
                    "移動元の名前を戻せませんでした（{} として残っています）: {}",
                    swap.temp.display(),
                    e
                )
            });
        }
        delete_entry_permanently(&swap.temp)
    }

    fn abort(&mut self) -> Option<String> {
        std::mem::take(&mut self.swaps)
            .iter()
            .filter_map(|s| self.discard(s).err())
            .next()
    }
}

fn remove_moved_source(src: &Path) -> Result<(), String> {
    delete_entry_permanently(src)
        .map_err(|e| format!("移動元の削除に失敗 ({}): {}", src.display(), e))
}

/// 1 項目をコピーまたは移動し、行ったことを `log` へ追記する
pub(crate) fn transfer_item(
    action: ClipboardAction,
    src: &Path,
    target: &Path,
    cancel_flag: &AtomicBool,
    on_item: &mut dyn FnMut(CopyEvent),
    log: &mut TransferLog,
) -> Result<(), String> {
    if cancel_flag.load(AtomicOrdering::Relaxed) {
        return Err(CANCELLED_MSG.to_string());
    }
    let is_move = action == ClipboardAction::Move;
    if same_path(src, target) {
        // 大文字小文字だけが違う移動は、表記を合わせるリネームとして扱う
        if is_move && src.file_name() != target.file_name() {
            std::fs::rename(src, target)
                .map_err(|e| format!("リネーム失敗 ({}): {}", src.display(), e))?;
        }
        return Ok(());
    }
    let dest_parent = target
        .parent()
        .ok_or_else(|| format!("出力先の親ディレクトリが不明です: {}", target.display()))?;
    let walks_into_src = if is_move {
        is_real_dir(src)
    } else {
        src.is_dir()
    };
    if walks_into_src && is_same_or_descendant(src, dest_parent) {
        return Err(format!(
            "自分自身または子フォルダへ{}できません: {}",
            if is_move { "移動" } else { "コピー" },
            src.display()
        ));
    }

    let mut job = Job {
        action,
        cancel: cancel_flag,
        on_item,
        log,
        swaps: Vec::new(),
        merged_dirs: Vec::new(),
    };
    match job.place(src, target) {
        Ok(()) => job.commit(),
        Err(e) => Err(match job.abort() {
            Some(e2) => format!("{} / {}", e, e2),
            None => e,
        }),
    }
}

/// 任意のターゲットパス（リネーム済み含む）へファイルまたはディレクトリをコピーする
pub fn copy_to_exact_path(src: &Path, target: &Path) -> Result<(), String> {
    copy_to_exact_path_with_progress(src, target, &AtomicBool::new(false), &mut |_| {})
}

pub fn copy_to_exact_path_with_progress(
    src: &Path,
    target: &Path,
    cancel_flag: &AtomicBool,
    on_item: &mut dyn FnMut(CopyEvent),
) -> Result<(), String> {
    let mut log = TransferLog::default();
    transfer_item(
        ClipboardAction::Copy,
        src,
        target,
        cancel_flag,
        on_item,
        &mut log,
    )
}

/// 任意のターゲットパスへ移動する。
/// - 同名の既存項目はゴミ箱へ退避してから置き換える（無言の完全削除はしない）
/// - フォルダ同士はエクスプローラーと同様に中身をマージする
/// - 別ドライブ時はコピー後に元を削除する
pub fn move_to_exact_path(src: &Path, target: &Path) -> Result<(), String> {
    move_to_exact_path_with_progress(src, target, &AtomicBool::new(false), &mut |_| {})
}

/// [`move_to_exact_path`] の進捗・キャンセル対応版。
/// 同じドライブ内はリネーム 1 回（`FileDone` を 1 回通知）、別ドライブはファイル単位のコピー進捗を通知する。
pub fn move_to_exact_path_with_progress(
    src: &Path,
    target: &Path,
    cancel_flag: &AtomicBool,
    on_item: &mut dyn FnMut(CopyEvent),
) -> Result<(), String> {
    let mut log = TransferLog::default();
    transfer_item(
        ClipboardAction::Move,
        src,
        target,
        cancel_flag,
        on_item,
        &mut log,
    )
}

/// `ERROR_NOT_SAME_DEVICE`（別ドライブへのリネーム）
const ERROR_NOT_SAME_DEVICE: i32 = 17;

/// フォルダ配下にジャンクション／ディレクトリシンボリックリンクがあるか（実体フォルダだけを辿る）
pub(super) fn contains_dir_links(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            if entry.path().is_dir() {
                return true;
            }
        } else if ft.is_dir() && contains_dir_links(&entry.path()) {
            return true;
        }
    }
    false
}

pub fn copy_entry(src: &Path, dest_dir: &Path) -> Result<(), String> {
    let name = src
        .file_name()
        .ok_or_else(|| format!("ファイル名を取得できません: {}", src.display()))?;
    copy_to_exact_path(src, &dest_dir.join(name))
}

pub fn move_entry(src: &Path, dest_dir: &Path) -> Result<(), String> {
    let name = src
        .file_name()
        .ok_or_else(|| format!("ファイル名を取得できません: {}", src.display()))?;
    move_to_exact_path(src, &dest_dir.join(name))
}

/// これから行う転送の量（進捗の分母と、空き容量の確認に使う）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Work {
    files: usize,
    bytes: u64,
}

fn measure_pair(src: &Path, target: &Path, action: ClipboardAction) -> Work {
    // 同じドライブ内の移動はリネームだけで済む。別ドライブへの移動は中身をコピーするので、コピーと同じに数える
    if action == ClipboardAction::Move && same_volume(src, target) {
        return Work { files: 1, bytes: 0 };
    }
    let mut work = if src.is_dir() {
        measure_dir(src)
    } else {
        Work {
            files: 1,
            bytes: std::fs::metadata(src).map_or(0, |m| m.len()),
        }
    };
    work.files = work.files.max(1);
    work
}

/// 進捗分母のためにコピー/移動対象の総ファイル数を数える
pub fn count_work_items(pairs: &[(PathBuf, PathBuf)], action: ClipboardAction) -> usize {
    pairs
        .iter()
        .map(|(src, target)| measure_pair(src, target, action).files)
        .sum::<usize>()
        .max(1)
}

fn measure_dir(dir: &Path) -> Work {
    let mut work = Work::default();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return work;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            let sub = measure_dir(&entry.path());
            work.files += sub.files;
            work.bytes += sub.bytes;
        } else if ft.is_symlink() && entry.path().is_dir() {
            // ジャンクション／ディレクトリリンクは辿らない（コピー側と同じ扱い）
        } else {
            work.files += 1;
            work.bytes += entry.metadata().map_or(0, |m| m.len());
        }
    }
    work
}

/// 出力先のドライブごとに必要な容量を合計し、最初に足りなかった所を返す
pub(super) fn find_space_shortage(needs: &[(PathBuf, u64)]) -> Option<SpaceShortage> {
    let mut per_volume: Vec<(Option<String>, PathBuf, u64)> = Vec::new();
    for (dir, bytes) in needs {
        let key = volume_key(dir);
        match per_volume.iter_mut().find(|(k, _, _)| *k == key) {
            Some((_, _, sum)) => *sum += bytes,
            None => per_volume.push((key, dir.clone(), *bytes)),
        }
    }
    per_volume.into_iter().find_map(|(_, dir, needed)| {
        let free = disk_space(&dir)?.free;
        (needed > free).then_some(SpaceShortage { dir, needed, free })
    })
}

/// 2 つのパスが同じドライブ（または同じ UNC 共有）上にあるかを、パスの先頭部分だけで判定する
pub(super) fn same_volume(a: &Path, b: &Path) -> bool {
    volume_key(a) == volume_key(b)
}

pub(super) fn volume_key(p: &Path) -> Option<String> {
    use std::path::{Component, Prefix};
    match p.components().next()? {
        Component::Prefix(prefix) => Some(match prefix.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                format!("{}:", (d as char).to_ascii_lowercase())
            }
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => format!(
                r"\\{}\{}",
                server.to_string_lossy().to_lowercase(),
                share.to_string_lossy().to_lowercase()
            ),
            other => format!("{:?}", other).to_lowercase(),
        }),
        _ => None,
    }
}

/// コピー進捗イベント
pub enum CopyEvent<'a> {
    /// 1 ファイルのコピーが完了した
    FileDone(&'a Path),
    /// 大きなファイルのコピー途中経過（バイト単位）
    Bytes {
        path: &'a Path,
        done: u64,
        total: u64,
    },
}

/// 1 ファイルをコピーする。Windows では `CopyFileExW` を使い、
/// バイト単位の進捗通知と「ファイルの途中でのキャンセル」に対応する（途中で止めた場合の出力は OS が削除する）。
#[cfg(windows)]
pub(super) fn copy_single_file(
    src: &Path,
    dst: &Path,
    cancel_flag: &AtomicBool,
    on_event: &mut dyn FnMut(CopyEvent),
) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        CopyFileExW, COPYFILE_FLAGS, COPYPROGRESSROUTINE_PROGRESS,
        LPPROGRESS_ROUTINE_CALLBACK_REASON,
    };

    const PROGRESS_CONTINUE: COPYPROGRESSROUTINE_PROGRESS = COPYPROGRESSROUTINE_PROGRESS(0);
    const PROGRESS_CANCEL: COPYPROGRESSROUTINE_PROGRESS = COPYPROGRESSROUTINE_PROGRESS(1);
    const ERROR_REQUEST_ABORTED: i32 = 1235;

    struct Ctx<'a> {
        cancel: &'a AtomicBool,
        path: &'a Path,
        on_bytes: &'a mut dyn FnMut(&Path, u64, u64),
    }

    unsafe extern "system" fn progress(
        total: i64,
        done: i64,
        _stream_size: i64,
        _stream_done: i64,
        _stream_no: u32,
        _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
        _h_src: HANDLE,
        _h_dst: HANDLE,
        data: *const core::ffi::c_void,
    ) -> COPYPROGRESSROUTINE_PROGRESS {
        // SAFETY: data は copy_single_file のスタック上の Ctx を指し、CopyFileExW の呼び出し中のみ有効
        let ctx = &mut *(data as *mut Ctx);
        if ctx.cancel.load(AtomicOrdering::Relaxed) {
            return PROGRESS_CANCEL;
        }
        (ctx.on_bytes)(ctx.path, done.max(0) as u64, total.max(0) as u64);
        PROGRESS_CONTINUE
    }

    let src_w = wide_path(src);
    let dst_w = wide_path(dst);

    let mut on_bytes = |p: &Path, done: u64, total: u64| {
        on_event(CopyEvent::Bytes {
            path: p,
            done,
            total,
        })
    };
    let mut ctx = Ctx {
        cancel: cancel_flag,
        path: src,
        on_bytes: &mut on_bytes,
    };
    let result = unsafe {
        CopyFileExW(
            PCWSTR(src_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            Some(progress),
            Some(&mut ctx as *mut Ctx as *const core::ffi::c_void),
            None,
            COPYFILE_FLAGS(0),
        )
    };
    match result {
        Ok(()) => {
            on_event(CopyEvent::FileDone(src));
            Ok(())
        }
        Err(e) if (e.code().0 & 0xFFFF) == ERROR_REQUEST_ABORTED => Err(CANCELLED_MSG.to_string()),
        Err(e) => Err(format!(
            "コピー失敗 ({}): {}",
            src.display(),
            e.message().to_string().trim()
        )),
    }
}

#[cfg(not(windows))]
pub(super) fn copy_single_file(
    src: &Path,
    dst: &Path,
    _cancel_flag: &AtomicBool,
    on_event: &mut dyn FnMut(CopyEvent),
) -> Result<(), String> {
    std::fs::copy(src, dst).map_err(|e| format!("コピー失敗 ({}): {}", src.display(), e))?;
    on_event(CopyEvent::FileDone(src));
    Ok(())
}

pub(super) fn copy_dir_recursive_with_progress(
    src: &Path,
    dst: &Path,
    cancel_flag: &AtomicBool,
    on_item: &mut dyn FnMut(CopyEvent),
) -> Result<(), String> {
    if cancel_flag.load(AtomicOrdering::Relaxed) {
        return Err(CANCELLED_MSG.to_string());
    }
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("フォルダ作成失敗 ({}): {}", dst.display(), e))?;
    let read_dir = std::fs::read_dir(src)
        .map_err(|e| format!("フォルダ読み込み失敗 ({}): {}", src.display(), e))?;

    for entry in read_dir {
        if cancel_flag.load(AtomicOrdering::Relaxed) {
            return Err(CANCELLED_MSG.to_string());
        }
        let entry = entry.map_err(|e| format!("エントリ取得失敗: {}", e))?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let ft = entry
            .file_type()
            .map_err(|e| format!("種別取得失敗 ({}): {}", src_path.display(), e))?;
        if ft.is_dir() {
            copy_dir_recursive_with_progress(&src_path, &dst_path, cancel_flag, on_item)?;
        } else if ft.is_symlink() && src_path.is_dir() {
            // ジャンクション／ディレクトリシンボリックリンクは辿らない。
            // 「Application Data」のような自己参照リンクでの無限再帰を防ぐ（robocopy /XJ 相当）。
            continue;
        } else {
            copy_single_file(&src_path, &dst_path, cancel_flag, on_item)?;
        }
    }
    Ok(())
}

/// これ以上のサイズのファイルはコピー中にパーセント表示する
const LARGE_FILE_PROGRESS_BYTES: u64 = 8 * 1024 * 1024;

/// 計画済みの転送。`ignore_space` は、空き容量不足の警告後に「それでも実行」を選んだ時に立てる
#[derive(Clone, Debug)]
pub struct PlannedTransfer {
    pub pairs: Vec<(PathBuf, PathBuf)>,
    pub action: ClipboardAction,
    pub ignore_space: bool,
}

pub fn spawn_planned_transfer(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    op_id: u64,
    cancel_flag: Arc<AtomicBool>,
    plan: PlannedTransfer,
) {
    // ファイル I/O は長時間ブロックするため UI スレッドではなくワーカースレッドで実行する
    let tx_panic = tx.clone();
    rt.spawn_long(
        "transfer",
        move || run_planned_transfer(&tx, op_id, &cancel_flag, plan),
        finish_on_panic(tx_panic, Some(op_id)),
    );
}

fn run_planned_transfer(
    tx: &Sender<AppMessage>,
    op_id: u64,
    cancel_flag: &AtomicBool,
    plan: PlannedTransfer,
) {
    let action = plan.action;
    // 移動は「リネーム」なので、配下のフォルダを監視していると拒否される。実行中は監視を外す
    let _pause = (action == ClipboardAction::Move).then(crate::dir_watcher::pause_watching);

    let mut total = 0usize;
    let mut needs = Vec::new();
    for (src, target) in &plan.pairs {
        let work = measure_pair(src, target, action);
        total += work.files;
        if let Some(parent) = target.parent().filter(|_| work.bytes > 0) {
            needs.push((parent.to_path_buf(), work.bytes));
        }
    }
    let total = total.max(1);
    if !plan.ignore_space && !cancel_flag.load(AtomicOrdering::Relaxed) {
        if let Some(shortage) = find_space_shortage(&needs) {
            let _ = tx.send(AppMessage::TransferNeedsSpace {
                op_id,
                plan,
                shortage,
            });
            return;
        }
    }

    let mut completed = 0usize;
    let mut errors = Vec::new();
    let mut affected = HashSet::new();
    let mut log = TransferLog::default();
    let mut removed_paths = Vec::new();
    let mut restored_paths = Vec::new();

    for (src, target) in plan.pairs {
        if cancel_flag.load(AtomicOrdering::Relaxed) {
            errors.push(CANCELLED_MSG.to_string());
            break;
        }
        affected.extend(src.parent().map(Path::to_path_buf));
        affected.extend(target.parent().map(Path::to_path_buf));

        let mut last_bytes_sent = std::time::Instant::now();
        let mut on_item = |ev: CopyEvent| {
            let (path, percent) = match ev {
                CopyEvent::FileDone(p) => {
                    // フォルダのマージ移動では見込みより多く通知されることがあるので上限で抑える
                    completed = (completed + 1).min(total);
                    (p, None)
                }
                CopyEvent::Bytes { path, done, total } => {
                    // 大きなファイルだけ、間引いてパーセント表示する
                    if total < LARGE_FILE_PROGRESS_BYTES
                        || last_bytes_sent.elapsed() < Duration::from_millis(150)
                    {
                        return;
                    }
                    last_bytes_sent = std::time::Instant::now();
                    (path, Some(done.saturating_mul(100) / total.max(1)))
                }
            };
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let _ = tx.send(AppMessage::FileOperationProgress {
                op_id,
                completed,
                total,
                current_item: match percent {
                    Some(pct) => format!("{} ({}%)", name, pct),
                    None => name.to_string(),
                },
            });
        };
        let first_new = log.done.len();
        let res = transfer_item(action, &src, &target, cancel_flag, &mut on_item, &mut log);

        // 途中で失敗しても、実際に置いた・移した分は一覧へ反映する
        for (s, d) in &log.done[first_new..] {
            restored_paths.push(d.clone());
            if action == ClipboardAction::Move {
                removed_paths.push(s.clone());
            }
        }
        match res {
            Ok(()) => {
                if action == ClipboardAction::Move && !path_entry_exists(&src) {
                    removed_paths.push(src);
                }
                restored_paths.push(target);
            }
            Err(err) => {
                errors.push(err);
                if cancel_flag.load(AtomicOrdering::Relaxed) {
                    break;
                }
            }
        }
    }

    let _ = tx.send(AppMessage::FileOperationFinished {
        op_id: Some(op_id),
        affected_dirs: affected.into_iter().collect(),
        removed_paths,
        restored_paths,
        errors,
        undo_record: undo_record_for(action, log),
    });
}

fn undo_record_for(action: ClipboardAction, log: TransferLog) -> Option<UndoRecord> {
    if log.done.is_empty() {
        return None;
    }
    // この時刻より後にゴミ箱へ入った物（Undo 自身が送る複製など）は、退避した元として扱わない
    let overwritten = crate::undo::Overwritten {
        paths: log.overwritten,
        trashed_before: crate::recycle_bin::filetime_now(),
    };
    Some(match action {
        ClipboardAction::Move => UndoRecord::Move {
            pairs: log.done,
            overwritten,
            displace: Vec::new(),
        },
        ClipboardAction::Copy => UndoRecord::Copy {
            created: log.done.into_iter().map(|(_, dst)| dst).collect(),
            overwritten,
        },
    })
}
