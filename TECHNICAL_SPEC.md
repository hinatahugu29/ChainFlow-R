# ChainFlow-R 技術仕様書（TECHNICAL_SPEC）

## 1. 概要と設計思想

**ChainFlow-R** は、Rust + `eframe`/`egui`（`wgpu`）で構築された Windows 向け高速ネイティブファイラー（`filer.exe`）および並列ファイル検索ツール（`search.exe`）です。

### 設計上の 5 つの柱
1. **マルチタブ × マルチレーン × Miller Columns のホバー駆動 UI**
   - 縦積みレーンと横展開カラムを自由に組み合わせ、マウスホバー中のペインを最優先の操作対象（アドレスバー連動、`Alt+D`、`Ctrl+A`、`Ctrl+V`、`/` 絞り込み、`F` お気に入り等）として扱う。
   - ファイル選択や選択解除時に開いている右ペインを消さずに維持し、左ペインから右ペインへのシームレスな比較・ドラッグ＆ドロップを可能にする。
2. **SMB / ネットワークドライブでの体感速度最適化**
   - Win32 `FindFirstFileExW`（`FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`）で 1 往復一括列挙。
   - `.lnk` 解決・ドライブ列挙・画像デコード・プレビュー生成をすべてバックグラウンドスレッドへ追い出し、**UI スレッド上の同期 I/O を徹底排除**。
   - 並行して走る列挙の結果は依頼順の通し番号で新旧を判定し、遅れて届いた古い結果（ファイル操作の完了前に始めた列挙を含む）は捨てる。採用した結果は、同じフォルダを開いている全レーンへ反映する（`src/app/listing_order.rs`）。
   - インメモリ LRU キャッシュ（256 フォルダ）＋ Stale-While-Revalidate により、再訪時の体感待ち時間をほぼ 0ms 化。
3. **安全第一のファイル操作**
   - ドラッグ＆ドロップはアプリ内・外部ともに **原則コピー**（意図して `Shift` を押した時のみ移動）。
   - ネットワークドライブ（`DRIVE_REMOTE` / UNC）にはゴミ箱が存在しないため、`Delete` であっても必ず自前の確認ダイアログを表示。
   - 上書き移動／コピー時のデータ消失防止、ジャンクションループ防止、読み取り専用属性の解除リトライ、`$Recycle.Bin` の `$I`/`$R` 解析によるゴミ箱からの Undo 復元を実装。
4. **外部アプリを起動しない Pure Rust 完結**
   - Excel（`calamine`）・CSV/TSV・ZIP（`zip` v9 + `encoding_rs`）・Word（`.docx` XML 抜粋）・画像・テキストを単一バイナリ内で非同期プレビュー。
   - ZIP 圧縮・スマート展開も外部 EXE 不要でネイティブ処理（CP932 日本語ファイル名・タイムスタンプ保持・Zip Slip 対策・Windows 予約名サニタイズ・中断時部分展開クリーンアップ）。
5. **軽量ランタイム ＆ 単一バイナリ配布**
   - 非同期ランタイム依存（`tokio`）を廃し、標準スレッドベースの軽量実行器（`src/runtime.rs`）を採用。
   - Release ビルドは `windows_subsystem = "windows"`（コンソール窓非表示）、`winresource` によるマルチ解像度アイコン埋め込み、`lto = "thin"` / `codegen-units = 1` / `strip = true` で最適化。

---

## 2. システムアーキテクチャ

```mermaid
flowchart TB
    subgraph UI["UI スレッド (eframe / egui / wgpu)"]
        App["FilerApp (src/app.rs)"]
        Shortcuts["shortcuts.rs<br/>グローバル・ホバー操作"]
        Views["ui/*<br/>lane_view / sidebar / preview_panel /<br/>palette / dialogs / status_bar / minimap"]
        Cache["DirCache (LRU 256)<br/>path_is_dir_cache"]
        App --> Shortcuts
        App --> Views
        App <--> Cache
    end

    subgraph BG["バックグラウンドスレッド (src/runtime.rs)"]
        DirLoad["file_ops::spawn_load_directory<br/>FindFirstFileExW + 後追い .lnk 解決"]
        FileOps["file_ops / undo / recycle_bin<br/>進捗付きコピー・移動・ゴミ箱・復元"]
        Archive["archive.rs<br/>ネイティブ ZIP 圧縮・スマート展開"]
        Pdf["pdf_convert.rs<br/>MS Office COM → LibreOffice"]
        Preview["preview.rs (PreviewCache)<br/>Excel / CSV / ZIP / Word / 画像 / サムネイル"]
    end

    subgraph Watch["ファイルシステム監視"]
        Watcher["DirWatcher (notify)<br/>非再帰監視 + 300ms デバウンス"]
    end

    App -- "spawn_blocking" --> BG
    BG -- "mpsc::Sender<AppMessage> / PreviewResult<br/>+ ctx.request_repaint()" --> App
    Watcher -- "変更ディレクトリ通知<br/>+ ctx.request_repaint()" --> App
```

