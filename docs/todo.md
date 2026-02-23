# Nextfiler TODO List

## 🧪 テスト拡充 (Testing)

### 優先度 高
- [ ] **`ZipArchiveProvider` – 暗黙的ディレクトリの `exists` / `list_directory`**: `folder/` エントリを持たず `folder/file.txt` だけを含む ZIP を対象に、`exists("folder")` が `true` を返し、`list_directory("")` が `folder` を含むことを検証する。実環境で最も多い ZIP 形式で未検証。(`zip_provider.rs`)
- [ ] **`FileService::request_create_dir` – `parent_path` 指定あり**: `parent_path` 引数を渡した場合（再帰フォルダ作成の実際の呼び出しパターン）の動作をテストする。現状はフラットパスのみ検証。(`file_service_test.rs`)
- [ ] **`FileService` エラー通知の操作名検証（全操作）**: `rename` / `copy` / `move` 失敗時に `notify_complete` へ渡る `op_name` 文字列が正しいか検証する。現状 `create_dir` のみ確認済み。ローカライズ破損の早期検出に直結。(`file_service_test.rs`)
- [ ] **`VirtualPath::from_string` – シェルパス判定の境界ケース**: `"shellextension"` や `"::{"`（閉じなしブレース）など境界入力を渡したとき、正しく `Physical` / `Shell` に分岐するかテストする。アドレスバー誤判定の防止に重要。(`virtual_path.rs`)
- [ ] **`ArchiveFileSystem::get_item` – ファイル/ディレクトリの区別**: 末尾 `/` や `\` を持つエントリ名で `FileType::Directory`、そうでなければ `FileType::File` が返ることを実 ZIP データで検証する。(`archive_filesystem.rs`)

### 優先度 中
- [ ] **`Pane` – タブ切り替え後のアクティブパスとリスト更新**: `switch_tab(idx)` 後に `active_tab().current_path` が変わること、および対応する `list_view` が正しく切り替わることをテストする。(`pane_test.rs`)
- [ ] **`FileService` キャンセルトークン経由の中断通知**: コピー/削除操作をキャンセルしたとき、`notify_complete` が適切に呼ばれる（またはされない）ことを検証する。進捗ダイアログのキャンセルボタンの動作保証に必要。(`file_service_test.rs`)
- [ ] **`NavigationHandler` – 未知コマンドIDは `None` を返す**: `u32::MAX` など存在しないコマンド ID を渡したとき、`handle()` がクラッシュせず `None` を返すことをテストする。(`command_handler/tests.rs`)
- [ ] **`normalize_path_buf` – Windows 予約デバイス名（CON, NUL 等）**: `CON` / `NUL` / `PRN` を含む物理パスを渡したとき `normalize()` がパニックしないことを検証する。ファイル名バリデーション強化の足がかりにもなる。(`virtual_path.rs`)

### 優先度 低
- [ ] **`ZipArchiveProvider::list_directory` – `__MACOSX` エントリのフィルタリング**: macOS 作成の ZIP に含まれる `__MACOSX/` プレフィックスエントリが結果から除外されることを、実際にそのエントリを含む ZIP で検証する。(`zip_provider.rs`)

## 🔧 リファクタリング (Refactoring)

### 優先度 高
- [ ] **`WindowState` ゴッドオブジェクトの分解**: `WindowState` が UI管理・ファイル操作・ツリービュー同期・フォーカス管理など多様な責務を担っている。`PaneController` / `TreeController` などサブコントローラを導入し、`WindowState` を薄い協調役（Coordinator）にする。
- [ ] **`handle_file_op_complete` の分割**: 完了後処理（ダイアログクローズ・エラー表示・リフレッシュ・ツリー同期・フォーカス復元）が1メソッドに詰め込まれている（~95行）。`on_error` / `sync_tree_after_op` などプライベートメソッドに分割する。(`file_operation_handlers.rs` L14-109)
- [ ] **フォーカスアイテム取得ボイラープレートの共通化**: `file_ops_properties.rs` / `file_ops_crud.rs` / `file_ops_transfer.rs` 等で `list_view → get_focused_item_index → current_items.get(...)` のパターンが多数重複。`Pane` または `WindowState` に `get_focused_item(pane_idx) -> Option<&FileItem>` ヘルパーを追加しDRY化する。
- [ ] **`refresh_pane` の選択復元ロジック整理**: 3段階の優先度（target_name / temp_focused_index / 現在選択）で分岐する選択復元ロジックを `SelectionStrategy` 列挙体に抽出し、メソッドを分かりやすくする。(`ui_management.rs` L79-195)

### 優先度 中
- [ ] **`Navigator::set_path` と `apply_path` の重複解消**: 両者で `current_fs` を更新するマッチ式がほぼ同一（`provider` 検索 → `archive_fs_factory.create`）。`update_current_fs(path)` を共通プライベートメソッドとして抽出する。(`navigator.rs`)
- [ ] **`KeyEventFilter::process_keydown` の分割**: 1メソッド（~195行）でフォーカス判定・修飾キー判定・各コントロール別分岐・コマンド送信まで処理している。`handle_address_bar_key()` / `handle_listview_key()` / `handle_treeview_key()` に分割し、`process_keydown` はディスパッチャに留める。
- [ ] **`save_config` 内の `splitter_pos` 二重代入を削除**: `config.window.splitter_pos = Some(...)` が2行（L142, L154）に重複して存在する。片方を削除する。(`layout_config.rs`)
- [ ] **シェルGUID文字列の定数化**: `"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"` が `tree_view_management.rs` 内に3箇所ハードコードされている。`constants.rs` 等に `SHELL_GUID_THIS_PC` として定数化する。
- [ ] **`file_service.is_some()` 二重チェックパターンの解消**: `if self.file_service.is_some() { if let Some(fs) = &self.file_service { ... } }` という冗長な二重アクセスパターンを `with_file_service(|fs| { ... })` 形式のヘルパーに置き換える。(`file_ops_crud.rs` 等)

### 優先度 低
- [ ] **`format_with_commas` の移動**: 汎用フォーマットユーティリティが `ui_management.rs` 末尾に孤立。`presentation/utils.rs` 等へ移動して再利用可能にする。

## 📚 ドキュメント (Documentation)

## 🚀 機能追加 (Features)

### 一般機能
- [ ] **ブックマーク**: 頻繁にアクセスするパスを登録・ジャンプできる機能（履歴とは別管理）
- [ ] **コマンドパレット**: `Ctrl+Shift+P` 等で全コマンドを検索・実行できるインターフェース
- [ ] **キーバインディング**: ユーザー設定ファイルによるショートカットキーのフルカスタマイズ

### ファイル操作
- [ ] **高度な一括リネーム**: 正規表現置換、連番付与、プレビュー機能を備えたリネームツール
- [ ] **ディレクトリ比較・同期**: 左右ペインの比較、差分強調表示、双方向同期機能
- [ ] **クイックプレビュー**: スペースキー等でファイルの中身（画像、テキスト、コード）を高速プレビュー (Quick Look)
- [ ] **フォルダサイズ計算**: 選択したフォルダ以下の合計サイズをオンデマンドで計算・表示
- [ ] **重複ファイル検索**: ハッシュ値やサイズ比較による重複ファイルの検出と一括削除
- [ ] **ゴミ箱からの復元**: ゴミ箱内のファイル/フォルダを元のパスへ復元する操作（ゴミ箱ブラウズ機能と連携）
- [ ] **クリップボード履歴（コピーキュー）**: 複数回コピーしたファイルをリスト管理し、貼り付け先で履歴から選択できる多段コピーキュー
- [ ] **ファイルハッシュ値表示**: 選択ファイルのMD5/SHA-256ハッシュを即座に計算・コピーできる機能（整合性確認用）
- [ ] **バッチ属性変更**: 複数ファイルの読み取り専用・隠しファイル・アーカイブ属性等をまとめて変更するダイアログ

### ファイルシステム拡張
- [ ] **シェルネームスペース**: シェルネームスペース（ゴミ箱、PCなど）のブラウズ対応
- [ ] **圧縮ファイル**: 圧縮ファイルの中身をフォルダーとしてブラウズ
- [ ] **クラウドストレージ**: Google Drive, OneDrive, iCloud, SharePoint等への対応
- [ ] **ネットワークプロトコル**: FTP, SMB, HTTP等への対応
- [ ] **検索フォルダー**: 検索結果を仮想フォルダーとして扱う機能
- [ ] **ファイルタグ付け**: OSの階層構造に依存しないファイル/フォルダへのタグ付けと抽出機能

### 検索・フィルタ
- [ ] **インクリメンタルフィルタ**: ファイルリストにフォーカスがある状態でキー入力すると表示エントリをリアルタイム絞り込みする機能
- [ ] **コンテンツ検索（全文検索）**: Windows Search インデックスや独自テキストスキャンで**ファイルの中身**を含む検索を行い結果をリスト表示する機能

### セッション・状態管理
- [ ] **セッション保存と復元**: 終了時に開いているタブ・パス・ペイン構成・ソート状態を保存し次回起動時に完全復元する機能
- [ ] **ピン留めタブ**: タブを固定してセッションをまたいで常に表示させる機能（ブックマークとは別概念）

### 国際化 (i18n)
- [ ] **残りのハードコード文字列のi18n化**: `file_operation_handlers.rs`の操作名やエラータイトル、各ダイアログの初期化エラー（"〇〇の作成に失敗しました: {}"）などの日本語固定文字列を `fl!` に置き換える。

### UI/UX改善
- [ ] **外観**: Fluent2, Material Designなどのモダンなデザイン適用
- [ ] **テーマ対応**: ダークモード/ライトモード切替機能
- [ ] **カラーテーマ**: ユーザーによるアクセントカラー等のカスタマイズ
- [ ] **背景画像**: ウィンドウ背景への画像設定（不透明度調整など）
- [ ] **高DPI対応**: 異なるディスプレイ解像度でも崩れないレイアウトと鮮明なアイコン表示 (#10)
- [ ] **タブの色分け**: 特定のパス（本番環境、システムフォルダ等）に基づくタブや背景色の自動変更
- [ ] **コマンドバーの機能強化**: 標準で使用できるコマンドボタンの種類を増やし、より多くの操作をワンクリックで実行可能にする
- [ ] **ツールバーのカスタマイズ**: ユーザーがツールバー（コマンドバー）に表示するボタンを自由に配置・変更し、その設定を保存・復元できる機能
- [ ] **ペインレイアウトのプリセット保存**: 左右ペイン・ツリー表示等のレイアウト構成を名前付きプリセットとして保存・瞬時切り替えできる機能
- [ ] **マウスジェスチャー/サイドボタン対応**: 進む/戻るサイドボタンでのナビゲーション履歴移動、右ボタン+ホイールでのタブ切り替え等のジェスチャー機能

## 🐛 バグ修正 (Bug Fixes)
- [x] **フォーカス管理の最終テストとエッジケースの修正**: マウス・キーボードを組み合わせた一連の操作フローでのフォーカス移動テスト、およびバグの修正
