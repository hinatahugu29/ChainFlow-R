use crate::runtime::Runtime;
use serde::Serialize;
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use crate::types::AppMessage;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OfficeKind {
    Word,
    Excel,
    PowerPoint,
}

/// Office ファイル種別を拡張子から判定する
pub fn detect_office_kind(path: &Path) -> Option<OfficeKind> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "doc" | "docx" => Some(OfficeKind::Word),
        "xls" | "xlsx" | "xlsm" => Some(OfficeKind::Excel),
        "ppt" | "pptx" => Some(OfficeKind::PowerPoint),
        _ => None,
    }
}

/// 拡張子で先に絞り込み、該当する時だけフォルダか確認する
/// （右クリックメニュー表示中は毎フレーム呼ばれるため、無関係な項目で stat しない）
pub fn is_convertible_office_file(path: &Path) -> bool {
    detect_office_kind(path).is_some() && !path.is_dir()
}

/// 選択パス群から PDF 変換対象の Office ファイルのみを抽出する
pub fn filter_convertible_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|p| is_convertible_office_file(p))
        .cloned()
        .collect()
}

/// 同名回避しつつ出力先 PDF パスを決定する（同一バッチ内の衝突も回避）
pub fn generate_unique_pdf_path(src: &Path, reserved: &mut HashSet<PathBuf>) -> PathBuf {
    let parent = src.parent().unwrap_or_else(|| Path::new("."));
    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("document");

    let base_candidate = parent.join(format!("{}.pdf", stem));
    if !base_candidate.exists() && !reserved.contains(&base_candidate) {
        reserved.insert(base_candidate.clone());
        return base_candidate;
    }

    for idx in 1..=9999 {
        let candidate = parent.join(format!("{}_{}.pdf", stem, idx));
        if !candidate.exists() && !reserved.contains(&candidate) {
            reserved.insert(candidate.clone());
            return candidate;
        }
    }

    let fallback = parent.join(format!("{}_pdf.pdf", stem));
    reserved.insert(fallback.clone());
    fallback
}

#[derive(Serialize)]
struct PdfJob {
    index: usize,
    kind: &'static str,
    src: String,
    dst: String,
}