### スレッドモデルと UI 応答性保証
- **UI スレッド**は描画・入力処理・メモリキャッシュ参照・チャネルの `try_recv()` のみを行う。
- ディスク I/O・SMB アクセス・ファイル解析・外部プロセス起動はすべて `Runtime::spawn_blocking` で別スレッドへ委譲し、完了／進捗を `std::sync::mpsc` チャネル経由で UI スレッドへ返す。
- プレビュー読み込みは世代番号（`generation: u64`）で管理し、矢印キーで高速に連続選択しても古い読み込み結果を自動破棄して最新選択のみ反映する。

---

## 3. データモデル

```text
FilerApp
 └── tabs: Vec<Tab>                      # 作業スペース（タブ）
      ├── bucket: Vec<PathBuf>           # タブ独立の収集リスト (Alt+Click)
      ├── scroll_offset / content_height / viewport_height  # ミニマップ連動用実測値
      └── lanes: Vec<Lane>               # 縦積みレーン (V で追加)
           ├── history_back / history_forward (最大 50 件)
           ├── h_scroll_offset / h_max_scroll (実測上限クランプ)
           ├── last_hovered_col_idx      # アドレスバー連動の安定化
           └── columns: Vec<Column>      # Miller Columns (右方向展開)
                ├── width / is_manual_width / sort_mode / sort_desc / filter_mode / view_mode
                ├── filter_query / filter_open  # ペイン内オンデマンド絞り込み
                └── sections: Vec<Section>      # 複数フォルダ同時展開に対応
                     ├── path: PathBuf
                     ├── entries: Vec<DirEntry>
                     └── cached_indices         # ソート・フィルタ結果キャッシュ
```

### ソート・絞り込みの最適化
- `Section::display_indices(sort_mode, sort_desc, filter_mode, filter_query)` は条件とエントリが変化した時だけ再計算してインデックス配列をキャッシュする。
- 自然順ソート（`natural_cmp`）は全角数字も含めて数値として比較し、絞り込み（`matches_filter_query`）は NFKC 正規化＋大文字小文字無視＋スペース区切り AND 検索を行う。
- 描画は `egui::ScrollArea::show_rows` による仮想スクロールのため、数千件のフォルダでも可視行のみ描画される。

---

## 4. Windows ネイティブ API 連携一覧

