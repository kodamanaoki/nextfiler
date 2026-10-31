# 設定・構成 詳細仕様

アプリケーション設定（`AppConfig`）のデータモデル・永続化フォーマット・設定ダイアログの構成、
および設定変更が UI に反映される経路をまとめる。

設定はクリーンアーキテクチャの 3 レイヤーに分かれて実装されている。

| レイヤー | 実体 | 役割 |
| --- | --- | --- |
| Domain | `src/domain/config.rs` | 設定スキーマ（`AppConfig` と関連構造体）・`ConfigStore` トレイト・スキーマバージョン定数 |
| Infrastructure | `src/infrastructure/config_repository.rs` | TOML ファイルの読み書き（`ConfigStore` の実装） |
| Presentation | `src/presentation/dialogs/settings_dialog/` | 設定ダイアログ（ユーザーが設定値を編集する UI） |

---

## 1. Config データモデル

### 1.1 AppConfig

`src/domain/config.rs` の `AppConfig` がアプリ全体の設定を保持するルート構造体。
TOML へ直接シリアライズ／デシリアライズされる。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `version` | `u32` | 設定スキーマのバージョン番号。欠如時は `0`（version 導入前）とみなす。詳細は [2.3](#23-スキーマバージョニング) |
| `window` | `WindowConfig` | ウィンドウの位置・サイズ・ペイン／タブの状態。`Option` ではないが `[window]` セクションを省略してよい（欠けたキーは既定値。[2.2](#22-読み書きフロー) の「エラーハンドリング方針」） |
| `language` | `Option<String>` | UI 言語コード（`"ja"` / `"en"`）。`None` ならシステムロケールから決定 |
| `theme` | `Option<ThemeConfig>` | テーマ（配色モード）とフォント設定、描画効果（#1421）と交互行色（#1430） |
| `history` | `Option<HistoryConfig>` | ナビゲーション履歴・アドレスバー入力履歴 |
| `sharepoint` | `Option<SharePointConfig>` | SharePoint の OAuth クライアント情報 |
| `onedrive` | `Option<OneDriveConfig>` | OneDrive の OAuth クライアント情報 |
| `google_drive` | `Option<GoogleDriveConfig>` | Google Drive の OAuth クライアント情報と、ネイティブ形式の書き出し形式（#1885） |
| `dropbox` | `Option<DropboxConfig>` | Dropbox の OAuth クライアント情報 |
| `box` | `Option<BoxConfig>` | Box の OAuth クライアント情報。`box` は Rust の予約語のためフィールド名は `box_storage` とし、`#[serde(rename = "box")]` で TOML セクション名を `[box]` にしている |
| `pcloud` | `Option<PCloudConfig>` | pCloud の設定（#2534）。`enabled` だけ（資格情報は埋め込みの公開 `client_id` なので持たない） |
| `registered_folders` | `Option<Vec<RegisteredFolder>>` | 登録フォルダー（ブックマーク）。詳細は [登録フォルダー仕様](registered_folders.md) |
| `tab_decorations` | `Option<Vec<TabDecorationEntry>>` | タブの色分け・カスタム名（#1437）。`{path, color, label}` の配列で、`path` は `VirtualPath::to_canonical_url()`。詳細は [1.2](#12-サブ構造体) |
| `pinned_folders` | `Option<Vec<String>>` | 左ペイン「ピン留め」セクションのピン一覧（`VirtualPath` の正規 URL 文字列）。登録フォルダーとは独立した別管理。詳細は [1.2](#12-サブ構造体) |
| `folder_views` | `Option<BTreeMap<String, ViewProperties>>` | フォルダー単位のビュー設定。キーは `VirtualPath::to_canonical_url()`。詳細は [1.2](#12-サブ構造体) |
| `view_defaults` | `Option<ViewProperties>` | ビュー設定のグローバル既定（`folder_views` の一段上のフォールバック）。詳細は [1.2](#12-サブ構造体) |
| `keybindings` | `Option<BTreeMap<String, KeybindingEntry>>` | キーバインディングのカスタマイズ。`"chord" = "コマンド名"`（`KeybindingEntry::Command`、全文脈で再定義。`"X K"` の空白区切りは二段ストローク）と、サブテーブル `[keybindings.list]` / `[keybindings.tree]`（`KeybindingEntry::Section`、その scope だけを置き換え。`#[serde(untagged)]`）のマップで既定の割当を上書きする（#1351）。詳細は [キーボード操作仕様](keyboard.md) |
| `keyboard_layout` | `Option<String>` | 既定キーバインドの配列差を選ぶ配列（`"jis"` / `"us"`、未知の値は JIS）。`None` なら初回起動時に判定して保存し、以後は保存値に従う（#1529）。詳細は [keyboard.md § キーバインディングのカスタマイズ](keyboard.md#キーバインディングのカスタマイズ41) |
| `incremental_search` | `Option<IncrementalSearchConfig>` | インクリメンタルサーチの起動修飾キー（`[incremental_search]` の `forward` / `backward`。`Ctrl`/`Alt`/`Shift` の組み合わせか `"none"`。未設定は `Shift` / `Ctrl+Shift`。#2585 で正方向の既定を `Ctrl` から移した）。予約帯もこれに追随する（#1380）。詳細は [incremental_search.md § 起動修飾キーの設定](incremental_search.md#起動修飾キーの設定1380)。同じセクションの `match_mode` で一致方式（`"prefix"` 前方一致・既定 / `"substring"` 部分一致）を選ぶ（#1469、[§ 一致方式の設定](incremental_search.md#一致方式の設定1469)） |
| `zip_filename_encoding` | `Option<u32>` | 書庫のエントリ名復号に使う Windows コードページ番号（形式が自分の既定を申告していなければこれが既定）。詳細は [1.3](#13-zip_filename_encoding-の初回確定) |
| `last_compress_format` | `Option<String>` | 圧縮コマンドで前回選んだアーカイブ形式（`"zip"` / `"7z"` / `"tar"` / `"tar.gz"` / `"tar.bz2"` / `"tar.xz"` / `"tar.zst"`）。次回の初期選択に使う。未設定・未知の値は ZIP 扱い。設定ダイアログには出さず、圧縮を実行するたびに更新される。詳細は [圧縮コマンド](commands.md#圧縮) |
| `last_compress_level` | `Option<String>` | 圧縮コマンドで前回選んだ圧縮レベル（`"store"` / `"fastest"` / `"fast"` / `"normal"` / `"good"` / `"best"`）。次回の初期選択に使う。未設定・未知の値は「標準」扱い。形式ごとに別々には覚えない。設定ダイアログには出さず、レベルを出す形式で圧縮を実行するたびに更新される。詳細は [圧縮コマンド](commands.md#圧縮) |
| `last_create_dir_enter_created` | `Option<bool>` | 新規フォルダー作成コマンドで前回チェックが入っていたか（「作成後にこのフォルダーを開く」）。次回の初期値に使う。未設定は偽＝従来どおり作った場所に留まる。設定ダイアログには出さず、フォルダーを作成して値が変わったときだけ更新される。詳細は [作成したフォルダーへ進入](commands.md#作成したフォルダーへ進入) |
| `last_extract_skip_single_root` | `Option<bool>` | 展開コマンドで前回チェックが入っていたか（「中身が単一のフォルダーなら、その階層を作らない」）。次回の初期値に使う。未設定は偽＝従来どおり階層を作る。設定ダイアログには出さず、展開を実行して値が変わったときだけ更新される。**剥がせる書庫かどうかの判定は展開側が持つ**ので、ここに入るのは利用者の意思だけである。詳細は [展開コマンド](commands.md#展開) |
| `batch_rename_presets` | `Option<Vec<BatchRenamePresetConfig>>` | 一括リネームダイアログの名前付きプリセット（配列＝ドロップダウンの並び順＝保存順）。設定ダイアログには出さず、ダイアログで保存・削除したときだけ更新される。詳細は [1.22](#122-一括リネームのプリセットbatch_rename_presets) |
| `mark_pattern_presets` | `Option<Vec<MarkPatternPresetConfig>>` | パターンでマーク（`G`）の名前付きプリセット（配列＝ポップアップの並び順＝保存順）。詳細は [1.25](#125-パターンマークのプリセットmark_pattern_presets) |
| `saved_filters` | `Option<Vec<SavedFilterConfig>>` | 保存可能フィルターの名前付きプリセット（配列＝設定パネルの一覧の並び順＝保存順）。詳細は [1.33](#133-保存可能フィルターのプリセットsaved_filters) |
| `update_check` | `Option<UpdateCheckConfig>` | 起動時の更新チェック（有効/無効と前回チェック時刻）。詳細は [1.4](#14-更新チェックupdate_check) |
| `resident` | `Option<ResidentConfig>` | 常駐運用（トレイ格納・グローバルホットキー。#1441）。セクションごと無い設定ファイルは既定（トレイ格納なし・ホットキーなし）として扱う。詳細は [1.32](#132-常駐運用resident) |
| `jump_list` | `Option<JumpListConfig>` | タスクバーのジャンプリスト。詳細は [1.5](#15-ジャンプリストjump_list) |
| `editor` | `Option<EditorConfig>` | `E` で開くエディターの明示指定と、複数選択時の扱い。詳細は [1.21](#121-エディターeditor) |
| `diff` | `Option<DiffConfig>` | 「差分ツールで比較」が起動する外部ツールの明示指定。未設定なら WinMerge を自動検出する。詳細は [1.35](#135-差分ツールdiff) |
| `viewer` | `Option<ViewerConfig>` | `V` で開く閲覧専用アプリ（ビューアー）の登録と、拡張子パターン別の振り分け。詳細は [1.6](#16-ビューアーviewer) |
| `open_rules` | `Option<Vec<LaunchRuleConfig>>` | `X` / Enter / ダブルクリックで開くアプリの、ファイル名パターン別の振り分け（配列＝評価順）。一致する行が無ければ Windows の関連付けで開く。1 行に 2 件以上のアプリを書くと実行時に選択メニューが出る（#1919）。詳細は [1.23](#123-開くアプリの振り分けopen_rules) |
| `user_commands` | `Option<Vec<UserCommandConfig>>` | `Ctrl+U` のランチャー（と `context_menus` を書いた登録は右クリックメニュー）に並べるユーザー定義外部コマンドの登録（配列＝ランチャーの並び順）。`patterns` を書いた登録は対象のファイル名に一致したときだけ、`when` を書いた登録は対象が条件（ItemCondition）に一致したときだけ並ぶ。`steps` を書いた登録は外部プログラムの代わりに内蔵コマンドを順に実行する。詳細は [1.7](#17-ユーザー定義外部コマンドuser_commands) |
| `user_command` | `Option<UserCommandOptionsConfig>` | ユーザー定義外部コマンド全体に掛かる設定（#1345）。登録の配列 `user_commands` とは別のセクション。セクションごと無い設定ファイルは既定として扱う。詳細は [1.27](#127-ユーザーコマンド全体の設定user_command) |
| `file_colors` | `Option<FileColorConfig>` | 拡張子別の色分け・隠しファイルの淡色表示・偽装名の警告色・経過時間の色分け・属性の色分け。詳細は [1.8](#18-一覧の色分けfile_colors) |
| `overlays` | `Option<OverlayConfig>` | アイテム状態オーバーレイ（Git 等の状態バッジ）。詳細は [1.9](#19-アイテム状態オーバーレイoverlays) |
| `tags` | `Option<TagConfig>` | ファイルタグ（#641 / #1317）の表示の可否。タグの実データは `config.toml` ではなく `tags.toml`。詳細は [1.37](#137-タグtags) |
| `migemo` | `Option<MigemoConfig>` | ローマ字で日本語ファイル名を引くインクリメンタルサーチ（migemo）。詳細は [1.10](#110-migemomigemo) |
| `search` | `Option<SearchConfig>` | `search://` の実行（Everything の索引を使うか）。詳細は [1.31](#131-検索search) |
| `panes` | `Option<PaneConfig>` | 非アクティブペインの減光（オプトイン）。詳細は [1.11](#111-ペインの見せ方panes) |
| `sort` | `Option<SortConfig>` | 並べ替えの共通設定（自然順ソート）。詳細は [1.12](#112-並べ替えsort) |
| `filter` | `Option<FilterConfig>` | 即時フィルターの共通設定（「上へ」でまず解除するか）と、全フォルダー共通の常時非表示パターン。詳細は [1.13](#113-即時フィルターと常時非表示filter) |
| `columns` | `Option<ColumnsConfig>` | 詳細表示の列の共通設定（常時オートフィット・列の自動非表示）。詳細は [1.26](#126-詳細表示の列columns) |
| `navigation` | `Option<NavigationConfig>` | マウス・カーソルによる移動の既定動作（余白のダブルクリックで「上へ」）。詳細は [1.17](#117-移動の既定動作navigation) |
| `mouse_gestures` | `Option<MouseGestureConfig>` | 一覧・ツリーの右ドラッグによるマウスジェスチャ（有効/無効・行の上での既定動作・方向列とコマンドの割当）。詳細は [1.34](#134-マウスジェスチャmouse_gestures) |
| `command_bar` | `Option<CommandBarConfig>` | コマンドバーに並べるコマンド（帯へ直接置く列と「…」へ収める列）。詳細は [1.38](#138-コマンドバーcommand_bar) |
| `preview` | `Option<PreviewConfig>` | プレビューのファイル送りで、フォルダーの端まで送ったとき隣のフォルダーへ続けて閲覧するか（オプトイン）と、スライドショーの間隔、自動読み込みの除外パターン。詳細は [1.30](#130-プレビューpreview) |
| `file_operations` | `Option<FileOperationsConfig>` | コピー / 移動の振る舞い（アクセス権・フォルダーの更新日時・無人モード）。詳細は [1.18](#118-コピー--移動の振る舞いfile_operations) |
| `confirmations` | `Option<ConfirmationsConfig>` | 操作前に確認を出すか（種別ごと）と、コピー / 移動の宛先を確認するか、マークが無いまま操作を起こしたときの既定動作。詳細は [1.19](#119-操作確認ポリシーconfirmations) |
| `watch` | `Option<WatchConfig>` | ディレクトリ監視（自動更新）のチューニング。詳細は [1.14](#114-自動更新watch) |
| `icons` | `Option<IconConfig>` | アイコン取得の応答性チューニング（簡易モード・拡張子指定・タイムアウト）。詳細は [1.16](#116-アイコンicons) |
| `network` | `Option<NetworkConfig>` | ネットワーク共有の到達性の事前チェック（TCP 445 を試す予算）。詳細は [1.36](#136-ネットワーク到達性の事前チェックnetwork) |

> `#[derive(Default)]` を持ち、すべてのフィールドが欠けてもデフォルト値で動作する。
> `Option<T>` または `#[serde(default)]` のフィールドは、設定ファイルに無くても
> 既存ファイルを壊さずに後から追加できる（破壊的でない変更）。

### 1.2 サブ構造体

#### WindowConfig

ウィンドウの状態を保持する。アプリ終了時の状態を次回起動時に復元するために使う。位置・大きさ・
最大化が書かれるのはウィンドウを閉じたとき（`WM_DESTROY`）・トレイへ格納したとき（#1441）・Windows の
サインアウト／シャットダウン／再起動（`WM_ENDSESSION`、#2194。ウィンドウは閉じられないので、その時点の
全ウィンドウを最後にアクティブだったものを最後に書く）。タブ列・分割位置・表示トグルは、登録フォルダーや
接続の確定など実行中の保存でも書かれる。

| フィールド | 型 | 既定 | 意味 |
| --- | --- | --- | --- |
| `x` / `y` | `i32` | `100` / `100` | ウィンドウ左上座標。`GetWindowPlacement` の `rcNormalPosition` 由来の**ワークスペース座標**（実ピクセル）で、復元も `SetWindowPlacement` で行う。**起動時に画面外でないか検証**し、どのモニターにも載っていなければ主モニター中央へ復帰する（設定は書き換えない。[UI 仕様](../ui/layout.md#restoring-the-window-position-and-returning-from-off-screen-1419)） |
| `width` / `height` | `i32` | `1024` / `768` | ウィンドウサイズ |
| `is_maximized` | `bool` | `false` | 最大化状態 |
| `is_dual_pane` | `bool` | `false` | 2 画面分割の有無 |
| `show_tree_view` | `bool` | `true` | ツリービュー（サイドバー）の表示 |
| `show_toolbar` | `bool` | `true` | ツールバー（コマンドバー）の表示（#1505）。隠すのはヘッダー帯の下段だけで、アドレスバー行は残る |
| `show_folder_bar` | `bool` | `false` | フォルダーバー（登録フォルダー常設バー、#1431）の表示。ヘッダー帯のコマンドバー行の下に 1 行足す。[フォルダーバー仕様](../ui/folder_bar.md) |
| `show_status_bar` | `bool` | `true` | ステータスバーの表示（#1505）。クラウド接続アイコンとインクリメンタルサーチのクエリ表示も一緒に隠れる |
| `splitter_pos` | `Option<f32>` | `None` | 左右ペインのスプリッター位置（比率）。`None` は 0.5。読み出し時に 0.1〜0.9 へクランプ |
| `tree_splitter_pos` | `Option<f32>` | `None` | ツリービューの幅（作業幅に対する比率）。`None` は 0.25。読み出し時に 0.1〜0.5 へクランプ（非有限値は既定へ） |
| `left_pane_path` / `right_pane_path` | `Option<String>` | `None` | 各ペインの表示パス |
| `left_tabs` / `right_tabs` | `Option<Vec<String>>` | `None` | 各ペインのタブ一覧（パス） |
| `left_active_tab_index` / `right_active_tab_index` | `Option<usize>` | `None` | 各ペインのアクティブタブ |
| `left_locked_tabs` / `right_locked_tabs` | `Option<Vec<usize>>` | `None` | ロック中のタブ（#1395）。`left_tabs` / `right_tabs` の並びに対する index で、ロックが 1 つも無ければ書かない。範囲外の index は読み飛ばす。`left_tabs` の要素を表形式にしないのは、旧ビルドがそれを読めずに config 全体を既定へ落とすため（未知のフィールドなら読み飛ばされる） |
| `preview_visible` | `bool` | `false` | プレビュー / 詳細情報ペインの表示状態（F3 でトグル） |
| `preview_width` | `Option<i32>` | `None` | プレビューペインの幅（96 DPI 論理ピクセル）。`None` は `LayoutState` の既定幅 |
| `side_pane_tab` | `"preview"` / `"details"` | `"preview"` | プレビューペインが映すタブ（#1507）。キーの無い旧 config は `"preview"` |
| `collapsed_tree_sections` | `Option<Vec<String>>` | `None` | ツリーで**折りたたみ中**のセクション見出しの疑似ルートパス（`"drives://"` / `"pinned://"` / `"cloud://"` / `"sync://"` / `"wsl://"`）。ここに無いセクションは展開扱い |
| `expanded_tree_nodes` | `Option<Vec<String>>` | `None` | ツリーで**展開中**のフォルダーノードのパス（#1456）。再起動後に開き直す。保存形は正規 URL ではなく**物理パスの文字列**（`C:\work` の形）。載るのは `VirtualPath::Physical` の絶対パスで、ネットワークの場所（UNC・割り当てドライブ。`network_path::is_network_path`）・クラウド・接続型 FS・書庫のノードは載らない（`TreeController::is_persistable_expansion_path`。復元側も同じ門を通す）。可視で展開中のノードに加えて、前回分でまだ開けていない枝（`pending_expansions`）も書き出す。並びは浅い順、上限 200 件。セクション見出しは `collapsed_tree_sections` が持つのでここには入らない |
| `new_tab_location` | `Option<String>` | `None` | 新規タブの初期表示（`"current"` = 現在のフォルダー / `"home"` = ホーム画面 `home://`）。未設定・未知の値はいずれも `"current"` 扱い |
| `new_tab_find_existing` | `Option<String>` | `None` | 「新しいタブで開く」で同じ場所のタブが既にあるとき合流するか（`"never"` = 常に新規タブ / `"pane"` = そのペインのタブへ切り替える）。未設定・未知の値はいずれも `"never"` 扱い。`Ctrl+Insert` とタブバーの + は対象外 |
| `new_tab_position` | `Option<String>` | `None` | 新規タブをタブ列のどこへ挿すか（`"end"` = 末尾 / `"adjacent"` = アクティブタブの右隣）。未設定・未知の値はいずれも `"end"` 扱い（従来の挙動）。**起動時のタブ復元は対象外**。詳細は [1.29](#129-新規タブの挿入位置new_tab_position) |
| `startup_location` | `Option<String>` | `None` | 起動時に開く場所（`"restore"` = 前回のセッションを復元 / `"folder"` = `startup_folder` / `"home"` = ホーム画面 `home://`）。未設定・未知の値はいずれも `"restore"` 扱い。詳細は [1.20](#120-起動時に開く場所startup_location--startup_folder) |
| `startup_folder` | `Option<String>` | `None` | `startup_location = "folder"` のときに開く場所。詳細は [1.20](#120-起動時に開く場所startup_location--startup_folder) |
| `close_tab_focus` | `Option<String>` | `None` | アクティブタブを閉じたあとにアクティブにするタブ（`"right"` = 右のタブ / `"left"` = 左のタブ / `"first"` = 先頭 / `"last"` = 末尾 / `"recent"` = 直前にアクティブだったタブ）。未設定・未知の値はいずれも `"right"` 扱い（従来の挙動）。詳細は [1.28](#128-タブを閉じたあとの落とし先close_tab_focus) |

#### ThemeConfig

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `mode` | `String` | 配色モード（`"system"` / `"light"` / `"dark"`） |
| `font_family` | `Option<String>` | フォント名。`None` ならタイプランプ既定の面（`Segoe UI Variable Text` / `Small`。非搭載環境は `Segoe UI` へフォールバック） |
| `font_size` | `Option<i32>` | フォントサイズ（pt）。`None` ならタイプランプ既定（`TextStyle` ごとの px サイズ）。詳細は [テーマ仕様](../ui/theme.md) |
| `backdrop` | `String` | 半透明のバックドロップ（Mica ＋ ポップアップメニューの Acrylic）を張るか。`"auto"`（既定）/ `"off"`。#1421 |
| `animations` | `String` | アプリ内アニメーション（hover のフェード / タブのスピナー）を動かすか。`"auto"`（既定）/ `"off"`。#1421 |
| `alternating_rows` | `bool` | 詳細（List）表示で 1 行おきに帯を敷くか。既定 `false`（オプトイン）。詳細は [1.24](#124-交互行色alternating_rows) |
| `alternating_row_light` | `Option<String>` | 帯の色をライトテーマで上書きする（`"#RRGGBB"`）。`None` はトークンからの導出色 |
| `alternating_row_dark` | `Option<String>` | 帯の色をダークテーマで上書きする。形式は `alternating_row_light` と同じ |

`backdrop` / `animations` は **`"off"`（大小文字は無視）だけが無効**で、空文字・`"auto"`・未知の
綴りはすべて自動判定へ倒す（`mode` と同じ規約）。`"auto"` でもハイコントラスト・非対応 OS・
システムのアニメーション設定による自動無効化はそのまま効く。詳細は
[テーマ仕様 2.7](../ui/theme.md)。

#### HistoryConfig

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `history` | `Vec<String>` | 訪問したパスの履歴 |
| `current_index` | `usize` | 履歴内の現在位置 |
| `input_history` | `Vec<String>` | アドレスバーへの入力履歴 |
| `exclude_patterns` | `Vec<String>` | 除外してコピー / 移動（`copy-excluding` / `move-excluding`, #1406）の入力履歴。先頭が最新、最大 20 件 |
| `drive_last_dirs` | `BTreeMap<String, String>` | ドライブごとの最終訪問ディレクトリ（#1350）。キーは大文字 1 文字のドライブ文字（例: `"C"`）、値は表示形パス（例: `"C:\\Windows"`）。`HistoryManager` が実行中保持し、終了時に config へ保存する。詳細は [1.17](#117-移動の既定動作navigation) |
| `cursor_positions` | `BTreeMap<String, SavedCursorPosition>` | フォルダーごとの最後のカーソル位置（#1405）。キーは `VirtualPath::to_canonical_url()`、値は `name`（行の名前）・`index`（行位置）・`scroll_offset`（px）。実行中は `HistoryManager` が LRU（最大 256 件）で保持し、**書き出すのは保存時に開いているタブの場所のぶんだけ**（書庫内のタブは保存パスが親フォルダーへ変わるので除く）。空なら出力しない。詳細は [1.17](#117-移動の既定動作navigation) |

#### クラウドストレージ設定

`SharePointConfig` / `OneDriveConfig` / `GoogleDriveConfig` / `DropboxConfig` / `BoxConfig` / `PCloudConfig` は、
各サービスの OAuth クライアント情報（pCloud は表示の有効/無効のみ）を保持する。

| 構造体 | フィールド | 備考 |
| --- | --- | --- |
| `SharePointConfig` | `client_id` / `tenant_id` / `enabled` | `tenant_id` 未設定・空は `common`（マルチテナント） |
| `OneDriveConfig` | `client_id` / `tenant_id` / `enabled` | OneDrive for Business の tenant は `[sharepoint].tenant_id` で決まる |
| `GoogleDriveConfig` | `client_id` / `client_secret` / `enabled` / `export_document` / `export_spreadsheet` / `export_presentation` / `export_drawing` | Bring-your-own credentials。`client_secret` は移行用の読み取り専用。`export_*` は認証と無関係な書き出し形式（#1885, 下記） |
| `DropboxConfig` | `client_id` / `enabled` | パブリッククライアント＋PKCE のため secret を持たない。app key は同梱しないので Bring-your-own（`client_id` 必須、#2821） |
| `BoxConfig` | `client_id` / `client_secret` / `enabled` | confidential client（PKCE 非対応）のため Bring-your-own credentials |
| `PCloudConfig` | `enabled` | 埋め込みの公開 `client_id` とトークンフローで動くため、資格情報を持たない。ログインは［ネットワーク］メニューの「pCloud ログイン」。[pCloud 仕様](../filesystem/pcloud.md) |

Dropbox はパブリッククライアント＋PKCE フローのため `client_id`（app key）のみを持ち、
`client_secret` は使用しない（過去に書かれた値は読み込み時に無視される）。
Google Drive と Box は Bring-your-own credentials 方式で、`client_id` を `config.toml` に保持するが、
`client_secret` は **DPAPI 暗号化ファイル**に保存し `config.toml` には書き込まない
（`#[serde(skip_serializing)]`）。

旧 toml に残った平文 `client_secret` の扱いは `dpapi_secret_store` の
`resolve_or_migrate_google_drive_secret` / `resolve_or_migrate_box_secret` が決める。

- **DPAPI に保存済みの値がある**場合はそれを優先し、平文は読まれず**移行も行われない**。
  この場合 toml に平文が残っていても除去されない（次回起動でも残る）。
- **DPAPI が未保存**で平文がある場合のみ DPAPI へ移行し、`main.rs` が `client_secret = None` に
  してから config を再保存する。**この再保存に成功したときだけ**（`skip_serializing` と併せて）
  toml から平文が消える。再保存に失敗した場合は `warn` ログを出すだけで平文は残る。
  DPAPI への保存自体に失敗した場合はそのセッションで平文を使うだけで、再保存も行わない。

> **平文が残り続けるケース**: 移行後は DPAPI に値があるため、次回以降の起動は 1 つ目の分岐
> （既存値を優先し移行しない）へ入る。したがって移行時の config 再保存に失敗すると、その平文は
> 以後の起動でも除去されない。手元の `config.toml` から `client_secret` 行を手動で削除するか、
> 設定ダイアログで入力し直して保存する（DPAPI へ書き直され、toml には出力されない）。
登録手順は [Google Drive 仕様](../filesystem/google_drive.md#30-registering-credentials-bring-your-own-credentials) /
[Box 仕様](../filesystem/box.md#30-registering-credentials-bring-your-own-credentials) を参照。

`enabled` は左ペインのツリールートへそのサービスを表示するかのトグルで、
`None`（未設定）は**無効扱い＝既定オフ**。判定は `AppConfig` のヘルパー
（`sharepoint_enabled()` / `onedrive_enabled()` / `google_drive_enabled()` /
`dropbox_enabled()` / `box_enabled()`）が行い、設定ダイアログの「ネットワーク」＞「サービス」パネル
（[3.2](#32-各パネルの責務)）から切り替える。

> これらは OAuth の**アプリ登録情報**であり、取得済みのアクセストークンは設定ファイルではなく
> DPAPI で別途保護して保存する。認証の全体像は [認証 / OAuth 仕様](../auth/oauth.md) を参照。

##### Google ネイティブ形式の書き出し形式（#1885）

`[google_drive]` の `export_document` / `export_spreadsheet` / `export_presentation` /
`export_drawing` は、Google ドキュメント等を**ほかの場所へコピーするとき**に変換する形式を決める
（Drive 上には実体が無いので変換しないと持ち出せない。#1868 / #1874）。値は**拡張子と同じ綴り**で、
config を人が読んで分かるようにしてある。

| キー | 選べる値（**太字が既定**） |
| --- | --- |
| `export_document` | **`docx`** / `odt` / `rtf` / `pdf` / `txt` / `epub` / `md` |
| `export_spreadsheet` | **`xlsx`** / `ods` / `pdf` / `csv` / `tsv` |
| `export_presentation` | **`pptx`** / `odp` / `pdf` / `txt` |
| `export_drawing` | **`png`** / `pdf` / `jpg` / `svg` |

**未設定・未知の綴りはすべて既定へ倒れる**（綴りを間違えたときに黙って別の形式で書き出される
より、設定が効いていないほうが気付ける。`[icons] mode` と同じ規約）。既定は Drive 自身の
ダウンロード既定なので、書かなければ #1874 のときと同じ出力になる。`csv` / `tsv` は Drive の
仕様で**先頭のシートだけ**が書き出される。

Apps Script（`json`）と Vids（`mp4`）は Drive が 1 形式しか返さないため設定を持たない。
選択がどう書き出す側へ届くかは
[Google Drive 仕様 5.3.1](../filesystem/google_drive.md#531-export-open_export-1874) を参照。

#### RegisteredFolder

登録フォルダー（ブックマーク）の 1 件分。`path` と任意の `label`、`cascade`（bool、既定 false、
false のときは保存時に省略。#1359: カスケード宛先メニューで階層サブメニューとして展開する）を持つ。
データモデルと UI の詳細は [登録フォルダー仕様](registered_folders.md) を参照。

#### TabDecorationEntry

タブの色分け・カスタム名（#1437）の 1 件分。同じ `path` を開いているタブすべてに適用される
（[コマンド仕様](commands.md#タブ名を変更--タブの色)）。

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `path` | `String` | 場所の正規 URL（`folder_views` のキーと同じ。照合は完全一致） |
| `color` | `Option<String>` | 色。`red` / `orange` / `yellow` / `green` / `blue` / `purple` / `gray`（タグと同じパレット。大文字小文字は区別しない）。未知の値は無色として表示し、保存では原文のまま書き戻す（そのパスの色を選び直すまで消さない） |
| `label` | `Option<String>` | タブに出す名前。前後の空白は落とし、空なら無し |

`path` を欠く（または空白だけの）エントリと、`color` も `label` も無いエントリは
**そのエントリだけ**を読み飛ばす（`deserialize_tab_decorations`、`registered_folders` と同じ方針）。
変更は即時保存し（`LayoutController::persist_tab_decorations`）、終了時の `save_config` も
メモリの値を書き戻す。設定の読み込み（インポート）は `reload_from_config` が読み直す。

```toml
[[tab_decorations]]
path = "file:///C:/work"
color = "blue"
label = "作業"
```

#### ViewProperties

フォルダー単位・グローバル既定のビュー設定。`folder_views`（フォルダー個別）と
`view_defaults`（グローバル既定）の双方が同じ構造体を使い、同一スキーマで階層を表現する。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `view_mode` | `Option<String>` | 表示モード（`"details"` / `"grid"`） |
| `sort_role` | `Option<String>` | ソート基準（`"name"` / `"size"` / `"modified"` / `"created"` / `"type"`、メタデータ列 #1385 の `"date_taken"` / `"dimensions"` / `"title"` / `"artist"` / `"album"` / `"pages"`） |
| `sort_descending` | `Option<bool>` | ソートが降順か |
| `sort_then` | `Option<Vec<String>>` | 副ソートキー（#1462）。要素は `"<role>:asc"` / `"<role>:desc"` で、主キーの次から優先順 |
| `show_hidden` | `Option<bool>` | 隠しファイルを表示するか |
| `visible_columns` | `Option<Vec<String>>` | 表示する列（列名の並び。`"name"` / `"size"` / `"type"` / `"modified"` / `"created"` / `"status"` / `"zone"` / `"tags"` / `"date_taken"` / `"dimensions"` / `"title"` / `"artist"` / `"album"` / `"pages"`） |
| `column_widths` | `Option<BTreeMap<String, i32>>` | 列名 → 幅（96 DPI 論理ピクセル） |
| `icon_size` | `Option<String>` | グリッドのアイコンサイズ段（`"medium"` / `"large"` / `"extra-large"`） |
| `group_role` | `Option<String>` | グループ表示の基準（`sort_role` と同じ文字列 / `"none"`）。メタデータの基準（`"date_taken"` など）も使える（#2570） |

各フィールドは `Option` で、未指定は上位のフォールバックへ委ねる。解決順は
**フォルダー個別（`folder_views[canonical_url]`）→ グローバル既定（`view_defaults`）→
ハードコード既定**。`AppConfig` が項目ごとに解決／更新のヘルパーを持つ。

| 用途 | メソッド |
| --- | --- |
| 解決 | `resolved_sort` / `resolved_view_mode` / `resolved_show_hidden` / `resolved_visible_columns` / `resolved_column_widths` / `resolved_icon_size` / `resolved_group_role` |
| 更新（部分 upsert） | `set_folder_sort` / `set_folder_view_mode` / `set_folder_show_hidden` / `set_folder_visible_columns` / `set_folder_column_widths` / `set_folder_icon_size` / `set_folder_group_role` |
| サブツリー一括適用 | `resolved_view_properties`（スナップショット）/ `apply_view_properties_to`（エントリ全置換） |
| 既定へ戻す | `clear_folder_view`（エントリ削除。消えたら `true`） |

- `sort_role` / `view_mode` / `icon_size` などは domain 層が application / presentation 層の enum に
  依存しないよう**文字列**で保持し、`SortRole::from_config_str` / `IconSize::from_config_str` などが
  相互変換する。未知の文字列は変換側が `None` を返し、その項目だけがハードコード既定へ落ちる。
- `sort_then` は**単独ではフォールバックしない**。`sort_role` を取った階層（フォルダー個別か
  グローバル既定か）と同じ側から組で取り、そちらにキーが無ければ副キー無しになる。独立に
  フォールバックさせると、フォルダーで「名前」だけに戻したのに既定の副キーが混ざって並ぶ。
  読めない要素（未知の基準・`asc` / `desc` 以外・主キーや既出と同じ基準・4 つ目以降）は
  `SortSpec::from_config` が捨てる。副キーが空なら保存時にキーごと消す。
- `group_role` だけは 3 状態を持つ: **キー無し**（上位へフォールバック）/ **`"none"`**
  （グループ化しないと決めた）/ **ロール名**（その基準でグループ化）。「グループ化しない」を
  キーの削除で表すと、グローバル既定でグループ化しているときにフォルダー個別の解除が
  上位へフォールバックして戻ってしまうため、番兵値 `GROUP_ROLE_NONE` を書く。
  `SortRole::from_config_str` はこれを未知として `None` を返すので、解決側は素通しでよい。
  折りたたみ状態は保存しない（フォルダーを開き直せば全展開）。
- `column_widths` だけは**列単位のオーバーレイ**（グローバル既定に個別を列ごとに重ねる）で、
  他の項目は「個別があれば個別、無ければ既定」のフォールバックになる。
- `folder_views` のキーは `VirtualPath::to_canonical_url()` の文字列。`#[serde(flatten)]` は
  `toml::Value::try_into`（`ConfigRepository::load` の経路）でフィールドを取りこぼすため使わず、
  `BTreeMap` で「キー → ネストしたテーブル」として保持する（キー順が安定し TOML 差分も抑えられる）。
- `set_folder_*` は指定項目だけを upsert して他フィールドを保持するのに対し、
  `apply_view_properties_to` はエントリ全体を置き換える（サブツリー一括適用で、開始フォルダーで
  未設定＝`None` の項目を子孫でも `None` に揃え、同じ上位フォールバックへ寄せるため）。
- `clear_folder_view` は 1 フォルダーのエントリを**丸ごと消す**（[表示設定を既定に戻す](commands.md#表示設定を既定に戻す)）。
  項目ごとに `None` を書き戻す形にしないのは、`group_role` の番兵 `"none"` が「キー無し」とは
  別の状態であり、キーを残したままではグローバル既定へ戻せないため。空になった `folder_views` は
  `None` へ畳む——`pinned_folders` と違い「未 seed」と「全消し」を区別しない（未登録フォルダーは
  `view_defaults` へ落ちるだけで再 seed の対象が無い）ので、空テーブルを書き残す意味がない。

#### pinned_folders

左ペインの「ピン留め」セクションに並ぶパスの一覧。登録フォルダー（`registered_folders`）とは
独立した別管理で、Explorer のクイックアクセスとも非連動。`VirtualPath` の正規 URL 文字列で
保持するため、クラウドパス（`gdrive://` 等）もピン留めできる。

- `None`（キー未存在）は「一度も初期化されていない」状態で、初回起動時に既定セット
  （デスクトップ / ダウンロード / ドキュメント）を seed する。
- `Some([])`（空リスト）はユーザーが全ピンを解除した状態で、再 seed しない
  （両者を区別するため、空でも `Some([])` を書き出す）。
- ピンはラベルを持たない（表示名はパスから解決）ため、`pinned_folders = ["...", "..."]` の
  文字列配列 1 個で保存する。読み込みは旧形式（`{ path = ... }` のテーブル配列）も許容する。

### 1.3 zip_filename_encoding の初回確定

ZIP 仕様は UTF-8 フラグ未設定時のファイル名エンコーディングを規定しておらず、作成側 OS の
ロケールに依存する（日本語 Windows なら CP932 など）。閲覧者の実行環境（`CP_ACP`）を毎回
参照するとロケールに暗黙依存してしまうため、明示的に設定として保持する。

初回起動時に `zip_filename_encoding` が `None` の場合、`src/main.rs` がシステムの ANSI
コードページ（`GetACP()`）を取得してこのフィールドへ書き込み、設定ファイルへ保存する。
以後は保存済みの値を使う。例: `932`（CP932/Shift-JIS）、`1252`（Windows-1252）、`65001`（UTF-8）。

この値は**閲覧（書庫を `archive://` として開いたときの一覧）と展開（[展開コマンド](commands.md#展開)）
の双方**が使う。片方だけに配ると、同じ書庫で一覧に出る名前と展開されるファイル名が食い違う（#1283）。

配るのは**1 つの値ではなく 1 つの解決器**である（#1502）。`main.rs` が
`ArchiveEncoding`（`src/application/archive_encoding.rs`）を 1 つ作り、閲覧側
`ZipArchiveProvider::new(encoding)`・展開側 `LocalFileSystem::with_zip_encoding(encoding)`・
指定 UI の 3 者へ同じ `Arc` を渡す。両側とも呼び出しごとに対象書庫の物理パスを受け取っており、
そのパスでこの 1 か所を引くため、答えは必ず一致する。

この設定は**上書きが無いときの既定**である。書庫 1 つ単位の上書きは
[書庫の文字コードを指定](commands.md#書庫の文字コードを指定)から設定でき、そちらはセッション
限りでこのファイルには残らない。

**形式が自分の既定を申告していれば、この設定より優先する**（#1633）。優先順は
**書庫ごとの上書き → 形式の既定 → この設定**（`ArchiveEncoding::code_page_for_format`）。
現状の申告は LZH のみで CP932（`LZH_DEFAULT_CODE_PAGE`）。LZH ヘッダーは ZIP の UTF-8 フラグに
相当するものを持たず、実在する書庫はほぼ日本語圏の道具で作られているため、閲覧者の ACP が
1252 でも CP932 が当たる。ZIP は世界中の道具が作るので申告せず、この設定をそのまま既定にする。

### 1.4 更新チェック（update_check）

起動時に GitHub Releases の最新リリースを確認し、新版があればトーストで知らせる（#803）。
**通知と誘導のみ**で、ダウンロードや自己更新（self-update）は行わない。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `enabled` | `Option<bool>` | チェックを行うか。**未設定は有効**（既定オン）。`false` で完全に停止し、通信も行わない |
| `last_checked` | `Option<String>` | 最後にチェックを**試みた**時刻（RFC 3339）。アプリが書き換える |

```toml
[update_check]
enabled = true
last_checked = "2026-07-29T09:00:00+00:00"
```

**通信先とタイミング**

| 項目 | 内容 |
| --- | --- |
| 通信先 | `https://api.github.com/repos/kodamanaoki/nextfiler/releases/latest`（この 1 本のみ） |
| 認証 | 不要（public リポジトリの匿名 API）。送信するのは `User-Agent: nextfiler/<version>` と `Accept` のみで、利用者を識別する情報は送らない |
| タイミング | アプリ起動時。前回チェックから 24 時間未満なら問い合わせない |
| 実行スレッド | 背景スレッド（UI スレッドでは HTTP を叩かない）。タイムアウトは 10 秒 |

- `last_checked` は成否ではなく「試みた」時点で、**問い合わせの前に**保存する。オフラインや
  レート制限で失敗しても、毎起動のたびに再試行しない。
- 失敗（オフライン・レート制限・未リリース）はログに残すだけで通知しない。起動が遅くなったり
  エラーが出たりしない。
- 新版があるときだけトーストを出し、クリックでリリースページを既定ブラウザーで開く
  （[ToastNotification 仕様](../ui/toast_notification.md)）。
- バージョン比較は `major.minor.patch` の 3 要素がそろったタグだけを対象にする。短縮タグ
  （`v1` / `v1.2`）・プレリリースタグ（`-` を含む）・解釈できないタグは、いずれも「新版なし」
  として扱う（欠けた要素を 0 で補うと、タグ付けミスのたびに誤ったリリースへ誘導してしまう）。

実装: `src/domain/update_check.rs`（比較）・`src/application/update_check_service.rs`（頻度制限と
判定）・`src/infrastructure/github_release_source.rs`（HTTP）・`src/main.rs`（起動時の起動）。

### 1.5 ジャンプリスト（jump_list）

タスクバーのボタンを右クリックしたときに出るジャンプリストへ、「ピン留め」と「最近使った場所」の
2 カテゴリを載せる（#799）。項目をクリックすると、そのフォルダーを開く引数付きで NextFiler が
起動し、既に起動していればシングルインスタンス IPC（#487）で既存ウィンドウの新規タブとして開く。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `recent_enabled` | `Option<bool>` | 「最近使った場所」を載せるか。**未設定は有効**（既定オン）。`false` にすると訪問履歴を載せない |

```toml
[jump_list]
recent_enabled = false
```

- **「ピン留め」は `recent_enabled` の影響を受けない。** ユーザーが明示的に登録した場所であり、
  訪問の記録ではないため。
- `recent_enabled = false` へ変えた場合、既にジャンプリストへ出ている「最近」も、設定変更の
  反映（またはアプリ再起動）時の再公開で消える。ジャンプリストはユーザープロファイル配下に
  永続化され NextFiler の終了後も残るため、消えることまでを含めて設定の意味とする。
- 載せる対象は**ピン留めできる場所と同じ集合**（`is_real_location`）。ツリーのセクション見出し
  （`pinned://` / `drives://` / `cloud://` / `sync://` / `wsl://`）とシェル名前空間（ごみ箱等）は載せない。
- 各カテゴリの上限は 10 件。実際に表示される件数は Windows 側の設定
  （「ジャンプ リストに表示する最近使った項目の数」）に従い、溢れた分は表示されない。
  同設定を切ると**カスタムカテゴリごと表示されなくなる**（アプリ側では制御できない）。
- ユーザーがジャンプリストの項目を自分で削除した場合、その場所は以後載せない
  （`GetRemovedDestinations` の内容を毎回除外する。除外を怠るとカテゴリごと登録に失敗する）。
- 項目の引数は、実体のあるローカル／UNC パスは**ネイティブ表記**（`C:\Users\foo`）、
  ネイティブ表記を持たないクラウド・アーカイブ・クラウド疑似ルートは正規 URL
  （`gdrive://…`）。`file:///C:/…` 形は使わない。

実装: `src/domain/jump_list.rs`（項目モデルと削除済み項目の除外）・
`src/application/jump_list.rs`（カテゴリの組み立て）・
`src/infrastructure/jump_list.rs`（`ICustomDestinationList` での登録）・
`src/presentation/windows/window_state/jump_list_controller.rs`（更新の起点）。

### 1.6 ビューアー（viewer）

`V` キーで、フォーカス中のファイルを「閲覧専用アプリ」で開く（#855）。Windows の関連付けに従う
`X`（実行）や edit 動詞の `E`（編集）とは独立した枠。**拡張子パターン別の振り分けを持ち**（#1384）、
一致する行が無ければ単一の登録（`command`）へ落ちる。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `command` | `Option<String>` | ビューアーを起動するコマンドラインの**前置き**。未設定・空白のみは「未登録」。`rules` のどれにも一致しなかったときのフォールバックでもある |
| `rules` | `Option<Vec<LaunchRuleConfig>>` | 拡張子パターン別の振り分け（#1384）。`[[viewer.rules]]` の**並びが評価順**。未設定は「振り分けなし」＝#1384 以前の挙動 |

`LaunchRuleConfig`（`[[viewer.rules]]` の 1 要素。`[[open_rules]]` と**同じ型**）:

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `patterns` | `Option<String>` | 対象のファイル名パターン。マスク（`*` / `?` を含む書き方）なら `;` 区切りで複数書ける |
| `command` | `Option<String>` | この行に一致したときの**1 つ目**の前置き。書き方は `[viewer] command` と同一 |
| `commands` | `Option<Vec<String>>` | **2 つ目以降**の前置き（#1919）。`command` の後ろへ並ぶ。合わせて 2 件以上になる行は、開くときに選択メニューが出る。未設定と空配列は同じ意味（書き出しではキーごと消える） |

```toml
[viewer]
command = '"C:\Program Files\Notepad++\notepad++.exe" -multiInst'

[[viewer.rules]]
patterns = "*.log;*.txt"
command = '"C:\tools\largefileviewer.exe" -readonly'

[[viewer.rules]]
patterns = "*.bin;*.dat"
command = '"C:\tools\hexedit.exe"'
# 2 つ目以降を書くと、`V` を押したときにどちらで開くかのメニューが出る（#1919）。
commands = ['"C:\tools\binviewer.exe"']
```

- **解決順**は「`rules` を先頭から見て最初に一致した行 → `command`」。判定は
  `ViewerDispatch`（`src/application/viewer_rules.rs`）が単独で持ち、config 側は生の値を運ぶだけ。
- **一致した行が 2 件以上の前置きを持つなら、実行時に選択メニューが出る**（#1919）。並びは
  `command` → `commands` の順そのままで、これがメニューの並びになる。`X` / Enter 側
  （[1.23](#123-開くアプリの振り分けopen_rules)）と**まったく同じ意味**——器は分かれていても
  行の読み方は 1 つなので、共有の編集ダイアログで足した 2 件目が片方でしか効かない、という
  差を作らない。フォールバック（`[viewer] command`）は 1 本しか書けないので、どの行にも
  一致しなかったときにメニューが出ることはない。
- **パターンの読み方は即時フィルター（`/`）と同一**（`NameMatcher`）。`m/…/` と書けば正規表現
  （#1444。部分一致が既定・大小文字は無視・`(?-i)` で区別可）、それ以外で `*` / `?` を含めば
  ファイル名**全体**に対するマスクで、`;` 区切りの複数マスクを OR で見る。どちらでもなければ
  **書いたとおりの部分一致**になる。ここだけ別の読み方にすると、同じ `img[0-9]?.txt` が
  絞り込みと振り分けで違う意味を持ってしまう。
  - したがって `log` と書くと `catalog.txt` にも当たる——拡張子だけに効かせたいなら `*.log`。
  - **`;` が区切りとして効くのもマスクのときだけ。** `"log;txt"` は「`log` または `txt`」では
    なく `log;txt` という並びの部分一致になり、事実上どのファイルにも当たらない（即時フィルター
    なら 0 件表示で気付けるが、振り分けは黙ってフォールバックへ落ちる）。
- **`patterns` か `command` を欠く行は `AppConfig::viewer_rules()` が落とす**（config からは
  消さない）。設定ダイアログは打ちかけの登録もそのまま保存できるので、判定を読み出し側の 1 か所へ
  寄せてある（`user_commands` と同じ方針）。
- 値は実行ファイルのパス**だけ**ではなく、コマンドラインの前置き。起動時にこの文字列をそのまま
  先頭へ置き、末尾へ**引用符で囲んだ対象ファイルのパス**を足す。したがって引数付きの登録が
  そのまま通る一方、前置き側の引用は利用者の責任になる（パスに空白を含む実行ファイルは自分で
  `"` で囲む）。設定ダイアログの「外部アプリ > ビューアー」の「参照…」で選んだ場合は、必要なら
  自動で囲まれる。**この規約は `rules` の各行も同じ**（実装は `executable_prefix` の 1 か所）。
- 設定ダイアログで入力欄を空にすると `command = ""`、振り分けを全部消すと `rules = []` として
  保存される（キーごと消すと旧値が残ってしまうため）。空文字列・空白のみは
  `AppConfig::viewer_command()` が未登録へ畳む。
- 起動は `CreateProcessW` を直接呼ぶ。`ShellExecuteW` は何も起動できなくても成功値を返すことが
  あり、登録の打ち間違いを利用者へ返せない。
- 起動しない場合（未登録・フォルダー・非ローカル・一致する行が無い・コマンドライン長超過）は
  無反応にせずトーストで理由を知らせる。**理由ごとに別の文言**にする——直しに行く先が違うので、
  畳むと事実と違う案内になる。詳細は [コマンド仕様の「閲覧」](commands.md#閲覧)。

#### なぜ振り分けの器が `[viewer]` なのか（#1384 / #1358）

`X` / Enter 側にも同型の「ファイル名パターン別の開くアプリテーブル」がある
（[1.23](#123-開くアプリの振り分けopen_rules)）が、**`V` の開き先を決める場所はここ 1 か所**に
する。`[viewer]`（`V`）と `[editor]`（`E`）が既にコマンドごとに分かれている構造へ「`V` も参照する
別テーブル」を足すと、どちらが勝つかを利用者もコードも毎回考えることになる。#1358 が扱うのは
`X` / Enter 側と `user_commands` の絞り込みで、共有するのは器ではなく**ルールの型
（`LaunchRuleConfig`）と照合器（`NameMatcher`）、そして表の読み方（`LaunchRules`）**。

型名に `Viewer` を残していないのはそのためで、serde が見るキー（`patterns` / `command`）は
#1384 のまま変わらない。

実装: `src/application/launch_rules.rs`（振り分けの表。`[[open_rules]]` と共有）・
`src/application/viewer_rules.rs`（`V` 固有の 2 段構え——表 → `[viewer] command`）・
`src/infrastructure/external_app_launch.rs`（コマンドラインの組み立てと起動。エディターと共有）・
`src/presentation/windows/window_state/file_execute_controller.rs`（対象と拒否条件の判定）・
`src/presentation/dialogs/settings_dialog/category/panel_viewer.rs`（設定 UI）・
`src/presentation/dialogs/launch_rule_edit_dialog.rs`（振り分け 1 件の編集。`[[open_rules]]` と共有）。

### 1.7 ユーザー定義外部コマンド（user_commands）

`Ctrl+U` のランチャーに並べる外部コマンドの登録（#867）。配列の**並び順がランチャーの並び順**で、
設定ダイアログの「外部アプリ > ユーザーコマンド」で編集する。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `name` | `Option<String>` | ランチャーに出す表示名。空欄の登録は一覧に出さない |
| `alias` | `Option<String>` | コマンドパレットと `[keybindings]` から名指しするための英単語名（#1344）。未設定はランチャー専用 |
| `program` | `Option<String>` | 実行ファイルのパス、または PATH 上の名前。`steps`（#1536）とはどちらか一方で、両方空・両方ありの登録は一覧に出さない |
| `args` | `Option<String>` | 引数テンプレート（マクロと `%NAME%` の環境変数が使える。一覧は [コマンド仕様](commands.md#ユーザーコマンド)）。未設定・空欄は「引数なし」 |
| `working_dir` | `Option<String>` | 作業ディレクトリのテンプレート（マクロと環境変数が使える）。未設定・空欄は NextFiler と同じ |
| `patterns` | `Option<String>` | この登録を出す対象のファイル名パターン（#1358）。未設定・空欄は常に出す。書き方は `[[viewer.rules]]` の `patterns` と同一 |
| `when` | `Option<String>` | この登録を出す対象の条件（#1736）。`ItemCondition` の検索トークン文法（`type:image` / `size:>1MB` / `attr:hidden` / `after:` など）。`patterns` とは別欄で AND。未設定・空欄は常に出す |
| `context_menus` | `Option<Vec<String>>` | この登録を出す右クリックメニュー（#1440 / #1735）。`"item"`（一覧の項目の上）/ `"background"`（一覧の余白）/ `"tree"`（フォルダーツリー）。未設定・空配列はランチャー専用 |
| `per_item` | `Option<bool>` | チェック項目 1 件ごとに 1 回ずつ起動する（#1345）。未設定・`false` は従来どおり 1 回だけ |
| `steps` | `Option<Vec<String>>` | 外部プログラムの代わりに順に実行する内蔵コマンド名の列（#1536）。`program` とはどちらか一方。名前は起動時に一括で解決し、1 つでも引けなければ何も始めない。詳細は [コマンド仕様](commands.md#内蔵コマンドの列1536) |

```toml
[[user_commands]]
name = "差分を取る"
alias = "win-merge"
program = 'C:\Program Files\WinMerge\WinMergeU.exe'
args = "$D $O"

[[user_commands]]
name = "画像を開く"
program = 'C:\tools\imageviewer.exe'
args = "$F"
patterns = "*.png;*.jpg"
context_menus = ["item"]

[[user_commands]]
name = "小さい画像だけ変換"
program = 'C:\tools\convert.exe'
args = "$F"
when = "type:image size:<10MB"
```

- **引用はすべて NextFiler が行う**。実行ファイルもマクロで差し込むパスも 1 引数として囲まれる
  ので、`args = '"$F"'` のように自分で囲む必要はない（囲むと二重引用になる）。テンプレートの
  リテラル部分は囲まないため、`--input=$F` のような綴りも壊れない。ビューアー（[1.6](#16-ビューアーviewer)）が
  「前置き 1 本・引用は利用者の責任」なのとは規約が違う。
- 使えるマクロは [コマンド仕様の「ユーザーコマンド」](commands.md#ユーザーコマンド)を参照。
  `$$` は `$` そのもの、未知の綴り（`$JAVA_HOME` など）はリテラルとして通る。
- 表示名を欠く登録と、実行ファイルと `steps` のちょうど一方を持たない登録（`is_runnable`）は `AppConfig::user_commands()` が落とす（設定ダイアログは
  打ちかけの登録もそのまま保存するため、判定は 1 か所に寄せてある）。
- 設定ダイアログで全部消すと `user_commands = []` として保存される（キーごと消すと旧値が
  残ってしまうため）。
- `alias` を書いた登録はコマンドパレット（`:`）に内蔵コマンドと並び、`[keybindings]` からキーを
  割り当てられる（#1344）。語形の規約・内蔵コマンドとの衝突時の優先順位・キー割当が並べ替えに
  追随する仕組みは
  [コマンド仕様の「ユーザー定義コマンド」](commands.md#ユーザー定義コマンド1344)を参照。
  語形が規約外の値や内蔵と衝突する値は採用されず `log::warn!` に落ちる（設定ダイアログは
  入力時に理由を出して拒む）。
- `context_menus` を書いた登録は、右クリックメニューの末尾へフラットに並ぶ（#1440 / #1735）。
  綴りは `"item"`（一覧の項目の上）・`"background"`（一覧の余白）・`"tree"`（フォルダーツリー）
  で、大文字小文字と前後の空白は無視される。**未知の綴りはその 1 つだけが落ち、設定の解析は落ちない**
  ——`Vec<ContextMenuScope>` にして serde に判定させると、綴りを 1 つ間違えただけで
  `config.toml` 全体が既定へ倒れ、次の保存で原本を消す（[保存前バックアップ](#保存前バックアップconfigtomlbak)）。
  掲載の可否だけを決める欄なので、非ローカルやマクロの値欠けは**掲載時には見ない**（出したうえで、
  実行時に既存のトーストが理由を言う）。
- `patterns` を書いた登録は、**対象のファイル名に一致したときだけ**ランチャーと右クリック
  メニューに並ぶ（#1358）。書き方は振り分け（[1.6](#16-ビューアーviewer)）と同じ `NameMatcher` で、
  `m/…/` なら正規表現（#1444）・`*` / `?` を含めば全体マスク・`;` 区切りで OR・どちらでもなければ
  部分一致。対象は `Ctrl+U` と一覧の
  右クリックがカーソル行 / 押した行、ツリーの右クリックが押したノード。**対象が決まらない場所
  （一覧の余白）では出ない。**
  - **掲載時に見るのはこの欄だけ**である。上の「掲載の可否だけを決める欄なので、非ローカルや
    マクロの値欠けは掲載時には見ない」は**環境側の**事情の話で、`patterns` は利用者が「この名前の
    ときだけ出す」と明示的に書いた条件なので扱いが違う。
  - **エイリアスやキー割当で名指しした起動は絞り込まない。** 利用者がその登録を名指ししている
    以上、対象の名前で黙って無反応にするほうが説明が付かない。
  - 読めないパターン（空白のみ）は**絞り込みなし**として扱う。ここで落とすと、打ち間違えた瞬間に
    登録がどこからも消えて直す手掛かりが無くなる（`context_menus` の未知の綴りと同じ寛容さ）。
  - 登録が 0 件のときと、あるのにどれも一致しないときは**別の文言**でトーストを出す（直しに行く
    先が違う）。
- `when` を書いた登録は、**対象が条件に一致したときだけ**ランチャーと右クリックメニューに
  並ぶ（#1736）。書き方は `ItemCondition` の検索トークン文法（`type:image` / `size:>1MB` /
  `attr:hidden` / `after:` / 名前マスクなど）で、`patterns` とは別欄で **AND**。
  - 一覧の項目上とランチャー（`$MF` と同じ選択集合）は**選択している全項目が一致したときだけ**
    出る。ツリー・タブは押したノード／タブを名前とフォルダーとして照合し、size / 日付 / attr
    のように読むにはファイルシステムへの追加アクセスが要る条件を含む `when` はそこには出さない
    （種類は常にフォルダーとして見るので、書庫のルートを開いたタブも `type:archive` には一致しない）。
    対象が決まらない場所（一覧の余白）では出ない。
  - `content:` / `empty:` / `tag:` / `in:` / `exclude:` は `ItemCondition::parse` が読めずに
    落とす（`dropped`）。落とした結果、条件が空になる（これらのトークンしか書いていない）
    ときは絞り込みなしとして扱う。
  - **エイリアスやキー割当で名指しした起動は絞り込まない**（`patterns` と同じ扱い）。
- `"tree"` から起動したときだけ、**マクロの対象が一覧ではなく右クリックしたノード**になる
  （#1735）。詳細は [コマンド仕様の「ユーザーコマンド」](commands.md#ユーザーコマンド)。
- `per_item` を書いた登録は、**チェック項目 1 件ごとに 1 回ずつ**起動する（#1345）。各回の
  `$F` / `$N` / `$MF` はその 1 件だけを指し、`$D` / `$O` は据え置く（逆ペインの項目 `$OF` 系・
  `$MO`・`$I`・`$~` も据え置き、#1537）。1 ファイル = 1 プロセスを
  前提とする外部ツール（変換・アップロード系）へ渡すためのもので、`$MF`（1 プロセスへ全件）
  とは渡し方が違う。
  - **反復するのは項目に紐づくマクロ（`$F` / `$N` / `$MF`）を使っている登録だけ**である。
    `$D` しか使わない登録を N 回起こしても、どの起動もその項目と無関係で、同じ引数の
    プロセスが N 個並ぶだけになる（外部ツール側は成功するので、事故に見えない形で事故に
    なる）。「実際に使っているマクロで判断する」のは起動の可否判定と同じ規則である。
  - 起動順は**マーク順**（＝一覧の並び）。**ただし「直列」なのは起動の順序だけで、前の
    プロセスの終了は待たない**——待つと UI スレッドが外部ツールの実行時間ぶん止まる。
    完了を待って次を起こす形は #1536（内蔵コマンドの列挙）の領分である。
  - 途中の 1 件が起動できなくても**残りは続ける**。利用者が求めたのは「この並びに対して
    実行すること」で、諦める判断はこちらのものではない（`E` の複数起動と同じ）。トーストで
    知らせるのは**最初の失敗だけ**——1 本しか出ないので、N 件ぶん積むと最初の理由が読めなく
    なる。
  - ツリーの右クリックから起動したときは対象がノード 1 件なので、`per_item` を書いても
    起動は 1 回である。
  - 大量マーク時の暴発は `[user_command] confirm_threshold`（[1.27](#127-ユーザーコマンド全体の設定user_command)）が
    止める。

実装: `src/domain/user_command.rs`（マクロの定義とテンプレートの解析・右クリックメニューの
スコープ）・
`src/infrastructure/user_command_launch.rs`（値の差し込み・引用・起動）・
`src/infrastructure/process_launch.rs`（`CreateProcessW` と Win32 引用規則の共通部）・
`src/presentation/command_registry/user_entries.rs`（エイリアスの採否判定・#1344）・
`src/presentation/windows/window_state/user_command_controller.rs`（ランチャーと対象の判定）・
`src/presentation/dialogs/settings_dialog/category/panel_user_commands.rs`・
`src/presentation/dialogs/user_command_edit_dialog.rs`（設定 UI）。

---

### 1.8 一覧の色分け（file_colors）

一覧の**名前**の文字色を拡張子グループごとに変え、隠し属性の項目を淡色で表示する（#865）。
加えて、偽装を狙って組まれたファイル名を警告色で最優先表示する（#1372）。
名前の色が及ぶのは名前だけで、サイズ・種類・作成日時の各列は既定色のまま（詳細は
[ListView 仕様](../ui/listview.md)の「描画」）。**更新日時列だけ**は別軸で、最終更新からの
経過時間の帯ごとに色を変えられる（#1416。既定オフ）。セクションごと無い設定ファイルは既定
（内蔵パレットで色分け・隠しは淡色・偽装名は警告色・経過時間の色分けは無し）として扱う。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `enabled` | `Option<bool>` | 拡張子グループごとの色分けを行うか。未設定は**有効** |
| `dim_hidden` | `Option<bool>` | 隠し属性（`FILE_ATTRIBUTE_HIDDEN`）の項目を淡色にするか。未設定は**有効** |
| `light` | `Option<BTreeMap<String, String>>` | ライトテーマでの色の上書き。「グループ名 → `"#RRGGBB"`」 |
| `dark` | `Option<BTreeMap<String, String>>` | ダークテーマでの色の上書き。形式は `light` と同じ |
| `warn_suspicious_names` | `Option<bool>` | 偽装名（#1372）を警告色で表示するか。未設定は**有効** |
| `suspicious_light` | `Option<String>` | 警告色をライトテーマで上書きする（`"#RRGGBB"`）。`None` は内蔵既定 |
| `suspicious_dark` | `Option<String>` | 警告色をダークテーマで上書きする。形式は `suspicious_light` と同じ |
| `age_colors` | `Option<bool>` | 更新日時を経過時間の帯ごとに色分けするか（#1416）。未設定は**無効**（オプトイン） |
| `age_light` | `Option<BTreeMap<String, String>>` | ライトテーマでの帯の色の上書き。「帯の名前 → `"#RRGGBB"`」 |
| `age_dark` | `Option<BTreeMap<String, String>>` | ダークテーマでの帯の色の上書き。形式は `age_light` と同じ |
| `created_age_colors` | `Option<bool>` | **作成日時列**にも経過時間の色分けを行うか（#1438）。未設定は**無効**（オプトイン）。色表は `age_light` / `age_dark` を更新日時列と共用する |
| `attribute_colors` | `Option<bool>` | 属性による名前の色分けを行うか（#1438）。未設定は**無効**（オプトイン） |
| `attribute_rules` | `Option<Vec<AttributeRuleConfig>>` | 属性の色分けの規則（#1438）。`[[file_colors.attribute_rules]]` の**並びが評価順**。書くと内蔵既定を丸ごと置き換える |

`AttributeRuleConfig` は `attr`（属性名） / `light` / `dark`（`"#RRGGBB"`）の 3 欄。

```toml
[file_colors]
enabled = true
dim_hidden = true
warn_suspicious_names = true
suspicious_light = "#A3006E"
suspicious_dark  = "#FF82D1"
age_colors = true
created_age_colors = true
attribute_colors = true

[file_colors.light]
executable = "#B3261E"
archive = "#7A3E9D"

[file_colors.age_light]
day = "#C43E00"
older = "#5B6270"

[[file_colors.attribute_rules]]
attr = "readonly"
light = "#467800"
dark = "#A5D364"
```

- グループ名は検索の `type=` フィルターと**同じ綴り**（`executable` / `archive` / `image` /
  `video` / `audio` / `document`）。拡張子とグループの対応は `domain/file_type_group.rs` の
  `FileTypeGroup` が単一定義として持ち、検索と色分けが共有する（表を 2 か所に持つと、
  片方だけ更新して静かに食い違う）。`folder` / `file` は拡張子を持たない検索専用の擬似
  グループなので、色は指定できない。
- 書いたグループだけが内蔵既定を置き換える。**解釈できない項目はその 1 行だけを捨てる**
  （未知のグループ名・読めない色）。enum や色を型で持つと、値 1 つの誤りで `AppConfig` 全体の
  デシリアライズが失敗し、`ConfigRepository::load` が設定をまるごと既定へ戻してしまうため、
  ここは文字列で保持する（`last_compress_format` と同じ理由）。
- 既定色はライト / ダークそれぞれの下地に対し WCAG 2.1 の本文基準（4.5:1）以上のコントラストを
  満たす。単体テスト `default_colors_are_readable_on_both_themes` が門になっており、
  `config.toml.example` に載せた既定値との食い違いも
  `config_example_documents_the_current_defaults` が検出する。
- **ハイコントラスト表示中は、この設定に関わらず色分け・淡色表示・経過時間の色分け・属性の
  色分けとも行わない**（#905 と同じ判断。コントラストを保証したい配色に、システムの想定外の
  色を混ぜない）。
- `enabled` / `dim_hidden` / `warn_suspicious_names` / `age_colors` / `created_age_colors` /
  `attribute_colors` は**それぞれ独立に効く**。
  色分けを切っても隠しファイルの淡色表示と偽装名の警告は残る。警告を装飾の ON/OFF に従属
  させないのは、これが見た目の好みではなく**誤実行を防ぐための表示**だから。経過時間の
  色分けが独立なのは理由が別で、こちらは**色が乗る列が違う**（名前列 / 更新日時列 /
  作成日時列）。属性の色分けは名前列という同じ列に乗るが、それでも独立にしてある——拡張子の
  色分けが「種別を色で表す」装飾の好みなのに対し、属性色は「この項目の扱いに注意が要る」
  という状態の表示で、`dim_hidden` と同じ位置付けだから。
- 反映はテーマ再適用（`LayoutController::apply_theme_all`）に相乗りする。テーマ変更と設定変更が
  どちらもここを通るため、色表の再計算フックは 1 か所で足りる。一覧モデルは色表を `Arc` で
  共有しているので、色が変わってもモデルの作り直しは要らない。

#### 偽装名の警告（#1372）

次の 3 つのいずれかに当たる名前を「偽装を狙って組まれた名前」とみなし、**拡張子グループの色を
上書きして**警告色で描く。判定は名前の文字列走査だけで完結し、FS への問い合わせを伴わない。

| 規則 | 内容 | 例（拾う） | 例（拾わない） |
| --- | --- | --- | --- |
| 双方向制御文字 | Unicode の Bidi_Control（U+061C / U+200E / U+200F / U+202A–U+202E / U+2066–U+2069）を含む | `photo<RLO>gnp.exe` | — |
| 拡張子直前の詰め物 | 最終拡張子の直前に空白が **4 個以上**連なる（Unicode の White_Space すべて。全角空白・NBSP を含む） | `document.txt          .exe` | `my file .txt` |
| 二重拡張子 | 最終拡張子が `RISKY_FINAL_EXTENSIONS`（後述）で、その 1 つ手前が**危険拡張子でない既知拡張子** | `invoice.pdf.exe` / `invoice.pdf.lnk` / `請求書.pdf.js` | `setup.v1.exe` / `data.tar.gz` / `installer.msi.exe` |

- 拡張子由来の 2 規則は**ファイルにだけ**当てる（フォルダーの `.` 以降は中身の種別を表さない
  ——拡張子別色分けが `is_dir` を除くのと同じ判断）。双方向制御文字だけはフォルダー名でも
  判定する。`..`（`ParentDir`）はどの規則の対象にもしない。
- **2 つの拡張子規則の間に隙間を作らない**。拡張子の前後の空白は照合前に落とすので、
  `invoice.pdf .exe`（空白 1 個＝詰め物の閾値未満）も二重拡張子として拾う。落とさないと
  内側が `"pdf "` になって表に当たらず、**`invoice.pdf.exe` に空白を 1 つ足すだけで
  両方の規則をすり抜けられる**（セルフレビュー high）。同じ理由で、内側の拡張子には
  「先頭ドットは拡張子ではない」の規約を当てない（`.pdf.exe` は正当な名前ではない）。
- **規則を意図的に狭く保つ**。誤検出を出すと利用者が警告色を無視するようになり、本当に危険な
  ファイルが埋もれる。二重拡張子で内側の拡張子が既知のものに限られるのは、`setup.v1.exe` の
  ような版番号付きの命名を拾わないため。

##### 危険拡張子の表（`RISKY_FINAL_EXTENSIONS`）

二重拡張子の**外側**に来たら危険とみなす拡張子は、`suspicious_name.rs` が
`FileTypeGroup::Executable` とは**別に持つ**。

- **`Executable` に相乗りしない理由**が 2 つある。(1) あちらは色分けと `type=` 検索のための
  見た目のグループで、`lnk` / `js` / `hta` / `url` のような「実行はされるがファイル種別として
  実行ファイルに見せたくないもの」を持たず、**最も多い手口である `invoice.pdf.lnk` /
  `請求書.pdf.js` を丸ごと取り逃がす**。(2) 誰かが色分けの都合で `Executable` から語を抜いた
  瞬間に、セキュリティ規則が静かに狭まる。
- 表を分けた代償（`Executable` に語を足したとき追随しない）は
  `risky_extensions_cover_every_executable_group_extension` が門にしており、包含が崩れると落ちる。
- 収録の基準は「Windows でダブルクリックすると実行され、かつ `<無害な拡張子>.<これ>` という
  綴りに正当な用途が無い」もの。`py` / `sh` のように**関連付け次第で実行される拡張子は入れない**
  ——関連付けの有無は名前から知り得ず、誤検出が誤実行より確実に増える。
- **「実行ファイルらしく見えない起動形式」を取りこぼしやすい**。ショートカット（`lnk` /
  `url` / `scf`）・スクリプト（`js` / `jse` / `wsh` / `hta`）に加え、ClickOnce の
  `application`（配置マニフェスト）と `appref-ms`（インストール済みアプリの起動用ファイル）が
  入っている。後者 2 つは PR#1986 のレビューで漏れが見つかったもので、基準は満たすのに
  「拡張子が実行ファイルに見えない」ため見落とされやすい類型。表へ語を足すときは、
  `.exe` から連想する語だけでなく**この類型を先に洗う**こと。
- `js` / `jse` は入れてある。生成物に `bundle.html.js` のような名前があるソースツリーでは
  警告色が出るが、`invoice.pdf.js` を取り逃がす損のほうが大きいと判断した（誤検出の代償は
  名前がマゼンタになることだけで、操作は一切妨げない。気になる場合は
  `warn_suspicious_names = false` で切れる）。
- **既定色は橙ではなくマゼンタ系**。出典（As/R）と Issue は橙を挙げていたが、このアプリでは
  `video`（色相 ≈32°）と `executable`（≈3°）が既に橙〜赤を占めており、その間に警告色を置くと
  **最も警告対象になりやすい実行ファイルと見分けられない**。色相環で最も混むのは
  `executable`（≈3°）と `archive`（≈278°）の間で、そこを二等分する位置が採り得る最大の余裕
  （約 42°）になる。ライト `#A3006E`・ダーク `#FF82D1` はどちらもその二等分点を狙ってある。
  単体テスト `warning_color_is_distinct_from_every_group_color` が全グループとの色相差
  **40° 以上**を門として守り、`default_colors_are_readable_on_both_themes` が下地との
  コントラスト 4.5:1 を守る。
  - ダーク側を素直に「ライトを明るくした色」（`#FF8AC8`）にすると `executable` のダーク色
    `#FF8A80` と **R・G が同値で B だけが違う**状態になり、最も弁別が要る組み合わせ
    （偽装名 vs 素の実行ファイル）がいちばん近くなる（36.5°）。門が 25° だった当初はこれを
    素通りさせていた（セルフレビュー medium）ので、色を離すと同時に門も実測の上限直下へ
    締めてある。
- **優先度は装飾器の並び順ではなく 1 つの `RowDecorator` の中で解決する**。警告と拡張子色は
  同じ `ItemRoles::text_color` を奪い合うため、別々の装飾器に分けると「警告が後」という不変条件が
  `RowDecorators::into_vec` の並びに埋もれ、並べ替えた瞬間に警告が静かに消える。
- 警告色が読めない綴りだったときは**既定色へ倒し、警告そのものは出し続ける**（設定の書き損じで
  安全機能が黙るのを避ける）。ハイコントラスト中に出さないのは色分けと同じ。
#### 双方向制御文字の可視化（#1987）

3 つの規則のうち**双方向制御文字だけ**は、色を付けるだけでは足りない。色は「この名前は怪しい」と
伝えるだけで、**欺瞞そのものは画面に残る**——実体 `photo\u{202E}gnp.exe` は警告色が付いたまま
`photoexe.png` と表示される（PR#1986 の実機検証で確認）。そこで `display_safe`
（`suspicious_name.rs`）が制御文字を `<U+202E>` の綴りへ開き、**描く直前にだけ**効かせる。

- **除去ではなく可視化**。落とすと表示名と実名が黙って食い違い、見えているとおりに打ち込んだ
  利用者が存在しないファイルを探すことになる。埋まっているものは埋まっていると見せる。
- **綴りは符号位置へ統一する**。Unicode の標準略号は `U+202C` が **`PDF`**（Pop Directional
  Formatting）で、`<RLO>` 形にすると一覧に `photo<PDF>gnp.exe` と出る。拡張子の偽装を伝える
  表示が別の拡張子を騙るので採らない（`display_safe_does_not_spell_a_control_as_a_file_extension`）。
- **`ItemRoles::name` は書き換えない**。あれはインラインリネームの原本（`state.inline.original`）・
  即時フィルターの照合対象・D&D の判定材料を兼ねており、無害化を引き上げると **F2 で開いた名前を
  そのまま確定した瞬間にファイルが `photo<U+202E>gnp.exe` という別名になる**。
  `roles_keep_the_real_name_even_when_it_carries_bidi_controls`（`item_model.rs`）と
  `filter_matches_the_real_name_not_the_displayed_spelling` が門になる。
- **`text_draw::draw_text` へ一律に仕込まない**。あの共有ラッパーはプレビューペインの**本文**
  （＝ファイルの中身）も通るため、正当な右横書き文書が `<U+202B>` の散らばった塊になる。
  加えて `DrawTextW` を直接呼ぶ箇所が別に残っており、あそこは合流点ではない。名前が画面へ出る
  口を数えて明示的に通す。

| 面 | 通す場所 |
| --- | --- |
| 一覧（詳細 / グリッド）・ツリー | `item_list_view::display_name`（`draw_name_text` / グリッドのラベル / `cell_text(NAME)`） |
| 列幅のオートフィット | `effective_cell_text` 経由で同じ綴りを測る |
| グループ見出し | `item_list_view::group_header_text`（種別グループのラベルは拡張子そのもの） |
| 支援技術（MSAA / UIA）の名前 | `accessible::get_accName` / `uia::row` / `uia::cell`（3 つとも画面と同じ綴り） |
| パンくず・そのフライアウト | `breadcrumb::segment_label` / `flyout_children` / `apply_tag_labels` / `address_bar_view`（Shell の表示名を載せ直す） |
| タブ | `Tab::get_name` |
| ホーム画面のカード（最近のファイル・ドライブ） | `home_view::renderer::draw_text`（この画面で文字を出す唯一の口） |
| インフォチップ | `info_tip::build_content` |
| プレビューの見出し | `preview_controller::safe_title`（本文は**通さない**） |
| 上書き確認 / 削除確認 / 転送確認 | `heading_text` / `section_title` / `display_items` / `transfer_confirm_text` |

**ホーム画面は一覧より危うい**。カードは 1 クリックで `ActivatedCard { is_file: true }` →
シェルの実行経路へ直行するのに、#1372 の警告色は一覧の `RowDecorator` にしか乗っていない。
`HomeCard::title` そのものを書き換えてはいけないのは `ItemRoles::name` と同型の理由で、
`ActivatedCard::name` としてファイルの実行経路の拡張子判定に使われる。

**転送確認は名前だけでなく宛先まで壊れる**。`fl!` は `set_use_isolating(false)`（`i18n.rs`）で
挿入値を FSI/PDI で囲まないため、名前に残った `U+202E` は**続く `dest` の並びまで反転させる**。
「`photoexe.png` を `…\pmeT\` へ移動しますか」という、名前も行き先も偽の文になる。

##### まだ通していない面

上表が全部ではない。名前を出すが**実行・削除の決め手にならない**補助的な表示は、今回は
手当てしていない:

- 進捗ダイアログの現在項目（`file_progress_dialog.rs`）・転送レポートの「名前」列
  （`transfer_report_controller.rs`）
- プロパティダイアログのキャプション（`property_dialog.rs`）
- 書庫のパスワード入力・文字コード選択が出す書庫名（`archive_password_dialog.rs` /
  `archive_encoding_controller.rs`）
- ファイルタイプサマリー・フォルダー比較・同期プレビューの各一覧

これらを 1 つずつ貼って回るより、**`fl!` に名前を差し込むメッセージそのものを数える**ほうが
筋が良い。`set_use_isolating(false)` である以上、名前を差し込むどのメッセージでも同じ「文の
続きまで反転する」が起こるため、`display_safe` を個別に貼るか `fl!` 側で名前用の引数だけ
分離するかは設計判断になる。ここは別 Issue の範囲とする。

- **描く側と測る側を必ず揃える**。名前列の幅は `effective_cell_text` が集めた文字列を測って
  決まる（#1829 で全列常時オートフィット）。片方だけ無害化すると、開いたぶん広がった綴りに
  列幅が足りず**末尾の本当の拡張子が `DT_END_ELLIPSIS` に食われる**。
  `the_width_measured_matches_the_name_drawn` が門。
- **編集する面には効かせない**。F2 のインラインリネーム・バッチリネーム・アドレスバー・Omnibar は
  `EDIT` に実名を載せる。上書き確認のアイコン解決（`SectionSpec::name` → `SHGetFileInfoW`）も
  実名のまま渡す。

#### 経過時間の色分け（#1416）

最終更新からの経過時間で**更新日時列**の文字色を変える。新しいものほど暖色・古いものほど寒色
（One Commander の hot/cold）。

| 帯（config キー） | 経過時間 | ライト既定 | ダーク既定 |
| --- | --- | --- | --- |
| `day` | 24 時間以内 | `#C43E00` | `#FF9E6B` |
| `week` | 7 日以内 | `#8A6A00` | `#E0C060` |
| `month` | 30 日以内 | `#1A6E5E` | `#66D6BC` |
| `older` | それ以前 | `#5B6270` | `#A8B0BE` |

- **ここだけ既定が無効**（オプトイン）。拡張子色は該当する種別だけ・警告は稀な名前だけに付くが、
  経過時間は**どの行にも必ず 1 つ当てはまる**ので、既定で入れると一覧の見た目が全行変わる。
- **帯の区切り（24 時間 / 7 日 / 30 日）は設定にしない**。帯の数と境界を可変にすると、
  「既定色と帯が 1 対 1 に対応する」という前提が崩れ、上書きの規約が書けなくなる。
  境界ちょうどは**新しい側**に属する（「24 時間以内」に 24 時間を含む）。
- 色が乗るのは**更新日時列だけ**。作成日時列（#1500）へ同じ帯を出すのは別の設定
  （`created_age_colors`, #1438）で、`age_colors` だけを有効にしても作成日時列は既定色のまま。
  どの列がどのロールを使うかは `renderer::cell_text_color` が 1 か所で決め、
  `only_the_modified_column_takes_the_age_color` が列レジストリ全体を対照に検査する
  （列名を手で並べた表にすると、あとから足した列が静かに検査を迂回する）。
- 列を持たない**グリッド表示では出ない**（適用先の列そのものが無い）。
- **更新日時を持たない項目**（列が `----`）と `..` には色を付けない。値の無いセルが
  ある帯に属しているように見えてしまう。**未来の日時**（クロック差・書庫やクラウドの申告値）は
  最も新しい帯へ倒す（「最も古い」と真逆に伝えるより無難）。
- 帯の判定は**描画のたびに現在時刻から**行う。色表には帯の色しか持たない——「今」を表へ
  畳み込むと、テーマも設定も変えずに開きっぱなしにしたウィンドウで時刻が凍る。逆に、
  時間が経っただけでは再描画は起きないので、色が切り替わるのは次にその行が描かれたとき。
- 既定色は 4.5:1 のコントラスト（`default_age_colors_are_readable_on_both_themes`）に加えて、
  **帯どうしが CIELAB の色差 ΔE76 で 25 以上離れている**ことを
  `age_bands_are_mutually_distinguishable` が門にする。#1372 の警告色が使う**色相距離の門は
  流用しない**——hot→cold のランプは隣接帯の色相が近いのが正しく、色相距離を課すと 4 帯を
  虹色に散らすことを強いられて「どちらが新しいか」が読めなくなる。
- 拡張子グループの色と色相が近い組み合わせはあるが、両者は**別々の列**に出るので取り違え
  ようがない（名前列＝拡張子・更新日時列＝経過時間）。

#### 作成日時の経過時間の色分け（#1438）

`created_age_colors` を有効にすると、上と**同じ帯・同じ色表**を作成日時列（#1500）へも出す。

- **色表は共用する**（`age_light` / `age_dark` の 1 組が両列に効く）。列ごとに別の色表を持たせると、
  同じ「24 時間以内」が列によって違う色になり、帯の色が表している「新しい＝暖色」という 1 つの
  意味が崩れる。上書きも 1 か所で両列に効く。
- **門は別**（`age_colors` / `created_age_colors`）で、片方だけ有効にできる。ロールも別
  （`modified_color` / `created_color`）——同じ行で更新と作成の帯が違うのは普通（作ってから
  何度も直したファイル）で、1 つのロールを共有すると後から入れたほうが前を消す。
  `the_two_date_columns_do_not_cross_their_age_colors` が、**片方だけ色を持つ行**で交差を検査する
  （両方に同じ色を入れた行で測ると、ロールを取り違えても同じ色が出て気付けない）。
- **既定は無効**。作成日時列そのものが既定非表示（供給しない FS がある。#1748）なので、
  有効にしても列を出すまで見た目は変わらない。
- **作成日時を持たない項目**（列が `----`。S3・SFTP/FTP・書庫・Dropbox）には色を付けない。
  未来の日時の扱い・「今」を表へ畳み込まない点は更新日時列と同じ。

#### 属性による色分け（#1438）

`attribute_colors` を有効にすると、属性を持つ項目の**名前**を専用の色で描く。

| 属性名（`attr`） | `FILE_ATTRIBUTE_*` | 既定の規則に入るか |
| --- | --- | --- |
| `readonly` | `READONLY` | ✅ |
| `system` | `SYSTEM` | ✅ |
| `hidden` | `HIDDEN` | ❌（淡色表示 `dim_hidden` が受け持つ） |
| `archive` | `ARCHIVE` | ❌（ほぼ全ファイルに立っている） |
| `compressed` | `COMPRESSED` | ❌ |
| `encrypted` | `ENCRYPTED` | ❌ |

- **優先順位は 偽装名の警告 > 属性 > 拡張子グループ。** 3 者は同じ `text_color` を奪い合うので、
  #1372 と同じく 1 つの `RowDecorator` の中で解決する。属性が拡張子より上なのは、属性が
  **この項目 1 つの状態**を表すのに対し拡張子は**種別という集合**を表すからで、既定オフの
  こちらを入れたのは利用者自身だから——切り替えた本人が期待するのは「属性が見える」ほう。
- **既定色は 1 つで、既定の 2 規則が共有する**（ライト `#467800` / ダーク `#A5D364`、色相 ≈85°）。
  属性ごとに色相を割り当てないのは、名前列に既に 6 グループ + 警告の 7 色相が乗っており、
  **実測でどの既存色からも 40°（`MIN_WARNING_HUE_DISTANCE`）離せる隙間が 1 本しか残っていない**
  から（最大の隙間は `Video` 32.6° と `Image` 137.6° の間の 105°）。分けたい利用者は規則ごとに
  色を書ける。既定色は `attribute_color_is_distinct_from_every_group_color` が門になって守る。
- **`[[file_colors.attribute_rules]]` を 1 つでも書くと、内蔵既定を丸ごと置き換える。** 並びが
  評価順で、最初に当たった規則の色を使う。継ぎ足しにすると「足した行がどこへ入るか」を
  利用者が決められない（`[[open_rules]]` と同じ判断）。**「書いていない」と「空の表を書いた」は
  別**で、後者は規則なしになる（空の表を書いて既定が戻ってくるのは説明が付かない）。
- 規則を順序付きの表にしてあるのは、#1474 の評価式基盤が入ったとき `attr = "readonly"` を
  `when = "<式>"` へ置き換えるだけで**条件式ベースの色分け**へ伸ばせるようにするため。
- **解釈できない行はその行だけ捨てる**。属性名の無い行・未知の属性名の行は落とし、読めない色は
  既定の属性色へ倒して規則自体は生かす。**全部の行が落ちたら規則なし**で、そこで内蔵既定へ
  戻したりはしない（利用者が置き換えた規則が黙って復活するほうが説明が付かない）。
- **ディレクトリにも付く**。拡張子の色分けは中身の種別を表すのでフォルダーに付けないが、
  システムフォルダー・隠しフォルダー・NTFS 圧縮/暗号化は属性そのものに意味がある。`..` は
  他の装飾と同じく対象外。
- **`readonly` だけはフォルダーに当てない**（`FileAttrKind::applies_to_dir`）。フォルダーに立つ
  `FILE_ATTRIBUTE_READONLY` は「読み取り専用」ではなく**「カスタム表示あり（`desktop.ini` を
  持つ）」の印**で、Microsoft のドキュメントもディレクトリでは honored されないと明記している。
  実測（開発機・2026-09-05）でユーザープロファイル直下は **62 フォルダー中 13** がこのビットを
  持ち、Desktop / Documents / Downloads / Pictures / OneDrive が並ぶ——当てると**最もよく開く
  フォルダーが軒並み属性色**になり、色が何も伝えなくなる（#1571 が `SFGAO_READONLY` を実属性へ
  写さなかったのと同じ形の取り違え）。当たらない規則は**飛ばして次を見る**（そこで走査を
  打ち切ると、`readonly` を先頭に書いた利用者の 2 本目以降がフォルダーに効かなくなる）。
- **属性を持たない FS では出ない**。クラウド・書庫・SFTP / FTP は `attributes` に 0 を入れる
  （`filesystem_requirements.md`）。シェル名前空間の項目は `READONLY` が
  `PKEY_FileAttributes` 側から入る（#1571 の `merge_attributes`）。
- `attr` の綴りは `FileAttrKind::as_str`。`archive` は**アーカイブ属性**であって、
  `[file_colors.light]` のキーに書く `archive`（書庫グループ）とは別物。別のマップに属するので
  キーとしては衝突しないが、同じ綴りが 2 つの意味を持つ。

実装: `src/domain/suspicious_name.rs`（偽装名の判定と `display_safe`）・
`src/domain/file_type_group.rs`（拡張子とグループの対応）・
`src/presentation/itemviews/file_colors.rs`（色の解決と `RowDecorator`・経過時間の帯）・
`src/presentation/itemviews/item_list_view/renderer.rs`（列ごとの文字色）・
`src/presentation/windows/window_state/directory_listing_controller.rs`（モデルへの配線）・
上表の各表示面。

---

### 1.9 アイテム状態オーバーレイ（overlays）

一覧のアイコン枠の隅に、そのアイテムの状態を小さな丸で重ねる（#479）。状態の提供元は
[`OverlayProvider`](../../development/columns_and_roles.md#providers-of-item-state-overlays-479) で、
現在の実装は Git 作業ツリーの状態のみ。セクションごと無い設定ファイルは既定（有効）として扱う。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `enabled` | `Option<bool>` | 状態バッジを出すか。未設定は**有効** |

```toml
[overlays]
enabled = true
```

- **切ると走査ごと止まる。** バッジを描かないだけでなく、[`OverlayProvider::begin`] への
  問い合わせ自体を行わない。状態の取得は外部プロセスの起動やネットワーク I/O を伴うため、
  出しもしない値のためにフォルダーを走査する理由が無い。判定は色表 1 つ
  （`OverlayBadgeState::is_active`）に寄せてあり、「描くのに走査しない」「走査するのに描かない」
  の食い違いが起こらない。
- **ハイコントラスト表示中は、この設定に関わらずバッジを描かない**（#905 / #865 と同じ判断）。
  したがって走査も起きない。
- 個々の提供元ごとの切り替えは持たない。提供元が 2 つ以上になってから足す。
- 既定色はライト / ダークそれぞれの下地に対し WCAG 2.1 の非テキスト基準（1.4.11、3:1）以上の
  コントラストを満たす。単体テスト `default_colors_are_visible_on_both_themes` が門になる。
- 色だけで意味を伝えない。各バッジは i18n メッセージ ID を持ち、項目のインフォチップ（#896）が
  「状態」の行として文字で出す。
- 反映は色分け（#865）と同じくテーマ再適用（`LayoutController::apply_theme_all`）に相乗りする。
  設定で後から有効にしたときは、そこで全ペインの走査も起こすため次のフォルダー移動を待たない。

[`OverlayProvider::begin`]: ../../development/columns_and_roles.md#providers-of-item-state-overlays-479

実装: `src/domain/overlay_state.rs`（状態の意味）・`src/application/overlay_provider.rs`
（提供口とレジストリ）・`src/infrastructure/overlay/git_status.rs`（Git の提供元）・
`src/presentation/itemviews/overlay_badges.rs`（色の解決と `RowDecorator`）・
`src/presentation/windows/window_state/overlay_controller.rs`（走査の起動と取り込み）。

### 1.10 migemo（migemo）

`Shift+[A-Z]`（起動修飾は `[incremental_search]` で変えられる）で始まる[インクリメンタルサーチ](incremental_search.md)を、ローマ字入力のまま
日本語ファイル名へ当てられるようにする（#864）。`kessan` と打つと「決算資料.xlsx」へ飛ぶ。

**辞書は同梱していない。** C/Migemo の標準辞書は SKK 辞書から生成された GPL であり、
配布物に含められないため、利用者が置いたファイルを `dict_path` で指したときだけ有効になる。
辞書の入手先と選び方は [migemo 辞書の入手](../../development/migemo_dictionary.md)。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `enabled` | `Option<bool>` | migemo を使うか。未設定は**有効**。辞書のパスを消さずに一時的に切るためのもので、無効なら辞書を読み込まない |
| `dict_path` | `Option<String>` | 辞書ファイルのパス。未設定・空欄は「辞書なし」 |

```toml
[migemo]
enabled = true
dict_path = 'C:\tools\migemo\migemo-dict'
```

- パスは**リテラル文字列（`'…'`）で書く**。`"…"` だと `\t` 等がエスケープとして解釈され、
  TOML として壊れて設定全体が既定へ戻る。
- **辞書が無い間は従来どおり**の ASCII 一致（既定は前方一致。`[incremental_search] match_mode`
  で部分一致にでき、候補一致にも同じ方式が効く）で動く。辞書があるときも ASCII 一致は
  生きており、migemo の候補一致が**加わる**だけなので、これまで当たっていた名前が
  当たらなくなることはない。
- 辞書の読み込みは**背景スレッド**で行う。実測で 2.6MB / 89,177 エントリに 180ms（debug
  ビルド）かかり、ネットワークドライブ上ならさらに伸びる。UI スレッドで待つと最初のキー
  入力が固まる（#1198 と同型）。読み終わるまでは ASCII 一致（設定の方式）で動く。
- 同じ辞書を指したまま設定ダイアログで OK しても読み直さない。ただし**前回失敗していれば
  読み直す**（辞書を置き直した利用者が、パスを変えずに再試行できる必要がある）。
- 候補が多すぎる入力（子音 1 文字は読みが行全体へ広がり、実辞書で 14,000 件を超える）では
  候補集合を作らず ASCII 一致（設定の方式）だけに落ちる。絞り込めていない候補で飛ぶと、利用者から見て
  無関係な項目へカーソルが動くため。上限は `MAX_CANDIDATES`（5,000）。
- 読み込み結果（読みの件数・失敗の理由）は設定ダイアログの「検索 > インクリメンタルサーチ」に出る。
  パスを間違えても検索は黙って従来動作へ落ちるので、表示が無いと原因が分からない。

実装: `src/domain/romaji.rs`（ローマ字 → 読み）・`src/application/migemo/`（辞書と候補展開）・
`src/application/incremental_matcher.rs`（該当判定の単一ソース）・
`src/infrastructure/migemo_dict_loader.rs`（ファイル読み込みとエンコーディング）・
`src/presentation/windows/window_state/migemo_state.rs`（背景読み込みと状態）。

### 1.11 ペインの見せ方（panes）

2 ペイン運用でどちらが操作対象かを分かりやすくするため、**非アクティブ側のペインの中身を
一律に減光する**（#1429）。セクションごと無い設定ファイルは既定（減光しない）として扱う。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `dim_inactive` | `Option<bool>` | 非アクティブペインの中身を減光するか。未設定は**無効**（オプトイン） |
| `inactive_opacity` | `Option<i64>` | 減光後の不透明度（%）。未設定は `80`。`50`〜`100` へクランプする（`100` は減光なしと同義）。`dim_inactive` が偽なら参照しない |

```toml
[panes]
dim_inactive = true
inactive_opacity = 80
```

- **既定はオフ。** 減光は「見えにくくする」方向の装飾なので、現行の見た目を変えずに済む
  オプトインにしてある。設定ダイアログの「表示 › 一覧」に ON/OFF のチェックボックスがあり、
  不透明度の微調整は `config.toml` を直接編集する（`file_colors` の色上書きと同じ扱い）。
- **ハイコントラスト表示中は、この設定に関わらず減光しない**（#905 / #865 / #479 と同じ判断）。
  「見える／見えない」の 2 値で組まれた配色に半透明を重ねても、区別の手掛かりは増えず
  コントラストだけが落ちる（[テーマ 2.5.1](../ui/theme.md)）。
- **単一ペインでは何も起きない。** 減光の対象は「アクティブでないペイン」なので、ペインが
  1 つのときは常に対象が無い。
- `inactive_opacity` を `i64`（TOML の整数そのもの）で受けるのは、`-5` や `1000` を書かれても
  **そのキーだけ**をクランプで吸収するため。狭い型にすると範囲外の 1 行で `AppConfig` 全体の
  デシリアライズが失敗し、設定がまるごと既定へ戻る（`last_compress_format` と同じ理由）。
- 反映は色分け（#865）と同じくテーマ再適用（`LayoutController::apply_theme_all`）に相乗りする。
  設定変更・テーマ変更・ハイコントラスト切替がすべてこの 1 か所を通るため、片方だけ古い状態が
  残る事故が起きない。

実装: `src/domain/config.rs`（`PaneConfig` と `AppConfig::inactive_pane_dim_alpha`）・
`src/presentation/windows/window_state/pane_manager.rs`（どのペインへいくつ配るか）・
`src/presentation/paint.rs`（半透明合成）・
`src/presentation/itemviews/item_list_view/renderer.rs` と
`src/presentation/components/home_view/renderer.rs`（ベールを乗せる位置）。

### 1.12 並べ替え（sort）

名前の比較規則（#1357）。フォルダー個別（`folder_views`）ではなく**アプリ全体**の設定です。
名前の比較は一覧・ツリー・列挙ワーカーの整列で共通の前提になっており、フォルダーごとに
変えると「どの規則で整列済みか」が経路ごとに割れるためです。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `natural` | `Option<bool>` | ファイル名中の連番を数値として比較するか（自然順）。未設定は**有効**（Explorer 準拠） |

```toml
[sort]
natural = true
```

- 有効なら `img1 / img2 / img10`、無効なら素の辞書順で `img1 / img10 / img2`。
  規則の詳細（先行ゼロの扱い・Explorer と一致しない範囲）は
  [listview.md の「自然順ソート」](../ui/listview.md#natural-order-sort-1357)。
- 設定ダイアログの「表示 › 一覧」から切り替えます。OK した時点で、開いている全ペイン・
  全タブの一覧とツリーが**即座に**並べ替え直されます（再起動も再列挙も不要）。
- 無効にすると名前の照合キーを作らなくなるため、大量件数でのソートのコストも #1357 以前へ
  戻ります。速度と引き換えに切りたい場合の逃げ道です。

実装: `src/application/name_sort.rs`（規則と実行時フラグ）・
`src/application/item_model.rs`（一覧の照合キーと `sort_in_display_order`）・
`src/application/tree_item_model.rs`（ツリーの比較）。

### 1.13 即時フィルターと常時非表示（filter）

[即時フィルター](commands.md#即時フィルター)（`/`）中の「上へ」の扱い（#1442）と、全フォルダー
共通の常時非表示パターン（#1457）。セクションごと無い設定ファイルは両方とも既定
（従来どおり 1 回で親フォルダーへ移動・常時非表示パターン無し）として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `clear_on_go_up` | `Option<bool>` | 即時フィルターが掛かっているあいだの「上へ」を、まずフィルター解除に充てるか。未設定は**無効**（オプトイン）。保持フィルター（#1347）の保持語だけが掛かっているときは対象外（1 回で移動する） |
| `hide_patterns` | `Option<Vec<String>>` | 全フォルダー共通の常時非表示パターン（#1457）。1 要素 1 パターン。`None`/空は無効 |
| `held_scopes_operations` | `Option<bool>` | 保持フィルター（#1347）の照合語を、フォルダーを選んだコピー/移動とフォルダーサイズ（#39）の配下計算にも効かせるか（#2229）。未設定は**無効**（オプトイン） |

```toml
[filter]
clear_on_go_up = true
hide_patterns = ['desktop.ini', 'Thumbs.db', '*.tmp']
held_scopes_operations = true
```

- **既定はオフ。** 「上へ」を押した回数と移動した階層が 1 対 1 でなくなる方向の変更なので、
  現行の操作感を変えずに済むオプトインにしてあります（減光 `panes` と同じ判断）。設定
  ダイアログの「移動 › カーソル」に ON/OFF のチェックボックスがあります。
- 対象は[「上へ」](commands.md#親ディレクトリへ移動)として呼ばれる経路（`BackSpace`・コマンド
  バーの「↑」）です。`..` 行を Enter / ダブルクリックで開く操作と、ドラッグ滞留のスプリング
  遷移は**フィルター中でもそのまま移動**します。前者は対象の行を目で見て選んでいるので 2 段階に
  する意味が無く、後者はフィルター中に `..` へスプリングできないとドラッグを中止せずに戻る手段が
  消えるためです。
- **コマンドパレットから実行する「上へ」も 1 回で移動します。** パレット（`:`）は開いた時点で
  即時フィルターを解除する（`OmnibarController::activate_command` の既存の後始末）ので、コマンドを
  選ぶ時点で隠れている行が無く、下の「行が隠れているか」で判定する規則がそのまま働きます。
- **判定は「フィルターモードか」ではなく「行が隠れているか」**です。`/` を押しただけ（照合語が
  空）の状態は絞り込みが掛かっていないので、解除を挟まずそのまま移動します。ここをモードで
  判定すると、画面が何も変わらないまま「上へ」が 1 回飲まれます。
- **`hide_patterns` は全体一致**（`NameMatcher::from_masks`。要素ごとに 1 マスクで、要素の中の `;` は文字そのもの）で、大小文字は無視します。**`m/…/` の正規表現（#1444）は読みません**——各行は名前そのものとして書かれる器で、`m/` で始まる名前を隠せなくなる方が困るためです。
  効くのは一覧とツリーの両経路（`VisibilityFilter::admits`）で、解決点は
  `DirectoryListingController::resolve_visibility` の 1 本です。項目が一覧へ入る入口は
  列挙（`StreamingSink`・起動時の同期列挙 `apply_initial_listing`）と監視イベントの差分
  （`list_diff_for_event` / `apply_tree_fs_events_for_dir`）の両方で、**どちらも同じ判定を
  通ります**——列挙だけで落とすと、`Thumbs.db` が作られた瞬間に監視経由で現れて次の再列挙まで
  居座ります。フィルターに掛かっていた名前からの改名（`a.tmp` → `a.txt`）は旧名が一覧に無いので、
  ビューが `Rename` を挿入として扱います。
- FS を選びません。`search://` の結果・書庫の中・クラウドでも同じパターンが効きます
  （DOpus の global filters と同じ）。検索で `*.tmp` を探しても出ないのはこのためです。
  検索とサブフォルダーを含めて表示（平坦化）は、パターンに当たるフォルダー（と、隠しファイルを
  表示しないときの隠し属性のフォルダー）の**配下へも降りません**（#2338。規則は列挙のたびに
  `ListingSink::visibility` で検索 FS へ渡ります）。
- 変更は設定ダイアログの OK で反映します。パターン列が変わったときだけ全ペインの再列挙と
  各ペインの現在フォルダーのツリーノードの取り直しまで込みで反映になります（`GlobalHideState::apply_config`）。他の展開中ノードは次に畳んで開いたときに新しいフィルターを通ります（可視ノード全部を取り直すとツリーが最上位まで畳まれる）。
- **一時解除はセッション限りで保存しません**（`GlobalHideState::suspended`）。トグルする
  コマンドは [commands.md](commands.md) を参照してください。
- **`held_scopes_operations` は既定オフ。** 保持フィルターの照合語を、フォルダーを選んだ
  コピー/移動とフォルダーサイズの配下計算にも効かせるオプトインです（#2229）。オンにすると、
  保持フィルターが張られたままの転送で、フォルダーの配下から照合語に一致しないファイルを
  黙って除外します——気付かないうちに一部だけ運ばれるとデータ欠落と誤認されうるため、
  既定では効きません。保持語のメタデータ条件（`width:` 等）もジョブが 1 件ずつ読んで評価します（#2577）。詳細は [features.md の「検索・絞り込み」](../features.md#3-検索絞り込み)
  を参照。トグルは `toggle-held-filter-scope`（[commands.md](commands.md)）。

実装: `src/presentation/windows/window_state/navigation_controller.rs`（`navigate_go_up` の
ガードと、ガードを通さない `navigate_go_up_ignoring_filter`）・
`src/presentation/windows/window_state/omnibar_controller.rs`（`clear_filter_if_filtering`）・
`src/domain/visibility_filter.rs`（`VisibilityFilter::admits`）・
`src/application/visibility_filter.rs`（解決材料 `VisibilitySource`）・
`src/presentation/windows/window_state/global_hide_state.rs`（`GlobalHideState`）。

### 1.14 自動更新（watch）

[ディレクトリ監視](../../architecture/directory_watcher.md)の効き方（#1375）。セクションごと
無い設定ファイルは既定（デバウンス 150ms・項目数の閾値なし・除外なし）＝**現行挙動**として
扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `debounce_ms` | `Option<u32>` | 変更検知後に追加の変更をまとめる窓（ミリ秒）。未設定は 150。読み出し時に 10〜10000 へクランプ |
| `max_items` | `Option<usize>` | 表示中フォルダーの項目数がこの数**以上**なら自動更新しない。未設定と `0` は無制限 |
| `excludes` | `Option<Vec<String>>` | 監視しないパスのワイルドカードパターン。未設定は空 |
| `on_folder_gone` | `Option<String>` | 表示中のフォルダーが消えたときの動作（`"ancestor"` = 最寄りの既存の祖先へ移動 / `"close-tab"` = そのタブを閉じる）。未設定・未知の値はいずれも `"ancestor"` 扱い |

```toml
[watch]
debounce_ms = 300
max_items = 200000
excludes = ['\\unstable-server\share', 'Z:\*']
on_folder_gone = "close-tab"
```

- **一時停止はここにありません。** セッション限りの状態として持ち、保存しません（表示メニューの
  「自動更新を一時停止」で切り替えます）。保存すると、止めたまま再起動した利用者に一覧が黙って
  古いまま出続けます。停止中はステータスバーに「自動更新 停止中」が出ます。
- **`debounce_ms` は上下にクランプします。** `0` を素通しすると変更 1 件ごとに通知が飛び、一括
  コピー中に per-item stat と差分適用がイベントの数だけ走ります——デバウンスを設定できるように
  したことで、まさに避けたかったイベント嵐を設定から作れてしまいます。上限で止めるのは、
  長すぎる窓が「自動更新が壊れている」と区別できないためです。設定ダイアログで入力した値も
  **同じ定数でクランプしてから保存**するので、保存値と実際に効く値は一致します。
- **`max_items` が効くのは一覧だけです。** ツリーのノード監視は対象外——ノードはそのフォルダーの
  項目数を知らず（子として読んだサブフォルダーの数は別物）、数え直すには閾値が避けようとしている
  ディレクトリ走査が要るためです。判定は列挙が確定した件数で行い、ストリーミング中は
  「分からない」として監視を張ります（途中までの件数で判定すると、大きいフォルダーほど
  「まだ少ない」と見えて閾値を素通りします）。
- **`excludes` のパターンはフォルダーを指し、そのフォルダー自身と配下すべてを外します。**
  `*` / `?` / `[...]` が使え、読み方は[一括リネーム](commands.md#一括リネーム)や即時フィルターの
  マスクと共通です。大文字小文字は区別せず、末尾の `\` の有無も問いません。UNC はサーバー名だけ
  では祖先を遡り切れない（`\\server\share` が根）ため、サーバー単位で外すときは `\\server\*` と
  書きます。
- 設定を変えると**監視を張り直します**（`on_settings_changed`）。デバウンス窓は監視スレッドの
  生成時に渡し切りで、除外・閾値も装着時にしか見ないため、張り直さないと次のナビゲーションまで
  古い方針のまま効き続けます。`on_folder_gone` だけは張り直しに関係しません（チューニングでは
  なく動作の選択で、畳むたびに読み直します）。
- **`on_folder_gone` が変えるのは「どう畳むか」だけで、「いつ畳むか」は変わりません（#1991）。**
  表示中のフォルダーが消えたら祖先へ移る、という #552 からの動きはそのまま既定で、`"close-tab"`
  はその行き先をタブのクローズに差し替えます。判定（確かに消えていると分かったときだけ・一時停止中は
  動かない・列挙中は見送る）は共有したままなので、NAS の切断や認証切れ（`PathPresence::Unknown` ＝
  在る側）でタブが閉じることはありません。
- **リムーバブルの取り外しやマップ解除ではタブは閉じません（#661）。** 閉じるのは**フォールバック先の
  祖先が求まったときだけ**です。ドライブごと消えると表示中フォルダーもその祖先も一緒に `Missing` に
  なって行き先が求まらず、従来どおり「何もしない」に落ちます。閉じるための条件を別に設けていないので、
  「一時的な不在」と「恒久的な削除」の線引きが 1 か所（祖先が生き残っているか）で済んでいます。
- **最後の 1 枚は閉じません。** タブが 1 枚しかないペインでは `tab_ops::close_tabs` が閉じるのを拒む
  （[タブ](../ui/tab_control.md)の規則）ので、既定と同じく祖先へ移ります。落とし先が枚数によって
  変わる（ペインを畳む・ホームへ飛ばす）形にはしていません。
- 閉じたことは**トーストで知らせます**。祖先へ移った場合はアドレスバーとツリーに移動の痕跡が残りますが、
  タブが消えると画面に何も残らないためです。名前は `display_safe`（#1987）を通してから出します。
- **引き金は「削除」に限りません。** 判定は `PathPresence::Missing`＝「その名前のものは無い」なので、
  エクスプローラーでの**名前の変更や別ドライブへの移動**でも同じ扱いになります。設定と通知の文言を
  「削除されたら」ではなく「なくなったら」にしてあるのはこのためです。

実装: `src/application/watch_tuning.rs`（設定の解決）・
`src/presentation/windows/window_state/watch_state.rs`（一時停止と解決済みチューニングの保持）・
`src/presentation/windows/window_state/dir_watcher_controller.rs`（一覧側の装着判定と、
`apply_fallback` ＝消えたときの動作の選択）・
`src/presentation/windows/window_state/tree_controller.rs`（ツリー側の装着判定）。

### 1.15 描画効果の手動制御（theme.backdrop / theme.animations）

Mica・Acrylic とアプリ内アニメーションを手で切る口（#1421）。`[theme]` セクションに属します
（[1.2 の ThemeConfig](#themeconfig)）。**既定は `"auto"` ＝現行挙動そのまま**で、
`"off"`（大小文字は無視）だけが無効、それ以外の綴りはすべて `"auto"` として読みます。

| フィールド | `"off"` で止まるもの |
| --- | --- |
| `backdrop` | メインウィンドウの Mica（#822）とヘッダー帯のフレーム延長、ポップアップメニューの Acrylic（#853） |
| `animations` | hover のフェード（#682）、タブの読み込みスピナーの回転（#679） |

```toml
[theme]
backdrop = "off"
animations = "off"
```

- **想定は逃げ道**です。描画が乱れる環境・低スペック機・リモートデスクトップで、半透明の地や
  短いフェードを止めるための手段で、既定で切る類のものではありません。
- **`"on"` はありません。** `"auto"` は「自動判定を殺さない」意味で、ハイコントラスト・
  非対応 OS・システムの「アニメーションを表示する」による無効化は `"auto"` でもそのまま効きます。
  設定ダイアログの「テーマ」ではチェック済み＝`"auto"`、外す＝`"off"` として書きます。
- **`backdrop` は Mica とメニューの Acrylic を一緒に切ります。** 半透明を切りたい理由は
  ウィンドウの種類で変わらないため、判定を `Theme::backdrop_requested()` 1 つに集約して両方が
  そこを見ます（片方だけ残ると「Mica は切れたのにメニューは透ける」状態になります）。
- **反映は再起動不要**で、テーマ再適用（`LayoutController::apply_theme_all`）に相乗りします。
  実行中に切っても直前の `DWMSBT_MAINWINDOW` が残らないよう、無効側では `DWMSBT_NONE` を
  明示的に設定し直します。

実装: `src/domain/config.rs`（`ThemeConfig::backdrop_allowed` / `animations_allowed`）・
`src/presentation/theme.rs`（`Theme::backdrop_requested` と `apply_window_frame_attributes`）・
`src/presentation/motion.rs`（`set_app_animations` / `animations_enabled`）・
`src/presentation/components/popup_menu.rs`（`MenuPopupStyle::from_theme`）。
詳細は [テーマ仕様 2.7](../ui/theme.md)。
### 1.16 アイコン（icons）

アイコン取得の速度と品質のトレードオフ（#1374）。セクションごと無い設定ファイルは既定
（通常モード・拡張子指定なし・タイムアウト無効）＝**現行挙動**として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `mode` | `Option<String>` | 取得モード。`"normal"`（既定）/ `"network-simple"` / `"simple"`。未知の文字列は `"normal"` へ倒す |
| `simple_extensions` | `Option<Vec<String>>` | 常に簡易アイコンで済ませる拡張子。`"exe"` / `".exe"` / `"EXE"` は同じ意味。未設定は空 |
| `timeout_ms` | `Option<u32>` | 1 件の取得がこの時間を超えたら、以後そのボリュームを簡易へ落とす。未設定と `0` は無効。読み出し時に 50〜60000 へクランプ |

```toml
[icons]
mode = "network-simple"
simple_extensions = ["exe", "dll"]
timeout_ms = 800
```

- **「簡易」とは `SHGFI_USEFILEATTRIBUTES` で引いたアイコンです。** 名前の拡張子とファイル属性
  だけから決まるのでファイルシステムへ触りません。クラウドの URL・WSL の共有ルート・書庫内の
  項目（`is_virtual`）が元から使っている経路と同じもので、この設定が足したのは**取得手段ではなく
  判定**です。
- **代償は 2 つあります。** シェルのオーバーレイ（ショートカットの矢印など）が付かず、実行ファイルは
  埋め込みアイコンではなく共通の EXE アイコンになります。速度と引き換えの設定なので、既定は
  オフのままにしてあります。
- **ネットワーク判定に I/O は伴いません。** UNC（`\\server\share`）は文字列の形で、ドライブレターは
  `GetDriveTypeW` で判定します。この判定は UI スレッド（ツリーのルート構築・ドライブ着脱・
  ピン追加）からも通るため、ここで実 I/O を撃つと「ネットワークを避ける設定」自体がネットワーク
  待ちを作ります。`GetDriveTypeW` はマウント情報を引くだけで、この開発機の NAS 実測で 0.02ms
  でした（同じパスに対する `SHGetFileInfoW` はコールドで 2,984ms）。WSL の `\\wsl.localhost` も
  ネットワーク側に含めます（9P も別プロセス越しで、シェルに触らせるとマウントが起きる。#658）。
- **`simple_extensions` はフォルダーには効きません。** 「その種別のファイルの中身をシェルに読ませ
  ない」ための設定なので、`backup.old` のような名前のフォルダーを巻き込みません。モードが
  `"normal"` のままでも効きます。
- **`timeout_ms` が記録する単位はフォルダーではなくボリューム**（ドライブレター、または
  `\\server\share`）です。遅さの原因は共有そのもので、フォルダー単位で覚えると同じ死んだ共有の
  隣のフォルダーを開くたびに閾値ぶんを払い直します。ボリュームを名指しできないパス（相対パス・
  シェルパーシング名）は記録も参照もしません。
- **閾値を超えた取得自体は最後まで待ちます。** `SHGetFileInfoW` は途中で諦められないので、効くのは
  「次の 1 件から」です。この記録はセッション限りで、設定を変えると白紙に戻ります。
- 設定を変えると**ツリーのルートと全ペインのアイコンを引き直します**（`on_settings_changed`）。
  解決済みのアイコンは引き直さない限り古い方針のまま残るためです。ツリーのルート（ドライブ・
  ピン留め）は UI スレッドで同期取得したアイコンを持ち、可視ノードのロール解決では引き直され
  ないので、ここだけはルート再構築を通します。

実装: `src/application/icon_tuning.rs`（設定の解決と判定）・
`src/infrastructure/network_path.rs`（ネットワーク判定の Win32 実装）・
`src/infrastructure/system_icon.rs`（唯一の取得口 `resolve_icon`）。
**実パスをシェルへ渡す `get_file_icon` は `system_icon` モジュールの外から呼べません。**
取得経路を 1 つ足すたびに「簡易モードが効かない経路」が静かに増えるのを、可視性で止めています。

### 1.17 移動の既定動作（navigation）

マウス・カーソルによる移動の既定動作（#1506 / #1350 / #1405 / #1482）。セクションごと無い設定ファイルは既定
（余白のダブルクリックでは何も起きない・端ループしない・←/→ は親へ行かない・ルートの Backspace は
ドライブ一覧を開かない・ドライブごとの最終訪問ディレクトリとカーソル位置の記憶は使う）として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `blank_double_click_go_up` | `Option<bool>` | 一覧の余白（行のない領域）のダブルクリックで親フォルダーへ移動するか。未設定は**無効**（オプトイン） |
| `wrap_cursor` | `Option<bool>` | 一覧の端で `↑` / `↓` を押したとき反対の端へ回り込むか（#1482）。未設定は**無効**（端で止まる） |
| `side_arrow_go_up` | `Option<bool>` | グループ表示していない詳細表示で、**左ペインの `←` / 右ペインの `→`** を親フォルダーへの移動に使うか（#1482）。未設定は**無効** |
| `root_backspace_drives` | `Option<bool>` | 親の無い場所（ルート）で一覧の `Backspace` を押したとき `drives://`（ドライブ一覧）へ移動するか（#1482）。未設定は**無効**（その場所を読み直すだけ） |
| `double_click` | `Option<BTreeMap<String, String>>` | 一覧の**行の上**のダブルクリック時、押されている修飾キー（Ctrl/Shift/Altの組）→ コマンド名の実効表（#1737）。未設定・割り当ての無い組は**無効**（従来どおり `ILVN_ITEM_ACTIVATED` で開く） |
| `remember_drive_dirs` | `Option<bool>` | ドライブごとの最終訪問ディレクトリ（#1350、`[history] drive_last_dirs`）を**使う**か。未設定は**有効** |
| `remember_cursor_positions` | `Option<bool>` | フォルダーごとのカーソル位置の記憶（#1405、`[history] cursor_positions`）を**使う**か。未設定は**有効**。設定ダイアログには無い（「タブ」パネルに行の余白が無い） |

```toml
[navigation]
blank_double_click_go_up = true
wrap_cursor = true
side_arrow_go_up = true
root_backspace_drives = true
remember_drive_dirs = true
remember_cursor_positions = true

[navigation.double_click]
"Alt" = "properties"
"Ctrl" = "open-in-new-tab"
```

- **`blank_double_click_go_up` の既定はオフ。** 余白は選択解除のために押す場所でもあり、素早く 2 回押しただけで場所が変わる
  のは現行の操作感を変える方向なので、減光 `panes`・即時フィルター `filter` と同じオプトインに
  してあります。設定ダイアログの「移動 › カーソル」に ON/OFF のチェックボックスがあります（#1482 で「表示」から移設）。
- **「余白」の定義はヒットテスト（`Layouter::hit_test`）に委ねます。** 詳細表示なら列合計幅より
  右の余りと行の無い下側、グリッド表示ならセルの外——いずれも「押しても行が選ばれない場所」で、
  クリックで選択が解除される範囲と自動的に一致します。**列ヘッダー帯とグループ見出し帯は
  対象外**です。前者はソート非対応の列（場所列 #653・状態列 #1105）と最終列より右がヒットテスト
  でも `None` になるため明示的に除き、後者は折りたたみ／展開が先に捌きます（[listview.md の
  グループ表示](../ui/listview.md)）。ツリービューには効きません。
- 呼ぶのは[「上へ」](commands.md#親ディレクトリへ移動)と同じ `navigate_go_up` です。`..` 行の
  Enter / ダブルクリックが使う `navigate_go_up_ignoring_filter` ではないので、`filter`
  （[1.13](#113-即時フィルターと常時非表示filter)）を on にしていれば絞り込み中の 1 回目はフィルター解除に
  充てられます。余白は目で見て選んだ対象ではないため、「必ず移動」側には置きません。
- 設定は**ダブルクリックのたびに読みます**（`ConfigStore::load`）。打鍵のたびに走る `BackSpace`
  と違い TOML の解析を挟んでも体感に出ない頻度なので、`UIComponents` のキャッシュ（1.13）を
  持たず、設定ダイアログで変えた直後の 1 回目から効きます（`window.new_tab_find_existing` と
  同じ規約）。

- **`double_click`（#1737）は行の上だけに効き、余白・列ヘッダー帯・フォルダーツリーには効きません。**
  修飾キーが 1 つも押されていないダブルクリックは表を引かず、従来どおり `ILVN_ITEM_ACTIVATED` を
  送ります。修飾キーが押されていても表に割り当てが無ければ同様に活性化へフォールバックします。
  完全一致（Ctrl/Shift/Alt 3 つとも一致）でのみ引くので、`"Ctrl"` の割り当ては `Ctrl+Shift` には
  効きません。コマンドの対象は**必ずダブルクリックした行を含む**——その行がクリック前に
  チェック済みならチェック集合、チェックの外ならチェックを外してその行 1 件です（キー操作の
  「チェックがあればチェックが対象」にすると、フォーカスで対象を取るコマンドと、チェックで
  取るプロパティ・削除などとで、指した行と別の項目が操作される）。1 打目の
  `WM_LBUTTONDOWN` で Ctrl は選択トグル・Shift は範囲選択が**チェックまで**書き換えている（#600）
  ため、割り当てがある修飾の組では 1 打目の直前に選択状態を控え（`pre_modifier_click`）、2 打目で
  そこへ戻してから当該行を単独ハイライトします（`ItemListController::on_modifier_dblclick_command`）。
  同じ修飾の組を別表記で重ねた場合は表記の辞書順で後ろが残り、警告を出します。ツリー専用
  コマンドは `binding::double_click_command` の解決時点で除外済みです。

#### カーソル移動の 3 トグル（#1482）

2 画面キーボードファイラー（あふw）流の作法を、3 つの独立したオプトインにしてあります。いずれも
**既定オフ**・設定ダイアログの「移動 › カーソル」で切り替えられ、**フォルダーツリーには効きません**
（ツリーは `↑` / `↓` がそのままフォルダー移動になり、`←` は既に「折りたたみ / 親へ」を持つため）。
ビュー（`ItemListView`）は config を持たないので、判断はビューの外で行います——端ループは
プロセス全体のフラグ（`item_list_view::set_cursor_wrap`。起動時と `SettingsChanged` で反映）、
残り 2 つは `UIComponents` のキャッシュ（`filter_clear_on_go_up` と同型。打鍵のたびに TOML を
読まない）です。どれも再起動なしで、設定ダイアログの OK 直後から効きます。

- **`wrap_cursor`**: 先頭の項目で `↑` を押すと末尾へ、末尾で `↓` を押すと先頭へ移ります。
  **回るのは修飾なしの `↑` / `↓` だけ**で、`Shift`（範囲選択を反対端へ飛ばさない）・
  `PageUp` / `PageDown`・`Ctrl+Home` / `Ctrl+End` は従来どおり端で止まります。グリッド
  （アイコン表示）では「先頭の項目 / 末尾の項目」が端で、先頭行の途中から `↑` を押すと従来どおり
  まず先頭の項目へ移り、もう一度押すと末尾へ回ります。**グループ表示中のグリッドは見出しも
  停留点**なので、行き先が無くなったところ（最初の見出しで `↑`・最後の停留点で `↓`）で回ります。
  着地点は常に項目で、見出しには着地しません（`Ctrl+Home` / `Ctrl+End` の着地点と同じ）。
  実装は `input::wrap_target`（詳細・グリッド）・`grid_group_nav` の行き先無し・
  `group_focus::wrap_keep`（見出し上の `↑` / `↓`）。
- **`side_arrow_go_up`**: **左ペインで `←`、右ペインで `→`**（＝外側を指す矢印）が「上へ」になります。
  内側を指す矢印は何もしません。**親の無い場所では何もしません**——「上へ」はそこで「その場所の
  読み直し」に落ちるので、矢印の押しっぱなしで SMB 共有やクラウドのルートを打鍵の数だけ再列挙
  しないよう、その手前で止めます（`root_backspace_drives` を on にしていても `drives://` へは
  行きません。そちらは `Backspace` だけの規則です）。1 画面表示ではペインが左（index 0）だけなので `←` が効きます。
  効くのは**詳細表示でグループ表示していないとき**だけです——グリッドでは `←` / `→` が水平移動、
  グループ表示中は折りたたみ / 展開（[listview.md のキーボードと支援技術](../ui/listview.md)）に
  使われているためです。修飾キー付き（`Shift` / `Ctrl`）は対象外で、インクリメンタルサーチ中も
  何もしません。呼ぶのは `Backspace` と同じ `navigate_go_up` なので `filter` の 2 段階も効きます。
  `[keybindings]` に `Left` / `Right` を割り当てた場合は**利用者の割当が優先**します（完全一致の
  割当は一覧へ届く前に横取りされる）。ビューは押された事実を `ILVN_LEFT_ARROW` /
  `ILVN_RIGHT_ARROW` で送るだけで、ペインの左右と設定の判定は `listview_notify_handler`
  （`side_arrow_goes_up`）が行います。キーバインドでは「左右のペインで別のキーを親へ」という
  条件分けが書けないので、設定として持っています。
- **`root_backspace_drives`**: 親の無い場所で一覧の `Backspace` を押すと `drives://` へ移動します。
  「親の無い場所」は「上へ」が行き先を持たない場所そのもの（`VirtualPathOps::parent` が `None`）で、
  UNC 共有のルート（`\\server\share`）・クラウドや SFTP / FTP / WebDAV / S3 のルート・
  `cloud://` などのセクションが当たります。**ドライブのルート（`C:\`）は設定に関わらず従来から
  `drives://` へ上がる**ので変わりません。`drives://` 自身と、検索結果・タグなどの合成ビューは
  対象外です（`navigation_controller::backspace_opens_drive_list`）。即時フィルターの 1 段目（1.13）が
  先に判定されます。効くのは一覧の `Backspace` だけで、ツールバーの「上へ」・`go-up` コマンド・
  ツリーの `Backspace` は変わりません。

実装: `src/presentation/itemviews/item_list_view/input.rs`（`dblclick_action`＝行の上と余白の
振り分け、修飾キーと実効表からコマンド実行を分ける）・
`src/presentation/keyboard/binding.rs`（`double_click_command`＝実効表の解決）・
`src/presentation/windows/listview_notify_handler.rs`（`handle_blank_dblclick`＝設定の
判定と「上へ」の呼び出し）。

`remember_drive_dirs`（#1350）はドライブごとの最終訪問ディレクトリの記憶を使うかで、
記憶そのもの（`[history] drive_last_dirs`）とは分けてあります。ドライブ文字で始まるパス
（割り当てたネットワークドライブ・`subst` を含む。UNC は対象外）への列挙が成功するたびに、
ドライブ文字ごとの最終ディレクトリを更新します。隠れたタブへ届いた完了も記録し、設定がオフでも
記録は続けます。**同一パスの再列挙（`Replace`）では記録しません**——更新・監視由来の再列挙に
加え、タブの切り替えもこれに当たるので、**切り替えて眺めただけのタブは「最後に訪れた」に
数えません**（記録は移動で辿り着いた場所だけ）。

- **`remember_drive_dirs` の既定はオン。**
- **使う入口**はドライブバーでのドライブ選択・`Ctrl+←`/`Ctrl+→` によるドライブの巡回・
  ホームのドライブカードとピン留め（`pinned://`）のドライブのルート・ドライブ一覧
  （`drives://`）の行の活性化です。いずれも `NavigationController::navigate_to_drive` に
  集まります。**今いるドライブと同じドライブを選んだときはルートへ**移動します（#972 の従来動作）。
  「今いるドライブ」はドライブバーのハイライトと同じく表示パス（`address_bar_path`）から
  導くので、書庫の中（`D:\x.zip\inner`）も D: に数えます（記憶キーは書庫の中を対象外にしている
  ので、同一ドライブの判定には使いません）。
- **使わない入口**（常にルートへ入る）は `\`（ルートへ移動）・ツリーのドライブノード
  （矢印キーでドライブ節を上下するたびに記憶先へ移り、ツリーのカーソルが記憶先へ引き剥がされる
  ため）・パンくず・アドレス入力・ドラッグ中のスプリング遷移（#902。ドロップ先を探す操作で、行が
  指す場所と別のフォルダーが開くと取り違える）です。
- 記憶先の列挙が **`PathNotFound`（確かに無い）で失敗したら**記憶を消してルートへ退避し、
  エラーは出しません。切断・通信断など「確かに無い」と言えない失敗では退避せず記憶も残し、
  通常のエラー通知に任せます（到達できないネットワークドライブで、ルートの列挙でもう一度
  タイムアウトを待たせないため）。`PermissionDenied` は退避せず通常のエラー通知にしたうえで
  **記憶だけ消します**——恒久的に入れなくなった記憶先を残すと、別ドライブから入るたびに同じ
  失敗を繰り返し、抜け出す手段が無いため。失敗が隠れたタブへ届いた場合と、列挙中にタブが
  ロック（#1395）された場合は、記憶を消すだけで退避しません（退避はアクティブタブにしか効かず、
  ロックされたタブは記憶先へまだコミットしておらず元の場所に居るので、ロックを越えて動かす
  理由が無い）。
- 記録から除くのは同一パスの再列挙（`Replace`）に加え、背景タブを**初めて**表示したときの遅延
  初回（`Tab::deferred_settle` の `Settle`。タブの復元・タブセット #1396・背景で開いたタブ）です。
  どちらもタブを切り替えて眺めただけなので、記憶を上書きしません。
- 退避の印（`Tab::pending_drive_fallback`）はジョブ ID で照合し、`navigate_to_drive` がその
  呼び出しで立てたジョブにだけ付けます。印には入場で使った記録の値も載せ、失敗時の消去は
  **記録がまだその値のときだけ**行います（`HistoryManager::forget_drive_dir_if`。比較と消去は
  同じロック内）。列挙の最中に別のタブが同じドライブの別の場所へ移って記録を更新していれば、
  それは新しい有効な記録なので残します。
- 設定ダイアログの「移動 › カーソル」に ON/OFF のチェックボックスがあります（`panel_navigation.rs`）。

`remember_cursor_positions`（#1405）はフォルダーごとのカーソル位置の記憶を使うかで、これも記憶
そのもの（`[history] cursor_positions`）とは分けてあり、設定がオフでも記録は続けます。

- **記録する時点**: そのフォルダーを離れるとき（`request_navigation` で種別が `Replace` 以外、
  ジョブ投入の前に離れる前の表示から採る）・タブ / ペインを閉じるとき（デュアルペイン解除を含む）・
  `save_config` のとき（全タブ）。**ストリーミング表示の途中（`Tab::streaming_listing`）は記録
  しません**——途中の一覧は `set_model` でカーソルが先頭へ潰れており、`..` で記憶を上書きするため。
  一度も列挙していないタブ（未表示の背景タブ）も記録しません。**タブの切り替えだけでは記録
  しません**——切り替えた先で同じフォルダーを開いても、当たるのは元のタブの今の位置ではなく
  最後に記録した位置です。
- **戻す時点**: 列挙完了（`handle_list_dir_complete`）で種別が `Replace` 以外、`target_name` も
  越境の着地（#1408）も無いとき。**空の `target_name`（`Some("")`＝「先頭を選ぶ」）は名指しなしとして
  記憶を引きます**——一覧でフォルダーを開く（Enter / ダブルクリック）・`\`・クラウドの項目を開く経路が
  これを渡すので、数えると最もよく使う入り方で記憶が効かない。名前を名指しした `target_name`
  （「上へ」の元フォルダー名など）は記憶より優先です。`Settle`（新規タブ・起動時に復元した背景タブの初回表示）も含み、
  隠れたタブへ届いた完了にも当てます。起動時の同期列挙（`apply_initial_listing`）でも引きます。
  戻し方は再列挙の復帰（#1049 / #1407）と同じ `SelectionStrategy::Restore`（名前 → 位置へ
  クランプ）で、スクロール位置も戻します（px のまま持ち越すので、DPI の違う画面で開き直すと見える範囲は
  おおよそ。カーソル行は `ensure_visible` で必ず画面内に入る）。`pending_selection` がある列挙ではそちらが優先です。
  **`Replace` でも記憶を当てる例外が 2 つあります**: ロック中タブ（#1395）から逃がした戻る / 進む /
  ジャンプと、表示状態の無いタブの複製（`navigate_seeded`。seed の選択が空なら記憶で埋める）、および
  起動時の初回列挙に失敗したペインの開き直し（`retry_failed_initial_listings`。空のヒントを記憶で
  置き換える）。
- **対象外**: 合成ビュー（`search://` / `tag://`、名前が重複しうる）と `home://`。
- **次回起動へ書き出すキー**は、起動時にタブとして復元される場所（ローカルの `Physical`・UNC 以外）
  のタブだけです（`compute_cursor_memory_keys`）。書庫の中のタブは保存時に親フォルダーへ置き換わる
  （`Pane::tab_path_string`）が、そのフォルダーの記憶も**持ち越しません**——再起動後は先頭から始まります。

実装: `src/presentation/windows/window_state/navigation_controller.rs`（`cursor_memory_key` /
`remember_tab_cursor` / `remembered_selection`）・`directory_listing_controller.rs`
（`apply_items_to_pane_with_memory`）・`src/application/history_manager.rs`（LRU）。

### 1.18 コピー / 移動の振る舞い（file_operations）

コピー / 移動でアクセス権（NTFS の DACL）をどう扱うか（#1583）・フォルダーの更新日時を
保持するか（#1486）・同名衝突で確認を出さずに流すか（無人モード #1448）・更新日時の比較で
どこまでを「同時刻」とみなすか（#1485）。セクションごと無い設定ファイルは**ほとんどが既定＝
現行挙動**です（唯一の例外は `timestamp_tolerance_secs`。理由はその節に書いてあります）。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `copy_acl` | `Option<String>` | コピー / 複製先のアクセス権。`"inherit"`（既定）＝宛先フォルダーからの継承だけ / `"preserve"`＝コピー元の明示 ACE と継承の遮断を持ち込む |
| `move_acl` | `Option<String>` | 移動先のアクセス権。`"keep"`（既定）＝運ばれてきた明示 ACE と遮断をそのまま / `"reinherit"`＝遮断を解除し明示 ACE を落として移動先の継承へ揃える |
| `preserve_dir_timestamps` | `Option<bool>` | 運んだフォルダーの**更新日時**を出所と同じ日時へ戻すか。`None`/未設定と `false` は無効（既定・現行挙動＝中身を書き込んだ時刻になる） |
| `unattended` | `Option<String>` | 同名衝突の既定動作（無人モード）。`"off"`（既定・現行挙動＝毎回確認する）/ `"overwrite"` / `"skip"` / `"keep-both"` / `"newer"`（新しい方を残す） |
| `timestamp_tolerance_secs` | `Option<u32>` | 更新日時の比較で「同時刻」とみなす許容差（秒）。`None`/未設定は **2 秒**、`0` は厳密比較。読み出し時に 0〜86400（1 日）へクランプする |
| `flatten_separator` | `Option<String>` | [階層を畳んでコピー / 移動](commands.md#階層を畳んでコピー--階層を畳んで移動)で所在を名前へ連結するときの区切り文字。`None`/未設定は `"_"`。**ファイル名に使える 1 文字**でなければならず、空・2 文字以上・`\ / : * ? " < > \|`・制御文字はすべて既定へ落ちる |
| `parallel_transfers` | `Option<bool>` | 無関係な宛先どうしの操作（コピー / 移動 / 複製 / 圧縮 / 展開）を同時に実行するか。`None`/未設定と `false` は無効（既定・現行挙動＝1 件ずつ） |
| `verify_after_copy` | `Option<bool>` | コピーの後で出所と宛先を読み直して SHA-256 で照合するか（の既定）。`None`/未設定と `false` は無効（既定・現行挙動＝照合しない） |
| `verify_after_move` | `Option<bool>` | FS をまたぐ移動・別ボリュームの移動で、出所を消す前に出所と宛先を読み直して SHA-256 で照合するか（の既定、#2621）。`None`/未設定と `false` は無効（既定・現行挙動＝照合しない） |
| `virtual_trash_days` | `Option<u32>` | 仮想ごみ箱（#1434）に退避した削除を残す日数。`None`/未設定は **7**、上限 3650 にクランプ。**`0` で仮想ごみ箱を無効**にし、ごみ箱の無い保存先の削除は従来どおり恒久削除になる |
| `virtual_trash_max_mb` | `Option<u64>` | 1 回の削除で仮想ごみ箱へ退避できる合計サイズの上限（MiB）。`None`/未設定は **1024**、1〜1048576 にクランプ。超えると何も消さずに `Shift+Delete` を案内する |
| `attention_flash_taskbar` | `Option<bool>` | ジョブ完了・入力待ちのとき、窓が前面に無ければタスクバーのボタンを点滅するか（#2669）。`None`/未設定と `false` は無効（既定・現行挙動）。詳細は[下の節](#attention_flash_taskbar2669) |
| `attention_restore_minimized` | `Option<bool>` | 同じ契機で、窓が最小化されていたら元のサイズへ戻すか（#2669）。`None`/未設定と `false` は無効（既定・現行挙動）。詳細は[下の節](#attention_restore_minimized2669) |
| `paste_name_format` | `Option<String>` | スマートペースト（#1367。クリップボードにファイルが無くテキスト / 画像だけのとき、貼り付けでファイルを作る）で付ける名前の strftime 書式。拡張子は含めない。`None`/未設定は `"clip_%Y%m%d_%H%M%S"`。不正な書式、およびファイル名に使えない結果（`:` を含む・空）は警告ログを残して既定へ落ちる。同名があれば `名前 (2).txt` から連番を送る |
| `clipboard_history_size` | `Option<u32>` | クリップボード履歴（#1433）に残す世代数。`None`/未設定は 15、`0` は記録しない。上限 100 にクランプする（解釈は `AppConfig::clipboard_history_size` が 1 か所）。記録するのは NextFiler 自身の「クリップボードへコピー/切り取り」だけで、セッション中のみ保持する（永続化しない） |

```toml
[file_operations]
copy_acl = "preserve"
move_acl = "reinherit"
preserve_dir_timestamps = true
unattended = "newer"
timestamp_tolerance_secs = 2
flatten_separator = "_"
parallel_transfers = false
verify_after_copy = false
verify_after_move = false
virtual_trash_days = 7
virtual_trash_max_mb = 1024
attention_flash_taskbar = false
attention_restore_minimized = false
paste_name_format = "clip_%Y%m%d_%H%M%S"
clipboard_history_size = 15
```

- **どちらも既定は現行挙動。** #1476 の実測が示したとおり事故は両方向にあり——コピーは継承の
  遮断が外れて私的フォルダーが公開され、移動は明示 ACE と遮断が運ばれて共有側の権限が付いて
  こない——**どちらの選択にも事故の方向がある**（継承し直せば元の明示 ACE は落ち、持ち込めば
  緩すぎる ACE が制限の厳しい場所へ付いてくる）。利用者が選んだときだけ書き換えます。
- **未知の綴りは既定へ倒します。** 設定ファイルは手で書けるので、打ち間違いが「知らないうちに
  権限を書き換える」側へ倒れてはいけません（`theme.backdrop` #1421 と同じ規約）。大文字小文字も
  区別するので、`"Preserve"` は既定になります。
- 効く範囲は[コピー](commands.md#コピー) / [移動](commands.md#移動)に書いたとおりで、**転送した
  トップレベル項目・上書きしなかった項目・出所と宛先が同一のローカルボリューム**に限ります。
  クラウド / 接続型はもちろん、**SMB 共有は NTFS を backing に持っていても対象外**です
  （判定はボリューム GUID の一致で、ネットワーク上のパスは GUID を持たない）。別ボリューム間も
  対象外で、そこは #1589 が未検証のまま残している範囲です。
- `move_acl = "reinherit"` で調整した移動は、**[取り消し](commands.md#取り消し)で権限も戻ります**。
  戻す値は転送時に記録したもので、設定を後から変えてもその移動は記録どおりに戻ります。
- 設定は**転送を投入するたびに読みます**（`ConfigStore::load`）。設定ダイアログで変えた直後の
  1 回目から効きます（`navigation` と同じ規約）。設定ダイアログの「ファイル操作 ›
  アクセス権」に 2 つのコンボボックスがあります。

#### `preserve_dir_timestamps`（#1486）

- **戻すのは更新日時だけ。** 作成日時・アクセス日時には触れません。ファイルが現に保持している
  のが更新日時だけで（実測: ローカル → ローカルのコピーではファイルの作成日時も転送時刻になり、
  ボリューム跨ぎの移動では OS が作成日時を保持する）、フォルダーをファイルと同じ扱いへ揃える
  のがこの設定の意味だからです。
- **書き戻すのは配下を全部書き終えた後。** フォルダーの更新日時は子を書き込んだ時点で進むので、
  作った直後に設定しても消えます。シェル任せの転送でも同じで、`IFileOperationProgressSink` の
  `PostCopyItem` は親 → 子 → 孫の順に届きます（親の Post は子を書く前に発火する）。
- **既定はオフ。** 既にあるフォルダーへ混ぜて運ぶと、**宛先フォルダー自身の更新日時も出所の値で
  上書き**されます。ACL と同じく、利用者が選んだときだけ書き換えます。
- **同じボリュームの移動はもともと保たれます**（OS が日時ごと付け替える。実測済み）。この設定が
  効くのはコピーと、ボリューム / FS を跨ぐ移動です。
- **クラウド / 接続先はベストエフォート。** 宛先 FS の
  `WritableFileSystem::timestamp_change_support()` が `None` 以外を返す場合だけ書き戻します
  （宣言は[§4.3 の表](../ui/dialogs/properties.md#43-filesystem-support-capability-query)）。
  書き戻しに失敗しても**転送そのものは失敗させません**
  （バイトはもう運び終わっており、日時が揃わないことを「コピーに失敗しました」と呼ぶのは事実に
  反する）。失敗は warn ログに残ります。
- **reparse point（ジャンクション / シンボリックリンク）の配下は対象外。** 出所の走査が
  #1516 と同じ規則でリンクへ降りないため、シェルがリンク先の実体を複製して作った宛先フォルダーは
  転送時刻のままになります。
- **[複製](commands.md#複製)と[フォルダー同期](commands.md#フォルダーの同期)には効きません。**
  複製は `duplicate_item` という別経路で、同期は自前の確認フローを持つ別の操作です。
- **この設定はフォルダーだけのものです。ファイルの更新日時に設定はありません**
  （#1827。ローカルのネイティブ転送は元から OS が保持し、クロス FS のストリーミング経路も
  運び終えたファイルごとに書き戻す）。この設定をオフにしたままクラウドや書庫からローカルへ
  コピーしても、ファイルの日付は失われません。フォルダー同期でも同じです。ただしフォルダーと
  同じく、**宛先が日時の変更を受け付ける場合だけ**で、同一クラウド内で完結するサーバーサイド
  転送は[コピー](commands.md#コピー)のとおり規定していません。
- 収集の経路は宛先 FS の性質で 3 つに分かれます。いずれも**書き戻すのは配下を書き終えた後**で、
  適用の規約は共通です。
    1. クロス FS のストリーミングコピーは `create_dir` の戻り値（ID ベース FS では実 id）を
       その場で控えるので追加の列挙が要りません。
    2. シェル任せのネイティブ転送は途中経過を覗けないため、**転送前に**出所ツリーを走査して
       相対セグメント列を採ります（移動では運び終えた時点で出所が消えているため）。相対
       セグメント列で子を指せない ID ベース宛先（Box / Google Drive）では走査自体を行いません。
    3. Google Drive のサーバーサイドコピーは、Drive がフォルダーのコピーを受け付けないため
       **器を作って配下をコピー**する形で階層を再現します（#1844）。器を作ったのは FS 自身なので
       実 id を持っており、`(実 id, 出所の更新日時)` を返させて書き戻します（#1854）。追加の
       往復はありません。**戻すかどうかを決めるのはこの設定**で、FS の側は事実を返すだけです。

#### `unattended`（無人モード・#1448）

同名の項目に当たったときの動作を**先に 1 つ決めておき、確認ダイアログを出さずに流します**。
選べるのは「上書き」「スキップ」「両方残す」「新しい方を残す」の 4 つで、既定の `"off"` は
毎回確認する現行挙動です。

- **効くのはコピーと移動、そして「やり直し」（Redo）まで。** [取り消し](commands.md#取り消し)の
  戻し転送には効かせません——戻し先に何かあるのは「取り消したい操作が上書きしていた」ときで、
  そこを設定の方針で黙って処理すると取り消しが 2 度目の破壊になります。[複製](commands.md#複製)・
  [フォルダー同期](commands.md#フォルダーの同期)・[展開](commands.md#展開)にも効きません
  （同期は自前の確認フローを持ち、`preserve_dir_timestamps` と同じ理由で別経路）。
- **未知の綴りは `"off"` へ倒します。** 打ち間違いが「知らないうちに上書きする」側へ倒れては
  いけないため（`copy_acl` と同じ規約）。
- **「新しい方を残す」で更新日時が片側でも分からない項目はスキップします。** 尋ねられない以上
  どちらかに倒すしかなく、既存を壊さない側を選んでいます。同時刻もスキップです。
- **「両方残す」の付ける名前は経路で違い、ローカル側の綴りは約束できません。** ローカルは
  シェルの `FOF_RENAMEONCOLLISION` に任せるので綴りは OS とロケールが決めます（実測: 日本語
  Windows は `dup - コピー.txt`。**同じ環境の OS 確認ダイアログが名乗る `dup (2).txt` とすら
  一致しませんでした**）。クラウド / 接続型 / FS 跨ぎは `application::unique_name` の規則
  （`foo~1.txt`。#801）です。**文書にも UI にも具体的な綴りを書かないこと。**
- **どの方針も、既存フォルダーへはマージして「衝突したファイル」単位で効きます。** 宛先に同名の
  フォルダーがあるというだけで、フォルダーごとスキップしたり別名にしたりはしません。クロス FS の
  `cross_fs_copy_items` が `create_dir` でマージしてファイル単位に解決するのと同じ粒度で、
  ここを揃えないと同じ設定・同じ操作が宛先の種類で別物になります。
- **ローカル同士の転送は `IFileOperation` にフラグで伝えます。** 上書きは
  `FOF_NOCONFIRMATION`、両方残すは `FOF_RENAMEONCOLLISION`、新しい方は `FOFX_KEEPNEWERFILE`。
  ただし**シェル任せでマージが成立するのは上書きと「新しい方」だけ**です（実 FS で確認済み）:
    - **スキップに対応するフラグは無い**ので、衝突した項目を渡す前に外します。
    - **`FOF_RENAMEONCOLLISION` はフォルダーをマージしません**。素で渡すと衝突したフォルダーを
      丸ごと別名で作り、既存のフォルダーには 1 件も足しません（実測。`box` が在ると
      `box - コピー` ができて `box\fresh.txt` は作られない）。
  
  そこでこの 2 方針では、衝突したのが**両側ともフォルダーなら中へ降り**、降りきった先の葉だけを
  （その既存フォルダーを宛先として）シェルへ積みます——スキップは葉を落とし、両方残すは葉を渡して
  シェルにファイル単位で改名させます。降りるのは両側にフォルダーがあるときだけなので、この経路が
  宛先のフォルダーを作ることはありません。出所の reparse point には降りません（#1516 と同じ規約）。
- **スキップだけは `FOF_NOCONFIRMATION` を付けません。** 衝突項目を渡していないので通常は確認が
  出ず、出るとしたら**判定から実行までに別プロセスが同名を作った本物のレース**だけです。そこで
  抑止していると、スキップが既存を無確認で上書きします（公開契約と正反対）。レースで確認が出れば
  無人運転は止まりますが、**止まるほうが壊すよりまし**という判断です。
- **移動では、開いた出所フォルダーが空になったら消します。** 降りた先の子だけが `MoveItem` に
  積まれ、フォルダー自身は移動されないため、始末しないと全部運び終えても空の殻が出所に残り
  「移動したのにコピーされただけ」に見えます。深い順に `remove_dir` を試すだけなので、
  **スキップした子や運べなかった子が残っているフォルダーは自然に残ります**（`remove_dir_all` は
  使いません——残っている子ごと消えます）。
  方針どおり外した項目は「転送できなかった」（`ItemsNotTransferred` #1720）としては報せません
  ——利用者が選んだとおりに転送しなかったのであって、取りこぼしではないからです。一方、
  **マージのために降りようとして列挙できなかったフォルダーと、シェルで指せない名前の子は
  取りこぼしとして報せます**（運ぶつもりだったので）。
- **クラウドの上書き順序は変わりません。** 「一時名で転送 → 既存を削除 → 改名」の順（#1153）は
  FS 側にあり、無人モードは `ConflictResolver` が返す答えを変えるだけです。
- **無人モードのときだけ OS のエラー UI も抑止します**（`FOF_NOERRORUI`。#1904）。付けないと、
  項目が 1 件失敗しただけでシェルのモーダルが出て**無人運転がそこで止まります**（実測: 宛先を
  排他で開いたままコピーすると「使用中のフォルダー」が出ました）。失敗を黙らせるのではなく、
  **顛末を捕まえて完了時の一覧で見せる**ほうへ寄せています。既定（`"off"`）では従来どおり OS の
  エラー UI が出ます——利用者が張り付いている前提の経路で、その場で再試行を選べるほうが速いためです。
- **運ばれなかった項目は完了時に一覧で見せます**（#1904）。無人モードは「確認で止まらない」代わりに、
  **何が運ばれなかったかを後から確認する手段**と対で初めて実用になります。詳細は
  [commands.md の「コピー」](commands.md#コピー)を参照してください。
- 設定は `copy_acl` と同じく**転送を投入するたびに読みます**。設定ダイアログの
  「確認 › 無人モード」にコンボボックスがあります。
- **転送 1 回だけの上書き**（#2017）。コピー / 移動の宛先入力ダイアログ（1 ペイン時、または
  `[confirmations] ask_transfer_destination` が有効なとき）の「衝突時」コンボは、この設定を
  初期値にして、**その転送だけ**別の方針（「確認する」を含む）を選べます。設定へは書き戻し
  ません——次の転送も、やり直し（Redo）も、この設定の値から始まります。取り消し（Undo）の
  戻し転送が常に確認するのは変わりません。効くのはそのダイアログを通る転送だけで、D&D・
  貼り付け・登録フォルダーへの転送は設定のままです。実装は
  `FileOperationController::open_transfer_destination`（開く前に解いた `TransferPolicy` の
  `unattended` を確定値で上書きし `submit_transfer_with_policy` へ）。

実装: `src/domain/acl.rs`（綴りの解釈と指示の型）・`src/infrastructure/local_filesystem/acl.rs`
（DACL の読み書き）・`src/application/job_manager/transfer_timestamps.rs`（日時の採取と書き戻し。
フォルダー / ファイル共通）・`src/application/job_manager/jobs.rs`（転送の実績へ適用）・
`src/presentation/dialogs/settings_dialog/category/panel_file_operations.rs`（アクセス権）と
`src/presentation/dialogs/settings_dialog/category/panel_timestamps.rs`（フォルダーの更新日時）。
無人モードは
`src/domain/job_ui.rs`（`UnattendedPolicy` と `ConflictResolver`）・
`src/infrastructure/local_filesystem/transfer.rs`（`IFileOperation` のフラグ写像とスキップの
事前の絞り込み）・`src/presentation/dialogs/settings_dialog/category/panel_unattended.rs`。
完了時の一覧（#1904）は `src/infrastructure/local_filesystem/win32_error_codes.rs`（Post イベント
の顛末の判定）・`src/infrastructure/local_filesystem/progress_sink.rs`（顛末の捕捉）・
`src/application/job_manager.rs`（`TransferReport`）・
`src/presentation/windows/window_state/transfer_report_controller.rs`（行の組み立てと再試行）・
`src/presentation/dialogs/transfer_report_dialog.rs`。シェルの非保証な挙動に乗っている部分は
`src/infrastructure/local_filesystem/transfer_outcome_probe.rs`（`#[ignore]`）が実測で押さえます。

#### `timestamp_tolerance_secs`（更新日時の許容誤差・#1485）

更新日時の差が**この秒数以内なら「同じ日時」**として扱います。`None`（未設定）は **2 秒**、
`0` は厳密比較。読み出し時に 0〜86400（1 日）へクランプします。

- **効くのは 3 か所**です。
    - [フォルダー比較でマーク](commands.md#フォルダー比較でマーク)の「逆ペインより新しい」
    - [フォルダーの同期](commands.md#フォルダーの同期)の差分判定（比較マークと同じ索引を通る）
    - [上書き確認ダイアログ](commands.md#コピー)が更新日時の行へ付ける「新しい」の印
- **無人モードの「新しい方を残す」には効きません。** ローカル同士の転送はこの方針を
  `FOFX_KEEPNEWERFILE` に預けており、日時を比べるのは Windows 側で、許容差を渡す手段が
  ありません。ここだけ緩めると**同じ設定・同じ操作が宛先の種類で別物になる**（1 秒新しい
  ファイルがローカルでは上書きされ、クラウドではスキップされる）ため、割らずに厳密比較のまま
  にしてあります。効く 3 か所は NextFiler が自分で比べているので、全ファイルシステムで同じ
  規則にできます。
- **既定が「現行挙動」ではない唯一の設定**です。比較マークとフォルダー同期は #1485 以前から
  同じ 2 秒をハードコードしていた（＝既定のままなら変わらない）のに対し、上書き確認ダイアログの
  「新しい」印だけは厳密比較でした。既定でも印の出方が変わりますが、**変わるのは表示だけ**で、
  何が上書きされるかは変わりません。
- **既定を 2 秒にしてあるのは FAT/exFAT と DOS 時刻の粒度**です。USB メモリと書庫の中は
  更新日時を 2 秒きざみでしか持てず、クラウドとの往復でも秒未満が丸められるため、厳密比較では
  中身が同じファイルが恒久的に「新しい」と判定され続けます。
- **境界は「超えたとき」だけ差が付きます。** 許容差 2 秒でちょうど 2 秒の差は同時刻です
  （丸めで生じうる最大の差がちょうど 2 秒になるため）。
- 上限を 1 日で止めているのは、無制限にすると何もかも同時刻になり比較機能そのものが黙って
  死ぬためです。夏時間の 1 時間差を吸収したい運用向けに 3600 は書けます。

実装: `src/domain/timestamp_tolerance.rs`（解釈・クランプ・比較の単一ソース）・
`src/application/folder_compare.rs`（`FolderIndex` が値を持つ）・`src/domain/job_ui.rs`
（`ConflictResolver` が `ConflictInfo` へ刻む）・
`src/presentation/dialogs/overwrite_confirm_dialog.rs`（「新しい」印）・
`src/presentation/dialogs/settings_dialog/category/panel_timestamps.rs`。

#### `virtual_trash_days` / `virtual_trash_max_mb`（#1434）

ごみ箱の無い保存先（SFTP / FTP・WebDAV・S3、ローカルの共有・ネットワークドライブ・リムーバブル）の
通常削除を、exe の隣の `virtual-trash\` への退避に置き換える機能の設定です。仕組みは
[commands.md の削除](commands.md#削除)、記録は [undo_redo.md](../../architecture/undo_redo.md#virtual-trash-1434)。

- `virtual_trash_days` は保持日数です。退避するたびに、期限を過ぎた器（名前が
  `YYYYMMDD-HHMMSS-xxxxxxxx` の形のもの）だけを恒久削除します。**`0` は機能の無効化**で、掃除も
  しません。退避済みの分は無効にした後でも取り消しで戻せます（記録が退避先の FS を持つため）。
- `virtual_trash_max_mb` は 1 回の削除の合計サイズの上限です（出所の FS ごとに測ります）。測って
  から動かすので、超えたときはその FS の項目は 1 件も消えません。
- 設定ダイアログの「ファイル操作 › 仮想ごみ箱」から変えられます（#2715,
  `src/presentation/dialogs/settings_dialog/category/panel_virtual_trash.rs`）。空欄はキーを書かず
  既定のまま、`0` 日は無効として書きます。保存する値は読み出しと同じ範囲へクランプするので、
  ファイルに残る値と実際に効く値はずれません。
- 起動時と設定ダイアログの OK で `JobManager` へ流し込みます（`set_virtual_trash`）。以後の削除から
  効きます。

実装: `src/domain/virtual_trash.rs`（方針・器の名前・期限・マニフェスト）・
`src/application/job_manager/virtual_trash_jobs.rs`（退避と復元）。

#### `parallel_transfers`（#1475）

`JobManager` の Exclusive レーンは、資源キーの交わらないジョブを並走させられます。この設定は
それを許可するかどうかの旗です。

- **既定はオフです。** 媒体の種類は自動では判別しません。HDD ではヘッドシークが競合して並列の
  ほうが遅くなり、SSD では並列のほうが速くなりますが、NAS や仮想ドライブでは seek penalty の
  有無を機械的に判別できないため、既定を「現行挙動＝直列」にし、利用者が選んだときだけ並列に
  します。
- **効く範囲は転送系 5 種**（コピー / 移動 / 複製 / 圧縮 / 展開）です。リネーム・削除・作成・
  フォルダー同期の適用・ごみ箱からの復元は、この設定に関係なく常に投入順どおり実行されます。
- **同じドライブ / 共有 / アカウントに触れる操作は、この設定をオンにしても投入順のまま**
  実行されます。並列に走るのは資源キーが交わらないジョブどうしだけです。
- 設定ダイアログの「ジョブ › 並列実行」から切り替えられます。
- 設定は起動時と設定ダイアログの OK（`AppMessage::SettingsChanged`）で `JobManager` へ
  流し込みます（`set_parallel_transfers`）。**以後の投入から効き**、待ち行列に入っている
  ジョブと実行中のジョブには遡りません（`submit()` が投入の瞬間の値を投入メッセージへ同梱し、
  ディスパッチャはそれだけを見ます——ディスパッチャ側で設定を読み直すと、前のジョブのキー解決で
  止まっている間に投入した分が切り替え後のモードで解かれます）。

実装: `src/application/job_manager.rs`（`JobManager::set_parallel_transfers` /
`parallel_transfers`）・
`src/presentation/windows/main_window_initializer.rs`（起動時の反映）・
`src/presentation/windows/main_window/app_messages.rs`（`on_settings_changed` での反映）・
`src/presentation/dialogs/settings_dialog/category/panel_parallel.rs`。

#### `verify_after_copy`（#1387）

コピーが終わった後に**検証段階**を足し、運んだファイルの出所と宛先を読み直して照合します。
重要なデータや大容量メディアへの転送で、宛先に届いたバイト列が出所と同じかを確かめるためのもの
です（Total Commander の Verify に相当）。

- **既定はオフです。** 読み直しのぶん時間がかかります（おおむね対象を 2 回読む時間）。
- この値は**既定**で、宛先入力ダイアログ（[コピー](commands.md#コピー)）の「コピー後に検証する」
  チェックの初期値になります。チェックはその転送 1 回だけに効き、設定へ書き戻しません。
  ダイアログを経ない転送（ドラッグ＆ドロップ・貼り付け・登録フォルダーへの転送）は設定の値のまま
  です。
- **このキーが効くのはコピーと、その[やり直し](commands.md#やり直し)だけです。** 複製・フォルダー
  同期・展開・取り消しの戻し転送は検証しません。移動は別のキー `verify_after_move` で決まります
  （下の「`verify_after_move`」）。
- **比べるのは転送が実際に書いたファイルだけです。** シェル転送（ローカル同士）はシェルが
  報告した `PostCopyItem` の `(出所, 実宛先)`、FS をまたぐ転送は書き込みを終えた点で控えた
  `(出所, 着地)` を使います。スキップ・失敗した項目、フォルダー、変換して書き出した項目
  （Google ドキュメント → Office 形式など。バイト列で比べられない）は比べません。
- **比べ方**: 宛先の大きさが出所と違えば読まずに不一致とします。同じなら両側を最後まで読んで
  SHA-256 を比べます。出所は暗号化書庫の鍵を尋ねられる入口（`open_read_with_password`）で、
  宛先は `FileSystem::open_read_for_verify` で開きます。
  - **ローカルの宛先はキャッシュを迂回して読みます**（`FILE_FLAG_NO_BUFFERING`）。書いた直後に
    普通に開くと書き込みで載ったキャッシュから返り、記憶装置へ届いたバイト列を照合できない
    ためです。迂回を受け付けない場所では通常の読みへ落ちます。クラウド・接続型はサーバーから
    読み直すので既定（`open_read`）のままです。他 FS へ委譲する FS（検索結果・タグ集約）は
    委譲先へ転送します。
- **結果は転送の一覧に載ります**（理由の列）。一致したファイルは載りません。
  - 「検証で不一致」: 両側を読み切って比べ、一致しなかった。**改ざん・破損を疑わせる強い主張
    なので、両側を読めたときにだけ使います**（#879 の教訓）。
  - 「検証できず」: 出所か宛先を読めず、比べられなかった（理由の詳細つき）。
  - 「未検証（サーバー内コピー）」: 同じクラウドの中で完結するコピーは、ファイル単位の着地を
    名指せないので検証していない。黙って成功にすると、検証を選んだのに検証されていないことが
    見えなくなるためです。転送そのものが失敗したグループには付けません（失敗はそれ自体が
    報告されます）。
  - 運べてはいるので、ジョブは成功で終わり、ジョブ履歴の結末は既存の「一部未転送」になります
    （詳細の見出しは「コピー・検証で問題のあった項目」へ切り替えます）。一覧から
    再試行すると、その項目をもう一度コピーします（上書き確認が出ます）。
- **進捗**: 検証段階は `ByteProgressScope::Verify` で、総量は対象ファイルの合計の 2 倍（両側を
  読む）です。進捗ダイアログは操作名に「（検証中）」を添え、速度・残り時間の推定をやり直します。
  バーは段階ごとに 0 から測り直します（TC の「コピー 0〜50%・検証 50〜100%」とは違います。
  シェル転送の進捗は OS の作業単位で数えており、半分へ縮めると経路ごとにずれるためです）。
- **再試行は元の転送の検証を引き継ぎます**（宛先入力ダイアログでその 1 回だけ付けた検証も）。
  「検証で不一致」を直すつもりの再コピーが、検証されないまま成功で終わらないようにするため
  です。
- **キャンセル**: コピー中に止めたなら検証しません。検証中に止めると結果はキャンセルになり
  ますが、運んだものは[取り消し](commands.md#取り消し)できるまま残ります。キャンセルした
  ジョブは他の転送と同じく一覧のダイアログを出さないので、それまでに見つかった不一致は
  **ジョブ履歴の詳細にだけ**残ります。
- **出所がコピーの後で変わったとき**（追記中のログなど）も「検証で不一致」になります。
  出所の変化と宛先の破損は区別しません。
- **ネットワーク上の宛先**（SMB など）でキャッシュを迂回できるのはこのパソコン側のキャッシュ
  だけで、サーバー側のキャッシュは迂回しません。

実装: `src/application/copy_verify.rs`（照合と一覧の行）・
`src/application/job_manager/jobs.rs`（`CopyJob::execute` の検証段階と対の収集）・
`src/application/job_manager.rs`（`copy_one_item` の書き込み完了点）・
`src/infrastructure/local_filesystem/transfer.rs`（シェル転送の対）・
`src/infrastructure/local_filesystem/unbuffered_read.rs`（キャッシュを迂回する読み）・
`src/presentation/dialogs/settings_dialog/category/panel_verify.rs`。

#### `verify_after_move`（#2621）

[`verify_after_copy`](#verify_after_copy1387) の移動版です。FS をまたぐ移動・別ボリュームの移動は
「コピーしてから出所を消す」ので、出所を消す**前**に出所と宛先を照合し、**一致した項目だけ**
出所を消します。

- **既定はオフです。** 読み直しのぶん時間がかかります。
- この値は**既定**で、宛先入力ダイアログ（[移動](commands.md#移動)）の「出所を消す前に検証する」
  チェックの初期値になります。チェックはその転送 1 回だけに効き、設定へ書き戻しません。
- 同じボリューム内の移動（名前の付け替え）と、同一アカウントのサーバー内で完結する移動は
  照合しません（`native_move_rewrites_data` の既定 `false`）。S3 のサーバー内移動は付け替えでなく
  サーバー側のコピー＋削除だが、1 回の呼び出しで削除まで済むため間に照合を挟めず、対象外とする。
- **ストリーミング移動**（クラウド・SFTP 等をまたぐ移動）は、グループごとに「コピー → 照合 →
  **一致したトップレベルだけ**出所を削除」を行います。進捗は Job → Verify → Job … と行き来し、
  進捗ダイアログの「（検証中）」は検証の間だけ付きます。
- **問題の行が 1 件でも属するトップレベルは、フォルダーごと出所を残します。** フォルダーの子 1 件が
  不一致・検証不能・未検証なら、そのフォルダー全体の出所を消しません。残した項目は完了時の一覧に
  移動版の文言（「出所を残しました」）で載り、一覧から再試行できます。
- **ボリュームをまたぐローカル移動**（C:→D:、ローカル→NAS）は、シェルの移動に渡さず、シェルの
  コピー → 照合 → 削除に割ります。出所の削除はごみ箱経由で、既存のクラウドへの移動と同じ削除です。
  そのため検証 OFF のシェル移動（出所を恒久的に消す）と違い、**出所のドライブの空き容量はごみ箱を
  空にするまで戻りません**（ごみ箱の上限を超える項目はシェルが恒久削除へ落とす）。
- 無人モード（スキップ・両方残す）で宛先の同名フォルダーへ降りた頂点は、子が運ばれても頂点の着地が
  無いので出所をフォルダーごと残し、一覧に「未検証（出所を残しました）」で載せます（黙って残さない）。
- **出所を残した項目があると、Undo の記録は取りません**（出所も残る中間状態であり、#544 と同じ扱い）。
- 照合をキャンセルしたら、照合していない出所は消しません。
- 取り消しの戻し転送は検証しません（`MoveJob.verify` は常に偽）。
- 設定ダイアログ「検証」ページ（`panel_verify.rs`）のもう 1 つのチェックが書き込み口です。

#### `attention_flash_taskbar`（#2669）

ジョブ完了・入力待ちのとき、**窓が前面に無ければ**タスクバーのボタンを点滅させます
（`FlashWindowEx`。窓を前面にすると止まります）。

- **既定はオフです。** 別の作業をしている利用者の注意を勝手に引かない現行挙動を保ちます。
- 契機は「投入したファイル操作がすべて終わったとき」と「操作の途中で応答を待つとき（上書きの
  確認・書庫のパスワードなど）」です。窓ごとに判定し、内蔵コマンドの連続実行は最後のステップが
  終わったときに知らせます。
- 読み手は `AppConfig::attention_flash_taskbar()` の窓口だけを通します。
- 設定ダイアログの「ジョブ › 注意喚起」から切り替えられます
  （`src/presentation/dialogs/settings_dialog/category/panel_attention.rs`）。

#### `attention_restore_minimized`（#2669）

`attention_flash_taskbar` と同じ契機で、窓が**最小化されていたら元のサイズへ戻します**。
既定はオフ（現行挙動＝最小化のまま）。読み手は `AppConfig::attention_restore_minimized()` の
窓口だけを通します。書き込み口は同じ「注意喚起」ページです。

---

### 1.19 操作確認ポリシー（confirmations）

操作を始める前に確認を出すか（種別ごと）と、コピー / 移動の宛先を確認するか、マークが 1 件も
無いまま操作を起こしたときの既定動作（#1484）。セクションごと無い設定ファイルは**どれも既定＝
現行挙動**として扱います。

| フィールド | 型 | 既定 | 意味 |
| --- | --- | :---: | --- |
| `before_copy` | `Option<bool>` | `false` | コピーを始める前に確認する |
| `before_move` | `Option<bool>` | `false` | 移動を始める前に確認する |
| `before_delete` | `Option<bool>` | **`true`** | ごみ箱へ送る削除の前に確認する |
| `before_permanent_delete` | `Option<bool>` | **`true`** | 恒久削除（#862）の前に確認する |
| `ask_transfer_destination` | `Option<bool>` | `false` | 2 ペインのコピー / 移動でも宛先入力ダイアログを挟む（初期値は反対ペイン。#1403） |
| `unmarked_action` | `Option<String>` | `"operate"` | マークが無いまま操作キーを押したとき。`"operate"` / `"mark"` / `"nothing"` |

```toml
[confirmations]
before_copy = true
before_move = true
before_delete = false
before_permanent_delete = true
ask_transfer_destination = true
unmarked_action = "mark"
```

`[file_operations]`（[1.18](#118-コピー--移動の振る舞いfile_operations)）と分けてあるのは、
あちらが「運ぶときに何を保つか」で、こちらが「どこで手を止めるか」だからです。設定ダイアログ
では確認を**増やす**側（ここ）と**減らす**側（無人モード）を「確認」の下に並べます。

#### 操作前の確認（`before_*`）

- **既定はすべて現行挙動。** 削除の 2 つだけ `true` なのは、削除の確認がもともと常に出て
  いるためで、ここは確認を**減らす**側のトグルになります。コピー / 移動は逆に、既定 `false`
  から増やす側です。Files の「常時 / 完全削除のみ / 確認なし」に当たる 3 通りは、削除 2 つの
  組み合わせで表せます。
- **コピー / 移動の確認は転送の合流点（`submit_transfer`）に置きます。** キー・メニューの
  コピー / 移動だけでなく、**内部 / 外部のドラッグ＆ドロップ、クリップボードからの貼り付け、
  登録フォルダーへの転送、選択を新しいフォルダーへ移す（#1412）にも出ます**。入口ごとに
  置くと、入口を足すたびに取りこぼしが再発します（#1672 と同じ型）。
- **外部からのドロップだけは、確認を投函せずその場で待ちます**（#1957）。他の経路の確認は
  `AppMessage` として投函してから開きます（`&mut WindowState` を握ったまま `MessageBoxW` を
  出せないため。`tests/modal_dialog_borrow_test.rs`）が、`IDropTarget::Drop` は**戻り値が
  そのままドラッグ元へ返す `DROPEFFECT` になる**ので、答えを待たずに戻ると「受理しなかった」と
  伝えた操作を後から実行することになります——ドラッグ元が拒否を見て一時データを片付けたり、
  利用者が消えたと思って引き直したりすると、出所の消失や二重投入になります。この経路が同期で
  待てるのは、`Drop` が COM の呼び出しで `wnd_proc` の借用の内側に居ないためです（借用は
  `handle_external_drop` が 3 区間へ割ります）。門番の述語と文言は合流点と共有しているので、
  **設定の読み方が経路で分かれることはありません**。
- **ただし「合流点は 1 つ」ではありません。** 転送ジョブを直に投入する経路が別に 3 本あります
  （#1916 で数え直したもの）。**合流点に次の門番を足す人は、その 3 本それぞれで要るかどうかを
  判断してください**——判断しないまま増やすと、同じ設定が経路ごとに違う意味を持ちます。
  一覧は `submit_transfer_with_policy` の**本体先頭のコメント**（門番を足す人が手を入れる
  場所そのもの）に置き、`tests/transfer_convergence_test.rs` が AST で数えて縛ります。
  4 本目が生えるとテストが赤になり、一覧へ足すか合流点へ寄せるかを決めるまで通りません
  ——`JobManager` が外から呼べる形で持つ `request_*`（`pub(crate)` などの制限付き公開を
  含む）は全体集合を鏡写しにしてあるので、**新しい転送系のジョブを足したときも「これは
  転送か」を分類しないと通りません**。
- **取り消し（Undo）の戻し転送には出ません**（例外 1）。`UndoController` は `submit_transfer`
  を通らずジョブを直に投入します。無人モード（#1448）を戻し転送に効かせないのと同じで、
  取り消しは利用者が既に一度答えた操作の巻き戻しにあたります。
- **「選択項目を新しいフォルダーへ移動」（#1412）だけは、フォルダーを作ったあとに訊きます。**
  この経路は `create_dir` の完了通知を受けてから転送を投入する（`move_into_created_dir`）ため
  です。断ると空のフォルダーが残ります——作成そのものは利用者が名前を入力して実行した別の
  操作なので、巻き戻しません（#543 / #544 の「自動でロールバックしない」と同じ扱い）。
- **フォルダーの同期（#940）には効きません**（例外 2。**恒久的な例外と決めました**。#1916）。
  実行内容が `(sources, dest)` に落ちないためです——プランは「宛先ごとに分かれたコピー群 ＋
  ミラーの削除群」で、しかも**削除を先に流す順序**に意味があります（種別違いの置き換えで順序が
  逆になると、置いたばかりのファイルを削除が持っていく）。合流点は宛先 1 つの転送しか表せない
  ので、寄せるには N ジョブへ割ることになり、通し進捗・キャンセル・その順序保証がまとめて
  壊れます。確認を重ねないのも決めのうちで、同期は実行前に**差分の全件を一覧で見せて承認を
  取る**——「N 件をコピーします」より強い確認なので、重ねると同じ問いが 2 回になります
  （展開 / 圧縮の宛先入力ダイアログを確認の代わりと見なすのと同じ扱い）。
- **複製（#1427）は合流点を通りませんが、`before_copy` は効きます**（例外 3）。
  `submit_duplicate` が `request_duplicate_items` を直に投げる——運ぶのが
  `(sources, dest)` ではなく項目ごとの新しい名前なので寄せられない——ため、**確認だけを投入元の
  承認関数 `confirm_duplicate` へ足しました**（#1924）。決めているのは件数ではなく**承認を
  兼ねるダイアログが出るかどうか**です。
  - **1 件**: 名前入力ダイアログが出て承認を兼ねるので、確認は重ねません（展開 / 圧縮に専用
    トグルを置かないのと同じ理由）。
  - **複数件**: 名前を訊かないので承認を兼ねるものが 1 つもありません。`before_copy` が on の
    ときだけ「N 件を複製します」と訊きます。引くトグルがコピーのものなのは、複製が内部でも
    コピーとして扱われている（進捗ラベル・`copy_acl`・タグ追従の `is_move: false`）ためです。
  - 既定（`before_copy = false`）では**どちらの件数でも現行どおり**何も増えません。#1924 の前は
    `before_copy = true` を明示した利用者にも複数件だけ無確認で、**件数の多い側だけ訊かない**
    状態でした。
- **ごみ箱の中の項目の恒久削除（#1600）とごみ箱を空にする（#1326）には効きません。** どちらも
  シェルの `delete` verb / `SHEmptyRecycleBin` が自前の確認を出し、`CMIC_MASK_FLAG_NO_UI` を
  立てても抑止できません（実測 #1765）。設定で消せないので、トグルの対象外です。
- **展開 / 圧縮のトグルはありません。** どちらも実行前に宛先入力ダイアログが必ず出るので、
  確認の役割は既に果たされています（Enter 一発で現行同等）。重ねると同じ問いが 2 回に
  なります。なお「書庫の中から取り出す」（#1364）は転送の合流点を通るため、コピーのトグルが
  効きます。
- 判定は `permanent` を**倒したあと**に引きます。恒久削除を保証できない FS が混ざれば通常削除
  へ倒れる（#862 / #1757）ので、実際に行う削除の種別でトグルを選びます。

#### 宛先の確認（`ask_transfer_destination`）

- 既定オフ＝現行挙動（2 ペインなら反対ペインへ即投入）。オンで 2 ペインでも宛先入力ダイアログが
  出る。初期値は反対ペインの現在フォルダー。そのまま Enter なら現行と同じ結果。1 ペインは元から
  尋ねるので変わらない。
- 読むのは転送の**入口**（`FileOperationController::handle_transfer_paths`）1 か所で、合流点
  （`submit_transfer`）ではない。宛先が決まる前の話で、D&D・貼り付け・登録フォルダーへの転送・
  「選択項目を新しいフォルダーへ移動」のように宛先が操作そのもので決まる経路には効かない。
  D&D の実行前に手を止めたいなら `before_copy` / `before_move`（上）を使う——あちらは
  ドロップにも出て、件数と宛先を名乗る（#1403 の後続コメントが求めた「D&D にも確認」は
  そちらで満たされている）。
- `before_copy` / `before_move` とは独立。両方オンなら宛先を入力した後に確認も出る（1 ペインの
  現行と同じ重なり方。展開 / 圧縮のように「ダイアログが確認を兼ねる」扱いにはしていない）。
- ダイアログには「衝突時」コンボ（#2017）が並び、その転送 1 回だけの同名衝突の方針を選べる。
  初期値は `[file_operations] unattended`（上の `unattended` 節を参照）。

#### マークが無いときの既定動作（`unmarked_action`）

| 値 | 動作 |
| --- | --- |
| `"operate"` | カーソル位置の項目をそのまま対象にする（**既定・現行挙動**） |
| `"mark"` | カーソル位置の項目をマークするだけで、操作は始めない。もう一度押すと実行される |
| `"nothing"` | 何もしない |

- **効くのはマーク集合を対象として消費するファイル操作コマンドだけ**です。対象の表は
  `command_handler.rs` の `MARK_CONSUMING_COMMANDS` 1 か所にあり、`WM_COMMAND` の合流点
  （`CommandHandler::handle`）で門番を通します。メニューバー・コマンドバー・パレット・
  キー割当はすべてここへ合流するので、門番も表も 1 つで足ります。
- 載せないのは (1) 読み取り専用（情報の表示・パスの複写・重複検索）、(2) カーソル 1 件に固有
  （開く・編集・ビューアー・その場改名）、(3) 貼り付け（運ばれるのはクリップボードの中身）、
  (4) タグ（ファイルの実体に触れず、同じキーで外せる）です。
- ツリーにフォーカスがあるとき**素通りするのは、対象がフォーカスに追随するコマンドだけ**です
  （表の `MarkTarget::FollowsFocus`）。そのときの対象はツリーのノードそのもので、マークという
  概念がありません。**対象が一覧固定のコマンド（`MarkTarget::ListOnly` ＝ 複製・分割・結合・
  属性変更・日時変更）はフォーカスに関係なく効きます**——これらは `panes[active_idx]` を直に
  引くので、ツリーを選んだまま実行しても対象は一覧のマーク集合です。一律に素通りさせると、
  ツリーにフォーカスしたまま押した複製が未マークのカーソル行をそのまま複製します
  （PR#1914 のレビュー指摘）。属性変更・日時変更のツリー版は `IDM_TREE_ATTRIBUTES` /
  `IDM_TREE_TIMESTAMP` という**別のコマンド**で、そちらはマークを見ないので表に載せません。
- **コマンド 1 つに対して対象の採り方が 1 つとは限りません。** 展開（`IDM_FILE_EXTRACT`）は
  カレントが書庫の中なら `extract_from_open_archive` へ分岐し、そこは `pane_selection_entries`
  ＝一覧固定（ツリーは書庫の外のフォルダーを指しうるため）、書庫の外なら `get_selected_paths`
  ＝フォーカス追随、と文脈で変わります。表ではこれを `MarkTarget::ListOnlyInArchive` として
  分岐ごと写しています——片方だけ見て分類すると、もう片方の文脈で門番が実際の対象採取と
  ずれます。
- `"mark"` でも **`..`（親フォルダー）はマークしません**。`..` はファイル操作の対象にならない
  （#1274）ので、結果は `"nothing"` と同じになります。
- **コマンドの淡色表示（グレーアウト）はこの設定を見ません。** `CommandContext` は選択が動く
  たびに組み直されるホットパス（#1266）で、そこへ設定の読み取りを混ぜると矢印キー 1 打ごとに
  TOML の解析が UI スレッドへ乗ります。「実行できるのに押せない」より害が小さい側を採る
  という #1274 のポリシーにも沿います。
- 設定は**キャッシュしません**（`WindowState::confirmation_policy`）。値が要るときにその場で
  読み直すので、設定ダイアログで変えた直後の 1 回目から効きます。裏返すと**要らないときは
  読みません**——門番がこれを解くのはチェックが 1 件も無いと分かってからで、マーク済みの
  通常経路では読みません（#1917）。コピー / 移動 / 削除には実行前確認（`before_*`）という
  別の読み手がいますが、それ以外のマーク消費コマンド（複製・属性変更・圧縮など）では
  この門番が唯一の読み手なので、マークがあればそのコマンドのあいだ 1 度も読まれません。

実装: `src/domain/confirm_policy.rs`（既定値・綴りの解釈・`ConfirmationPolicy`）・
`src/domain/config.rs`（`ConfirmationsConfig`）・
`src/presentation/windows/window_state/state.rs`（`confirmation_policy` ＝ **設定を読む 1 か所**）・
`src/presentation/windows/window_state/file_operation_controller/operations.rs`
（`confirm_transfer` と `delete_paths_inner` の門番）・`src/presentation/command_handler.rs`
（`MARK_CONSUMING_COMMANDS` と `passes_unmarked_gate`）・
`src/presentation/dialogs/settings_dialog/category/panel_confirm_before.rs`。

---

### 1.20 起動時に開く場所（startup_location / startup_folder）

起動したときにどこを開くか（#1472）。どちらのキーも無い設定ファイルは既定
（前回のセッションを復元する＝**現行挙動**）として扱います。`[window]` セクションに置くのは、
この設定が効く／殺す対象（`left_tabs` / `left_pane_path` / `is_dual_pane`）と、同じ形の
「場所の方針」である `new_tab_location` がそこにあるためです。

| 値 | 開く場所 |
| --- | --- |
| `"restore"`（既定） | 前回終了時のペイン / タブをそのまま復元する（#1472 以前からの挙動） |
| `"folder"` | `startup_folder` をタブ 1 枚で開く |
| `"home"` | ホーム画面（`home://`）をタブ 1 枚で開く |

```toml
[window]
startup_location = "folder"
startup_folder = "D:\\work"
```

- **未知の綴りは既定（復元）へ倒します**（`new_tab_location` #1261 と同じ規約）。enum ではなく
  文字列で持つのは、打ち間違いで**設定ファイル全体が既定へ落ちない**ようにするためです
  （`ConfigRepository::load` はデシリアライズ失敗を全体のフォールバックとして扱う）。
- **`"folder"` なのに `startup_folder` が未設定 / 空白だけのときも復元へ倒します。** 行き先の
  無い「固定フォルダー」は起動のたびに `C:\` を開くだけで、利用者が選んだ意味を持ちません。
  この判断は `AppConfig::startup_location()` 1 か所が持ち、消費側は成立している組み合わせしか
  受け取りません。
- 固定フォルダー・ホームは**左右のペインとも同じ場所**をタブ 1 枚で開きます。2 画面分割
  （`is_dual_pane`）とツリー・バーの表示状態はレイアウトなので、モードに関わらず復元します。
- 固定フォルダーが**実在しない**ときは `C:\` を開きます（復元パスが実在しないときと同じ）。
  実在の確認に `Path::exists()` は使いません（到達できないネットワークパスで起動が数十秒
  固まる。#1198）。`drives://` や `tag://{id}` のような疑似パスはファイルシステム上の実体を
  持たないので、この足切りを通しません。
- 固定フォルダーが**書庫**を指していれば、その中身のルートを開きます（アドレスバーと同じ
  #1212 の規則）。`foo.zip` という名前のディレクトリは書庫にしません（判定は拡張子ではなく
  実体）。
- **セッションの保存はモードに関わらず行います。** 復元モードへ戻したときに、直前の
  セッションから続けられるようにするためです。
- 起動引数（`argv` / IPC）で場所を渡された起動では、この設定で開いたあとにその場所へ移動
  します（`IpcCommand` はウィンドウ生成後に処理されるため）。
- 設定ダイアログの「全般 > 起動」にラジオボタンとフォルダーの入力欄があります。入力欄と
  「参照...」は**固定フォルダーを選んでいる間だけ**有効です。

実装: `src/presentation/windows/window_state/startup_tabs.rs`（モードからタブ列を決める判断と
書庫の解釈）・`src/presentation/windows/window_state/initialization.rs`（ペインの構築）・
`src/presentation/dialogs/settings_dialog/category/panel_startup.rs`。

### 1.21 エディター（editor）

`E` キーで開くエディターの明示指定と、チェックで複数選択しているときの扱い（#1490）。
セクションごと無い旧 config は「明示指定なし・カーソル行 1 件」＝ #1886 までの挙動になる。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `command` | `Option<String>` | エディターを起動するコマンドラインの**前置き**。未設定・空白のみは「明示指定なし」で、`E` は Windows の `edit` 動詞へ回る |
| `multiple` | `Option<String>` | 複数選択時の動作。`"focused"`（既定）/ `"together"` / `"separate"`。未知の文字列は既定へ倒す |
| `confirm_threshold` | `Option<i64>` | 対象がこの件数**以上**なら起動前に確認する。未設定は既定 10 件、`0` は確認しない。読み出し時に 0〜100000 へクランプする |

```toml
[editor]
command = '"C:\Program Files\Microsoft VS Code\Code.exe" -n'
multiple = "together"
confirm_threshold = 10
```

- `command` の書き方は[ビューアー](#16-ビューアーviewer)と**まったく同じ規約**である——値は
  前置きで、起動時にそのまま先頭へ置き、末尾へ引用符で囲んだ対象パスを足す。したがって
  引数付きの登録がそのまま通り、前置き側の引用は利用者の責任になる。組み立ても起動も
  `src/infrastructure/external_app_launch.rs` の 1 か所を共有しており、「`V` では動く書き方が
  `E` では動かない」が起きないようにしてある。拡張子別の振り分け（#1358 / #1384）も同じ
  規約に乗る予定。
- `multiple` の既定が `"focused"`（＝現状維持）なのは、`E` が #1886 まで一貫してカーソル行
  1 件だったから。既定を変えると**設定を触っていない環境の挙動が黙って変わる**。
- **`"together"` は `command` の指定があって初めて成立する。** `edit` 動詞（`ShellExecuteW`）は
  1 回に 1 ファイルしか受け取らないので、指定が無ければ `"separate"` と同じ動作になる。
  ただし**畳むのは起動の判定だけ**で、config の値はそのまま保つ——ここで畳むと、明示指定を
  消して設定ダイアログを開き直しただけでコンボボックスの選択が別の値へ変わってしまう。
- `confirm_threshold` が数えるのは**ファイルの件数**で、起こすプロセスの数ではない。
  `"together"` の 1 プロセスでも 500 件を渡してしまえば事故であることに変わりはない。
  既定 10 件は他ファイラーの実績（As/R 16 件、One Commander 3.108.0 は 10 件）の低いほうへ
  寄せてある——出過ぎる確認は `0` で消せるが、出なかった 30 プロセスは後から閉じるしかない。
- 型が `i64` なのは、負値や桁違いの値を書かれても**このキーだけを**クランプで吸収するため。
  狭い型にすると範囲外の 1 行で `AppConfig` 全体のデシリアライズが失敗し、`ConfigRepository::load`
  が設定をまるごと既定へ戻してしまう（`panes.inactive_opacity` と同じ理由）。
- 設定ダイアログで入力欄を空にすると `command = ""` として保存される（キーごと消すと旧値が
  残ってしまうため）。空文字列・空白のみは `AppConfig::editor_command()` が未指定へ畳む。
- `"together"` で選びすぎると `CreateProcessW` のコマンドライン上限（終端 NUL を含めて
  32,767 文字）に当たる。**起動を試みる前に**専用の文言で断る——超えたまま渡すとプロセス生成
  そのものが失敗し、1 件も開かないうえに「外部アプリで開けませんでした（…）」という
  **登録したエディターが悪いように読める**案内になる。判定は起動 1 回ぶんごとなので、
  `"separate"` なら同じ選択でも開ける。`confirm_threshold` は件数を確認するだけで長さは見ない。
- 起動しない場合（フォルダー・ごみ箱・外部へ渡せない FS・出所を解決できない行・コマンドラインが
  長すぎる）と起動の失敗は、無反応にせずトーストで理由を知らせる。判定の詳細は
  [コマンド仕様の「編集」](commands.md#編集)。

実装: `src/infrastructure/external_app_launch.rs`（コマンドラインの組み立てと起動。ビューアーと
共有）・`src/presentation/windows/window_state/file_execute_controller.rs`（対象・拒否条件・
件数の関門）・`src/presentation/dialogs/settings_dialog/category/panel_editor.rs`（設定 UI）・
`src/presentation/dialogs/settings_dialog/category/executable_prefix.rs`（「参照…」と引用の共通部）。

---

### 1.22 一括リネームのプリセット（batch_rename_presets）

[一括リネーム](commands.md#一括リネーム)ダイアログの設定一式に名前を付けて保存し、次回以降は
名前を選ぶだけで呼び出せるようにする（#1452）。

```toml
[[batch_rename_presets]]
name = "写真の連番"
name_template = "photo_{counter}"
seq_start = 1
seq_width = 3

[[batch_rename_presets]]
name = "空白をアンダースコアへ・小文字"
name_template = "{name}"
search = " "
replace = "_"
case_mode = "lower"
extension_scope = "full-name"
```

| キー | 型 | 意味 |
| --- | --- | --- |
| `name` | `Option<String>` | ドロップダウンに出す名前。**空欄の登録は一覧に出さない**（選べない項目になるため） |
| `name_template` | `Option<String>` | 名前テンプレート（`{name}` / `{counter}` 等のトークンを含む, #1386）。**このキーが有る登録が新形式**で、無い登録は下の旧形式として読み替える |
| `extension_scope` | `Option<String>` | 拡張子の扱い。`"stem"`（拡張子を対象に含めない）/ `"full-name"` |
| `search` / `replace` | `Option<String>` | 置換の検索文字列・置換文字列。検索文字列が空なら置換しない |
| `search_mode` | `Option<String>` | 検索文字列の解釈。`"fixed"` / `"wildcard"` / `"regex"` |
| `ignore_case` | `Option<bool>` | 置換で大文字小文字を区別しない |
| `seq_start` / `seq_step` / `seq_width` | `Option<u64>` | `{counter}` の既定の開始値・増分・ゼロ埋め桁数（ダイアログの「連番」行） |
| `pad_enabled` | `Option<bool>` | 桁揃えの段を掛けるか（#1386）。未設定は偽 |
| `pad_auto` | `Option<bool>` | 桁揃えの幅を、桁揃えに入る名前の最大桁に自動追従させる |
| `pad_width` | `Option<u64>` | 桁揃えの固定桁数（`pad_auto` が偽のときだけ使う） |
| `pad_target` | `Option<String>` | 桁揃えの対象。`"all"` / `"first"` / `"last"` / `"nth"` |
| `pad_nth` | `Option<u64>` | `pad_target = "nth"` のときの n（**1 始まり**） |
| `case_mode` | `Option<String>` | 大文字小文字変換。`"none"`（変えない）/ `"upper"` / `"lower"` / `"title"`。新形式では未設定・未知は `"none"` |
| `operation` | `Option<String>` | **旧形式専用・読み込みのみ**。`"replace"` / `"sequence"` / `"pad"` / `"case"` |
| `seq_prefix` / `seq_suffix` | `Option<String>` | **旧形式専用・読み込みのみ**。連番の接頭辞・接尾辞 |

**旧形式（#1386 より前）の読み替え**

`name_template` の無い登録は、操作を 1 つだけ選ぶ排他のダイアログで保存されたもので、`operation`
の操作だけが効いていた。読み込むときは**その操作の段だけ**を有効にし、ほかの操作のために一緒に
保存されていた値（置換の検索文字列・大文字小文字の種類など）は効かせない——そのまま載せると、
元は効いていなかった段が同時に効いて名前が変わってしまう。

| `operation` | 読み替え |
| --- | --- |
| `"replace"`・未設定・未知 | 名前 `{name}`・置換は保存値・桁揃えなし・大文字小文字は変えない |
| `"sequence"` | 名前 `<seq_prefix>{counter}<seq_suffix>`・検索は空・桁揃えなし・大文字小文字は変えない |
| `"pad"` | 名前 `{name}`・検索は空・桁揃えあり・大文字小文字は変えない |
| `"case"` | 名前 `{name}`・検索は空・桁揃えなし・`case_mode`（未設定・未知は `"upper"`） |

連番の開始値・増分・桁数、検索モード、桁揃えの幅・対象、拡張子の扱いは、どの場合も保存値を読む。
旧形式の `seq_prefix` / `replace` に `{name}` / `{ext}` / `{counter}` のような文字が入っていた
場合は、#1386 以後はトークンとして読まれる（`{name:x}` のように指定が読めなければ、ダイアログが
理由を出して実行を止める）。**保存し直すと新形式で書き**、`operation` / `seq_prefix` / `seq_suffix` は書かない。

**規約**

- **1 件のプリセットは効いている段の欄だけでなく入力一式を持つ。** 利用者が段を切り替え
  ながら詰めた値はどれもそのプリセットの中身で、呼び出したときに全部戻るのが期待どおり
  だからである。
- **選択肢は enum ではなく文字列で持つ。** 綴りが 1 つ違うだけで `AppConfig` 全体の
  デシリアライズが落ちると、既定へ落ちた設定が次の保存で原本を上書きする
  （[2.2](#22-読み書きフロー) のエラーハンドリング方針、および `last_compress_format` と
  同じ理由）。**欠けた項目・未知の綴りは、その項目だけ**既定へ倒す。
- 並び順＝保存順で、それがドロップダウンの並び順になる。同名で保存すると**その位置のまま**
  中身が差し替わる（末尾へ移動しない）。
- 名前は前後の空白を落として比較し、**大文字小文字は区別する**（利用者が付けた表示名なので
  `Photos` と `photos` は別物とする）。
- 名前の無い登録と、同名が複数ある登録（手で書けば作れる）は読み込み時に畳む。ただし
  **畳んだ結果を書き戻すのは利用者が保存・削除したときだけ**で、ダイアログを開いただけでは
  原本に触らない。
- **[パターンマークのプリセット](#125-パターンマークのプリセットmark_pattern_presets)・
  [保存可能フィルターのプリセット](#133-保存可能フィルターのプリセットsaved_filters)とは器を共有しない。**
  3 者に共通するのは「名前」だけで、中身は互いに無関係である。1 つの配列へ混ぜると片方の
  スキーマ変更が他方の読み込みを巻き込む。名前付き一覧の作法（上記の 3 点）だけは揃うので、
  2 つ目の要求（#1487）が来た時点で `domain::named_presets` へ抽出した。

### 1.23 開くアプリの振り分け（open_rules）

`X`（実行）・Enter・ダブルクリック・右クリック「開く」でファイルを開くときのアプリを、ファイル名
パターンごとに指定する（#1358）。**Windows の関連付けは書き換えない**——`[[open_rules]]` は
関連付けの上から被せる表で、一致する行が無ければ #1358 以前とまったく同じ経路（置き場所の FS の
能力どおり）へ落ちる。

`LaunchRuleConfig`（`[[open_rules]]` の 1 要素。`[[viewer.rules]]` と**同じ型**）:

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `patterns` | `Option<String>` | 対象のファイル名パターン。マスク（`*` / `?` を含む書き方）なら `;` 区切りで複数書ける |
| `command` | `Option<String>` | この行に一致したときの**1 つ目**の前置き。書き方は `[viewer] command` と同一 |
| `commands` | `Option<Vec<String>>` | **2 つ目以降**の前置き（#1919）。`command` の後ろへ並ぶ。合わせて 2 件以上になる行は、開くときに選択メニューが出る。未設定と空配列は同じ意味（書き出しではキーごと消える） |

```toml
[[open_rules]]
patterns = "*.md;*.markdown"
command = '"C:\tools\marktext.exe"'
# 2 つ目以降を書くと、開くときにどれで開くかのメニューが出る（#1919）。
commands = ['"C:\Program Files\Microsoft VS Code\Code.exe"', 'notepad.exe']

[[open_rules]]
patterns = "*.log;*.txt"
command = '"C:\tools\largefileviewer.exe" -readonly'
```

- **解決順**は「先頭から見て最初に一致した行」。判定は `LaunchRules`
  （`src/application/launch_rules.rs`）が単独で持ち、ビューアーの振り分け（[1.6](#16-ビューアーviewer)）と
  **同じ表**である。パターンの読み方（`NameMatcher`・`m/…/` の正規表現・`;` 区切り・
  ワイルドカードなしは部分一致）もそこに書いたとおりで、`log` と書くと `catalog.txt` にも当たる。
- **一致した行が 2 件以上の前置きを持つなら、実行時に選択メニューが出る**（#1919）。並びは
  `command` → `commands` の順そのまま。
  - **「一致した行を全部集める」形にはしない。** パターンはワイルドカードを含まなければ
    部分一致なので、`log` の行と `*.txt` の行のように**互いに無関係な 2 行が同じ名前に当たる**
    ことが普通に起きる——集める形にすると、`catalog.txt` を開くたびに書いた覚えのない 2 択が
    出る。行の中に並べる形なら、選ばせたい組み合わせを書いたときだけメニューが出る。
  - 長さ超過（下記）の判定は**選んだ後**に候補ごとに行う。並べる前に落とすと「登録したはず
    のアプリがメニューに出ない」という、原因が読み取れない消え方になる。
  - メニューは**アクティブペインの一覧の左上**に出る（キーボードからも開くので、カーソル
    位置には出さない）。先頭 9 件には数字キーが振られる。`Esc` で閉じれば何も起動しない。
  - 候補が 64 件（コマンド id 帯の広さ）を超える分は載せず、**省略した件数をメニューに明示
    する**。
- **フォールバックの欄が無い**のがビューアーとの違い。`V` は専用の枠なので一致しなければ
  `[viewer] command` へ落ちるしかないが、こちらの落ちる先は Windows の関連付け＝設定の外側で、
  入力させる欄そのものが要らない。
- **外部プロセスへ OS のパスを渡せる項目にだけ効く。** クラウド・書庫の中・疑似 FS・ごみ箱・
  シェル名前空間の項目では振り分けを**引かずに**従来経路（Office URI / ブラウザー /「開く先が
  ありません」）へ落ちる。引いてしまうと、パターンには当たるのに渡すパスが無い、という起動
  できない組み合わせができる。
- `.lnk` / `.url` は**参照先を解決してから**この表を見るが、照合する名前は `.lnk` の置き場所で
  変わる。参照先がフォルダーならペイン内で遷移し（#1054 / #1055）、ファイルの場合は 2 つに分かれる。
  - **ローカル物理パス上の `.lnk`**（`FileTargetMode::ExecuteLink`）は `.lnk` 自体をシェルへ渡すので、
    照合するのは **`.lnk` の名前**。参照先を取り出して自前で起動すると `.lnk` が持つ引数・作業
    ディレクトリ・表示状態が失われる（`foo.exe --flag` を指すショートカットが単なる `foo.exe` の
    起動に化ける）ので、#1062 の設計をそのまま尊重する。`*.md` の行を書いても `report.md` への
    ショートカットは関連付けで開き、`*.lnk` の行を書けばショートカット自体を振り分けられる。
  - **リモート FS 上の `.lnk`**（`FileTargetMode::ExecuteTarget`）は `.lnk` をシェルへ渡せず解決後の
    ローカルパスを直接実行するため、照合するのは**参照先の名前**——この枝が開くのは参照先の
    ファイルそのものなので、一覧から直接開いたときと同じアプリでなければ説明が付かない。
- 組み立てたコマンドラインが `CreateProcessW` の 32,767 文字の上限を超えるときは、**関連付けへ
  落とさずトーストで知らせる**。落とすと「振り分けを書いたのに既定のアプリで開いた」になり、
  設定が効いていないのと区別が付かない（#1490 / #1384 と同じ規約）。
- `patterns` を欠く行と、**使える前置きが 1 件も無い行**は `AppConfig::open_rules()` が落とす
  （config からは消さない）。理由は [1.6](#16-ビューアーviewer) と同じ。判定を `command` の
  有無で行わないのは、`command` を空にして `commands` にだけ書いた行も開き先を持っているため
  （#1919）。
- 設定ダイアログで振り分けを全部消すと `open_rules = []` として保存される（キーごと消すと旧値が
  残ってしまうため）。
- フォルダーには効かない。`X` でフォルダーにカーソルがあるときはその中へ移動する（[コマンド仕様の
  「ファイルの実行」](commands.md#ファイルの実行)）ので、そもそもこの表を引く経路に入らない。
- **書庫（`FileType::Archive`）に効くのは `X` だけ。** Enter / ダブルクリック / 右クリック「開く」は
  書庫の**中へ入る**（`listview_notify_handler` / `navigation` の活性化経路）ので `open_file_item` を
  通らない。`X` は「実行」であって中へ入るのは活性化側の役目、という #1718 以来の切り分けが
  そのまま効いている。したがって `patterns = "*.zip"` の行は `X` でだけ働く。

実装: `src/application/launch_rules.rs`（振り分けの表。ビューアーと共有）・
`src/infrastructure/external_app_launch.rs`（コマンドラインの組み立てと起動。ビューアー / エディターと共有）・
`src/presentation/windows/window_state/file_execute_controller.rs`（判定は `open_rule_action`。
呼ぶのは `launch_by_open_rule` の 1 か所で、そこへ入る経路は `open_directly`（`X` / Enter /
ダブルクリック / 右クリック「開く」）と、リモート FS 上の `.lnk` の参照先を直接実行する
`handle_shortcut_resolved` の枝（#1062）の 2 つ）・
`src/presentation/windows/window_state/open_with_menu.rs`（2 件以上のときの選択メニュー、#1919）・
`src/presentation/dialogs/settings_dialog/category/panel_open.rs`（設定 UI）・
`src/presentation/dialogs/launch_rule_edit_dialog.rs`（振り分け 1 件の編集。ビューアーと共有）。

### 1.24 交互行色（alternating_rows）

詳細（List）表示で **1 行おきに薄い帯を敷き**、横に長い行を目で追いやすくする（#1430）。
`[theme]` セクションのキーで、セクションごと無い設定ファイルは既定（敷かない）として扱う。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `alternating_rows` | `bool` | 帯を敷くか。未設定は**無効**（オプトイン） |
| `alternating_row_light` | `Option<String>` | ライトテーマでの帯の色（`"#RRGGBB"`）。未設定はトークンからの導出色 |
| `alternating_row_dark` | `Option<String>` | ダークテーマでの帯の色。形式は同上 |

```toml
[theme]
alternating_rows = true
alternating_row_light = "#F0F0F0"
alternating_row_dark  = "#353535"
```

- **既定はオフ。** 現行の見た目を変えずに済むオプトインにしてある（#1429 と同じ判断）。
  ON/OFF は設定ダイアログの「表示 › 一覧」にチェックボックスがあり、色の微調整は `config.toml` を
  直接編集する（`file_colors` の色上書き・`[panes] inactive_opacity` と同じ扱い）。
- **適用は詳細（List）表示だけ。** グリッドはセルが格子に並ぶので「1 行おき」に対応する単位が
  無く、ツリーは階層をインデントで読ませる場所なので、1 行おきの帯は親子関係と無関係な縞を
  重ねるだけになる（File Pilot も list / column view に限り grid view を外している）。
- **ハイコントラスト表示中は、この設定に関わらず敷かない**（#905 / #865 / #1429 と同じ判断）。
  色の上書きを書いてあっても同じ——システムの想定外の色を混ぜない。
- 色を書かなければ `ColorTokens::list_alternating_fill`（コンテンツレイヤーへ
  `SubtleFillColorSecondary` を 1 枚重ねた色）を使う。**ライトはわずかに暗く・ダークはわずかに
  明るく**なり、既定アクセントで `#F0F0F0`（地 `#F9F9F9`）/ `#353535`（地 `#282828`）。
  アクセントには追随しない（帯は無彩色の薄膜で、アクセントの淡色を使う選択・hover とは別系統）。
  帯は hover より弱い——ただし**無彩色のアクセントでは差が 1/255 まで詰まり、実質は同値**
  （#1430 の時点では hover が白へ潰れて逆転していた。#1937 で `accent_wash` に色味の下限を
  入れて解消。下限は HSV 彩度が 60% を割るアクセント全般に効くので、色味があっても淡色の
  実値は動く）。
  詳細と実測値は [ListView 仕様の「描画」](../ui/listview.md#9-drawing)。
- 色は文字列で持ち、**読めない綴りはそのキーだけを捨てて**導出色へ落ちる（`file_colors` と
  同じ理由——型で持つと値 1 つの誤りで `AppConfig` 全体のデシリアライズが失敗し、
  `ConfigRepository::load` が設定をまるごと既定へ戻す）。
- `alternating_rows` が `Option<bool>` ではなく素の `bool` なのは、`skip_serializing_if` を
  持たないこのセクションでは**必ず書き出される**ため。オンからオフへ戻したときにキーごと
  消えて旧 `true` が生き残る事故（#1429 が `Some(false)` を明示的に書いて避けているもの）が、
  型の側で起こり得なくなる。
- **`[theme]` は 3 つのパネルが書く唯一のセクション**（テーマ＝モードと描画効果／フォント＝
  `font_family` と `font_size`／表示＝交互行色）。3 つとも既存の値を読んでから自分のキーだけを
  差し替える（clone-modify-write）ので、保存順に関わらず値は失われない。**次にここを触る人は
  この 3 つを数え直すこと**——安全性の根拠が列挙である以上、列挙が 1 つ欠ければ主張は未検証に
  なる。パネルは全カテゴリぶんが `on_create` で作られ、表示していないパネルも OK で
  `write_to_config` が走る。
- 反映は値を [`Theme`] が運ぶことで済む。ビューを作る `ItemListView::new` とテーマを当て直す
  `ItemListView::apply_theme` が**どちらも `&Theme` を受け取る**ため、ビューの生成・テーマ
  再適用・設定変更（`Theme` ごと作り直される）・ハイコントラスト切替がすべて自動で覆われる。
  値を別経路で配ると、新しく作ったタブだけ設定が効かないまま残る。
- 重なりの優先順位（選択・hover・カーソル行との関係）は
  [ListView 仕様の「描画」](../ui/listview.md#9-drawing)。

実装: `src/domain/config.rs`（`ThemeConfig` の 3 キー）・
`src/presentation/theme/color_tokens.rs`（`list_alternating_fill` の導出）・
`src/presentation/theme.rs`（`Theme::alternating_row_fill` — オフ / ハイコントラスト / 上書きの
掛け合わせ）・`src/presentation/itemviews/item_list_view/renderer.rs`（帯の描画と当たり判定）。

[`Theme`]: ../ui/theme.md
### 1.25 パターンマークのプリセット（mark_pattern_presets）

[パターンでマーク](commands.md#パターンでマーク)（`G`）の入力に名前を付けて登録し、
[プリセットでマーク](commands.md#プリセットでマーク)のポップアップから呼び出せるようにする（#1487）。

```toml
[[mark_pattern_presets]]
name = "画像だけ"
pattern = "-F *.jpg;*.png"

[[mark_pattern_presets]]
name = "連番の写真"
pattern = 'm/^img\d+\.jpg$/'
```

| キー | 型 | 意味 |
| --- | --- | --- |
| `name` | `Option<String>` | 一覧に出す名前。**空欄の登録は一覧に出さない**（選べない項目になるため） |
| `pattern` | `Option<String>` | `G` の入力欄へ打つのと同じ 1 行（スイッチ込み）。書式は[パターンでマーク](commands.md#パターンでマーク)を参照 |

**規約**

- **中身は解析結果へ分解せず、生の 1 行で持つ。** 書式を足したときに config のスキーマを
  追いかけずに済み、書式が読めない登録が 1 つあっても**一覧そのものは開ける**。読めるか
  どうかは呼び出して確定したときに判定し、トーストで知らせる。
- 名前の扱い（並び順＝保存順・同名はその位置のまま上書き・前後の空白を落として大文字小文字は
  区別する・名前の無い登録と同名の重複は読み込み時に畳む）は
  [一括リネームのプリセット](#122-一括リネームのプリセットbatch_rename_presets)と**同一**で、
  実装も `domain::named_presets` を共有する。**器（config の配列）だけが別**である。
- 一括リネームのプリセットと違い、登録・削除・並べ替えは**設定ダイアログ**（「マーク > プリセット」）で行う。`G` の入力欄は Omnibar の 1 行しかなく、登録用の欄を並べる場所が無いため。
- 畳んだ結果を書き戻すのは利用者が設定ダイアログで OK を押したときだけで、`G` を押しただけでは
  原本に触らない。

### 1.26 詳細表示の列（columns）

詳細表示の列の共通設定（#1829 / #1422）。セクションごと無い設定ファイルは既定（保存済みの
列幅で開き、幅が足りなければ優先度の低い列を隠す）として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `auto_fit` | `Option<bool>` | 表示中の全列を常に内容の幅へ合わせ続けるか。未設定は**無効**（オプトイン） |
| `auto_hide` | `Option<bool>` | ペインの幅が足りないとき、優先度の低い列から自動で隠すか（#1422）。未設定は**有効** |

```toml
[columns]
auto_fit = true
auto_hide = false
```

- **`auto_fit` の既定はオフ。** 現行の見え方（保存済みの列幅で開く）を変えない方向なので、減光 `panes`・
  即時フィルター `filter` と同じオプトインにしてあります。設定ダイアログの「表示 › 一覧」に ON/OFF の
  チェックボックスがあります。
- **フォルダー個別（`folder_views`）ではなくアプリ全体**です。この設定の価値は「開いた先で毎回
  合っている」ことなので、フォルダーごとに入れて回るなら[明示操作のオートフィット](../ui/listview.md#autofit-1499)
  （列境界のダブルクリック / ヘッダー右クリック、#1499）で足りてしまい、設定として分けた意味が
  消えます。並べ替えの `sort` がアプリ全体である理由と同じ形の判断です。
- **on のあいだ、列幅は config へ書かれません。** オートフィットの結果もヘッダードラッグで変えた
  幅も `ViewProperties.column_widths` へは載りません（`stage_pending_widths` が止める）。書いて
  しまうと、開いたフォルダーの数だけ「最後に見たときの内容幅」が溜まり、off へ戻した利用者に
  身に覚えのない幅が残ります。off の間に保存した幅は無傷で、off に戻すとそのまま復活します
  （設定ダイアログで off にした瞬間に、開いている全タブへ解決済みの保存幅を引き直します）。
- 合わせ直す契機と負荷の測定値は[一覧ビュー仕様](../ui/listview.md#always-autofit-1829)に
  あります。
- **`auto_hide` は既定オン**です。隠すのは描画だけで、手動の列の表示/非表示
  （`folder_views` の `visible_columns`）は書き換えません。オフにすると、従来どおり右端の列が
  ペインの外で切れます。判定規則と優先度は[一覧ビュー仕様](../ui/listview.md#automatic-hiding-of-columns-1422)に
  あります。

実装: `src/presentation/itemviews/item_list_view/autofit.rs`（フラグ・印・デバウンス・実行）・
`src/presentation/itemviews/item_list_view/auto_hide.rs`（自動非表示のフラグと判定）・
`src/presentation/windows/window_state/view_settings_controller.rs`（`apply_auto_fit_columns` /
`apply_auto_hide_columns`）。

### 1.27 ユーザーコマンド全体の設定（user_command）

登録によらずユーザー定義外部コマンド全体に掛かる設定（#1345）。セクションごと無い旧 config は
既定として扱う。

**登録の配列（[1.7](#17-ユーザー定義外部コマンドuser_commands)）とは別のセクションである。**
`[[user_commands]]` は配列なので、登録によらず全体へ掛かる値を置く場所が無い。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `confirm_threshold` | `Option<i64>` | 起動が**この回数以上**になるなら起こす前に確認する。未設定は既定 10 回、`0` は確認しない。読み出し時に 0〜100000 へクランプする |

```toml
[user_command]
confirm_threshold = 10
```

- 数えるのは**起動回数**であって対象の件数ではない。この関門が守るのは「N 個のプロセスが
  一斉に立ち上がる」事故で、`$MF`（1 プロセスへ N 引数）は件数が伸びてもプロセスは 1 つ＝
  事故の形が別である。`$MF` へ関門を掛けるかは #1371 で「趣旨が違うので別 Issue」と判断済み
  なので、ここでは 1 回と数える。`[editor]` の `confirm_threshold`
  （[1.21](#121-エディターeditor)）が**ファイルの件数**を数えるのとは意図的に違う。
- 既定値と上限は `[editor]` と**同じ定数を共有する**（`DEFAULT_LAUNCH_CONFIRM_THRESHOLD` /
  `MAX_LAUNCH_CONFIRM_THRESHOLD`）。守っているものが同じ（一度に起こす外部プロセス）なので、
  片方だけ別の既定にすると「`E` では訊かれたのにユーザーコマンドでは訊かれない」という説明の
  付かない差になる。
- 型が `i64` なのは `[editor]` と同じ理由で、負値や桁違いの値を書かれても**このキーだけを**
  クランプで吸収するため。狭い型にすると範囲外の 1 行で `AppConfig` 全体のデシリアライズが
  失敗し、設定がまるごと既定へ戻る。
- 閾値は**起動の判定側で読んで計画に載せる**。起動する側で読み直すと、判定と関門が別々の
  世代の設定を見うる（`[editor]` の `EditPlan` と同じ）。
- 確認は**投函してから**開く（#1957）。押した時点で起動の計画は確定しているので、配送先は
  訊いて起こすだけで `WindowState` を要らない。

実装: `src/domain/config.rs`（`UserCommandOptionsConfig` と読み出しのクランプ）・
`src/presentation/windows/window_state/user_command_controller.rs`（`LaunchPlan` が閾値を
計画へ載せて運ぶ）・
`src/presentation/dialogs/settings_dialog/category/panel_user_commands.rs`（入力欄）。

### 1.28 タブを閉じたあとの落とし先（close_tab_focus）

アクティブタブを閉じたあと、どのタブをアクティブにするか（#1992）。`[window]` セクションの
`close_tab_focus` に綴りで持つ。未設定・未知の値はいずれも `"right"`＝**従来の挙動**。

| 値 | 落とし先 |
| --- | --- |
| `"right"`（既定） | 右（後ろ）で最初に残るタブ。無ければ左へ回る |
| `"left"` | 左（手前）で最初に残るタブ。無ければ右へ回る |
| `"first"` | 残っているタブのうち最も先頭に近いもの |
| `"last"` | 残っているタブのうち最も末尾に近いもの |
| `"recent"` | 直前にアクティブだったタブ（活性化履歴が新しい順で最初に残るもの） |

```toml
[window]
close_tab_focus = "recent"
```

- **選ぶのは「残っているタブ」だけ。** 一括クローズ（他 / 左 / 右をすべて閉じる）では基準の
  隣も一緒に消えるので、「右のタブ」は *右で最初に**残る**タブ* を意味する。
- **左右は互いにフォールバックする。** 末尾のタブを閉じたら「右」でも左へ回る（回らないと
  落とし先が無くなる）。この折り返しが #1992 以前からの既定の挙動そのもので、`"right"` は
  それを名前で選べるようにしただけである。
- **`"recent"` だけがセッション内の状態を要る。** ペインごとに「タブがアクティブになった順」を
  `Pane::activation_history`（`Tab::view_id` の列）で持つ。index ではなく同一性で持つのは、
  並べ替えと削除で番号が動くため。**config へは保存しない**ので、起動直後は履歴が復元した
  アクティブタブ 1 件だけになり、そこで閉じると `"right"` の規則へ倒れる。
- **落とし先を決めるのは 1 か所**（`tab_ops::next_active_after_close`）で、閉じる経路 2 本
  ——コマンド / キー（`tab_ops::close_tabs`）と帯のクリック
  （`PaneLifecycleController::close_tab`）——が同じ関数を通る。`Pane::remove_tab` の丸め込みは
  範囲を保つだけで落とし先を選ばない。
- 設定は**閉じるたびに読む**（`window.new_tab_location` と同じ規約）。設定ダイアログで変えた
  直後の 1 回から効く。

実装: `src/domain/config.rs`（`CloseTabFocus` と `AppConfig::close_tab_focus`）・
`src/presentation/keyboard/tab_ops.rs`（`next_active_after_close`）・
`src/presentation/components/pane.rs`（活性化履歴）・
`src/presentation/windows/window_state/pane_lifecycle_controller.rs`（帯のクリック経路）・
`src/presentation/dialogs/settings_dialog/category/panel_tab.rs`（ラジオボタン）。

### 1.29 新規タブの挿入位置（new_tab_position）

新規タブをタブ列のどこへ挿すか（#1994）。`[window]` セクションの `new_tab_position` に
綴りで持つ。未設定・未知の値はいずれも `"end"`＝**従来の挙動**。綴りの解釈は
`AppConfig::new_tab_position` 1 か所が持つ。

| 値 | 挿入位置 |
| --- | --- |
| `"end"`（既定） | タブ列の末尾 |
| `"adjacent"` | アクティブタブの右隣 |

```toml
[window]
new_tab_position = "adjacent"
```

- **入口を問わず一律に効く。** `Ctrl+Insert` / タブバーの + / IPC 起動 / 「新しいタブで開く」
  （#1418）/ タブの複製（#1993）のどれで増えたタブも同じ規則に従う。開く**場所**の設定
  `new_tab_location` が `open_new_tab_in_pane` の経路（`Ctrl+Insert` / + / メニュー）だけを
  対象にしているのとは違い、挿入位置は「増えたタブがどこに現れるか」の一貫性を優先している。
- **起動時のタブ復元（#1472）は対象外。** 復元は保存された並びをそのまま戻すのが仕事で、
  構造としても復元だけが末尾固定の `Pane::add_tab` を通り、位置設定を読む
  `Pane::add_tab_positioned` を経由しない。
- **`"adjacent"` で同じタブから連続して開いた分は開いた順に右へ並ぶ。** 毎回基準タブの隣へ
  挿すと逆順になるため、直前に挿したタブを覚えて右へ続ける「連鎖」を持つ。連鎖は次の
  いずれかでやり直す: 基準タブが変わった／連鎖先が閉じられた／連鎖先が基準タブより手前へ
  動かされた。
- **連鎖は入口で分けない。** 背景タブ・前面タブ・複製が混ざっても、同じ基準タブから開いた
  ものは開いた順に並ぶ。読むときだけ連鎖を見て更新しない経路を作ると、その次に同じタブから
  開いたタブが**先に開いたタブより左**へ入り、逆順がそのまま戻る。前面で開く経路は開いた
  タブへ移るので、次に開くときは基準がそのタブになり自然に連鎖がやり直しになる。
- 基準タブは**アクティブタブ**。ただしタブの複製だけは**押したタブ**が基準になる
  （右クリックメニュー（#1734）は非アクティブなタブを押せるため）。
- 設定は**開くたびに読む**（`window.close_tab_focus` と同じ規約）。設定ダイアログで変えた
  直後の 1 回目から効く。

実装: `src/domain/config.rs`（`NewTabPosition` と `AppConfig::new_tab_position`）・
`src/presentation/components/pane.rs`（`add_tab_positioned` / `adjacent_insert_index`）・
`src/presentation/keyboard/tab_ops.rs`・
`src/presentation/windows/window_state/navigation_controller.rs`。

### 1.30 プレビュー（preview）

[プレビューのファイル送り](commands.md#プレビューのファイル送り)（#1408）がフォルダーの端まで
送ったとき、隣のフォルダーへ続けて閲覧するかと、[スライドショー](commands.md#プレビューのスライドショー)
（#2015）の自動送りの間隔、自動読み込みの除外パターン（#1471）。セクションごと無い設定ファイルは
既定（フォルダーの端で止まる・5 秒間隔・除外なし）として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `advance_across_folders` | `Option<bool>` | フォルダーの端まで送ったとき、隣のフォルダーへ続けて閲覧するか。未設定は**無効**（オプトイン） |
| `slideshow_interval_secs` | `Option<i64>` | スライドショーの自動送りの間隔（秒）。未設定は **5**。1〜3600 の範囲へ丸める |
| `excludes` | `Option<Vec<String>>` | 選んでも自動では読み込まないファイルのパターン（`*` / `?` / `[...]`）。未設定は除外なし |

```toml
[preview]
advance_across_folders = true
slideshow_interval_secs = 3
excludes = ['\\*', 'L:\*', '*.iso']
```

- **既定は false。** 送りがペインの現在フォルダーを変える（履歴も積む）方向の変更なので、
  移動の既定動作 `navigation`・即時フィルター `filter` と同じオプトインにしてあります。
- true にすると、フォルダーの端に達したとき隣のフォルダーへ続けて閲覧します。false（未設定を
  含む）では端で止まり、トーストで知らせます。
- 設定ダイアログの「プレビュー」カテゴリからも切り替えられます。
- `slideshow_interval_secs` は範囲外の値（0 や負数、3600 超）を書いても設定ファイル全体は
  捨てられず、読み出し時に 1〜3600 へ丸めます（`[panes] inactive_opacity` と同じ規約）。
  スライドショーの開始のたびに読むので、走行中に変えた値は次に始めたときから効きます。
  設定ダイアログの「プレビュー」カテゴリの数値欄からも編集でき、空欄にすると既定へ戻ります。
- `excludes`（#1471）の各要素は、区切り（`\` `/`）かドライブの `:` を含めば**場所**、含まなければ
  **名前**として読みます。
  - 場所: `\\*`（ネットワーク上のすべて）・`L:\*`（ドライブ丸ごと）・`C:\work\big`（そのフォルダー
    自身と配下）。照合規則は自動更新の除外 [`[watch] excludes`](#114-自動更新watch) と同じです。
    書庫の中のファイルは、書庫ファイル（ネストしていれば最外の実体）の場所でも照合するので、
    `L:\*` は L: 上の書庫の中身にも効きます。クラウドでは各ファイルシステムの内部パス
    （`gdrive://*` など）に当たります。
  - 接続型（SFTP / FTP・FTPS / WebDAV / S3）のファイルは、サーバー上のパス（`/home/alice/a.txt`）と、
    アドレスバーに出る接続先つきの URL（`sftp://alice@nas.local:22/home/alice/a.txt`）の両方で
    照合します（#2435）。URL は常にポートを含み、ユーザー名があれば `ユーザー@` を含むので、
    サーバー単位で外すには `sftp://*@nas.local:*`（ユーザー名の無い接続なら `ftp://nas.local:*`）と、
    ホスト名の直後に `:` を書きます。`*` は区切りもまたぐため、`sftp://*nas.local*` のように
    書くと `nas.local2` のような別ホストや、パスに同じ文字列を含む別サーバーのファイルにも当たります。
    `sftp://nas.local/*` はポートが無いのでどこにも当たりません。スキームごと外すときは
    `sftp://*` と書きます。スキームは `sftp` / `ftp` / `ftps` / `webdav` / `davs`（HTTPS の WebDAV）/
    `s3` / `s3http` で、`webdav://*` は `davs://` の接続には効きません。パスだけの `/home/*` は
    従来どおりすべての接続先の同名パスに当たります。
  - 名前: `*.pdf` / `*.iso`。ファイル名全体と大文字小文字を無視して照合します。
- 除外に当たったファイルも、詳細（種類・サイズ・更新日時・属性）は一覧が持っている値で表示します。
  本文は、プレビューの右クリック「このファイルを読み込む」かコマンド `preview-load-excluded` で
  読み込みます。除外した場所のフォルダー情報では、アイコンも引きません（描画時の
  `SHGetFileInfoW` が低速な共有で待たされるため）。
- 設定ダイアログの「プレビュー」カテゴリの複数行の欄（1 行 1 件）からも編集できます。変えた
  除外は、いま表示しているファイルにも選び直さずに効きます。

実装: `src/domain/config.rs`（`PreviewConfig`・`AppConfig::preview_advance_across_folders`・
`AppConfig::preview_slideshow_interval_secs`）・`src/application/preview_exclusion.rs`（除外の解釈）・
`src/presentation/dialogs/settings_dialog/category/panel_preview.rs`（設定パネル）。

### 1.31 検索（search）

`search://` の実行（#651）。ローカルフォルダーの検索を、常駐している voidtools Everything の
索引で答えるかを決めます。セクションごと無い設定ファイルは既定（Everything を使う）として
扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `everything` | `Option<bool>` | Everything の索引を使うか。未設定は**有効** |

```toml
[search]
everything = true
```

- Everything が無い環境では効果がありません（索引が無ければ従来どおりの走査へ落ちます）。
  結果の集合は走査と同じで、Everything が索引しない場所（ネットワークドライブ・除外フォルダー）
  や索引で表せない条件（`content:` / `empty:folders` / `;` や `[` を含むワイルドカード）は
  自動的に走査へ切り替わります（`*.docx` のような単純なマスクは索引から答えます、#2217）。
- 設定ダイアログの「検索 > 索引」からも切り替えられ、そちらには常駐している Everything の版が
  表示されます。
- 詳細は `docs/dev/development/search_backends.md` の「Everything backend (#651)」を
  参照してください。

実装: `src/domain/config.rs`（`SearchConfig`・`AppConfig::everything_search_enabled`）・
`src/presentation/dialogs/settings_dialog/category/panel_search.rs`。

---

### 1.32 常駐運用（resident）

閉じる・最小化でウィンドウを壊さずタスクトレイへ格納するか（トレイアイコンを出すか）と、
前面化するグローバルホットキーを決めます（#1441）。セクションごと無い設定ファイルは既定
（トレイ格納なし・ホットキーなし）として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `tray` | `Option<bool>` | ×ボタンと最小化でウィンドウを閉じずタスクトレイへ格納するか。未設定は**無効** |
| `hotkey` | `Option<String>` | 前面化（主窓が前面のときはトレイへ格納）するグローバルホットキーの chord 文字列（`[keybindings]` と同じ書式。`Ctrl` か `Alt` を含み、`Shift` は併用のみ）。未設定・空文字列は登録しない |

```toml
[resident]
tray = true
hotkey = "Ctrl+Shift+F9"
```

- Windows サインイン時の自動起動（スタートアップ登録）は**この `[resident]` セクションに
  持ちません**。真実は `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` の値 `NextFiler`
  （実行ファイルの絶対パスを引用符で囲んだものに `--tray` を添えたもの）の有無そのもので、
  設定パネルが `StartupRegistrar` 越しに直接読み書きします。config へ書くと「config の値」と
  「実際に登録されているか」がズレうる（他アプリの体験と同じくタスクマネージャーからも切り替え
  られるため）ので、config はこの状態を持たず追随もしません。タスクマネージャーの「スタートアップ
  アプリ」で無効化された状態は `StartupApproved` 側の印であり、これとは別に管理されます。
- コマンドラインスイッチ `--tray`（`single_instance::TRAY_SWITCH`。`Run` 値と
  `command_from_args` の単一ソース）は、起動時に**トレイアイコンを実際に出せたか**
  （`resident::apply` を最初のウィンドウを建てる前に呼んだ結果）で最初のウィンドウを隠したまま
  建てるかを決めます（`single_instance::first_window_starts_hidden`）。config の `tray` フィールド
  そのものでは判定しません——サインイン直後にタスクバーが無く `Shell_NotifyIconW(NIM_ADD)` が
  失敗したとき、戻す手段の無い隠れた窓を作らないためです。もう 1 つの条件は**最初のウィンドウに
  開く場所が指定されていない**こと——`--tray --new-window <path…>` はパス群が最初のウィンドウの
  タブ列へ消費されて IPC の前面化（`bring_to_front`）を通らないので、隠すと開けと言われた場所を
  持った窓が出てきません。アイコンを出せなかった（`tray` が有効なのに）なら `warn`、`tray` が
  無効・開く場所がある場合は `info` のログを 1 行出して通常起動（ウィンドウを表示）へ倒れます。
  隠したまま建てる窓の最大化は `SetWindowPlacement` の `showCmd` でなく `WS_MAXIMIZE` スタイルで
  持たせ、復帰時に最大化のまま出します。保存位置がどのモニターにも載っていなかったときの
  「主モニター中央へ置き直す」（`center_window_on_primary`。最大化中なら `SW_RESTORE` で表示して
  しまう）は隠したまま建てる窓では行わず、OS が寄せた位置をそのまま使います。既にインスタンスが
  動いているときの `--tray` だけの起動（パス無し）は `single_instance::command_to_forward` が
  `None` を返して既存インスタンスへ何も送らず終了します（既存の窓を前面へ引き出さない）。パスを
  添えた `--tray <path…>` は通常どおり転送されます。スイッチを持たない古い `Run` 値は、設定
  ダイアログの OK のたびに今の実行ファイルで書き直される（上）ので、そこで `--tray` 付きへ揃います。
- トレイ格納が有効なとき、×・`Alt+F4`・`Esc` の終了確認・最小化はウィンドウを壊さず隠します
  （台帳には残る）。復帰はトレイアイコンのクリック・グローバルホットキー・トレイメニューの
  「開く」のいずれでも、隠れている窓を全部表示して最後にアクティブだった窓を前面化します。
  プロセスを終えるのはメニューバー「ファイル > 終了」とトレイメニューの「終了」だけです。
- グローバルホットキーは**往復**します（#2192）。主窓が前面（`GetForegroundWindow()` が台帳の
  主窓そのもの。モーダルダイアログやジョブ一覧が前面なら前面化側へ倒れます）で、かつトレイ
  アイコンが実際に出ているときに押すと、表示中の全窓をトレイへ格納します。格納の実体は
  `WM_CLOSE`・最小化と同じ `hide_to_tray`（config 保存つき）で、ホスト窓から各主窓へ
  `AppMessage::HideToTrayRequested` を投函し、受け側が `CloseDisposition` を引き直してから
  通します（投函から配達までの間にアイコンが消えていれば隠しません）。モーダルダイアログに
  押さえられている窓（`IsWindowEnabled` が偽。多窓で前面でない窓が上書き確認等を出したまま）も
  受け側が除きます——× / 最小化と違って投函は無効化された窓にも届くので、隠すとダイアログだけが
  画面に浮きます。格納が無効なとき、または
  主窓が前面でないときは前面化のみで、隠すと戻す手段が無い窓を作ることはありません。トレイ
  アイコンのクリックとトレイメニューの「開く」は往復させず、常に前面化です。判定は
  `resident::HotkeyAction::decide`。
- `hotkey` は `RegisterHotKey` で OS に登録するため、アプリのどの窓より手前で奪われます。
  検証は `[keybindings]` と同じパーサと予約述語（インクリメンタルサーチの修飾キー+英字——既定は `Shift`+英字と `Ctrl+Shift`+英字——・`Alt+F4` 等は不可）に加えて
  「`Ctrl` か `Alt` を含む」ことを要求し（`Shift` だけの chord は OS 全体から大文字・記号の
  入力を奪うので不可。設定パネルの hotkey コントロールも `HKCOMB_NONE | HKCOMB_S` で同じ
  2 形を拒む）、config に書ける名前を持たないキー（テンキー・OEM 記号）も通しません。既定値は
  ありません。他のアプリが同じ chord を握っていて `RegisterHotKey` が失敗した場合や、手書きの
  値が検証を通らない場合は、設定ダイアログからの変更・起動時のどちらもトーストで知らせます
  （起動時は `AppMessage::ResidentApplyFailed` をループ開始前に積む）。
- トレイ格納は**アイコンが実際に出ているとき**だけ効きます。サインイン直後などタスクバーが
  無く `Shell_NotifyIconW(NIM_ADD)` が失敗したときは、× は従来どおり閉じ（戻す手段の無い
  隠れた窓を作らない）、エクスプローラーの `TaskbarCreated` で出し直せた時点から格納が効きます。
  出せなかったこともトーストで知らせます。
- 格納（隠す）のときも `WM_DESTROY` と同じく config を保存します。×／最小化を押した時点の
  配置とタブ列を「閉じた」状態として残すためで、最大化の判定は隠れた窓でも残る
  `WS_MAXIMIZE`（`IsZoomed`）で見ます。格納したまま Windows をサインアウト／シャットダウン
  した場合は `WM_ENDSESSION` でも保存されます（#2194。隠れている窓も台帳にある限り対象）。
- 反映は起動時と設定変更時の両方から `resident::apply` を通り、**冪等**（前回反映した状態との
  差分だけを OS へ反映）です。詳細は [4. 設定変更の UI 反映経路](#4-設定変更の-ui-反映経路)。

実装: `src/domain/config.rs`（`ResidentConfig`・`AppConfig::tray_enabled`・
`AppConfig::global_hotkey`）・`src/infrastructure/startup_registration.rs`・
`src/presentation/windows/resident.rs`・`src/presentation/windows/resident/host.rs`・
`src/presentation/windows/resident/tray_menu.rs`・
`src/presentation/keyboard/global_hotkey.rs`・
`src/presentation/dialogs/settings_dialog/category/panel_startup.rs`。

### 1.33 保存可能フィルターのプリセット（saved_filters）

即時フィルター／検索の条件式に名前を付けて登録する器（#1451）。呼び出し側は 4 つ——
「プリセットで絞り込み」ポップアップの下段（即時フィルター）・`search-saved-filter`（現在の
フォルダーからの検索）・`copy-filtered` / `move-filtered`（条件に一致するものだけを運ぶ）・
`delete-filtered`（条件に一致するファイルだけをごみ箱へ送る, #2240）。
詳細は [コマンド](commands.md)。

```toml
[[saved_filters]]
name = "大きい画像"
query = "*.jpg size:>=1MB"

[[saved_filters]]
name = "最近の更新"
query = "after:2026-01-01"
```

| キー | 型 | 意味 |
| --- | --- | --- |
| `name` | `Option<String>` | 一覧に出す名前。**空欄の登録は一覧に出さない**（選べない項目になるため） |
| `query` | `Option<String>` | 即時フィルター／検索と同じトークン文法の条件式 1 行（[3. 検索・絞り込み](../features.md#3-検索絞り込み)のトークン文法参照） |

**規約**

- **中身は解析結果へ分解せず、生の 1 行で持つ。** [パターンマークのプリセット](#125-パターンマークのプリセットmark_pattern_presets)
  と同じ理由——書式を足したときに config のスキーマを追いかけずに済み、書式が読めない登録が
  1 つあっても**一覧そのものは開ける**。書式の妥当性は呼び出して `ItemCondition` /
  `SearchQuery` が判定したときに確定する。
- 名前の扱い（並び順＝保存順・同名はその位置のまま上書き・前後の空白を落として大文字小文字は
  区別する・名前の無い登録と同名の重複は読み込み時に畳む）は
  [一括リネームのプリセット](#122-一括リネームのプリセットbatch_rename_presets)と**同一**で、
  実装も `domain::named_presets` を共有する。**器（config の配列）だけが別**である。
- 登録・削除・並べ替えは**設定ダイアログ**（「フィルター > プリセット」）で行う。即時
  フィルター／検索の入力欄は Omnibar の 1 行しかなく、登録用の欄を並べる場所が無いため。
- 畳んだ結果を書き戻すのは利用者が設定ダイアログで OK を押したときだけで、フィルター／検索を
  実行しただけでは原本に触らない。

実装: `src/domain/config.rs`（`SavedFilterConfig`）・`src/domain/named_presets.rs`・
`src/presentation/dialogs/settings_dialog/category/panel_saved_filters.rs`（設定 UI）。

---

### 1.34 マウスジェスチャ（mouse_gestures）

一覧・ツリー（`ItemListView`）の余白（既定。`on_items = "gesture"` なら行の上も）で右ボタンを
押したまま上下左右へ動かした方向列に、コマンドを割り当てます（#1436）。セクションごと無い
設定ファイルは既定（有効・L/R/U の既定割当・行の上は右ドラッグ優先）として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `enabled` | `Option<bool>` | マウスジェスチャを有効にするか。未設定は**有効** |
| `on_items` | `Option<String>` | 行の上で右ボタンを押したときの既定動作。`"drag"`（既定・従来どおり右ドラッグ D&D）／`"gesture"`（行の上もジェスチャにする。その場合、行の上からの右ドラッグ D&D はできない）。未設定・未知の値は `"drag"` |
| `bindings` | `Option<BTreeMap<String, String>>` | ジェスチャ表記（`"L"` / `"UD"` 等、`U`/`D`/`L`/`R` の並び）→ コマンド名のマップ。既定の割当へ重ねる |

```toml
[mouse_gestures]
enabled = true
on_items = "drag"

[mouse_gestures.bindings]
"L" = "go-back"
"R" = "go-forward"
"U" = "go-up"
"LR" = "refresh"
```

- **既定の割当は `L` = 戻る（`go-back`）・`R` = 進む（`go-forward`）・`U` = 上へ（`go-up`）の
  1 画ずつ**です。`bindings` は既定へ**重ねます**——同じジェスチャ表記を書けば上書き、値を
  空文字列にすればその既定を外せます。書いていないジェスチャは既定のまま。
- **ジェスチャ表記は `U`/`D`/`L`/`R` の並びで、同じ向きの連続（`"LL"`）は書けません**——認識器
  （[`GestureTracker`](../../../../src/domain/mouse_gesture.rs)）が同方向の続きを 1 画にまとめる
  ため、その形は絶対に生成されず、手打ちの誤りとみなして無視します。空文字列・`U`/`D`/`L`/`R`
  以外の文字を含む表記も同様です。
- **コマンド名の解決は [`[keybindings]`](keyboard.md) と共通**です
  （内蔵コマンド名・エイリアス・旧名の順で引き、無ければ `[[user_commands]]` のエイリアスとして
  解決します）。解決できないコマンド名・パースできないジェスチャ表記は、そのエントリだけを
  `log::warn!` して無視し、起動を妨げません。
- **判定距離は 96DPI で 24px**（`domain::mouse_gesture::DEFAULT_STROKE_PX_96DPI`、DPI に比例して拡大）で、大きい軸の
  向きを 1 画として採ります。**1 画も成立せずに離すと通常の右クリック**（押下点でコンテキスト
  メニュー）、**1 画以上あって割当が無ければ何もしません**（メニューも出しません）。
- **押下位置がドラッグ候補の行（チェックボックス・展開 glyph・`..` 以外の行）なら、既定
  （`on_items = "drag"`）では右ドラッグ（D&D）を優先し、ジェスチャは始まりません。**
  `on_items = "gesture"` にすると行の上の押下もジェスチャへ回り、その代わり行の上からの右ドラッグ
  D&D ができなくなります（余白からの右ドラッグはどちらの設定でも元々ありません）。
- **割当が 1 件も残らなければ（既定を全部空文字列で外した場合も）、`enabled = true` のままでも
  ジェスチャは始まらず**、右ボタンは従来の経路（行の上は右ドラッグ、余白は既定処理のメニュー）に
  戻ります。
- **一覧専用（`Scope::List`）のコマンドはツリーでは、ツリー専用（`Scope::Tree`）は一覧では引きません**
  （`[keybindings]` で「一覧専用の操作はツリーでは何も起きない」のと揃える）。その場合は割当が
  無いのと同じく何も起きず、軌跡チップにも「（未割り当て）」と出ます。ユーザー定義コマンドは
  どちらでも効きます。
- 素早く押し直した 2 回目（`CS_DBLCLKS` の下での `WM_RBUTTONDBLCLK`）も押下と同じに扱います。
- **途中で取り消すキー（Esc 等）はありません**。割当のある向きへ動いてしまったら、割当の無い
  向きへさらに動かしてから離せば何も起きません。
- 追跡中はインフォチップと同じ窓（軌跡チップ）に、確定した方向列（矢印）と割り当てコマンド名
  （無ければ「（未割り当て）」）を出します。
- タブバー・パンくず等はこの機能の対象外です（一覧・ツリーの `ItemListView` だけ）。
- 設定は起動時と、設定ダイアログの OK・設定の読み込み（`SettingsChanged`）で読み込み直します
  （`binding::reload_from_config`。`[keybindings]`・ダブルクリック・`[incremental_search]` と
  同じ 1 つの実効値としてまとめて差し替わる、#1409）。ファイルは監視しません。

実装: `src/domain/mouse_gesture.rs`（`Gesture` / `GestureTracker`、Win32 非依存の認識器）・
`src/presentation/keyboard/binding/merge.rs`（`resolve_gestures`＝既定へ `bindings` を重ねる解決）・
`src/presentation/itemviews/item_list_view/gesture.rs`（右ボタン押下の追跡・軌跡チップ・実行の投函）。

---

### 1.35 差分ツール（diff）

「差分ツールで比較」（`compare-files`、[コマンド仕様](commands.md#差分ツールで比較)）が 2 件を渡す
外部ツールの明示指定（#1382）。セクションごと無い config は「明示指定なし」で、WinMerge の自動検出に回る。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `command` | `Option<String>` | 差分ツールを起動するコマンドラインの**前置き**。未設定・空白のみは「明示指定なし」 |

```toml
[diff]
command = '"C:\Program Files\WinMerge\WinMergeU.exe" /u /e'
```

- `command` の書き方は[エディター](#121-エディターeditor)・[ビューアー](#16-ビューアーviewer)と
  **同じ規約**で、値は前置き。起動時にそのまま先頭へ置き、末尾へ引用符で囲んだ左・右の絶対パスを
  この順に 1 本ずつ足す。組み立てと起動は `src/infrastructure/external_app_launch.rs` を共有する。
  **引数の途中へパスを差し込む書き方（`-diff $F $O` 形式）は持たない**——必要な場合は
  [ユーザーコマンド](#17-ユーザー定義外部コマンドuser_commands)で登録する。
- **未設定のときの WinMerge 検出**: `%ProgramFiles%` / `%ProgramFiles(x86)%` / `%LOCALAPPDATA%\Programs`
  の `WinMerge\WinMergeU.exe` を順に探し、最初に見つかったものを `"<パス>" /u` で起動する
  （`/u` は最近使った項目へ載せない指定。ほかのオプションは好みが分かれるので付けない）。見る場所は
  ローカルディスクだけで、UI スレッドを止めない。検出結果は設定ダイアログの「差分ツール」パネルにも出る。
  どちらも無ければトーストで設定を案内する。
- 設定ダイアログで入力欄を空にすると `[diff]` ごと書かれなくなる（値が `command` 1 つだけなので、
  キーごと消えても旧値は残らない）。
- 例: Beyond Compare は `command = '"C:\Program Files\Beyond Compare 5\BComp.exe"'`、VS Code は
  `command = '"C:\Program Files\Microsoft VS Code\Code.exe" --diff'`。

実装: `src/domain/config.rs`（`DiffConfig` / `AppConfig::diff_command`）・
`src/infrastructure/diff_tool.rs`（検出・コマンド解決・起動）・
`src/presentation/windows/window_state/diff_controller.rs`（対象選定の結線と起動）・
`src/presentation/dialogs/settings_dialog/category/panel_diff.rs`（設定 UI）。

---

### 1.36 ネットワーク到達性の事前チェック（network）

ネットワーク共有を列挙する前に、サーバーの TCP 445 へ短い予算で接続を試みる（#1376）。
応答が無ければ OS の長いタイムアウト（到達不能 IP の UNC は初回約 21 秒）を待たずに
`AppError::NetworkUnreachable`（トースト）で失敗させる。仕組みは
[SMB 仕様 §8](../filesystem/smb.md#8-reachability-pre-check-1376) を参照。セクションごと無い設定ファイルは既定として扱う。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `reachability_timeout_ms` | `Option<u32>` | 接続を試みる予算（ミリ秒）。未設定は **2500**。`0` は無効（従来どおり OS に任せる）。それ以外は 100〜10000 へ丸める |

```toml
[network]
reachability_timeout_ms = 2500
```

- **既定は 2 秒を割らない。** Windows は接続の拒否（RST）を受けても SYN を再送し、拒否が返るまで
  約 2.05 秒かかる（実測）。予算がこれより短いと、生きていて 445 を閉じているホストを
  「応答なし」と区別できず、到達不能と誤って列挙を止める。
- 解釈は `AppConfig::network_reachability_timeout_ms` 1 か所。値は起動時（`main.rs` の argv 分類の前と
  `WindowState::new`）と設定の適用時に `network_reachability::set_timeout_ms` へ配る。
- 設定ダイアログには載せない（config.toml のみ）。

実装: `src/domain/config.rs`（`NetworkConfig`）・`src/infrastructure/network_reachability.rs`。

### 1.37 タグ（tags）

ファイルタグ（#641 / #1317）の表示の可否を決める `[tags]` セクション。`TagConfig { enabled: Option<bool> }`
の 1 項目だけで、セクションごと無い設定ファイルは既定として扱う。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `enabled` | `Option<bool>` | タグ機能を使うか。未設定は**有効**（`AppConfig::tags_enabled()` が `unwrap_or(true)`） |

```toml
[tags]
enabled = true
```

- **`false` にすると止まるもの**: 行のタグバッジと「タグ」列、メタデータルール由来のタグ、右クリックの
  「タグ」メニュー、タグの付与 / 解除の操作（コマンドパレット・`[keybindings]` から起こしたものは
  `toast-tags-disabled` のトーストで理由を知らせる）、詳細タブ（#1507）のタグ操作の対象、
  ツリーの「タグ」セクション。
  いずれも `TagState::is_active()`（設定の `enabled` とストアの配線だけで決まる。ハイコントラストでは
  落ちない）か `tags_enabled()` を見る箇所で、網羅は両者の参照元を正典とする。
- **タグそのものは消えない**: 付与の実データは exe 隣の `tags.toml`（`app_paths::tags_file()`）が持ち、
  `config.toml` には置かない。設定は終了時に全体を書き戻すため、設定が既定へ落ちた 1 回でタグまで
  失わないようにファイルを分けてある。`enabled = false` から戻せば元どおり出る。
- **ハイコントラスト**では `enabled` に関わらず色の丸（バッジ）だけを描かない。タグ名・「タグ」列・
  付与 / 解除のメニューは残る。
- 設定ダイアログに対応するパネルは無い（`config.toml` のみ）。`config.toml.example` の `[tags]` と
  同じ内容。

実装: `src/domain/config.rs`（`TagConfig` / `AppConfig::tags_enabled`）・
`src/presentation/itemviews/tag_badges.rs`（`TagState`）。

### 1.38 コマンドバー（command_bar）

ヘッダー帯のコマンドバー（[toolbar.md](../ui/toolbar.md)）に並べるコマンドを決めます（#2604）。
セクションごと無い設定ファイルは既定構成として扱います。

| フィールド | 型 | 意味 |
| --- | --- | --- |
| `primary` | `Option<Vec<String>>` | 帯へ直接並べる並び。未設定は既定、`[]` は空 |
| `overflow` | `Option<Vec<String>>` | 「…」メニューへ収める並び。未設定は既定、`[]` は空 |

```toml
[command_bar]
primary = ["go-back", "go-forward", "go-up", "separator", "copy", "move", "rename", "delete"]
overflow = ["new-folder", "toggle-grid", "toggle-hidden", "select-all", "attributes"]
```

上の例が既定構成そのものです。

- 各要素は**コマンド名**（コマンドパレット・[`[keybindings]`](keyboard.md) と同じ名前・エイリアス。
  区切り `-` / `_` と大小は無視）、`[[user_commands]]` の alias、または `"separator"`（区切り線。
  大小・ハイフンは無視）です。
- 列ごとに独立して既定へ落ちます（片方だけ書けばもう片方は既定）。`[]` は空で、主ボタンが 0 個でも
  「…」だけは帯の先頭に出ます（罫線は引きません）。`overflow` にコマンドが 1 つも無ければ「…」は
  無効（グレーアウト・読み上げでも利用不可）になります——空のメニューが即座に閉じるだけになるため。
- **不明名・コマンドパレットに載らない（`WM_COMMAND` に配線されていない）コマンド・重複**
  （primary → overflow の順で先勝ち、両列をまたぐ）は、そのエントリだけ `log::warn!` して無視します。
  区切り線は連続を 1 本に、先頭・末尾を除去します。
- **設定は書かれた文字列のまま保持し、保存で正規化して書き戻しません**（不明名も消えません）。
  例外は設定ダイアログのパネルで並びを変えたときだけで、その場合は下記の規則で正規名に書き直します。
- glyph の無いコマンドは仮グリフ（稲妻）、ユーザー定義コマンドはターミナルのグリフで描きます。
  表示名（ツールチップ・読み上げ・「…」）はユーザー定義コマンドならエイリアスです。
- ユーザー定義コマンドの id は `[keybindings]` / マウスジェスチャと同じ名指し帯を共有します。
- 設定ダイアログの OK（`SettingsChanged`）で即時に反映されます（再起動不要）。
  支援技術の child id は実効構成の主ボタン列の宣言順 + 「…」です。
- 設定ダイアログ「カスタマイズ › コマンドバー」（パネル index 49、`CATEGORIES` の末尾）で編集できます（#2605）。
  - 構成: 検索エディット + 候補の ListView（アイコン + 名前。配線済み＝`in_palette` の内蔵コマンドと、
    エイリアスを持つユーザー定義コマンドのうち未配置のもの）+ 「帯に追加」「「…」に追加」ボタン +
    並びの ListView（帯のボタン → 境界行「ここから下は「…」メニュー」→「…」の中身。アイコン + 名前で
    プレビューを兼ねる）+ 「上へ」「下へ」「削除」「区切り線を挿入」ボタン + 「既定に戻す」ボタン + 説明ラベル。
  - 追加は右の一覧で選んだ行の直後（境界行を選んで「「…」に追加」なら「…」の先頭、選んだ行が同じ列に無ければ
    その列の末尾）。帯の末尾で「下へ」→「…」の先頭へ、「…」の先頭で「上へ」→帯の末尾へ移り、境界をまたぎます。
    検索欄の入力は候補だけを組み直し、右の選択は保ちます。
  - 区切り線は常に整えた形（連続なし・列の先頭末尾なし）で持ちます。整えると消える位置（列の端・区切り線の隣）
    では「区切り線を挿入」を無効にし、削除・移動で端や隣どうしに出た区切り線はその場で取り除きます——
    プレビューに出るのに帯には出ない区切り線を作らず、見た目の変わらない操作で設定を書き直さないためです。
  - 書き戻し: 何も変えていなければ（整えた形で開いた時点と同じなら）`[command_bar]` に触れません（手書きの
    不明名もそのまま）。変えたときは正規名（コマンド名・ユーザーコマンドのエイリアス・`"separator"`）で
    `primary` / `overflow` の両方を書き直します。結果が既定と同じならセクションごと消します。手書きの不明名は
    変えた時点で残りません（キーバインドの編集と同じ）。
  - OK で再起動なしに反映します。ユーザー定義コマンドの候補はダイアログを開いた時点の登録から作るため、
    同じダイアログで付け足したエイリアスは開き直すまで出ません。同じダイアログで配置済みの登録を消す・
    エイリアスを変えると、並びを変えていれば古いエイリアスのまま書き戻され、次の読み込みで不明名として
    無視されます（キーバインドの編集と同じ）。

実装: `src/domain/config.rs`（`CommandBarConfig`）・
`src/presentation/components/toolbar/commands.rs`（`default_layout` / `resolve_layout`）・
`src/presentation/components/toolbar/commands/draft.rs`（編集モデル `CommandBarDraft`）・
`src/presentation/dialogs/settings_dialog/category/panel_command_bar.rs`（編集パネル）。

## 2. 永続化フォーマット

### 2.1 形式と保存場所

- **形式**: TOML（`toml` クレートでシリアライズ）
- **ファイル名**: `config.toml`
- **保存場所**: 実行ファイル（`nextfiler.exe`）と**同じディレクトリ**。
  パスを決めるのは `infrastructure::app_paths::config_file()`（`data_dir()` が `current_exe()` の
  親ディレクトリを返し、そこに `config.toml` を結合する）。`src/main.rs` はそれを呼んで
  `ConfigRepository` へ渡すだけ。`tags.toml` などほかのデータファイルも同じ `app_paths` から導く。
- `config.toml` は `.gitignore` 対象（ユーザー固有の状態のためリポジトリには含めない）。
- 同じディレクトリに退避ファイルが作られることがある。`config.toml.bak` は保存前の内容を
  1 世代残したもの、`config.toml.invalid` は読めなかった原本の退避で、いずれもアプリは
  読み込まない（手で `config.toml` へ戻すためのもの）。詳細は
  [2.2](#22-読み書きフロー) の「保存前バックアップ」「全体フォールバックの通知と原本の退避」。

TOML 表現の例:

```toml
version = 2
language = "ja"
registered_folders = [
    { path = "C:\\Users\\user\\Documents", label = "ドキュメント" },
    { path = "D:\\Archive" },
]
pinned_folders = ["file:///C:/Users/user/Desktop", "gdrive://root:Google%20Drive"]
zip_filename_encoding = 932

[window]
x = 100
y = 100
width = 1280
height = 800
is_maximized = false
is_dual_pane = true
show_tree_view = true
show_toolbar = true
show_folder_bar = false
show_status_bar = true
splitter_pos = 0.5
tree_splitter_pos = 0.25
preview_visible = true
preview_width = 320
side_pane_tab = "details"
collapsed_tree_sections = ["drives://"]
new_tab_location = "home"
new_tab_find_existing = "pane"
new_tab_position = "adjacent"

[theme]
mode = "dark"
font_family = "Consolas"
font_size = 12
backdrop = "auto"
animations = "auto"

[view_defaults]
sort_role = "name"
sort_descending = false

[folder_views."file:///C:/Users/user/Pictures"]
view_mode = "grid"
icon_size = "large"
show_hidden = true

[keybindings]
"F2" = "rename"
"J I" = "information"    # 二段ストローク（J を押してから I）

[keybindings.list]
"J" = "copy-path"         # 一覧でだけ再定義

[box]
enabled = true
```

> **TOML レイアウト上の注意**: トップレベルのスカラー値（`version`、`language` など）は、
> テーブル見出し（`[window]` 等）より**前**に置く必要がある。TOML ではテーブル見出し以降の
> key-value はそのテーブルに属するため。`version` は `AppConfig` の先頭フィールドであり、
> `save` 時はファイル冒頭に `version = N` として書き込まれる。

### 2.2 読み書きフロー

`ConfigRepository`（`src/infrastructure/config_repository.rs`）が `ConfigStore` トレイトを実装する。

**load**:

1. ファイルが存在しなければ `AppConfig::default()` を返す（初回起動時の正常系）。
2. ファイルをまず生の `toml::Value` として読み込む。
3. トップレベルの `version` を先読みし、`migrate` で現行スキーマへ段階的に変換する（[2.3](#23-スキーマバージョニング)）。
4. 変換後の値を `AppConfig` へデシリアライズして返す。

**save**:

1. 渡された設定の `version` を常に `CURRENT_CONFIG_VERSION` で上書きする。
2. TOML へシリアライズする。このとき `registered_folders` だけは
   `toml_edit` でインラインテーブルの配列（`registered_folders = [ { path = ... }, ... ]`）へ
   整形し直す。`toml::to_string` 既定のテーブル配列（`[[registered_folders]]`）は
   1 エントリ 1 ブロックで冗長になるため。他のセクション（`[window]` など）の書式は変えない。
   読み込み側は serde のデシリアライズで両書式を区別なく扱うので、旧来のテーブル配列形式の
   設定ファイルもそのまま読み込める。
3. **書き込む前に**、いま置かれているファイルを `config.toml.bak` へ 1 世代だけ残す。ただし
   `.bak` を書くのは**起動ごとに最初の、内容が変わる save だけ**で、2 回目以降の save と書く内容が
   現ファイルと同じ save は触らない（[保存前バックアップ](#保存前バックアップconfigtomlbak)）。
4. ファイルへ書き込む。ただし**書く内容が現ファイルと一致するなら書き込み自体を行わない**
   （`fs::write` は既存ファイルを先に truncate するため、同じ内容で書き直すだけの save でも
   途中失敗すれば原本を壊す。このケースはバックアップを取らずに済ませているので、書き込みを
   省いて初めて「原本はディスクに残る」が成り立つ）。

#### エラーハンドリング方針

load 時、ファイル読み込み・TOML パース・デシリアライズのいずれかに失敗しても、
アプリの起動を妨げないよう**デフォルト値で続行**し、失敗内容は `warn` ログに記録する。
これは意図的な設計で、設定ファイルが壊れていてもユーザーが操作できる状態を維持することを優先する。

ただしこのフォールバックは**設定ファイル全体**に効く（書いた設定が 1 つ残らず無かったことに
なる）ため、対象は「TOML として壊れている」「キーの型が合わない」場合だけに限る。
**キーやセクションが書かれていないことは失敗として扱わない**——`AppConfig` および
ネストしたセクション（`[window]` / `[history]` / `[theme]`）には struct 全体へ
`#[serde(default)]` を付けてあり、欠けたキーは**そのフィールドだけ**が既定値になる（#1289）。
したがって `[[user_commands]]` だけを書いた設定ファイルも、`config.toml.example` を
コピーしただけの設定ファイル（`[window]` を含まない）も、書いた内容がそのまま効く。

> `#[serde(default)]` は必ず**コンテナ属性**（struct 側）として付けること。フィールド側に
> 付けるとフィールド**型**の `Default` が使われるため、`width` が `i32::default()` ＝ 0 に
> なり幅ゼロのウィンドウが復元される。struct 側なら `WindowConfig::default()`（1024×768）
> から埋まる。回帰テストは `test_partial_config_keeps_written_values`。

`registered_folders` だけは扱いが別で、`path` を欠く（または空白だけの）エントリは
**そのエントリだけ**を捨てる（`deserialize_registered_folders`）。`path` は登録フォルダーの
同定に使う値なので、空文字で残すと「どこへも行かない空行」がブックマーク一覧に出るため。
`[file_colors]` の「解釈できない項目はその 1 行だけを捨てる」と同じ方針。

#### 全体フォールバックの通知と原本の退避（#1290）

全体フォールバックが起きたことは**起動時にトーストで伝える**。warn ログ 1 行だけだと、
利用者からは「書いたのに効かない」としか見えず実装のバグと区別が付かないため
（#1289 の原因特定が実際に遠回りになった）。

- 通知するのは**ファイルはあるのに読めなかった**ときだけ。ファイルが存在しない初回起動は
  正常系なので通知しない。判定は `read_to_string` の `ErrorKind::NotFound` だけで行い、
  **`Path::exists()` は使わない**——metadata の取得失敗も `false` に潰すため、ACL や一時的な
  I/O エラーで読めないだけの既存ファイルが「無い」に化け、通知も退避もされないまま既定で
  上書きされる。
- 失敗を受け取るのは `ConfigRepository::load_reporting`（`(AppConfig, Option<ConfigLoadFailure>)`）
  で、**起動時の 1 回だけ**が使う。`ConfigStore::load` はこれへ委譲しつつ失敗を捨てる——
  読み直しは選択が動くたびにも走るため、都度通知する類のものではない。
- トーストは幅固定で折り返し、8 行を超えると省略記号に落ちる（[ToastNotification 仕様](../ui/toast_notification.md)）。
  文面は `toast-config-load-failed` の短文に留め、失敗の詳細（`missing field ...` など）は
  warn ログに残す。クリックすると退避先のフォルダーを開く。

**原本は読み込み直後に `config.toml.invalid` へ退避する**（`preserve_if_unreadable`）。
既定へ落ちた `AppConfig` は**この起動の途中でそのまま保存される**——`main` が
`zip_filename_encoding` の初期化などで早々に `save` を呼ぶため、通知が出るころには
書いた設定がファイルからも消えている。したがって退避は**最初の `save` より前**に行う。
`rename` ではなく `copy` なのは退避に失敗しても原本をその場に残すため。退避先が既にある
場合は上書きする（同じ壊れ方を繰り返したときは新しいほうが現状に近い）。

**退避できなかったときは、そのセッションの `save` を止める**（`ConfigRepository` が拒否して
`Err` を返す）。原本を残しても直後の保存が上書きしてしまえば同じことで、退避先が読み取り
専用やディレクトリだと「残す」という契約が守れない。保存を止めれば設定が 1 回分保存され
ないだけで、書いた設定は手元に残る。

退避はファイルを書き換える操作なので、**single-instance の判定より後**に行う（`main`）。
判定前に行うと同時起動した全プロセスが同じ `.invalid` へ書き、先行プロセスが既定を保存した
後に後発プロセスがコピーして、保全したはずの原本を既定値で上書きしてしまう。設定の読み込み
自体は i18n の初期化に必要なので判定より前のままでよい。

#### 保存前バックアップ（`config.toml.bak`）

`save` は、ファイルへ書き込む**前**に、いま置かれている内容を `config.toml.bak` へ
1 世代だけ残す（`back_up_before_overwrite`, #1446）。

**`.invalid` との役割分担**。`config.toml.invalid`（前節）が受け持つのは「**読めなかった**原本」で、
`config.toml.bak` が守るのはその逆、「**load は成功するのに内容が失われる**」経路である:

- 手書きのコメントや `AppConfig` が知らないキーは、保存のたびに struct 由来の出力へ
  置き換わって消える（`config.toml.example` をコピーして書き足した注釈が典型）。
- `path` を欠く `registered_folders` のエントリは黙って捨てられ、次の保存で確定する。
- アプリの実行中に手で `config.toml` を編集すると、終了時の保存で上書きされる。
- 将来の migration がセクションを黙って落としても、保存前の姿が 1 世代残る。

**世代は起動につき 1 つ**。最初の save で確定させ、以降の save では `.bak` を触らない。
save のたびに回転させると、設定が既定へ落ちた起動でまさに事故が起きたときに、同じセッションの
2 回目の save（終了時のウィンドウ位置など）が救えていた原本を既定値で上書きしてしまう。
保存は頻繁に走るので、それでは救出できる時間が数秒しか残らない。

- **書く内容が現ファイルと同じなら世代を消費しない**。無変更の save で `.bak` を
  `config.toml` の複製に劣化させないため、世代は最初に内容が変わる save が受け取る。
  判定も保全もバイト列で行う（文字列にすると非 UTF-8 の手書きファイルを取りこぼす）。
  このとき原本の**書き込み自体も省く**（上の save 手順 4）。
- **`.bak` は一時ファイルへ書き切ってから `rename` で置き換える**。退避先へ直接 `fs::write`
  すると既存ファイルを先に truncate するため、容量不足や途中の I/O エラーで前セッションの
  健全な `.bak` を壊したうえで失敗する。バックアップの失敗は `save` を止めないので、続けて
  `config.toml` も上書きされ、どちらの世代も復旧できなくなる。途中で落ちたら一時ファイル
  （`config.toml.bak.tmp`）だけを捨てる。
- **ファイルが無い初回起動では `.bak` を作らない**。残す原本が無く、以降そのセッションで
  書かれるのは自分が書いた内容だけなので、世代はそのまま確定させる。欠損判定に
  `Path::exists()` を使わないのは load と同じ理由（`ErrorKind::NotFound` だけを欠損とする）。
- **読めなかった起動では `.bak` を回転させない**。その回の原本は `.invalid` が持つので、
  `.bak` には前世代の読めていた内容を残す。両方へ同じ壊れた中身を入れると、健全だった設定を
  持つ退避先が 1 つも無くなる。判定は `load_reporting` が失敗を返した時点でリポジトリ側に
  記録する（呼び出し側に置くと入口を足すたび漏れる）。
- **バックアップを作れなくても `save` は止めない**。`.invalid` の退避失敗が `save` を止めるのは
  それが唯一残っている原本だからで、ここは上書きされる内容自体が健全に読めたもの。止めると
  `.bak` が読み取り専用になっているだけで設定を二度と保存できなくなるので、warn ログに残して
  保存は続ける。**ただし後続の `save` で再試行はしない**——その `save` が原本を上書きして
  しまう以上、次に `.bak` へ書けるのは自分が書いた内容だけで、前セッションの健全な `.bak` を
  既定値で潰しかねない。世代は最初の `save` で結果によらず確定させる。

**1 世代しか持たないため、事故に気づかずアプリを再起動すると `.bak` も失われる**
（新しいセッションの最初の save が回転させる）。多世代管理は行わない。

### 2.3 スキーマバージョニング

`AppConfig.version` と `CURRENT_CONFIG_VERSION` 定数により、設定スキーマのバージョンを管理する。
キー名変更・型変更・フィールド廃止といった**破壊的変更**は、読み込み時に古い TOML 値を
現行スキーマへ段階的に変換する migration で吸収する。

仕組みの詳細・新しい migration の追加手順は
[Config Migration ガイド](../../development/config_migration.md) を参照。

---

### 2.4 タブセット（tab_sets.toml）

名前付きのタブ構成（[コマンド仕様](commands.md#タブセット)、#1396）は `config.toml` とは別の
`tab_sets.toml`（exe の隣、`app_paths::tab_sets_file()`）に置く。設定は終了時に全体を書き戻す
ので、同じファイルに同居させると設定が既定へ落ちた保存でタブセットまで消える——`tags.toml` と
同じ理由。

```toml
version = 1

[[sets]]
name = "作業用"
dual = true
active_pane = 0

[[sets.panes]]
tabs = ["file:///C:/work", "file:///C:/work/reports"]
active = 0
locked = [1]      # ロック中のタブの index（無ければキーごと省く）

[[sets.panes]]
tabs = ["file:///D:/tmp"]
active = 0
```

- タブの場所は `VirtualPath::to_canonical_url()` の綴り（ローカルなら `file:///` 形。日本語などの
  名前はパーセントエンコードされる）。読み込みは `VirtualPath::from_string` なので、手で書くときは
  Windows のパスの綴りでも読める。
- 読み書きは `TabSetRepository`（`infrastructure/tab_set_repository.rs`）。**メモリ上に持たず
  操作のたびに読む**ので、設定の読み込み（インポート）で置き換わっても再読込は要らない。
- 書き込みは一時ファイルへ書き切ってから置き換える（`tags.toml` と同じ）。
- 保存・削除は書く直前に読み直し（`load_for_update`）、その場で判断する（起動時に決めて覚えて
  おかない）: TOML として解釈できない原本は `tab_sets.toml.invalid` へ複製してから書き直し、
  複製できなければ書かない。**読めなかった**（共有違反・ACL 等）ときは書かない——同期フォルダーや
  ウイルス対策が一瞬掴んでいるだけのことがあり、空の一覧から書き直すと他のタブセットが消える。
  どちらも次の操作でもう一度試す。
- 手で編集された値に寛容に読む: ロック index の範囲外は無視、アクティブ index の範囲外は 0、
  タブが 1 枚も無いペインは読み飛ばす（規則は起動時のタブ復元と共通の `startup_tabs::saved_tabs`）。
- 保存できるのは **64 件まで**（一覧のポップアップの帯に載る数。`TAB_SET_LIMIT`）。超える新しい
  名前は保存を断ってトーストで知らせる（同名の上書きは件数が増えないので通す）。手で 65 件以上
  書いた場合、ポップアップには先頭 64 件が出て溢れた件数を末尾に示す。

### 2.5 フォルダーサイズキャッシュ（folder_sizes.toml）

フォルダーサイズの計算結果（#1415）は `folder_sizes.toml`（exe の隣、`app_paths::folder_sizes_file()`）
に置く。`config.toml` と分けるのは `tab_sets.toml` と同じ理由。

```toml
version = 1

[[entries]]
url = "file:///C:/work"
bytes = 123456
files = 42
dirs = 3
measured_at = 1790000000   # 計算した時刻（UNIX 秒）
modified = 1789999999      # 計算時点のフォルダー自身の更新日時。取れない FS ではキーごと省く
```

- 読み書きは `FolderSizeCacheRepository`（`infrastructure/folder_size_cache_repository.rs`）。
  起動時に 1 回読んでメモリ上の `FolderSizeCache` に持ち、設定の保存（`save_config`。終了時の
  ほか、設定を書き戻す操作の節目でも呼ばれる）のついでに、**前回の保存から変更があったときだけ**
  書き出す。書き込みは一時ファイルへ書き切ってから置き換える。版（`version`）が 1 でない
  ファイルは読まずに空で始める。
- **作り直せるキャッシュ**なので、読めない・解釈できない原本は退避せず空で始める。設定の
  書き出し / 読み込み（`settings_archive`）にも含めない。
- 上限は 4096 件で、超えたら `measured_at` の古い順に捨てる。

## 3. 設定ダイアログ

`src/presentation/dialogs/settings_dialog/`。左にカテゴリツリー、右に選択カテゴリのパネルを
表示するモーダルダイアログ。`SettingsDialog::show` で起動する。

### 3.1 全体構成

左ペインのツリーは 52 カテゴリで構成される。カテゴリの定義は `category.rs` の `CATEGORIES`
**1 箇所**にあり、ツリー構造・パネル生成・パネル index はすべてここから導出される（#791）。
ツリーノードの選択（`TVN_SELCHANGEDW`）で対応するパネルへ切り替わる。

```text
全般 (idx=0)
  ├── 言語 (idx=1)
  ├── 起動 (idx=2)
  └── バックアップ (idx=3)
表示 (idx=4)
  ├── レイアウト (idx=5)
  ├── 一覧 (idx=6)
  ├── アイコン (idx=7)
  ├── プレビュー (idx=8)
  └── 自動更新 (idx=9)
外観 (idx=10)
  ├── テーマ (idx=11)
  └── フォント (idx=12)
フィルター (idx=13)
  ├── 常時非表示 (idx=14)
  └── プリセット (idx=15)
検索 (idx=16)
  ├── インクリメンタルサーチ (idx=17)
  └── 索引 (idx=18)
移動 (idx=19)
  ├── カーソル (idx=20)
  ├── タブ (idx=21)
  └── 登録フォルダー (idx=22)
ネットワーク (idx=23)
  ├── サービス (idx=24)
  ├── Google Drive (idx=25)
  └── Box (idx=26)
マーク (idx=27)
  ├── プリセット (idx=28)
  └── 未マーク時 (idx=29)
ファイル操作 (idx=30)
  ├── 検証 (idx=31)
  ├── アクセス権 (idx=32)
  ├── タイムスタンプ (idx=33)
  └── 仮想ごみ箱 (idx=34)
確認 (idx=35)
  ├── 操作前 (idx=36)
  └── 無人モード (idx=37)
ジョブ (idx=38)
  ├── 並列実行 (idx=39)
  └── 注意喚起 (idx=40)
外部アプリ (idx=41)
  ├── 開くアプリ (idx=42)
  ├── エディター (idx=43)
  ├── ビューアー (idx=44)
  ├── 差分ツール (idx=45)
  └── ユーザーコマンド (idx=46)
カスタマイズ (idx=47)
  ├── キーバインド (idx=48)
  └── コマンドバー (idx=49)
詳細設定 (idx=50)
  └── 設定一覧 (idx=51)
```

> インデックスはツリーノードの `lParam`（＝パネル ID）で、`CATEGORIES` の並び順に一致する。
> 並び順は「ツリーの表示順」「パネル index」「OK 時の `write_to_config` の走査順」を兼ねる。
> 走査順に意味を持たせないため、同じ config セクションを触るパネルは clone-modify-write する
> 規約になっている（[3.3](#33-保存フロー)）。

上のツリー図とカテゴリ数、[3.2](#32-各パネルの責務) の表は `tests/settings_category_doc_test.rs` が
`CATEGORIES` と突き合わせており、カテゴリを足したり並べ替えたりしたまま文書を直し忘れると
`cargo test` が落ちる（#1594。表示名は `i18n_key` を ja カタログで解決したもので照合する）。

エントリは `{ id, i18n_key, parent, make_panel }` を持ち、`settings_dialog.rs` の共通走査が
コンテナ生成・ツリー挿入（`parent` の `id` 参照で親子を解決）・パネル `Vec` の構築をまとめて行う。
ツリーは初期選択（先頭）のグループだけを開き、以降はマウスで選んだノードのグループだけを開いて
ほかを畳む（#2589。全部開くと 52 行になりツリーに収まらない。キーボードでは ← / → で開閉する）。親は自身より前に定義する（挿入が 1 パスのため。
`category.rs` の `parent_ids_exist_and_precede_children` が保証する）。
`make_panel: None` はコントロールを持たないグルーピング用の親カテゴリで、`EmptyPanel` になる。

カテゴリを足す手順は次の 2 つ:

1. `settings_dialog/category/panel_xxx.rs` を作る（`SettingsPanel` 実装 + `create`）。
2. `category.rs` へ `pub mod panel_xxx;` と `CATEGORIES` のエントリを 1 つずつ足す。

> パネル本体を `category/` 配下に置き、その `pub mod` 宣言も `category.rs` に持たせているのは、
> **カテゴリ登録で編集するファイルを `category.rs` 1 本に閉じる**ため（#1315）。以前は宣言が
> `settings_dialog.rs` にあり、登録が 2 ファイルに跨っていた。パネルを持たないグルーピング用
> カテゴリなら `CATEGORIES` のエントリだけで済む。
>
> **ツリー上の位置・パネル index・展開・`write_to_config` の走査順は `CATEGORIES` だけで決まる**——
> これらは以前は複数箇所へ手書きされ、食い違っても**コンパイルは通ってしまう**（ツリーのノードが
> 別のパネルを開く等）のが #791 の解消対象だった。

各パネルは右ペインに重ねて生成され、選択中のものだけを `ShowWindow` で表示する。
レイアウト定数（ダイアログサイズ・左ペイン幅など）は `layout.rs` に集約され、DPI に応じてスケールする。

入れ物を作るのは `DialogState::create_panel_container` **1 か所だけ**で、そこで
`ControlBuilder::hosts_controls()`（`WS_EX_CONTROLPARENT`）を付ける。これが無いと、パネル内の
コントロールは `WS_TABSTOP` を持っていても `GetNextDlgTabItem` の候補に入らず、Tab が OK と
キャンセルだけを行き来する（#1681。決まりの全体は [UI仕様](../ui/layout.md) の
「パス入力ダイアログ」節にまとめてある）。
選択されていないカテゴリのコントロールが巡回に混ざらないのは、**不可視の入れ物には巡回が
降りない**ため——`switch_panel` の `ShowWindow` にそのまま乗っている。到達性は
`settings_dialog.rs` と `panel_layout.rs` / `panel_theme.rs` のテストが実物の `HWND` で測る
（`panel::test_support::PanelHost` が production と同じ入れ物を建てる）。

### 3.2 各パネルの責務

各パネルは `panel.rs` の `SettingsPanel` トレイトを実装し、自身のコントロール HWND を内部に
保持する。ダイアログ本体（`settings_dialog.rs`）は `Vec<Box<dyn SettingsPanel>>` を持ち、
OK 押下・DPI 変更・コマンドをすべてこのトレイト越しにイテレートする。

| メソッド | 役割 |
| --- | --- |
| `container()` | コンテナパネルの HWND（ツリー選択時の show/hide 切替に使う） |
| `write_to_config(&mut AppConfig)` | OK 押下時にコントロールの値を `config`（および DPAPI）へ書き出す |
| `commit_pending()` | OK の保存より前に、未確定の入力（設定一覧の［適用］前の値など）を確定する。受け付けなければ理由をパネルに出して `false` を返し、本体は保存も閉じもせずそのパネルへ移る（#2809。`write_to_config` は失敗を返せないため）。既定は `true` |
| `reposition(dpi)` | DPI 変更時にパネル内コントロールを再配置する |
| `apply_font(font)` | DPI 変更で作り直したフォントを自パネルのコントロールへ適用する |
| `on_command(window, id, code)` | パネル固有の `WM_COMMAND` を処理する（処理したら `true`）。`code` は通知コード（`wParam` の HIWORD）。一覧・コンボ・入力欄の id を拾う腕は必ず `code` で絞る——絞らないと `LBN_SETFOCUS` / `LBN_KILLFOCUS` のような選択変更以外の通知でも同じ腕が走る（#1946）。**絞るのは腕の中身であって腕そのものではない**: id が自分のものなら `code` によらず `true` を返す（`false` を返すと後続パネルへ id が流れる） |
| `on_list_item_changed(window, id)` | パネル内 ListView の `LVN_ITEMCHANGED` を処理したら `true`（#1409）。コンテナのサブクラスがこの 1 通知だけ本体へ転送し、コンテナの既定処理にも渡す（`WM_NOTIFY` を丸ごと横取りすると、戻り値に意味のあるヘッダーの `NM_CUSTOMDRAW` などが既定処理へ届かなくなる）。`id` は通知元コントロールの id |

| カテゴリ | ファイル | コントロール | 対応する設定 |
| --- | --- | --- | --- |
| 全般 (0) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 言語 (1) | `panel_language.rs` | コンボボックス（日本語 / 英語） | `language` |
| 起動 (2) | `panel_startup.rs` | ラジオボタン 3 種（起動時に開く場所: 前回のセッションを復元する / 指定したフォルダーを開く / ホームを開く）＋ フォルダーエディット + 「参照...」ボタン（固定フォルダーを選んでいる間だけ有効）＋ チェックボックス（Windows へのサインイン時に起動する）＋ チェックボックス（閉じる・最小化でタスクトレイに格納する）＋ hotkey コントロール（`msctls_hotkey32`。前面化するグローバルホットキー）+ 状態ラベル | `window.startup_location` / `window.startup_folder` / `resident.tray` / `resident.hotkey` /（レジストリ `Run` 値。`StartupRegistrar` 越し） |
| バックアップ (3) | `panel_settings_transfer.rs` | 説明ラベル + 「書き出し...」「読み込み...」ボタン + 設定ファイルの場所（読み取り専用エディット） | 設定値ではなく操作（[3.4](#34-設定の書き出しと読み込み)） |
| 表示 (4) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| レイアウト (5) | `panel_layout.rs` | チェックボックス 5 種（2 画面分割 / ツリービュー / ツールバー / ステータスバー / フォルダーバーを表示する） | `window.is_dual_pane` / `window.show_tree_view` / `window.show_toolbar` / `window.show_status_bar` / `window.show_folder_bar`（#1431） |
| 一覧 (6) | `panel_list.rs` | チェックボックス 5 種（非アクティブペインの減光 / 交互行色 / 連番を数値として比較 / 全列を常に内容の幅に合わせる / 幅が足りないとき優先度の低い列から自動で隠す） | `panes.dim_inactive` / `theme.alternating_rows` / `sort.natural` / `columns.auto_fit` / `columns.auto_hide` |
| アイコン (7) | `panel_icons.rs` | 説明ラベル + 取得方法のコンボボックス（通常 / ネットワークのみ簡易 / 常に簡易）+ タイムアウトエディット（`ES_NUMBER`）+ 簡易にする拡張子の複数行エディット | `icons.mode` / `icons.timeout_ms` / `icons.simple_extensions` |
| プレビュー (8) | `panel_preview.rs` | チェックボックス 1 種（プレビューの送りを隣のフォルダーへ続ける）＋ 数値入力欄 1 つ（スライドショーの間隔）＋ 説明ラベル ＋ 自動で読み込まないファイルのパターンの複数行エディット（1 行 1 件） | `preview.advance_across_folders` / `preview.slideshow_interval_secs` / `preview.excludes` |
| 自動更新 (9) | `panel_watch.rs` | 説明ラベル + デバウンス時間エディット（`ES_NUMBER`）+ 項目数閾値エディット（`ES_NUMBER`）+ チェックボックス（フォルダーがなくなったらタブを閉じる, `BS_MULTILINE`）+ 除外パスの複数行エディット | `watch.debounce_ms` / `watch.max_items` / `watch.on_folder_gone` / `watch.excludes` |
| 外観 (10) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| テーマ (11) | `panel_theme.rs` | ラジオボタン 3 種（System / Light / Dark）＋ チェックボックス 2 種（半透明の背景 / アニメーション）＋ 説明ラベル | `theme.mode` / `theme.backdrop` / `theme.animations` |
| フォント (12) | `panel_font.rs` | フォント名エディット + サイズスピン | `theme.font_family` / `theme.font_size` |
| フィルター (13) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 常時非表示 (14) | `panel_global_hide.rs` | 説明ラベル + 常時非表示にする名前の複数行エディット（1 行 1 パターン） | `filter.hide_patterns` |
| プリセット (15) | `panel_saved_filters.rs` | リストボックス + 名前エディット + 条件エディット + 保存 / 削除 / 上 / 下ボタン + 説明ラベル（「保存」「削除」は名前欄の内容で有効/無効が変わる） | `saved_filters` |
| 検索 (16) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| インクリメンタルサーチ (17) | `panel_migemo.rs` | 一致方式チェックボックス（ファイル名の途中にも一致させる）+ 説明ラベル + チェックボックス（migemo を使う）＋ 辞書パスエディット + 「参照…」ボタン + 読み込み状態ラベル | `incremental_search.match_mode` / `migemo.enabled` / `migemo.dict_path` |
| 索引 (18) | `panel_search.rs` | チェックボックス（Everything を使う）+ 常駐状態ラベル + 説明ラベル | `search.everything` |
| 移動 (19) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| カーソル (20) | `panel_navigation.rs` | チェックボックス 6 種（一覧の端で ↑↓ を押すと反対の端へ回り込む / 左ペインの ←・右ペインの → で親フォルダーへ移動する / 親の無い場所で Backspace を押すとドライブ一覧へ移動する / 一覧の余白をダブルクリックしたら親フォルダーへ移動する / ドライブを切り替えたとき前回のフォルダーに戻る / 即時フィルター中の「上へ」でまず解除する）。ドライブの記憶だけ既定オン | `navigation.wrap_cursor` / `navigation.side_arrow_go_up` / `navigation.root_backspace_drives` / `navigation.blank_double_click_go_up` / `navigation.remember_drive_dirs` / `filter.clear_on_go_up` |
| タブ (21) | `panel_tab.rs` | ラジオボタン 2 種（新規タブで開く場所: 現在のフォルダー / ホーム）＋ チェックボックス 1 種（同じフォルダーのタブがあれば切り替える）＋ ラジオボタン 2 種（新規タブを追加する位置: 末尾 / アクティブタブの右隣）＋ ラジオボタン 5 種（タブを閉じたあとにアクティブにするタブ: 右 / 左 / 先頭 / 末尾 / 直前にアクティブだったタブ） | `window.new_tab_location` / `window.new_tab_find_existing` / `window.new_tab_position` / `window.close_tab_focus` |
| 登録フォルダー (22) | `panel_bookmark.rs` | リストボックス + 追加 / 削除 / 上 / 下ボタン | `registered_folders` |
| ネットワーク (23) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| サービス (24) | `panel_cloud.rs` | チェックボックス 6 種（SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud） | 各サービスの `enabled` |
| Google Drive (25) | `panel_google_drive.rs` | client_id エディット + client_secret エディット（`ES_PASSWORD`）+ 書き出し形式コンボ 4 種（ドキュメント / スプレッドシート / スライド / 図形描画） | `google_drive.client_id` / DPAPI の client_secret / `google_drive.export_*` |
| Box (26) | `panel_box.rs` | client_id エディット + client_secret エディット（`ES_PASSWORD`） | `box.client_id` / DPAPI の client_secret |
| マーク (27) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| プリセット (28) | `panel_mark_presets.rs` | リストボックス + 名前エディット + パターンエディット + 保存 / 削除 / 上 / 下ボタン + 説明ラベル（「保存」「削除」は名前欄の内容で有効/無効が変わる） | `mark_pattern_presets` |
| 未マーク時 (29) | `panel_unmarked.rs` | 説明ラベル + マークが無いときのコンボボックス（カーソル位置を対象 / マークする / 何もしない）+ 説明ラベル | `confirmations.unmarked_action` |
| ファイル操作 (30) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 検証 (31) | `panel_verify.rs` | 「コピー後に検証する（既定）」「移動で出所を消す前に検証する（既定）」チェックボックス + 説明ラベル | `file_operations.verify_after_copy` / `file_operations.verify_after_move` |
| アクセス権 (32) | `panel_file_operations.rs` | 説明ラベル + コピー / 複製先のアクセス権のコンボボックス（運び先フォルダーから継承する / コピー元のアクセス権を保持する）+ 移動先のアクセス権のコンボボックス（移動元のアクセス権を保持する / 移動先フォルダーから継承し直す） | `file_operations.copy_acl` / `file_operations.move_acl` |
| タイムスタンプ (33) | `panel_timestamps.rs` | 「コピー・移動でフォルダーの更新日時を保持する」チェックボックス + 説明ラベル + 更新日時の許容誤差エディット（`ES_NUMBER`）+ 説明ラベル | `file_operations.preserve_dir_timestamps` / `file_operations.timestamp_tolerance_secs` |
| 仮想ごみ箱 (34) | `panel_virtual_trash.rs` | 説明ラベル + 保持日数エディット（`ES_NUMBER`）+ 説明ラベル + 1 回の削除で退避できる上限（MB）エディット（`ES_NUMBER`）+ 説明ラベル。空欄はキーを書かない（既定）、`0` 日は無効として保存する | `file_operations.virtual_trash_days` / `file_operations.virtual_trash_max_mb` |
| 確認 (35) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 操作前 (36) | `panel_confirm_before.rs` | 説明ラベル + 操作種別ごとのチェックボックス 4 種（コピー / 移動 / 削除 / 恒久削除）+ 宛先の確認チェックボックス + 説明ラベル | `confirmations.before_*` / `confirmations.ask_transfer_destination` |
| 無人モード (37) | `panel_unattended.rs` | 説明ラベル + 無人モードのコンボボックス（確認する / 上書き / スキップ / 両方残す / 新しい方を残す）+ 説明ラベル | `file_operations.unattended` |
| ジョブ (38) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 並列実行 (39) | `panel_parallel.rs` | 「関係のないドライブどうしの操作を同時に実行する」チェックボックス + 説明ラベル | `file_operations.parallel_transfers` |
| 注意喚起 (40) | `panel_attention.rs` | 「窓が前面に無いとき、タスクバーのボタンを点滅させる」「最小化されていたら元のサイズに戻す」チェックボックス 2 種 + 説明ラベル | `file_operations.attention_flash_taskbar` / `file_operations.attention_restore_minimized` |
| 外部アプリ (41) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 開くアプリ (42) | `panel_open.rs` | 説明ラベル + 振り分けのリストボックス + 追加 / 編集 / 削除 / 上 / 下ボタン（1 件の編集は `launch_rule_edit_dialog.rs`） | `open_rules` |
| エディター (43) | `panel_editor.rs` | 説明ラベル + コマンドエディット + 「参照…」ボタン + 複数選択時の動作のコンボボックス（カーソル行 1 件 / 1 回で開く / 1 件ずつ開く） + 確認件数エディット（`ES_NUMBER`） | `editor.command` / `editor.multiple` / `editor.confirm_threshold` |
| ビューアー (44) | `panel_viewer.rs` | 振り分けのリストボックス + 追加 / 編集 / 削除 / 上 / 下ボタン（1 件の編集は `launch_rule_edit_dialog.rs`）+ フォールバックのコマンドエディット + 「参照…」ボタン | `viewer.rules` / `viewer.command` |
| 差分ツール (45) | `panel_diff.rs` | 説明ラベル + コマンドエディット + 「参照…」ボタン + ヒントラベル + WinMerge の検出結果ラベル（ダイアログ生成時に 1 回検出） | `diff.command`（空欄は `[diff]` ごと書かない） |
| ユーザーコマンド (46) | `panel_user_commands.rs` | リストボックス + 追加 / 編集 / 削除 / 上 / 下ボタン + 確認回数エディット（`ES_NUMBER`） | `user_commands` / `user_command.confirm_threshold` |
| カスタマイズ (47) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| キーバインド (48) | `panel_keybindings.rs` | 絞り込みエディット + ListView（コマンド / キー / 既定）+ 選んだコマンドのキーのリストボックス + 「追加...」「削除」「既定に戻す」ボタン + 「すべて既定に戻す」ボタン + 説明ラベル（「追加...」は `keybinding_edit_dialog.rs`。編集は純粋モデル `KeymapDraft`、[keyboard.md § GUI エディター](keyboard.md#gui-エディター1409)） | `keybindings`（無変更なら書かない） |
| コマンドバー (49) | `panel_command_bar.rs` | 検索エディット + 候補 ListView + 「帯に追加」「「…」に追加」ボタン + 並びの ListView（帯 → 境界行 → 「…」）+ 「上へ」「下へ」「削除」「区切り線を挿入」ボタン + 「既定に戻す」ボタン + 説明ラベル（編集は純粋モデル `CommandBarDraft`、[§ 1.38](#138-コマンドバーcommand_bar)） | `command_bar`（無変更なら書かない） |
| 詳細設定 (50) | — （`EmptyPanel`） | （子カテゴリの親ノード。専用コントロールなし） | — |
| 設定一覧 (51) | `panel_config_list.rs` | 絞り込みエディット + ListView（キー / 値 / 状態）+ 選んだキーの名前ラベル + 値の入力欄（真偽・列挙はコンボボックス、それ以外はエディット）+ 「適用」「既定に戻す」「パネルを開く」ボタン + ヒントラベル（種類・範囲・候補・既定値）+ 拒否理由ラベル（#2809）。キーはカタログ `config_catalog.rs` のホワイトリスト。専用パネルを持つキーと表の配列は読み取り専用で、「パネルを開く」は `WM_SETTINGS_OPEN_CATEGORY` を本体へ投函して専用パネルへ移る。編集は純粋モデル `ConfigDraft`（`panel_config_list/draft.rs`）に溜め、値を差し替えた結果を `AppConfig` へ戻せるかで検証する（`domain::config::key_value`）。［適用］前の入力は OK で確定し（`commit_pending`）、受け付けなければ理由を出して保存を止める | 専用パネルの無いキーのうち変えたものだけ（無変更なら書かない） |

> カテゴリ名はツリーに出る表示名（ja カタログの値）をそのまま書く。
>
> 14 のグループ（「全般」「表示」「外観」「フィルター」「検索」「移動」「ネットワーク」「マーク」「ファイル操作」「確認」「ジョブ」「外部アプリ」「カスタマイズ」「詳細設定」）はツリーの親ノードとして機能するのみで、
> 専用コントロールを持たない。
> `CATEGORIES` 上は `make_panel: None` で、パネル自体は他と同様に生成されるが
> `EmptyPanel`（`panel.rs`）で中身は空。

各パネルの `create` はダイアログ生成時に現在の `config`（Google Drive / Box は加えて DPAPI ストア）を
読んでコントロールの初期状態を設定し、確定時は `write_to_config` で値を書き出す。登録フォルダー
パネルは `RegisteredFolderManager` を介して追加・削除・並べ替えを行い、ダイアログ内で即座にリストへ
反映する。

> ボタンを持つパネル（登録フォルダー・開くアプリ・ビューアー・ユーザーコマンド・migemo・バックアップ・設定一覧）は、子ボタンの `WM_COMMAND` が
> コンテナ止まりでダイアログ本体へ届かないため、コンテナをサブクラス化して転送する。対象は
> `settings_dialog.rs` 側の index リストではなく各パネルの `forwards_commands()` の申告で決まる
> （`on_command` を実装するパネルは必ずこれも `true` にする）。

### 3.3 保存フロー

OK ボタン押下時（`on_command` の `ID_OK`）の処理:

1. `config_store.load()` で現在の設定を読み込む。
2. 全パネルを**インデックス順（＝`CATEGORIES` の並び順）に**走査し、`write_to_config(&mut config)`
   で UI の値を反映する。登録フォルダーは `RegisteredFolderManager::to_vec()` の結果が入り、
   Google Drive / Box の `client_secret` はこの時点で DPAPI ストアへ保存される（`config` には残さない）。
3. `config_store.save(&config)` で TOML へ保存する。
4. 保存成功時、`window_registry::broadcast` で**開いている全窓へ** `AppMessage::SettingsChanged` を投函する（#798）
   （搬送は `WM_APP_DISPATCH` 1 本。詳細は [非同期メッセージフロー](../../architecture/async_message_flow.md)）。

> **走査順に依存しないための規約**: 同じ config セクションを触るパネルが複数ある
> （Google Drive / Box の `client_id` とクラウド全般の `enabled`、テーマの `mode` とフォントの
> `font_family`）。いずれも `write_to_config` で **clone-modify-write** する
> （`config.google_drive.clone().unwrap_or_default()` を変更して書き戻す）ため、どの順で走っても
> 結果は同じで、`CATEGORIES` の並べ替えが保存結果を変えない。セクションごと差し替える書き方を
> すると、この性質が壊れて「どちらが勝つか」が並び順依存になる。

キャンセル時は何も保存せずダイアログを閉じる。

### 3.4 設定の書き出しと読み込み

設定一式を 1 つの zip にまとめて持ち出し、別のマシンや復旧時に読み込む（#1504）。導線は
設定ダイアログの「全般 › バックアップ」パネルと、コマンド `settings-export` / `settings-import`
（メニュー「設定」・コマンドパレット・`[keybindings]`）の 2 つ。**操作の流れは
`presentation/dialogs/settings_transfer.rs` の 1 本を共有する**——確認の取り方や検証の順序が
入口ごとに違うと、片方だけ「確認せずに置き換える」形へ倒れうる。

#### 対象と形式

対象は `app_paths::data_dir()`（exe の隣）の `config.toml` と `tags.toml`、`tab_sets.toml`（#1396）の 3 つで、一覧は
`infrastructure/settings_archive.rs` の `ARCHIVED_FILES` が唯一のソース。キーバインドは
`config.toml` の `[keybindings]` なので別ファイルとしては現れない。

`%APPDATA%\nextfiler\` 配下は**入れない**。認証情報（`*.dat`）は DPAPI でユーザー / マシンに
紐づいており他のマシンでは復号できず、`known_hosts.json` と `*_trusted_certs.json` は
「この鍵 / この証明書を信頼する」という判断そのもので、別マシンへ黙って運ぶ性質のものではない。

アーカイブは zip で、中身はフラット（ディレクトリを作らない）。

```text
nextfiler-settings.toml   ← マニフェスト（format_version / app_version / exported_at / files）
config.toml
tags.toml                 ← 無い環境では入らない
tab_sets.toml             ← 無い環境では入らない
```

読み込み側はマニフェストが無い zip を受け付けない（`config.toml` を含むだけの無関係な zip を
黙って展開しないため）。エントリ名は `ARCHIVED_FILES` との**完全一致**しか通さないので、
`../` 付きやディレクトリ付きのエントリはここで落ちる。`format_version` が現行より大きい
アーカイブも拒否する。マニフェストの一覧と実体は**集合として**突き合わせる——並び順は
zip ツールで開いて保存し直すだけで変わるので、そこで弾くと中身の正しいアーカイブが読めなくなる。

**収録ファイルは「実際の読み手」で読めることまで確かめる**（`ensure_readable`）。zip の形・名前・
大きさだけを見て置き換えると、壊れた `config.toml` を持つアーカイブが成功メッセージのまま通り、
直後に `ConfigRepository::load` が既定値へ潰し（起動時と違って読めなかった原本の退避も通らない）、
次の保存が持ち込んだ内容を既定値で上書きする。検証は `toml` を叩き直すのではなく、一時ファイルへ
書いて `ConfigRepository` / `TagRepository` / `TabSetRepository` にそのまま食わせる——移行もスキーマも本番と同じ経路を
通るので、片方だけが緩む余地が無い。

**書き出し先が保全対象そのものなら、読む前に断る**（`reject_protected_destination`）。出力は
`File::create` で始まる＝宛先を truncate するので、`data_dir/config.toml` を宛先に選ばれると
「設定を控える操作」が現用の設定を zip で潰す。保存ダイアログのフィルターと `SetDefaultExtension`
は、利用者が明示的に別の名前を打つことまでは防がない。守るのは `ARCHIVED_FILES` と
`.preimport`（このモジュールが名前を決めているもの）で、`ConfigRepository` の `.bak` / `.invalid`
は含めない——あちらが名付けている文字列をここへ写すと、片方だけ変わったときに黙って守れなくなる。

#### 読み込みの順序

1. zip を検査し、収録内容をすべてメモリへ読み出す。
2. 置き換える対象を 1 世代だけ `<名前>.preimport` へ退避する。
3. 一時ファイルへ書き切ってから置き換える。

2 が失敗したら**何も書かずに中断する**。読み込みは「今の設定を捨てて別のものにする」と決めて
始める操作なので、退避が取れないなら始めない方が安全側になる（`ConfigRepository` の `.bak` が
「save を止めない」のとは逆の判断——あちらは原本がディスクに残る通常の保存で、こちらは原本を
消す操作そのもの）。`.bak`（[2.2](#22-読み書きフロー)）とは別のサフィックスにするのは、
読み込みで `.bak` を消費すると「設定が既定へ落ちた起動」を救う世代が無くなるため。

3 の途中で落ちた場合は自動でロールバックしない。復旧材料は退避した `.preimport` で、
これは他のファイル操作（#543 / #544）と同じ方針。

#### 反映

読み込みが成功すると `AppMessage::SettingsImported` を投函する（[4](#4-設定変更の-ui-反映経路)）。
設定ダイアログから実行した場合は**その場でダイアログを閉じる**——各パネルは開いた時点の値を
コントロールに持っており、読み込みの後に OK を押されると読み込む前の値が上から書き戻るため。

書き出しはディスク上の `config.toml` / `tags.toml` / `tab_sets.toml` をそのまま読む。設定ダイアログで変更して
まだ OK していない内容は入らない（パネルの説明文にそう書いてある）。

---

## 4. 設定変更の UI 反映経路

設定ダイアログで保存した変更は、**再起動なし**でメインウィンドウへ反映される。

```text
設定ダイアログ OK
  → config_store.save(&config)
  → window_registry::broadcast(|| AppMessage::SettingsChanged)  // 全窓へ（#798）。各窓へ WM_APP_DISPATCH で搬送
  → 各メインウィンドウ（main_window/app_messages.rs）が受信
       config を再ロードし、差分を反映
```

受信側（`app_messages.rs` の `on_settings_changed`）が行う反映の主なもの（網羅は `on_settings_changed`
を正典とする）:

| 設定 | 反映内容 |
| --- | --- |
| クラウドの有効/無効 | 現在のツリールートの有無と `config` の `enabled` に差があるときだけ `MainWindowInitializer::rebuild_tree_roots` でツリールートを再構築（テーマ変更等で毎回ツリーを畳まないための差分判定） |
| テーマ / フォント | `Theme::new(&config.theme)` で再構築し `LayoutController::apply_theme_all` で全コントロールへ適用 |
| 描画効果（Mica / アニメーション） | `apply_theme_all` が `apply_window_frame_attributes` を呼び直して Mica を切替（`DWMSBT_NONE` を明示するので実行中に切っても残らない）、アニメーションは `motion::set_app_animations` へ流し込み、**変わったときだけ**スピナーのタイマーを張り直す（#1421） |
| 非アクティブペインの減光 | `apply_theme_all` が `[panes]` とハイコントラストから減光量を決め、`PaneManager::set_inactive_dim_alpha` で全ペインのビューへ配る（#1429） |
| キー割当・ジェスチャ・ダブルクリック・インクリメンタルサーチの起動修飾 | `binding::reload_from_config` を呼び、実効値（束縛表・ユーザーコマンド名指しの slot 表を含む）を**1 つの値として**差し替える（#1409）。差分判定は挟まず、全窓が呼んでも最後の 1 回が勝つ |
| 2 画面分割 | 現状と異なれば `PaneLifecycleController::set_dual_mode` で切り替え |
| ツリービュー | 現状と異なれば表示状態を更新し、レイアウト再計算後にパネルを再同期 |
| 言語 | 変更があれば `i18n::change_language` で切り替え、`LocaleController::reapply` で**コントロールへ置いてある文字列**を作り直す（メニューバー / 一覧の列ヘッダー / ステータスバー Part 0 / ツリーの見出し / パンくず・アドレスバー・タブの見出し / 支援技術向けの名前）。描画のたびに `fl!` を引くラベル（ホーム画面のカード見出し・一覧のプレースホルダー）は、これらの更新に巻き添えで描き直されるため明示的な無効化はしない（実機で対照と差が出なかった）。ローダーの差し替えだけでは既に書き込んだ文字列が残るため、作り直す対象はこの 1 か所に集約してある（#1667 / #1675）。**シェルの表示名（デスクトップ・ごみ箱・ネットワーク）は対象外**——OS の表示言語に従うのが正しい |
| 自然順ソート | 実行時フラグ（プロセス共通）は無条件に更新し、**その窓の反映済みの値**（`UIState.applied_view`。窓を作った時点のフラグで初期化）と異なるときだけ、全ペイン・全タブの一覧とツリーへ `set_natural_sort` を適用して `roles_updater` を再 seed（名前の照合キーを全件作り直すため、差があるときに限る）。差をフラグと取らないのは、全窓へ配られる通知で 1 窓目がフラグを立て替えると 2 窓目以降が「変化なし」と判定して反映しなくなるため（#2384） |
| 常時オートフィット | 自然順と同じ形で、フラグは無条件に更新し、その窓の反映済みの値と異なるときだけ全タブへ反映する（on: `request_auto_fit`、off: 解決済みの保存幅の引き直し, #1829 / #2384） |
| 列の自動非表示 | フラグを無条件に更新し、全タブの一覧へ列構成の再計算（`refresh_column_layout`）を毎回要求する（`apply_auto_hide_columns`, #1422）。再計算は軽いので差分判定は挟まない——フラグとの差分で止めると 2 窓目以降へ届かない |
| 即時フィルター中の「上へ」 | `filter.clear_on_go_up` を `UIComponents` のキャッシュへ写す（#1442）。「上へ」の打鍵ごとに `ConfigRepository::load` を通さないためのもので、次の「上へ」から効く |
| 常駐運用（`[resident]`） | `resident::apply` を呼び、トレイアイコンの表示 / 非表示・`RegisterHotKey` の登録 / 解除を**差分だけ**反映する（冪等。全窓へ配られるので窓の数だけ呼ばれる）。失敗は primary の窓だけがトーストにする |
| Google ネイティブ形式の書き出し形式 | `set_google_export_formats` でセルの中身を入れ替えるだけ（生きている FS インスタンスは同じセルを見ているので作り直さない。#1885） |
| Everything の利用 | `set_everything_search_enabled` でスイッチの中身を入れ替える（タブごとのレジストリは同じハンドルを見ているので組み直さない。#651） |
| 並列実行（`parallel_transfers`） | `JobManager::set_parallel_transfers`。旗は投入時に読まれるので、以後の投入から効く（#1475） |
| ネットワーク到達性プローブの予算 | `network_reachability::set_timeout_ms`。列挙のたびに読まれるので、以後のナビゲーションから効く（#1376） |
| 自動更新（`[watch]`） | `watch.apply_config` が変化を返したときだけ `DirWatcherController::reapply_watch_policy` で監視を張り直す（デバウンス窓・除外・閾値は監視スレッドの生成・装着時にしか読まれないため。一時停止はセッション状態なので触らない。#1375） |
| プレビューの自動読み込みの除外 | `PreviewController::apply_config`。変わったときは映しているものを新しい除外で出し直す（#1471） |
| 常時非表示パターン（`[filter] hide_patterns`） | `global_hide.apply_config` が変化を返したときだけ全ペインを再列挙し、現在フォルダーのツリーノードを取り直す。一時解除はセッション状態なので触らない（#1457） |
| アイコン設定（`[icons]`） | `RolesController::apply_icon_tuning` が変化を返したときだけツリーのルートを再構築し、全ペインのロールを引き直す（#1374） |
| migemo 辞書 | `migemo.apply_config`。辞書が変わっていなければ読み直さない（#864） |
| インクリメンタルサーチの一致方式（`match_mode`） | `search_state.set_match_mode` で照合器を組み直し、検索中ならハイライトも新しい照合器へ差し替える（`SearchController::sync_highlight`。#1469） |
| ツールバー / フォルダーバー / ステータスバーの表示 | `show_toolbar` / `show_folder_bar` / `show_status_bar` を写して `LayoutController::apply_bar_visibility`（Mica の延長量とトーストの下端余白まで追随させる。#1505）。続けてレイアウトを再計算する |
| Google Drive / Box の BYO 資格情報 | `apply_byo_credentials` が `config.toml` の `client_id` と DPAPI ストアの `client_secret` を読み直し、実行中の `AuthService` を差し替える。資格情報が実際に変わったときだけ、旧 client に紐づくセッション・タイマー・トークンを破棄して再ログインを促す（#792） |
| ジャンプリストの「最近」 | `config.jump_list_recent_enabled()` を写して `JumpListController::refresh`（#799） |
| 全パネルへの通知 | 最後に `PanelHost::refresh_settings` を呼ぶ |

> クラウドの差分判定は、統合スキームレジストリのクラウド記述子（`navigator::cloud_services()`）を
> 反復し、各サービスのツリールートが現在表示されているかと `config` 上の有効/無効を突き合わせる。
> サービスを増やしてもこの判定コードは変わらない。

設定の読み込み（[3.4](#34-設定の書き出しと読み込み)）は `AppMessage::SettingsImported` という
別のメッセージで、上の反映の**前に**メモリ側のホルダーを作り直す
（`LayoutController::reload_from_config`）。

| ホルダー | 読み直す理由 |
| --- | --- |
| `HistoryManager` | `save_config` が `to_config()` の結果で `history` を上書きする |
| `RegisteredFolderManager` | 同じく `to_vec()` の結果で `registered_folders` を上書きする |
| `PinnedFolderManager` | 同じく `to_vec()` の結果で `pinned_folders` を上書きする |
| `TagManager` | タグを 1 つ付け外しするだけで `tags.toml` 全体を書き直す |

**`save_config` がメモリ側の値で書き戻すものは、読み込み側で読み直す。** 対応が崩れると
「読み込んだのに、終了したら元に戻っていた」という形で静かに壊れるので、両者は
`layout_controller.rs` の隣り合った関数として置き、`import_then_save_config_keeps_imported_values`
が対応を縛る。ウィンドウ位置・タブ・ペイン構成は意図的に読み直さない（今開いている窓の状態で
あって、実行中のウィンドウを設定ファイルへ合わせにいくのは読み込みの仕事ではない）。

読み込みではツリーを無条件に組み直す。上のクラウド差分判定と違い、登録フォルダーとピン留めの
セクションこそが最も変わるため。キーバインド・ジェスチャ・ダブルクリック・インクリメンタルサーチの
起動修飾は、ツリー再構築とは別に `binding::reload_from_config` が実効値を差し替えるので、
読み込みの直後から反映される（#1409）。

テーマ反映の詳細なステップ（ダークタイトルバー・フォント再生成・各コントロールへの配色適用）は
[テーマ仕様](../ui/theme.md) を参照。

---

## 5. テスト

- **シリアライズ往復**: `src/domain/config.rs` の `#[cfg(test)]` ブロックで、`AppConfig` と
  各サブ構造体が TOML を往復できることを検証する。`box` セクション名の rename・`client_secret` を
  書き出さないこと・`pinned_folders` の旧形式読み込みなど、serde 属性に依存する挙動も含む。
- **ビュー設定の解決規則**: 同ブロックで `resolved_*` / `set_folder_*` / `apply_view_properties_to`
  の階層フォールバック（フォルダー個別 → グローバル既定、`column_widths` は列単位オーバーレイ）と
  部分 upsert が他フィールドを壊さないことを検証する。
- **読み書きと回帰**: `src/infrastructure/config_repository.rs` の `#[cfg(test)]` ブロックで、
  save/load の往復、存在しないファイル・不正な TOML でのデフォルト継続、旧バージョン固定 TOML の
  読み込み（migration 回帰）、`registered_folders` がインライン配列で書き出されること
  （旧テーブル配列形式も読めること）を検証する。

CI は `windows-latest` で動作するが、これらのテストは Win32 API に依存しないため
すべてのプラットフォームで実行可能である。

---

## 6. 認証情報の登録（初期セットアップ）

クラウドストレージ（SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud）を使うには、各サービスの
OAuth クライアント情報（`client_id` など）を `config.toml` に設定する。リポジトリには
プレースホルダのみの **`config.toml.example`** を同梱しており、これをコピーして使う。

```powershell
# nextfiler.exe と同じディレクトリで
Copy-Item config.toml.example config.toml
```

`config.toml.example` の `client_id` 行はすべて**コメントアウト済みの例**になっている。
そのままコピーすると、SharePoint / OneDrive は NextFiler 既定の `client_id` で動作し、
Google Drive・Box・Dropbox は未構成（要登録）の状態になる。独自アプリを使うサービスだけ、対応する行の
コメントを外して実値に置き換える。プレースホルダ文字列（`YOUR_...`）を有効化したままにすると、
それが実際の `client_id` として送られてログインに失敗するため注意する。

`client_id` は公開識別子のため `config.toml` に平文で保持する。一方、`client_secret`・
特定テナントの `tenant_id`（GUID）・個人の URL 履歴は配布物に含めない（[1.1](#11-appconfig) /
[認証 / OAuth 仕様](../auth/oauth.md) の方針）。`config.toml` 自体は `.gitignore` 済み。

なお、クラウドサービスは `client_id` を設定しても**既定では左ペインに表示されない**。
利用するサービスの `enabled = true` を設定するか、設定ダイアログの「ネットワーク」＞「サービス」で
チェックを入れる（[1.2](#12-サブ構造体) / [3.2](#32-各パネルの責務)）。

### 6.1 Microsoft（SharePoint / OneDrive for Business）

Azure ポータルでアプリ（**パブリッククライアント**）を登録し、`client_id` を取得する。

1. [Azure ポータル](https://portal.azure.com/) → **Microsoft Entra ID（旧 Azure AD）→ アプリの登録 →
   新規登録**。
2. 「サポートされているアカウントの種類」で**任意の組織ディレクトリ＋個人の Microsoft アカウント**
   （マルチテナント）を選ぶと、`tenant_id` を `common` のまま運用できる。
3. **リダイレクト URI** はプラットフォーム「**モバイルアプリケーションとデスクトップアプリケーション**」を
   追加し、ループバック `http://localhost`（任意ポートのループバックを許可）を登録する。NextFiler は
   認証時に動的ポートで `http://localhost:{port}` を待ち受ける。
4. 「認証」で**パブリッククライアントフロー（モバイルおよびデスクトップ）を許可**を有効にする
   （クライアントシークレットは作らない）。
5. 「概要」に表示される**アプリケーション (クライアント) ID** を、`config.toml` の `[sharepoint].client_id`
   と `[onedrive].client_id` に設定する。
6. 特定テナントへ固定したい場合のみ `[sharepoint].tenant_id` に GUID／ドメインを指定する。未設定・空なら
   `common` で動作する。OneDrive for Business は `[sharepoint]` と同じ AuthService を共有するため、
   tenant は `[sharepoint].tenant_id` で決まる（[OAuth 仕様](../auth/oauth.md#resolving-tenant_id-and-the-shipped-default)）。

> `client_id` 未設定時は NextFiler 既定のパブリッククライアントが使われるため、まず試すだけなら
> 設定なしでも動作する。独自アプリを使う場合のみ上記を登録する。

### 6.2 Google Drive

GCP プロジェクトで「デスクトップアプリ」型 OAuth クライアントを発行し、`client_id` /
`client_secret` を登録する（Bring-your-own credentials）。手順の詳細は
[Google Drive 仕様 §3.0](../filesystem/google_drive.md#30-registering-credentials-bring-your-own-credentials) を参照。

- `client_id` は `config.toml` の `[google_drive].client_id` に設定する。
- `client_secret` は **`config.toml` に書かない**。設定ダイアログ →「ネットワーク」＞「Google Drive」から
  入力すると DPAPI で暗号化したファイルに保存される。

### 6.3 Dropbox

[Dropbox App Console](https://www.dropbox.com/developers/apps) でアプリを作成し、**App key** を取得する。
PKCE フローのため **App secret は不要**。手順の詳細は
[Dropbox 仕様 §3.3](../filesystem/dropbox.md#33-oauth-flow-pkce) を参照。

- App key を `config.toml` の `[dropbox].client_id` に設定する（設定一覧の `dropbox.client_id` でもよい。
  反映は再起動後）。未設定・空文字 `""`・空白のみなら未構成で、ログインを始めずに登録を促す案内を出す
  （NextFiler は Dropbox 用の app key を同梱しない。#2821）。
- リダイレクト URI として `http://localhost:48484` を登録する（Dropbox は完全一致が必要なため固定ポート）。

### 6.4 Box

[Box Developer Console](https://app.box.com/developers/console) で**カスタムアプリ**を作成し、認証方式に
**ユーザー認証（OAuth 2.0）** を選んで `client_id` / `client_secret` を取得する。Box の OAuth 2.0 は confidential client
（token 交換に `client_secret` が必須）で PKCE 非対応のため、Google Drive と同じ
Bring-your-own credentials 方式を採る。手順の詳細は
[Box 仕様 §3.0](../filesystem/box.md#30-registering-credentials-bring-your-own-credentials) を参照。

- `client_id` は `config.toml` の `[box].client_id` に設定する。
- `client_secret` は **`config.toml` に書かない**。設定ダイアログ →「ネットワーク」＞「Box」から入力すると
  DPAPI で暗号化したファイルに保存される。
- リダイレクト URI として `http://localhost:48485` を登録する（Box はポートを含む完全一致で照合するため
  固定ポート）。

---

## 7. 関連ドキュメント

- [Config Migration ガイド](../../development/config_migration.md) — スキーマバージョニングと移行手順
- [登録フォルダー仕様](registered_folders.md) — ブックマークのデータモデルと UI
- [キーボード操作仕様](keyboard.md) — 既定のキー割当と `[keybindings]` によるカスタマイズ
- [テーマ仕様](../ui/theme.md) — テーマ／フォント／言語の即時反映フロー
- [認証 / OAuth 仕様](../auth/oauth.md) — クラウドストレージの認証とトークン保存
- [非同期メッセージフロー](../../architecture/async_message_flow.md) — `AppMessage` バリアント一覧