#[cfg(windows)]
fn find_soffice_path() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("soffice.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for fixed in [
        r"C:\Program Files\LibreOffice\program\soffice.exe",
        r"C:\Program Files (x86)\LibreOffice\program\soffice.exe",
    ] {
        let p = PathBuf::from(fixed);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[cfg(not(windows))]
fn find_soffice_path() -> Option<PathBuf> {
    Some(PathBuf::from("soffice"))
}

/// LibreOffice (`soffice --headless --convert-to pdf`) で単一ファイルを変換する
/// LibreOffice 1 ファイルあたりの変換上限時間（固まったプロセスを待ち続けないため）
const LIBREOFFICE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// パスを `file:///C:/...` 形式の URL にする（LibreOffice の `-env:UserInstallation` 用）。
/// 英数字と一部記号以外は UTF-8 バイト単位でパーセントエンコードする。
pub fn path_to_file_url(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s).to_string();
    let mut out = String::from("file:///");
    for b in s.trim_start_matches('/').bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// 子プロセスとその子孫をまとめて終了する（soffice.exe は soffice.bin を起動するため）
fn kill_process_tree(child: &mut std::process::Child) {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = cmd.status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn convert_with_libreoffice(
    soffice: &Path,
    src: &Path,
    dst: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let temp_dir = std::env::temp_dir().join(format!(
        "chainflow_lo_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("一時フォルダの作成に失敗しました: {}", e))?;

    // 使い捨てのユーザープロファイルを使い、起動中の LibreOffice へ処理が渡されるのを防ぐ
    let out_dir = temp_dir.join("out");
    let profile_dir = temp_dir.join("profile");
    let stderr_path = temp_dir.join("stderr.txt");
    let result = (|| -> Result<(), String> {
        std::fs::create_dir_all(&out_dir)
            .map_err(|e| format!("一時フォルダの作成に失敗しました: {}", e))?;
        let stderr_file = std::fs::File::create(&stderr_path)
            .map_err(|e| format!("一時ファイルの作成に失敗しました: {}", e))?;

        let mut cmd = Command::new(soffice);
        cmd.arg(format!(
            "-env:UserInstallation={}",
            path_to_file_url(&profile_dir)
        ))
        .args([
            "--headless",
            "--norestore",
            "--nolockcheck",
            "--convert-to",
            "pdf",
            "--outdir",
        ])
        .arg(&out_dir)
        .arg(src)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file));

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("LibreOffice の起動に失敗しました: {}", e))?;

        let started = std::time::Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(e) => {
                    kill_process_tree(&mut child);
                    return Err(format!("LibreOffice の監視に失敗しました: {}", e));
                }
            }
            if cancel.load(Ordering::Relaxed) {
                kill_process_tree(&mut child);
                return Err(crate::file_ops::CANCELLED_MSG.to_string());
            }
            if started.elapsed() > LIBREOFFICE_TIMEOUT {
                kill_process_tree(&mut child);
                return Err(format!(
                    "LibreOffice の変換が {} 秒以内に終わらなかったため中止しました: {}",
                    LIBREOFFICE_TIMEOUT.as_secs(),
                    src.display()
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        };

        if !status.success() {
            let stderr = std::fs::read_to_string(&stderr_path)
                .unwrap_or_default()
                .trim()
                .to_string();
            return Err(format!(
                "LibreOffice 変換エラー ({}): {}",
                src.display(),
                if stderr.is_empty() {
                    format!("exit code {:?}", status.code())
                } else {
                    stderr
                }
            ));
        }
        Ok(())
    })();

    let result = match result {
        Ok(()) => {
            let stem = src
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("document");
            let produced = out_dir.join(format!("{}.pdf", stem));
            if produced.exists() {
                std::fs::rename(&produced, dst)
                    .or_else(|_| {
                        std::fs::copy(&produced, dst)?;
                        std::fs::remove_file(&produced)
                    })
                    .map_err(|e| format!("PDF の配置に失敗しました ({}): {}", dst.display(), e))
            } else {
                Err(format!(
                    "LibreOffice で PDF が生成されませんでした: {}",
                    src.display()
                ))
            }
        }
        Err(e) => Err(e),
    };

    let _ = std::fs::remove_dir_all(&temp_dir);
    result
}

/// Office からの出力（1 ファイルごとの結果行）がこの時間途切れたら、応答なしとみなして強制終了する
#[cfg(windows)]
const OFFICE_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);
/// キャンセル後、スクリプトが自分で止まるのを待つ時間
#[cfg(windows)]
const OFFICE_CANCEL_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// PowerShell（Office COM）の出力を監視し、応答なし・キャンセル時に強制終了する。
///
/// 出力を別スレッドで読むので、Office が非表示のダイアログ等で止まっても読み取りで固まらない。
/// 強制終了時は PowerShell に加えて、スクリプトが起動した Office プロセス（`PID:` 行で通知）も終了する。
#[cfg(windows)]
struct OfficeSupervisor {
    child: std::process::Child,
    rx: std::sync::mpsc::Receiver<String>,
    cancel: Arc<AtomicBool>,
    last_output: std::time::Instant,
    cancel_since: Option<std::time::Instant>,
    office_pids: Vec<u32>,
    timed_out: bool,
    idle_timeout: std::time::Duration,
    cancel_grace: std::time::Duration,
}

#[cfg(windows)]
impl OfficeSupervisor {
    fn new(
        child: std::process::Child,
        stdout: Option<std::process::ChildStdout>,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Some(stdout) = stdout {
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        Self {
            child,
            rx,
            cancel,
            last_output: std::time::Instant::now(),
            cancel_since: None,
            office_pids: Vec::new(),
            timed_out: false,
            idle_timeout: OFFICE_IDLE_TIMEOUT,
            cancel_grace: OFFICE_CANCEL_GRACE,
        }
    }

    fn kill_all(&mut self) {
        kill_process_tree(&mut self.child);
        for pid in std::mem::take(&mut self.office_pids) {
            let _ = Command::new("taskkill")
                .args(["/F", "/PID", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
    }

    fn finish(mut self) {
        let _ = self.child.wait();
    }
}

#[cfg(windows)]
impl Iterator for OfficeSupervisor {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        loop {
            match self.rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(line) => {
                    self.last_output = std::time::Instant::now();
                    if let Some(pid) = line.trim().strip_prefix("PID:") {
                        if let Ok(pid) = pid.parse() {
                            self.office_pids.push(pid);
                        }
                        continue;
                    }
                    return Some(line);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if self.cancel.load(Ordering::Relaxed) {
                        let since = *self
                            .cancel_since
                            .get_or_insert_with(std::time::Instant::now);
                        if since.elapsed() >= self.cancel_grace {
                            self.kill_all();
                            return None;
                        }
                    }
                    if self.last_output.elapsed() >= self.idle_timeout {
                        self.timed_out = true;
                        self.kill_all();
                        return None;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

/// PowerShell + MS Office COM によるバッチ変換スクリプト（純 ASCII・JSON は UTF-8 で読み込み）
#[cfg(windows)]
const MS_OFFICE_PS_SCRIPT: &str = r#"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'Stop'
$jobsPath = $env:CHAINFLOW_PDF_JOBS
$cancelPath = $env:CHAINFLOW_PDF_CANCEL
# Dummy password: protected files fail immediately instead of showing an invisible prompt
$noPw = '__chainflow_no_password__'
$raw = [System.IO.File]::ReadAllText($jobsPath, [System.Text.Encoding]::UTF8)
# Windows PowerShell 5.1 emits a JSON array as ONE pipeline object; unroll it explicitly
$jobs = @($raw | ConvertFrom-Json | ForEach-Object { $_ })

# Report PIDs of Office processes started by this script, so the caller can kill only those
# if Office hangs (an Office instance the user already had open is never reported)
function Get-OfficePids($name) {
    @(Get-Process -Name $name -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
}
function Report-NewPids($name, $before) {
    foreach ($p in (Get-OfficePids $name)) {
        if ($before -notcontains $p) {
            [Console]::Out.WriteLine("PID:$p")
            [Console]::Out.Flush()
        }
    }
}

$word = $null
$excel = $null
$ppt = $null
$wordFailed = $false
$excelFailed = $false
$pptFailed = $false

try {
    foreach ($job in $jobs) {
        if ($cancelPath -and (Test-Path -LiteralPath $cancelPath)) {
            [Console]::Out.WriteLine("CANCELLED")
            [Console]::Out.Flush()
            break
        }
        $idx = $job.index
        $kind = $job.kind
        $src = $job.src
        $dst = $job.dst
        try {
            if ($kind -eq 'word') {
                if ($wordFailed) {
                    [Console]::Out.WriteLine("NO_COM:$idx")
                    [Console]::Out.Flush()
                    continue
                }
                if ($null -eq $word) {
                    try {
                        $before = Get-OfficePids 'WINWORD'
                        $word = New-Object -ComObject Word.Application
                        Report-NewPids 'WINWORD' $before
                        $word.Visible = $false
                        $word.DisplayAlerts = 0
                    } catch {
                        $wordFailed = $true
                        [Console]::Out.WriteLine("NO_COM:$idx")
                        [Console]::Out.Flush()
                        continue
                    }
                }
                $doc = $word.Documents.Open($src, $false, $true, $false, $noPw, $noPw, $false, $noPw, $noPw)
                try {
                    $doc.ExportAsFixedFormat($dst, 17)
                } finally {
                    $doc.Close($false)
                }
                [Console]::Out.WriteLine("OK:$idx")
                [Console]::Out.Flush()
            } elseif ($kind -eq 'excel') {
                if ($excelFailed) {
                    [Console]::Out.WriteLine("NO_COM:$idx")
                    [Console]::Out.Flush()
                    continue
                }
                if ($null -eq $excel) {
                    try {
                        $before = Get-OfficePids 'EXCEL'
                        $excel = New-Object -ComObject Excel.Application
                        Report-NewPids 'EXCEL' $before
                        $excel.Visible = $false
                        $excel.DisplayAlerts = $false
                    } catch {
                        $excelFailed = $true
                        [Console]::Out.WriteLine("NO_COM:$idx")
                        [Console]::Out.Flush()
                        continue
                    }
                }
                # (WriteResPassword is NOT passed: a dummy one makes Excel refuse even unprotected books)
                $wb = $excel.Workbooks.Open($src, 0, $true, 5, $noPw)
                try {
                    if ($wb.Worksheets.Count -ge 1) {
                        $sheet = $wb.Worksheets.Item(1)
                        $sheet.ExportAsFixedFormat(0, $dst)
                    } else {
                        $wb.ExportAsFixedFormat(0, $dst)
                    }
                } finally {
                    $wb.Close($false)
                }
                [Console]::Out.WriteLine("OK:$idx")
                [Console]::Out.Flush()
            } elseif ($kind -eq 'ppt') {
                if ($pptFailed) {
                    [Console]::Out.WriteLine("NO_COM:$idx")
                    [Console]::Out.Flush()
                    continue
                }
                if ($null -eq $ppt) {
                    try {
                        $before = Get-OfficePids 'POWERPNT'
                        $ppt = New-Object -ComObject PowerPoint.Application
                        Report-NewPids 'POWERPNT' $before
                    } catch {
                        $pptFailed = $true
                        [Console]::Out.WriteLine("NO_COM:$idx")
                        [Console]::Out.Flush()
                        continue
                    }
                }
                $pres = $ppt.Presentations.Open("${src}::${noPw}::${noPw}", -1, 0, 0)
                try {
                    $pres.SaveAs($dst, 32)
                } finally {
                    $pres.Close()
                }
                [Console]::Out.WriteLine("OK:$idx")
                [Console]::Out.Flush()
            }
        } catch {
            $msg = $_.Exception.Message -replace "[\r\n]+", " "
            [Console]::Out.WriteLine("ERR:${idx}:${msg}")
            [Console]::Out.Flush()
        }
    }
} finally {
    if ($null -ne $word) {
        try { $word.Quit() } catch {}
        try { [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($word) } catch {}
    }
    if ($null -ne $excel) {
        try { $excel.Quit() } catch {}
        try { [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($excel) } catch {}
    }
    if ($null -ne $ppt) {
        try { $ppt.Quit() } catch {}
        try { [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($ppt) } catch {}
    }
}
"#;

/// 非同期で選択された Office ファイル群を PDF に変換する（MS Office 優先 → LibreOffice フォールバック）
pub fn spawn_convert_to_pdf(
    rt: &Runtime,
    tx: Sender<AppMessage>,
    op_id: u64,
    cancel_flag: Arc<AtomicBool>,
    paths: Vec<PathBuf>,
) {
    let tx_panic = tx.clone();
    rt.spawn_long("pdf", move || {
        let mut reserved = HashSet::new();
        let mut planned: Vec<(PathBuf, PathBuf, OfficeKind)> = Vec::new();
        let mut affected = HashSet::new();

        for src in paths {
            let Some(kind) = detect_office_kind(&src) else {
                continue;
            };
            let abs_src = if src.is_absolute() {
                src
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(&src))
                    .unwrap_or(src)
            };
            let dst = generate_unique_pdf_path(&abs_src, &mut reserved);
            if let Some(parent) = dst.parent() {
                affected.insert(parent.to_path_buf());
            }
            planned.push((abs_src, dst, kind));
        }

        let total = planned.len();
        if total == 0 {
            let _ = tx.send(AppMessage::FileOperationFinished {
                op_id: Some(op_id),
                affected_dirs: Vec::new(),
                removed_paths: Vec::new(),
                restored_paths: Vec::new(),
                errors: Vec::new(),
                undo_record: None,
            });
            return;
        }

        let mut errors: Vec<String> = Vec::new();
        let mut fallback_indices: Vec<usize> = Vec::new();
        let mut completed: usize = 0;

        #[cfg(windows)]
        {
            let jobs: Vec<PdfJob> = planned
                .iter()
                .enumerate()
                .map(|(idx, (src, dst, kind))| PdfJob {
                    index: idx,
                    kind: match kind {
                        OfficeKind::Word => "word",
                        OfficeKind::Excel => "excel",
                        OfficeKind::PowerPoint => "ppt",
                    },
                    src: src.to_string_lossy().into_owned(),
                    dst: dst.to_string_lossy().into_owned(),
                })
                .collect();

            let stamp = format!(
                "{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let jobs_file = std::env::temp_dir().join(format!("chainflow_pdf_jobs_{}.json", stamp));
            let cancel_file =
                std::env::temp_dir().join(format!("chainflow_pdf_cancel_{}.flag", stamp));

            if let Ok(json) = serde_json::to_string(&jobs) {
                if std::fs::write(&jobs_file, json).is_ok() {
                    let mut cmd = Command::new("powershell.exe");
                    cmd.args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-Command",
                        MS_OFFICE_PS_SCRIPT,
                    ])
                    .env("CHAINFLOW_PDF_JOBS", &jobs_file)
                    .env("CHAINFLOW_PDF_CANCEL", &cancel_file)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW);

                    // キャンセル監視スレッド（sentinel ファイルを作成して PowerShell 側で安全終了）
                    let cancel_watcher_stop = Arc::new(AtomicBool::new(false));
                    let watcher_flag = cancel_flag.clone();
                    let watcher_stop = cancel_watcher_stop.clone();
                    let watcher_cancel_file = cancel_file.clone();
                    let watcher = std::thread::spawn(move || {
                        while !watcher_stop.load(Ordering::Relaxed) {
                            if watcher_flag.load(Ordering::Relaxed) {
                                let _ = std::fs::write(&watcher_cancel_file, b"1");
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                    });

                    let mut handled: HashSet<usize> = HashSet::new();

                    if let Ok(mut child) = cmd.spawn() {
                        let stdout = child.stdout.take();
                        let mut sup = OfficeSupervisor::new(child, stdout, cancel_flag.clone());
                        {
                            for line in &mut sup {
                                let trimmed = line.trim();
                                if trimmed == "CANCELLED" {
                                    break;
                                } else if let Some(rest) = trimmed.strip_prefix("OK:") {
                                    if let Ok(idx) = rest.parse::<usize>() {
                                        handled.insert(idx);
                                        completed += 1;
                                        let item_name = planned
                                            .get(idx)
                                            .and_then(|(s, _, _)| s.file_name())
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let _ = tx.send(AppMessage::FileOperationProgress {
                                            op_id,
                                            completed,
                                            total,
                                            current_item: item_name,
                                        });
                                    }
                                } else if let Some(rest) = trimmed.strip_prefix("NO_COM:") {
                                    if let Ok(idx) = rest.parse::<usize>() {
                                        handled.insert(idx);
                                        fallback_indices.push(idx);
                                    }
                                } else if let Some(rest) = trimmed.strip_prefix("ERR:") {
                                    if let Some((idx_str, msg)) = rest.split_once(':') {
                                        if let Ok(idx) = idx_str.parse::<usize>() {
                                            handled.insert(idx);
                                            completed += 1;
                                            let name = planned
                                                .get(idx)
                                                .and_then(|(s, _, _)| s.file_name())
                                                .and_then(|n| n.to_str())
                                                .unwrap_or("(不明)");
                                            errors.push(format!("PDF変換失敗 ({}): {}", name, msg));
                                            let _ = tx.send(AppMessage::FileOperationProgress {
                                                op_id,
                                                completed,
                                                total,
                                                current_item: name.to_string(),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        if sup.timed_out {
                            errors.push(format!(
                                "Office が {} 秒間応答しなかったため中止しました（未変換分は LibreOffice で再試行します）",
                                OFFICE_IDLE_TIMEOUT.as_secs()
                            ));
                        }
                        sup.finish();
                    } else {
                        // PowerShell 起動自体に失敗した場合は全件 LibreOffice へフォールバック
                        fallback_indices.extend(0..total);
                        handled.extend(0..total);
                    }

                    cancel_watcher_stop.store(true, Ordering::Relaxed);
                    let _ = watcher.join();

                    if !cancel_flag.load(Ordering::Relaxed) {
                        for idx in 0..total {
                            if !handled.contains(&idx) {
                                fallback_indices.push(idx);
                            }
                        }
                    }
                } else {
                    fallback_indices.extend(0..total);
                }
            }

            let _ = std::fs::remove_file(&jobs_file);
            let _ = std::fs::remove_file(&cancel_file);
        }

        #[cfg(not(windows))]
        {
            fallback_indices.extend(0..total);
        }

        // MS Office が利用できなかった項目を LibreOffice でフォールバック変換
        if !fallback_indices.is_empty() && !cancel_flag.load(Ordering::Relaxed) {
            if let Some(soffice) = find_soffice_path() {
                for idx in fallback_indices {
                    if cancel_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let (src, dst, _) = &planned[idx];
                    let item_name = src
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_string();
                    let _ = tx.send(AppMessage::FileOperationProgress {
                        op_id,
                        completed,
                        total,
                        current_item: format!("{} (LibreOffice)", item_name),
                    });
                    if let Err(e) = convert_with_libreoffice(&soffice, src, dst, &cancel_flag) {
                        errors.push(e);
                    }
                    completed += 1;
                    let _ = tx.send(AppMessage::FileOperationProgress {
                        op_id,
                        completed,
                        total,
                        current_item: item_name,
                    });
                }
            } else {
                errors.push(
                    "PDF変換に失敗しました: Microsoft Office または LibreOffice が見つかりません。"
                        .to_string(),
                );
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
    }, crate::file_ops::finish_on_panic(tx_panic, Some(op_id)));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 実機の Office / LibreOffice を使う確認用テスト。
    /// `CHAINFLOW_PDF_TEST_DIR` に plain.docx / pw.docx などを置いて
    /// `cargo test -- --ignored office_conversion` で実行する。
    #[test]
    #[ignore]
    fn office_conversion_skips_password_protected_files() {
        let Some(dir) = std::env::var_os("CHAINFLOW_PDF_TEST_DIR").map(PathBuf::from) else {
            return;
        };
        let names = [
            "plain.docx",
            "pw.docx",
            "plain.xlsx",
            "pw.xlsx",
            "plain.pptx",
            "pw.pptx",
        ];
        let paths: Vec<PathBuf> = names
            .iter()
            .map(|n| dir.join(n))
            .filter(|p| p.exists())
            .collect();
        let (tx, rx) = std::sync::mpsc::channel();
        let started = std::time::Instant::now();
        spawn_convert_to_pdf(
            &Runtime::new().unwrap(),
            tx,
            1,
            Arc::new(AtomicBool::new(false)),
            paths,
        );
        let errors = loop {
            match rx
                .recv_timeout(std::time::Duration::from_secs(240))
                .expect("timed out")
            {
                AppMessage::FileOperationFinished { errors, .. } => break errors,
                _ => continue,
            }
        };
        eprintln!("elapsed {:?}, errors: {:#?}", started.elapsed(), errors);
        for n in ["plain.docx", "plain.xlsx", "plain.pptx"] {
            if dir.join(n).exists() {
                assert!(
                    dir.join(n).with_extension("pdf").exists(),
                    "{} の PDF がない",
                    n
                );
            }
        }
        let protected = names
            .iter()
            .filter(|n| n.starts_with("pw") && dir.join(n).exists())
            .count();
        assert_eq!(errors.len(), protected, "{:?}", errors);
    }

    #[test]
    #[ignore]
    fn libreoffice_converts_with_isolated_profile() {
        let (Some(dir), Some(soffice)) = (
            std::env::var_os("CHAINFLOW_PDF_TEST_DIR").map(PathBuf::from),
            find_soffice_path(),
        ) else {
            return;
        };
        let dst = dir.join("plain_lo.pdf");
        let _ = std::fs::remove_file(&dst);
        convert_with_libreoffice(
            &soffice,
            &dir.join("plain.docx"),
            &dst,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(dst.exists());
        // 中止フラグが立っていれば即座にキャンセル扱いで返る
        let cancelled = convert_with_libreoffice(
            &soffice,
            &dir.join("plain.docx"),
            &dir.join("cancelled.pdf"),
            &AtomicBool::new(true),
        );
        assert_eq!(cancelled, Err(crate::file_ops::CANCELLED_MSG.to_string()));
        assert!(!dir.join("cancelled.pdf").exists());
    }

    #[cfg(windows)]
    fn spawn_hanging_script(extra_pid: u32) -> std::process::Child {
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!(
                    "[Console]::Out.WriteLine('PID:{}'); [Console]::Out.WriteLine('OK:0'); [Console]::Out.Flush(); Start-Sleep -Seconds 60",
                    extra_pid
                ),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap()
    }

    /// 応答が途切れたら PowerShell と、通知された Office 相当のプロセスを強制終了する
    #[cfg(windows)]
    #[test]
    fn office_supervisor_kills_hung_script_and_reported_processes() {
        let mut fake_office = Command::new("ping")
            .args(["-n", "120", "127.0.0.1"])
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let mut child = spawn_hanging_script(fake_office.id());
        let stdout = child.stdout.take();
        let mut sup = OfficeSupervisor::new(child, stdout, Arc::new(AtomicBool::new(false)));

        // PowerShell の起動は遅いことがあるので、最初の出力を受け取ってから短い待ち時間にする
        assert_eq!(
            sup.next().as_deref(),
            Some("OK:0"),
            "PID lines are consumed internally"
        );
        sup.idle_timeout = std::time::Duration::from_secs(2);
        let started = std::time::Instant::now();
        assert_eq!(sup.next(), None);
        assert!(sup.timed_out);
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        sup.finish();

        // 通知されたプロセスも終了している
        let exited = (0..50).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            fake_office.try_wait().ok().flatten().is_some()
        });
        assert!(exited, "reported Office process should be killed");
    }

    #[cfg(windows)]
    #[test]
    fn office_supervisor_stops_after_cancel_grace() {
        let mut fake_office = Command::new("ping")
            .args(["-n", "120", "127.0.0.1"])
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let mut child = spawn_hanging_script(fake_office.id());
        let stdout = child.stdout.take();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut sup = OfficeSupervisor::new(child, stdout, cancel.clone());
        sup.cancel_grace = std::time::Duration::from_millis(500);

        assert_eq!(sup.next().as_deref(), Some("OK:0"));
        cancel.store(true, Ordering::Relaxed);
        let started = std::time::Instant::now();
        assert_eq!(sup.next(), None);
        assert!(!sup.timed_out);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        sup.finish();
        let _ = fake_office.kill();
        let _ = fake_office.wait();
    }

    #[test]
    fn file_url_encodes_spaces_and_non_ascii() {
        assert_eq!(
            path_to_file_url(Path::new(r"C:\Users\A B\テスト")),
            "file:///C:/Users/A%20B/%E3%83%86%E3%82%B9%E3%83%88"
        );
        assert_eq!(
            path_to_file_url(Path::new(r"\\?\C:\tmp\p")),
            "file:///C:/tmp/p"
        );
    }

    #[test]
    fn detects_office_extensions_case_insensitively() {
        assert_eq!(
            detect_office_kind(Path::new("a.DOCX")),
            Some(OfficeKind::Word)
        );
        assert_eq!(
            detect_office_kind(Path::new("b.xls")),
            Some(OfficeKind::Excel)
        );
        assert_eq!(
            detect_office_kind(Path::new("c.XLSM")),
            Some(OfficeKind::Excel)
        );
        assert_eq!(
            detect_office_kind(Path::new("d.pptx")),
            Some(OfficeKind::PowerPoint)
        );
        assert_eq!(detect_office_kind(Path::new("e.pdf")), None);
        assert_eq!(detect_office_kind(Path::new("f.txt")), None);
    }

    #[test]
    fn unique_pdf_path_avoids_existing_and_batch_collisions() {
        let dir = std::env::temp_dir().join(format!("chainflow_pdf_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 既に report.pdf が存在するケース
        std::fs::write(dir.join("report.pdf"), b"existing").unwrap();

        let mut reserved = HashSet::new();
        let p1 = generate_unique_pdf_path(&dir.join("report.xlsx"), &mut reserved);
        let p2 = generate_unique_pdf_path(&dir.join("report.docx"), &mut reserved);

        assert_eq!(p1, dir.join("report_1.pdf"));
        assert_eq!(p2, dir.join("report_2.pdf"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