| 機能 | 使用 Win32 / COM API | モジュール | 目的 |
| :--- | :--- | :--- | :--- |
| 高速ディレクトリ列挙 | `FindFirstFileExW` (`FindExInfoBasic`, `FIND_FIRST_EX_LARGE_FETCH`) | `src/file_ops/listing.rs` | SMB 往復回数を最小化し属性・サイズ・更新日時を一括取得 |
| ネットワークドライブ判定 | `GetDriveTypeW` (`DRIVE_REMOTE`) + UNC 判定 | `src/file_ops/paths.rs` | ゴミ箱の無いネットワーク上の削除時に確認ダイアログを強制 |
| エクスプローラー準拠起動 | `ShellExecuteW`（`lpDirectory` に親フォルダ指定） | `src/file_ops/open.rs` | `.ahk` / `.bat` / `.exe` 等の相対パス参照の正常動作を保証 |
| ゴミ箱移動 | `SHFileOperationW` (`FO_DELETE`, `FOF_ALLOWUNDO`) | `src/file_ops/delete.rs` | ローカル項目の安全なゴミ箱移動 |
| ゴミ箱からの Undo 復元 | `$Recycle.Bin\<SID>\$I*` / `$R*` 直接解析（v1/v2・8.3短縮名対応） | `src/recycle_bin.rs` | `Ctrl+Z` による削除項目の元パス復元 |
| 空き容量 | `GetDiskFreeSpaceExW` | `src/file_ops/paths.rs` | サイドバー表示とコピー前の容量チェック |
| 260 文字超のパス | `\\?\` 接頭辞（`wide_path`） | `src/file_ops/paths.rs` | 深い階層の一覧・コピー |
| プロセス間の「開く」依頼 | 名前付きイベント（`CreateEventW` / `SetEvent`）＋依頼ファイル | `src/instance.rs` | `search.exe` の結果を起動中の `filer.exe` で表示 |
| `.lnk` フォルダ解決 | `IShellLinkW` / `IPersistFile` | `src/shortcut_lnk.rs` | ディレクトリを指す `.lnk` をカラムへ透過展開（後追い非同期） |
| OS サムネイル取得 | `IShellItemImageFactory::GetImage` + `GetDIBits` | `src/preview.rs` | PDF / PowerPoint / 動画等のネイティブサムネイル表示 |
| 外部 D&D・クリップボード | `IDataObject` (`CF_HDROP`, `Preferred DropEffect`) / `DoDragDrop` / `OleSetClipboard` | `src/drag_handler.rs` | エクスプローラー等との完全なコピペ・外部ドロップ相互運用 |
| 外部ドラッグ中実座標 | `GetCursorPos` + `ScreenToClient` | `src/win_chrome.rs` | 外部 OLE ドラッグ中の正確なドロップ先ペイン／フォルダ判定 |
| ダークタイトルバー | `DwmSetWindowAttribute` (`DWMWA_USE_IMMERSIVE_DARK_MODE`) | `src/win_chrome.rs` | Windows 10/11 のウィンドウ枠をダークテーマへ同期 |
| リアルタイム監視 | `notify`（内部で `ReadDirectoryChangesW`） | `src/dir_watcher.rs` | 開いているフォルダの変更を非再帰・デバウンス付きで自動反映。子フォルダの監視ハンドルは親フォルダのリネーム・移動を妨げるため、非アクティブ時は解放してポーリングへ切替、アプリ内のリネーム・移動・削除中は `pause_watching()` で一時停止 |

---

## 5. 主要サブシステム仕様

### 5.1 3 段リフレッシュとキャッシュ整合性
1. **リアルタイム監視 (`DirWatcher`)**: アクティブタブで開いているフォルダのみを非再帰監視。300ms デバウンス＋連続イベント時の最大待機フラッシュ付きで該当ディレクトリだけ再取得。監視失敗パスは `failed` 集合へ記録し毎フレームの再試行を防ぐ。
2. **ウィンドウ復帰時リフレッシュ**: 他アプリからフォーカスが戻った瞬間にアクティブタブを裏で静かに再取得（通知が届かない NAS / SMB の取りこぼし対策）。
3. **手動リフレッシュ (`🔄` / `F5`)**: `DirCache`・`path_is_dir_cache`・`PreviewCache`・監視失敗リストをすべてクリアして再取得。
4. **SMB ゴースト対策**: 移動・削除完了直後に `hidden_deleted_paths` で全タブ・全レーンから対象を即時非表示にし、SMB キャッシュ残像による一時的な再出現を抑制。

### 5.2 非同期プレビューエンジン (`src/preview.rs`, `src/ui/preview_panel.rs`)
- **Excel** (`.xlsx`/`.xls`/`.xlsm`/`.xlsb`/`.ods`): `calamine` でシート名一覧と先頭シートのみ先行読込し、他シートはタブ切替時にオンデマンド遅延読込（最大 120 行 × 30 列）。`.xlsx` / `.xlsm` は先頭の表示行のみをストリーミング読込し、それ以外の非ストリーミング形式は 40MB 超を省略してメモリ消費を抑制。
- **CSV / TSV**: UTF-8（BOM 除去）/ Shift_JIS 自動判定＋引用符対応パーサで表形式表示。
- **ZIP**: 解凍せずに先頭 300 エントリ＋合計展開サイズを表示（UTF-8 / CP932 対応）。
- **Word (`.docx`)**: `word/document.xml` から段落テキストを抽出。
- **画像**: バックグラウンドスレッドでデコード＋大画像のダウンサンプリングを実施し、UI スレッドでのテクスチャ生成負荷を軽減。
- **その他（PDF / PowerPoint / 動画等）**: `IShellItemImageFactory` で OS サムネイルを取得。

### 5.3 ドラッグ＆ドロップ ＆ クリップボード相互運用
- **原則コピー**: アプリ内・外部ともデフォルトは `Copy`。`Shift` 押下時のみ `Move`（外部 OLE でも `Shift` なしは `DROPEFFECT_COPY` のみ許可）。
- **シームレス外部移行**: ドラッグ中にウィンドウ外へ出た／`Alt` を押した（`Alt+Tab` 含む）／フォーカスを失った瞬間に自動で Windows OLE `DoDragDrop` へ切替。
- **OS クリップボード正本化**: 貼り付け（`Ctrl+V`）時は OS クリップボードの `CF_HDROP`＋`Preferred DropEffect` を優先参照し、エクスプローラーでコピー／切り取りしたファイルもそのまま貼り付け可能。
- **タブまたぎ操作**: タブ切替時に前タブの `active_lane_idx` / `active_col_idx` をクリアし、`Ctrl+V` はホバー中ペインを最優先に解決。
- **破壊的操作の対象ペイン**: `Delete` / `Shift+Delete` / `F2` / `Ctrl+C` / `Ctrl+X` は、最後にクリック・キー操作したペイン（active）の選択を最優先する。Miller Columns では左ペインに親フォルダの選択が残るため、ホバー優先だと親フォルダを誤って削除しうる。

### 5.4 PDF 変換 ＆ ネイティブ ZIP
- **PDF 変換 (`src/pdf_convert.rs`)**:
  - 対象: `.doc` / `.docx` / `.xls` / `.xlsx` / `.xlsm` / `.ppt` / `.pptx`（複数選択一括対応）。
  - 第 1 優先: 非表示 PowerShell（`CREATE_NO_WINDOW`）経由の MS Office COM（アプリ種別ごとに 1 インスタンス起動・読み取り専用・Excel は原則 1 シート目出力・パスワード保護スキップ・キャンセル用センチネルファイルによる安全な `Quit()`・180 秒無応答タイムアウト／中断時は変換用に起動した Office プロセスのみ強制終了）。
  - 第 2 優先: LibreOffice（`soffice.exe`、隔離プロファイル `-env:UserInstallation` 指定で既存 LibreOffice と衝突しない）。
  - 出力先: 元ファイルと同フォルダ（既存・同バッチ衝突時は `_1.pdf`, `_2.pdf` で自動回避）。
- **ZIP 圧縮・スマート展開 (`src/archive.rs`)**:
  - 圧縮: 選択項目を 1 つの Deflate ZIP へ圧縮し、元ファイルの更新日時を保持。中断時は未完成 ZIP を削除。
  - スマート展開: 直下が単一フォルダのみなら二重フォルダ化を防いで展開（既存フォルダ衝突時は `_1` へ回避）、散在ファイルなら `<ZIP名>` フォルダを作成して展開。暗号化 ZIP 検出・Zip Slip 拒否・Windows 予約名サニタイズ・展開中断時の部分フォルダクリーンアップを実装。

### 5.5 設定ファイルの永続化 (`src/session.rs`)
- **保存先優先順位**:
  1. 実行ファイル（`filer.exe`）と同フォルダに既に設定ファイルがある場合は **ポータブルモード** としてそこを使用。
  2. それ以外は `%APPDATA%\ChainFlow-R\` へ保存（旧バージョンのカレントディレクトリ設定があれば初回自動移行）。
- **安全性**: `.tmp` へ書き込んでから `rename` するアトミック保存。破損 JSON 読み込み時は `*.broken` へ退避して手掛かりを保持する。
- **対象ファイル**: `session.json`（1 秒デバウンス自動保存）、`quick_access.json`、`file_theme.json`、`tools.json`、`chainflow.log`（パニック・操作エラー記録、1MB 超で `chainflow.log.old` へローテーション）。

### 5.6 ファイル転送・取り消し (`src/file_ops/transfer.rs`, `src/undo.rs`)
- **上書きの手順**: 同じフォルダの一時名へ書き込み → 既存項目をゴミ箱へ退避 → 一時名から正式名へ変更。どの段階で失敗・中断しても、元の項目は元の場所に残す。
- **容量チェック**: 転送前に必要量をボリュームごとに合計し、不足時は転送を始めずに確認ダイアログを出す。同一ボリューム内の移動は対象外。
- **転送の待ち行列**: 衝突の確認中に次の貼り付けが来ても、前の転送を捨てずに順番に処理する。
- **途中までの結果**: 一部だけ成功した転送も、実際に作成・移動した分を取り消し対象として記録する。
- **取り消し・やり直し**: 取り消しの実行結果から逆向きの記録を作り、`Ctrl+Y` に使う。失敗した分は履歴に戻し、続けて 2 回失敗したら外す。新しい操作をするとやり直しの履歴は消える。
- **一括リネーム**: 全件を一時名へ変えてから新しい名前へ変えるため、名前の入れ替えもできる。途中で失敗したら全件を元に戻す。

---

## 6. モジュール構成一覧

| モジュール | 主な責務 |
| :--- | :--- |
| `src/bin/filer.rs` / `src/bin/search.rs` | 各バイナリのエントリポイント（GUI サブシステム・アイコン・ダークバー） |
| `src/app.rs` | `FilerApp` 状態管理、毎フレームの処理 |
| `src/app/{messages,ops}.rs` | 非同期メッセージ処理 / 操作の登録・開始、転送の待ち行列、取り消し、容量確認 |
| `src/applog.rs` | `chainflow.log` への記録（パニックフック・操作エラー・1MB ローテーション） |
| `src/types.rs` | 共通データ型・非同期メッセージ（`AppMessage`）定義 |
| `src/runtime.rs` | バックグラウンド実行器。ローカル用プール／ネットワーク用プール（切断中 NAS がローカル閲覧を止めない）／ユーザー操作の長時間処理用の専用スレッドに分け、ジョブのパニックを捕捉する |
| `src/lane.rs` | `Tab` / `Lane` / `Column` / `Section`、自然順ソート、NFKC 絞り込み |
| `src/file_ops/{listing,transfer,conflict,delete,edit,open,paths}.rs` | 列挙 / 進捗付きコピー・移動 / 衝突の事前確認 / 削除 / 新規作成・名前変更 / 起動 / パス判定・空き容量 |
| `src/batch_rename.rs` | 一括リネームの規則・事前チェック・実行 |
| `src/folder_size.rs` | フォルダサイズの計算（中断・途中経過つき） |
| `src/instance.rs` | 起動中の `filer.exe` への「開く」依頼 |
| `src/recycle_bin.rs` | `$Recycle.Bin` の `$I`/`$R` 解析とゴミ箱からの復元 |
| `src/undo.rs` | 取り消し・やり直しの履歴（最大 50 件）と実行 |
| `src/dir_cache.rs` | LRU ディレクトリキャッシュ（最大 256 フォルダ） |
| `src/dir_watcher.rs` | `notify` 非再帰監視、300ms デバウンス、失敗パス記憶 |
| `src/preview.rs` | 非同期プレビューキャッシュ、Excel/CSV/ZIP/Word/画像/OS サムネイル生成 |
| `src/pdf_convert.rs` | MS Office COM → LibreOffice ハイブリッド PDF 変換 |
| `src/archive.rs` | Rust ネイティブ ZIP 圧縮・スマート展開 |
| `src/drag_handler.rs` | Windows OLE `CF_HDROP` 外部 D&D ＆ OS クリップボード相互運用 |
| `src/shortcuts.rs` | グローバル・ホバー優先ショートカット、パス整形、カラムリサイズ |
| `src/session.rs` | 設定パス解決、アトミック保存、破損バックアップ、ドライブ列挙 |
| `src/shortcut_lnk.rs` | `.lnk` ショートカットターゲット解決 |
| `src/tools.rs` | Search / PowerShell / `tools.json` 外部ツール起動 |
| `src/win_chrome.rs` | DWM ダークバー、アイコン読込、`HWND` 抽出、実カーソル座標取得 |
| `src/ui/lane_view/{mod,column,header,entry_row}.rs` | タブバー、レーン・カラム・セクションヘッダ、仮想スクロール行、リネーム、右クリック、D&D |
| `src/ui/{sidebar,preview_panel,palette,dialogs,batch_rename_dialog,status_bar,minimap,theme}.rs` | サイドバー、プレビュー、パレット、各種確認／進捗ダイアログ、一括リネーム、ステータスバー、ミニマップ、テーマ |
| `src/search/{app,engine,types}.rs` | 並列スナップショット検索アプリ（高速走査・NFKC・AND/OR/NOT・種類の絞り込み・並べ替え） |

---

## 7. 品質保証・ビルド仕様

- **テスト**: 118 テスト（通常実行 114 件パス＋環境依存統合テスト 4 件 `#[ignore]`）
  - ファイル操作（上書きマージ・ジャンクションループ・読み取り専用削除・大文字小文字リネーム・中断）
  - ゴミ箱 `$I` v1/v2 解析・8.3 短縮名・ゴミ箱往復復元
  - ZIP タイムスタンプ保持・スマート展開・Zip Slip／予約名対策・暗号化 ZIP・部分展開クリーンアップ
  - プレビュー（Excel 遅延シート・画像縮小・CSV・Word XML・テキスト切り詰め）
  - 監視デバウンス・LRU キャッシュ・自然順ソート・ミニマップ計算・アトミック設定保存
- **CI**: `.github/workflows/ci.yml` による自動チェック
- **Release プロファイル (`Cargo.toml`)**:
  ```toml
  [profile.release]
  lto = "thin"
  codegen-units = 1
  strip = true
  ```
