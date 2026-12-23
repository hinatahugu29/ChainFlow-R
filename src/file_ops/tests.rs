use super::*;
use crate::types::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

fn make_temp_dir(label: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("chainflow_r_test_{}_{}", label, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn copy_move_rename_delete_flow() {
    let root = make_temp_dir("flow");
    let src_dir = root.join("src");
    let dst_dir = root.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let file_a = src_dir.join("a.txt");
    create_entry(false, &file_a).unwrap();
    std::fs::write(&file_a, "hello").unwrap();

    copy_entry(&file_a, &dst_dir).unwrap();
    assert!(dst_dir.join("a.txt").exists());

    let renamed = rename_entry(&dst_dir.join("a.txt"), "b.txt").unwrap();
    assert!(renamed.exists());
    assert!(!dst_dir.join("a.txt").exists());

    move_entry(&renamed, &src_dir).unwrap();
    assert!(src_dir.join("b.txt").exists());
    assert!(!renamed.exists());

    delete_entry_permanently(&src_dir.join("b.txt")).unwrap();
    assert!(!src_dir.join("b.txt").exists());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn move_rejects_self_or_descendant() {
    let root = make_temp_dir("descendant");
    let parent = root.join("parent");
    let child = parent.join("child");
    std::fs::create_dir_all(&child).unwrap();

    assert!(is_same_or_descendant(&parent, &parent));
    assert!(is_same_or_descendant(&parent, &child));
    assert!(move_entry(&parent, &child).is_err());
    assert!(copy_entry(&parent, &child).is_err());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rename_rejects_invalid_names() {
    let p = PathBuf::from("C:\\dummy\\file.txt");
    assert!(rename_entry(&p, "").is_err());
    assert!(rename_entry(&p, "   ").is_err());
    assert!(rename_entry(&p, "sub\\name.txt").is_err());
    assert!(rename_entry(&p, "sub/name.txt").is_err());
}

#[test]
fn generate_unique_path_creates_numbered_suffix() {
    let root = make_temp_dir("unique");
    let f = root.join("report.txt");
    std::fs::write(&f, "v0").unwrap();

    let c1 = generate_unique_path(&f);
    assert_eq!(c1.file_name().unwrap().to_str().unwrap(), "report (1).txt");

    std::fs::write(&c1, "v1").unwrap();
    let c2 = generate_unique_path(&f);
    assert_eq!(c2.file_name().unwrap().to_str().unwrap(), "report (2).txt");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn resolve_conflict_target_handles_strategies() {
    let root = make_temp_dir("conflict");
    let src = root.join("src.txt");
    let dst = root.join("dst.txt");
    std::fs::write(&src, "new").unwrap();
    std::fs::write(&dst, "old").unwrap();

    assert_eq!(
        resolve_conflict_target(&src, &dst, ConflictResolution::Overwrite),
        Some(dst.clone())
    );
    assert_eq!(
        resolve_conflict_target(&src, &dst, ConflictResolution::Skip),
        None
    );
    assert_eq!(
        resolve_conflict_target(&src, &dst, ConflictResolution::CancelAll),
        None
    );
    let renamed = resolve_conflict_target(&src, &dst, ConflictResolution::Rename).unwrap();
    assert_eq!(
        renamed.file_name().unwrap().to_str().unwrap(),
        "dst (1).txt"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn prepare_transfer_items_classifies_ready_duplicate_and_conflict() {
    let root = make_temp_dir("prepare_transfer");
    let src_dir = root.join("src");
    let dst_dir = root.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let fresh = src_dir.join("fresh.txt");
    let clash = src_dir.join("clash.txt");
    std::fs::write(&fresh, "a").unwrap();
    std::fs::write(&clash, "b").unwrap();
    std::fs::write(dst_dir.join("clash.txt"), "old").unwrap();

    let items = prepare_transfer_items(
        vec![fresh.clone(), clash.clone()],
        &dst_dir,
        ClipboardAction::Copy,
        false,
    );
    assert_eq!(items.len(), 2);
    assert!(matches!(&items[0], PreparedTransferItem::Ready { src, .. } if src == &fresh));
    assert!(matches!(
        &items[1],
        PreparedTransferItem::Conflict { src, rename_target, .. }
        if src.path == clash && rename_target.file_name().unwrap().to_str().unwrap() == "clash (1).txt"
    ));

    // 同一フォルダへのコピー貼り付けは別名 Ready になる
    let dup = prepare_transfer_items(vec![fresh.clone()], &src_dir, ClipboardAction::Copy, true);
    assert_eq!(dup.len(), 1);
    assert!(matches!(
        &dup[0],
        PreparedTransferItem::Ready { target, .. }
        if target.file_name().unwrap().to_str().unwrap() == "fresh (1).txt"
    ));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn copy_with_progress_respects_cancel_flag() {
    let root = make_temp_dir("progress_cancel");
    let src = root.join("src");
    let dst = root.join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("1.txt"), "a").unwrap();
    std::fs::write(src.join("2.txt"), "b").unwrap();

    assert_eq!(
        count_work_items(&[(src.clone(), dst.clone())], ClipboardAction::Copy),
        2
    );

    let cancel = AtomicBool::new(true);
    let mut seen = 0usize;
    let res = copy_to_exact_path_with_progress(&src, &dst, &cancel, &mut |_| seen += 1);
    assert!(res.is_err());
    assert_eq!(seen, 0);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn detects_unc_network_paths() {
    assert!(is_network_path(Path::new(r"\\fileserver\share\doc.xlsx")));
    assert!(is_network_path(Path::new(
        r"\\?\UNC\fileserver\share\doc.xlsx"
    )));
    assert!(!is_network_path(Path::new(r"C:\Users\Test\doc.xlsx")));
}

#[test]
fn delete_entry_permanently_handles_readonly_file() {
    let root = make_temp_dir("readonly_del");
    let f = root.join("locked.txt");
    std::fs::write(&f, b"hello").unwrap();
    let mut perms = std::fs::metadata(&f).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&f, perms).unwrap();

    delete_entry_permanently(&f).expect("readonly file should be deleted");
    assert!(!f.exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn move_merges_into_existing_folder_without_losing_files() {
    let root = make_temp_dir("merge");
    let src = root.join("a").join("docs");
    let dst = root.join("b").join("docs");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(src.join("new.txt"), "new").unwrap();
    std::fs::write(dst.join("keep.txt"), "keep").unwrap();

    move_to_exact_path(&src, &dst).unwrap();

    // 移動先にだけあったファイルが消えずに残り、移動元の中身が合流する
    assert_eq!(
        std::fs::read_to_string(dst.join("keep.txt")).unwrap(),
        "keep"
    );
    assert_eq!(std::fs::read_to_string(dst.join("new.txt")).unwrap(), "new");
    assert!(!src.exists());

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn same_path_ignores_case_on_windows() {
    let root = make_temp_dir("samepath");
    let f = root.join("Report.txt");
    std::fs::write(&f, "x").unwrap();
    let variant = PathBuf::from(f.to_string_lossy().to_lowercase());
    assert!(same_path(&f, &variant));
    assert!(!same_path(&f, &root.join("other.txt")));
    // 存在しないパス同士も大文字小文字を無視して比較する
    assert!(same_path(
        Path::new(r"C:\NoSuch\A.txt"),
        Path::new(r"c:\nosuch\a.txt")
    ));
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn move_to_case_variant_of_itself_keeps_file() {
    let root = make_temp_dir("casevariant");
    let f = root.join("data.txt");
    std::fs::write(&f, "important").unwrap();
    let variant = PathBuf::from(f.to_string_lossy().to_uppercase());

    move_to_exact_path(&f, &variant).unwrap();
    copy_to_exact_path(&f, &variant).unwrap();

    assert_eq!(std::fs::read_to_string(&f).unwrap(), "important");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn rename_allows_case_only_change() {
    let root = make_temp_dir("casename");
    let f = root.join("readme.txt");
    std::fs::write(&f, "x").unwrap();
    let renamed = rename_entry(&f, "README.txt").unwrap();
    let names: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["README.txt".to_string()]);
    assert_eq!(renamed.file_name().unwrap(), "README.txt");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn copy_does_not_follow_junction_loops() {
    let root = make_temp_dir("junction");
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), "a").unwrap();
    // 自分自身を指すジャンクション（管理者権限なしで作成できる）
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(src.join("loop"))
        .arg(&src)
        .output()
        .expect("run mklink");
    if !status.status.success() {
        let _ = std::fs::remove_dir_all(&root);
        return; // 環境的に作れない場合はスキップ
    }

    let dst = root.join("dst");
    assert_eq!(
        count_work_items(&[(src.clone(), dst.clone())], ClipboardAction::Copy),
        1
    );
    copy_to_exact_path(&src, &dst).unwrap();
    assert!(dst.join("a.txt").exists());
    assert!(!dst.join("loop").exists());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn volume_key_distinguishes_drives_and_shares() {
    assert!(same_volume(Path::new(r"C:\a\b"), Path::new(r"c:\x")));
    assert!(same_volume(Path::new(r"\\?\C:\a"), Path::new(r"C:\x")));
    assert!(!same_volume(Path::new(r"C:\a"), Path::new(r"D:\a")));
    assert!(same_volume(
        Path::new(r"\\srv\share\a"),
        Path::new(r"\\SRV\Share\b")
    ));
    assert!(!same_volume(
        Path::new(r"\\srv\share\a"),
        Path::new(r"\\srv\other\b")
    ));
}

/// 一時フォルダと別ドライブにある作業用フォルダ（無ければ None でテストをスキップ）
fn other_volume_dir(label: &str) -> Option<(PathBuf, PathBuf)> {
    let a = make_temp_dir(label);
    let base = std::env::current_dir().ok()?.join("target");
    let b = base.join(format!("chainflow_r_xvol_{}_{}", label, std::process::id()));
    if same_volume(
        &std::fs::canonicalize(&a).ok()?,
        &std::fs::canonicalize(&base).ok()?,
    ) {
        let _ = std::fs::remove_dir_all(&a);
        return None;
    }
    let _ = std::fs::remove_dir_all(&b);
    std::fs::create_dir_all(&b).ok()?;
    Some((a, b))
}

#[test]
fn cross_volume_move_reports_per_file_progress() {
    let Some((a, b)) = other_volume_dir("xvol_move") else {
        return;
    };
    let src = a.join("docs");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("1.txt"), "1").unwrap();
    std::fs::write(src.join("sub").join("2.txt"), "2").unwrap();
    let dst = b.join("docs");

    assert_eq!(
        count_work_items(&[(src.clone(), dst.clone())], ClipboardAction::Move),
        2
    );
    let mut done = 0;
    let cancel = AtomicBool::new(false);
    move_to_exact_path_with_progress(&src, &dst, &cancel, &mut |ev| {
        if let CopyEvent::FileDone(_) = ev {
            done += 1;
        }
    })
    .unwrap();
    assert_eq!(done, 2);
    assert!(!src.exists());
    assert_eq!(
        std::fs::read_to_string(dst.join("sub").join("2.txt")).unwrap(),
        "2"
    );

    let _ = std::fs::remove_dir_all(&a);
    let _ = std::fs::remove_dir_all(&b);
}

#[test]
fn cancelled_cross_volume_move_keeps_source_and_cleans_target() {
    let Some((a, b)) = other_volume_dir("xvol_cancel") else {
        return;
    };
    let src = a.join("docs");
    std::fs::create_dir_all(&src).unwrap();
    for i in 0..5 {
        std::fs::write(src.join(format!("{}.txt", i)), "x").unwrap();
    }
    let dst = b.join("docs");
    let cancel = AtomicBool::new(false);
    let res = move_to_exact_path_with_progress(&src, &dst, &cancel, &mut |ev| {
        if let CopyEvent::FileDone(_) = ev {
            cancel.store(true, AtomicOrdering::Relaxed);
        }
    });
    assert_eq!(res, Err(CANCELLED_MSG.to_string()));
    assert_eq!(
        std::fs::read_dir(&src).unwrap().count(),
        5,
        "source must be intact"
    );
    assert!(!dst.exists(), "partial target should be removed");

    let _ = std::fs::remove_dir_all(&a);
    let _ = std::fs::remove_dir_all(&b);
}

#[test]
fn cross_volume_move_refuses_folders_with_junctions() {
    let Some((a, b)) = other_volume_dir("xvol_junction") else {
        return;
    };
    let src = a.join("proj");
    std::fs::create_dir_all(src.join("real")).unwrap();
    std::fs::write(src.join("real").join("f.txt"), "f").unwrap();
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(src.join("link"))
        .arg(src.join("real"))
        .output();
    if !status.is_ok_and(|s| s.status.success()) {
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
        return;
    }
    let dst = b.join("proj");
    let err = move_to_exact_path(&src, &dst).unwrap_err();
    assert!(err.contains("ジャンクション"), "{}", err);
    assert!(src.join("link").exists());
    assert!(!dst.exists());

    let _ = std::fs::remove_dir_all(&a);
    let _ = std::fs::remove_dir_all(&b);
}

#[cfg(windows)]
#[test]
fn open_path_reports_missing_file_without_fallback() {
    let missing = std::env::temp_dir().join("chainflow_r_no_such_file_7f3a.txt");
    let err = open_path(&missing).unwrap_err();
    assert!(err.contains("見つかりません"), "{}", err);
}

#[test]
fn read_directory_entries_reports_missing_folder_as_error() {
    let root = make_temp_dir("readerr");
    assert!(read_directory_entries(&root).unwrap().is_empty());
    assert!(read_directory_entries(&root.join("missing")).is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn large_copy_reports_bytes_and_can_cancel_mid_file() {
    let root = make_temp_dir("bigcopy");
    let src = root.join("big.bin");
    std::fs::write(&src, vec![7u8; 32 * 1024 * 1024]).unwrap();

    // 途中経過が通知され、完了イベントも来る
    let cancel = AtomicBool::new(false);
    let mut saw_bytes = false;
    let mut saw_done = false;
    copy_to_exact_path_with_progress(&src, &root.join("ok.bin"), &cancel, &mut |ev| match ev {
        CopyEvent::Bytes { .. } => saw_bytes = true,
        CopyEvent::FileDone(_) => saw_done = true,
    })
    .unwrap();
    assert!(saw_bytes && saw_done);

    // 最初の進捗通知でキャンセルすると、ファイルの途中で止まり出力も残らない
    let cancel = AtomicBool::new(false);
    let dst = root.join("cancelled.bin");
    let res = copy_to_exact_path_with_progress(&src, &dst, &cancel, &mut |ev| {
        if let CopyEvent::Bytes { .. } = ev {
            cancel.store(true, AtomicOrdering::Relaxed);
        }
    });
    assert_eq!(res, Err(CANCELLED_MSG.to_string()));
    assert!(!dst.exists());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn create_entry_never_touches_an_existing_item() {
    let root = make_temp_dir("create_existing");
    let f = root.join("memo.txt");
    std::fs::write(&f, "important").unwrap();
    assert!(create_entry(false, &f).is_err());
    assert!(create_entry(true, &f).is_err());
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "important");
    assert!(create_entry(true, &root).is_err());
    assert!(create_entry(false, &root.join("a:b")).is_err());
    let _ = std::fs::remove_dir_all(&root);
}

/// `src/a.txt`（new）を `dst/a.txt`（old）へ上書きする状況を作る
fn overwrite_fixture(label: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = make_temp_dir(label);
    let (src, dst) = (root.join("src"), root.join("dst"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    let (src, dst) = (src.join("a.txt"), dst.join("a.txt"));
    std::fs::write(&src, "new").unwrap();
    std::fs::write(&dst, "old").unwrap();
    (root, src, dst)
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[cfg(windows)]
fn open_exclusively(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

#[cfg(windows)]
#[test]
fn failed_overwrite_keeps_both_files_in_place() {
    let (root, src, dst) = overwrite_fixture("overwrite_fail");
    for action in [ClipboardAction::Copy, ClipboardAction::Move] {
        // コピー元・上書き先のどちらが使用中でも、両方とも元のまま残り、一時ファイルも残らない
        for locked in [&src, &dst] {
            let lock = open_exclusively(locked);
            let mut log = TransferLog::default();
            let res = transfer_item(
                action,
                &src,
                &dst,
                &AtomicBool::new(false),
                &mut |_| {},
                &mut log,
            );
            drop(lock);
            assert!(res.is_err(), "{:?} {:?}", action, locked);
            assert_eq!(log, TransferLog::default());
            assert_eq!(std::fs::read_to_string(&src).unwrap(), "new");
            assert_eq!(std::fs::read_to_string(&dst).unwrap(), "old");
            assert_eq!(file_names(src.parent().unwrap()), ["a.txt"]);
            assert_eq!(file_names(dst.parent().unwrap()), ["a.txt"]);
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn cancelling_an_overwrite_mid_file_keeps_the_original() {
    let (root, src, dst) = overwrite_fixture("overwrite_cancel");
    std::fs::write(&src, vec![1u8; 32 * 1024 * 1024]).unwrap();
    let cancel = AtomicBool::new(false);
    let res = copy_to_exact_path_with_progress(&src, &dst, &cancel, &mut |ev| {
        if let CopyEvent::Bytes { .. } = ev {
            cancel.store(true, AtomicOrdering::Relaxed);
        }
    });
    assert_eq!(res, Err(CANCELLED_MSG.to_string()));
    assert_eq!(std::fs::read_to_string(&dst).unwrap(), "old");
    assert_eq!(file_names(dst.parent().unwrap()), ["a.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// 転送を実際の経路（ワーカー）で実行し、完了通知の `(エラー, Undo 記録)` を返す
fn run_transfer(
    pairs: Vec<(PathBuf, PathBuf)>,
    action: ClipboardAction,
) -> (Vec<String>, Option<crate::undo::UndoRecord>) {
    let rt = crate::runtime::Runtime::with_workers(1).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let plan = PlannedTransfer {
        pairs,
        action,
        ignore_space: false,
    };
    spawn_planned_transfer(&rt, tx, 1, Default::default(), plan);
    loop {
        if let AppMessage::FileOperationFinished {
            errors,
            undo_record,
            ..
        } = rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap()
        {
            return (errors, undo_record);
        }
    }
}

#[cfg(windows)]
#[test]
fn merging_folders_can_be_undone_exactly() {
    for action in [ClipboardAction::Copy, ClipboardAction::Move] {
        let root = make_temp_dir(&format!("merge_undo_{:?}", action));
        let (src, dst) = (root.join("s").join("docs"), root.join("d").join("docs"));
        for (dir, files) in [
            (&src, [("same.txt", "new"), ("sub/only_src.txt", "s")]),
            (&dst, [("same.txt", "old"), ("sub/only_dst.txt", "d")]),
        ] {
            std::fs::create_dir_all(dir.join("sub")).unwrap();
            for (name, text) in files {
                std::fs::write(dir.join(name), text).unwrap();
            }
        }
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();

        let (errors, undo) = run_transfer(vec![(src.clone(), dst.clone())], action);
        assert!(errors.is_empty(), "{:?}", errors);
        assert_eq!(read(dst.join("same.txt")), "new");
        assert_eq!(
            file_names(&dst.join("sub")),
            ["only_dst.txt", "only_src.txt"]
        );
        assert_eq!(src.exists(), action == ClipboardAction::Copy);

        let out = crate::undo::execute_undo_record(&undo.expect("undo record"));
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(read(dst.join("same.txt")), "old");
        assert_eq!(file_names(&dst.join("sub")), ["only_dst.txt"]);
        assert_eq!(read(src.join("same.txt")), "new");
        assert_eq!(read(src.join("sub").join("only_src.txt")), "s");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(windows)]
#[test]
fn partly_copied_folder_is_reported_and_undoable() {
    let root = make_temp_dir("partial_copy");
    let (src, dst) = (root.join("src"), root.join("dst"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("1.txt"), "1").unwrap();
    std::fs::write(src.join("2.txt"), "2").unwrap();
    let lock = open_exclusively(&src.join("2.txt"));
    let (errors, undo) = run_transfer(vec![(src, dst.clone())], ClipboardAction::Copy);
    drop(lock);
    assert!(errors[0].contains("Ctrl+Z"), "{:?}", errors);
    assert_eq!(file_names(&dst), ["1.txt"]);
    let out = crate::undo::execute_undo_record(&undo.expect("undo record"));
    assert!(out.errors.is_empty() && !dst.exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn partly_failed_trash_reports_only_moved_items() {
    let root = make_temp_dir("partial_trash");
    let (a, b) = (root.join("a.txt"), root.join("b.txt"));
    std::fs::write(&a, "a").unwrap();
    std::fs::write(&b, "b").unwrap();
    let lock = open_exclusively(&b);
    let (moved, err) = trash_tracked(&[a.clone(), b.clone()]);
    drop(lock);
    assert!(err.is_some() && b.exists());
    assert_eq!(moved.contains(&a), !a.exists());
    assert!(!moved.contains(&b));
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn paths_longer_than_260_chars_can_be_listed_and_copied() {
    let root = make_temp_dir("longpath");
    let mut deep = root.clone();
    for _ in 0..6 {
        deep = deep.join("d".repeat(50));
    }
    std::fs::create_dir_all(&deep).unwrap();
    let f = deep.join("deep.txt");
    std::fs::write(&f, "x").unwrap();
    assert!(f.as_os_str().len() > 260);

    let listed = read_directory_entries(&deep).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, f, "表示用のパスには接頭辞を付けない");
    copy_to_exact_path(&f, &deep.join("copy.txt")).unwrap();
    copy_to_exact_path(&f, &root.join("out.txt")).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("out.txt")).unwrap(), "x");
    // 長すぎる項目があっても、送れる項目はゴミ箱へ送る
    let (moved, err) = trash_tracked(&[f.clone(), root.join("out.txt")]);
    assert_eq!(moved, vec![root.join("out.txt")]);
    assert!(err.unwrap().contains("長すぎる"));
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn space_shortage_is_found_per_volume() {
    let dir = std::env::temp_dir();
    let free = disk_space(&dir).unwrap().free;
    assert!(find_space_shortage(&[(dir.clone(), 1)]).is_none());
    // 1 件ずつは収まっても、合計で足りなければ検出する
    let part = free / 2 + 512 * 1024 * 1024;
    let shortage = find_space_shortage(&[(dir.clone(), part), (dir, part)]).unwrap();
    assert_eq!(shortage.needed, part * 2);
}

#[test]
fn invalid_windows_names_are_rejected() {
    for bad in [
        "", " ", "a?b", "a:b", "a/b", "end.", "end ", "CON", "nul.txt", "com1",
    ] {
        assert!(invalid_name_reason(bad).is_some(), "{:?}", bad);
    }
    for ok in [".gitignore", "資料 (1).txt", "console", "com10", "a.b.c"] {
        assert!(invalid_name_reason(ok).is_none(), "{:?}", ok);
    }
}
