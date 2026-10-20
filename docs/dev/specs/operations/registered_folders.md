# 登録フォルダー（ブックマーク）詳細仕様

頻繁にアクセスするパスを登録し、アドレスバーや専用ダイアログから素早くジャンプできる機能の仕様。
ローカルパスに加え、SharePoint / OneDrive / Dropbox / Google Drive などの URL 形式パスも登録できる。

---

## 1. データモデル

### 1.1 RegisteredFolder

`src/domain/config.rs` に定義される登録フォルダーの単位:

```rust
pub struct RegisteredFolder {
    pub path: String,           // ローカルパス または クラウド URL
    pub label: Option<String>,  // 表示ラベル（None なら path から導出）
    pub cascade: bool,          // #1359: カスケード宛先メニューで階層サブメニューとして展開する（既定 false）
    pub alias: Option<String>,  // #1461: アドレス欄・移動先ダイアログで `/名前` と打って開くための別名（None なら無し）
}
```

| フィールド | 型 | 既定 | 保存 |
| --- | --- | --- | --- |
| `path` | `String` | （必須） | 常に出力 |
| `label` | `Option<String>` | `None` | `None` なら省略 |
| `cascade` | `bool` | `false` | `false` なら省略（`true` のときだけ `cascade = true`） |
| `alias` | `Option<String>` | `None` | `None` なら省略（キーごと出さない） |

- `alias`（#1461）は `/alias` で開くための別名。綴りの規則・重複の扱い・解決順（内蔵フォルダー名より
  優先）は [アドレスバー仕様 §12](../ui/address_bar.md#12-フォルダーエイリアス1461) を参照。

- `path` を欠く（または空白だけの）エントリは読み込み時に**そのエントリだけ**が捨てられる（#1289）。
  設定ファイル全体や他のエントリは巻き添えにならない。詳細は
  [設定ファイル仕様](configuration.md#エラーハンドリング方針)。
- `display_label()` は `label` があればそれを、無ければ `path` の末尾コンポーネントを返す。`path` が
  `https://` / `file://` / `archive://` で始まる場合は、末尾コンポーネントを URL デコードして人が
  読みやすい形にする（ネイティブパスはデコードしない。実在ディレクトリ名の `%` を変えないため）。

### 1.2 永続化フィールド

`AppConfig` に次のフィールドとして保持し、設定ファイル（TOML）にシリアライズされる:

```rust
pub registered_folders: Option<Vec<RegisteredFolder>>,
```

TOML 表現例:

```toml
registered_folders = [
    { path = "C:\\Users\\user\\Documents", label = "ドキュメント" },
    { path = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents", label = "Team" },
    { path = "D:\\Archive" },  # label は None のため省略される
    { path = "D:\\Work\\docs", alias = "docs" },  # アドレス欄で /docs と打つとここへ移動する
]
```

エントリ数が増えても設定ファイルが冗長にならないよう、各エントリはインラインテーブルの
配列としてまとめて書き出される。`config_repository` の保存時に `toml_edit` で整形している
（`toml::to_string` 既定のテーブル配列 `[[registered_folders]]` ではない）。読み込み側は
serde のデシリアライズで両書式を区別なく扱うため、旧来のテーブル配列形式の設定ファイルも
そのまま読み込める。

保存先は実行ファイル（`nextfiler.exe`）と同じディレクトリの `config.toml`。パスを決めるのは
`infrastructure::app_paths::config_file()`（`data_dir()` が `current_exe()` の親ディレクトリ）で、
`src/main.rs` はそれを呼んで `ConfigRepository` へ渡すだけ。
詳細は [設定仕様](configuration.md) を参照。

---

## 2. RegisteredFolderManager

`src/application/registered_folder_manager.rs`。登録フォルダーの状態をスレッドセーフに管理する
アプリケーション層のコンポーネント。

```rust
pub struct RegisteredFolderManager {
    folders: Mutex<Vec<RegisteredFolder>>,
    registered_cursor: Mutex<usize>,  // next_registered / prev_registered のカーソル位置（名残。下表）
    generation: AtomicU64,            // #1431: 一覧の世代。中身が実際に変わった変更でだけ進む
}
```

| メソッド | 役割 |
| --- | --- |
| `add(path)` | 同一パスが未登録なら追加（ラベルは `None`） |
| `add_with_label(path, label)` | ラベル付きで追加 |
| `get()` | 全登録フォルダーのリストを取得（複製） |
| `remove(path)` | 指定パスを削除（無ければ何もしない） |
| `rename(path, label)` | 指定パスのラベルを変更（`None` で削除） |
| `set_alias(index, alias)` | 指定インデックスのエイリアス（#1461）を設定。`None`・空白だけで解除。使えない綴り（`AliasRejection::Invalid`）と、大文字小文字を無視した他の行との重複（`Duplicate`）は拒否する。内蔵フォルダー名と同名は許可（ユーザー定義が優先＝上書き）。範囲外は何もしない |
| `move_up(index)` / `move_down(index)` | 並び順を 1 つ上/下へ入れ替え |
| `set_cascade(index, cascade) -> bool` | 指定インデックスの「階層メニューで展開」フラグ（#1359）を設定する。範囲外なら何もせず `false`、成功で `true` |
| `load_state(...)` | 設定から状態をロードし、既存内容を置き換え |
| `to_vec()` | 現在の状態を `Vec<RegisteredFolder>` で返す（設定保存用） |
| `generation() -> u64` | 一覧の世代（#1431）。`add` / `add_with_label` / `remove` / `rename` / `set_cascade` / `set_alias` / `move_up` / `move_down` / `load_state` のうち**中身が実際に変わったもの**でだけ進む（同一パスの再追加・存在しないパスの削除・同じ値の設定などは進めない。`load_state` だけは差分を取らず必ず進める） |
| `snapshot() -> (u64, Vec<RegisteredFolder>)` | 世代と一覧を**同じロックの下で**読む。世代は `folders` のロックを握ったまま進めるので「新しい一覧に古い世代」の組は作られない |
| `next_registered()` / `prev_registered()` | カーソルを進め/戻し、対応するパスを返す（端で循環）。登録 0 件なら `None`。**名残であり現行ビルドは使わない**（参照はこのファイルのテストだけ。アドレスバーの送り（端で止まり循環しない）は [§ 3.1](#31-アドレスバーからの呼び出し) の `AddressBarMode::RegisteredFolder` が自前の `cursor` で行う） |

---

## 3. UI と呼び出し導線

### 3.1 アドレスバーからの呼び出し

`src/presentation/keyboard/handlers/address_bar.rs`。アドレスバーの入力モードを次の enum で管理する:

```rust
enum AddressBarMode {
    Normal,
    History { cursor, saved_text },           // 入力履歴
    RegisteredFolder { cursor, saved_text },  // 登録フォルダー
}
```

| 操作 | 動作 |
| --- | --- |
| `Normal` 状態で ↓（VK_DOWN） | `RegisteredFolder` モードへ遷移し、先頭の登録フォルダーを表示（登録 0 件なら何もしない） |
| `RegisteredFolder` 中の ↓ / ↑ | 次 / 前の登録フォルダーへ。末尾では停止（循環しない）。先頭でさらに ↑ を押すと `Normal` に復帰 |
| Enter（VK_RETURN） | 表示中のパスを確定してナビゲーション |
| Esc（VK_ESCAPE） | 元のテキストを復元して `Normal` に戻る |

> [!NOTE]
> アドレスバーの ↑（VK_UP）は入力履歴（`History`）の呼び出しに割り当てられている。登録フォルダーは
> ↓（VK_DOWN）側に対応する。詳細は [keyboard.md](keyboard.md) を参照。

移動先・宛先ダイアログ（`FileOperationDialog`。[layout.md](../ui/layout.md) §4）も、上と同じ
`DialogMode::RegisteredFolder` による ↓ 循環を持つ。利用者の打鍵（プログラムの書き換えでない
`EN_CHANGE`）は循環モードを `Normal` へ戻す——戻さないと確定が循環中の控えを指したままになり、
打った文字列が捨てられてしまうため（#2317）。

### 3.2 登録フォルダーダイアログ

`src/presentation/dialogs/registered_folder_dialog.rs`。登録フォルダーを一覧表示する独立ダイアログ。

- リストボックス + 「実行」「閉じる」ボタンで構成。転送先として開いたとき（`Shift+C` / `Shift+M`、
  `action_label` が `Some`）だけ［階層から選ぶ…］（#1359）を足す
- `1`〜`9` キーで直接選択、Enter またはダブルクリックで確定
- 戻り値は `(Option<RegisteredFolderPick>, bool)` = （選ばれたもの, 変更有無）。
  `RegisteredFolderPick` は `Path(String)`（一覧の登録フォルダー）か `Cascade`（［階層から選ぶ…］）
- 絞り込みつきの横断ジャンプ（登録フォルダー・ピン留め・ドライブ・定番フォルダー・訪問履歴）は
  `go-to-place`（[commands.md](commands.md#場所へ移動)）が担う。このダイアログは登録の管理と転送先の
  選択のために残す

### 3.3 登録フォルダーへの転送（`Shift+C` / `Shift+M`）とカスケード宛先メニュー（#1359）

選択項目を登録フォルダーへコピー / 移動する入口は 2 つあり、**宛先の選び方だけが違う**。

| コマンド | 既定キー | 宛先の選び方 |
| --- | --- | --- |
| `copy-to-registered` / `move-to-registered` | `Shift+C` / `Shift+M` | 3.2 のダイアログ（一覧） |
| `copy-to-folder-menu` / `move-to-folder-menu` | なし（パレット・`[keybindings]` の名前指定） | カスケード宛先メニュー（階層ポップアップ） |

ダイアログの［階層から選ぶ…］は、同じ対象のままカスケード宛先メニューへ切り替える（ダイアログを
閉じてから `ModalDialogKind::TransferCascadeMenu` を投函し直す——モーダルループを入れ子にしない）。

対象の確定（選択が空・登録 0 件・対象の FS を引けないときの扱い）は両入口で
`FileOperationController::registered_transfer_sources` の 1 か所、宛先が決まった後（合成ビューの拒否・
冗長判定・投入）は `finish_registered_transfer` の 1 か所を通る。

カスケード宛先メニュー（`window_state/cascade_dest_menu.rs`）の形:

- ルートに登録フォルダーを並べる（先頭 9 件に数字キー）。`cascade = true` の登録フォルダーは
  サブメニュー、それ以外はその場で確定する項目。
- サブメニューの先頭は常に「このフォルダーへ」。その下に子フォルダーをサブメニューとして並べる
  （子を持つかは開くまで分からないので、全部を矢印付きにする）。
- 子フォルダーは**開いたときに**列挙する（[ポップアップの遅延サブメニュー](../ui/popup_menu.md)）。
  列挙中は「読み込み中…」を出し、「このフォルダーへ」は待たずに選べる。列挙はパンくずのフライアウト
  （#825）と同じ `TreeExpansionJob` で、隠しフォルダーの扱い・既知フォルダー名・上限 100 件
  （超えた件数は「他 N 件は表示していません」）も同じ。
- 列挙できない（未ログインのクラウド・アクセス拒否・通信断）ときは「サブフォルダーを読み込めません
  でした」と出す。「サブフォルダーはありません」とは区別する（読めなかっただけの場所を空と偽らない）。
- 子フォルダーの FS は、開いたときのアクティブペインのナビゲーターで解決する（宛先 FS と同じ）。
- 列挙は 1 フォルダーにつき 1 回だけ投げ、別のサブメニューへ移っても取り消さない（戻ったときに結果を
  そのまま使う）。取り消すのはメニューを閉じたとき。読み込めなかったフォルダーも、そのメニューを
  閉じるまでは読み直さない（開き直せば改めて読む）。

As/R の DIRECTORY コマンドにある「ファイルも選べる」「上位階層を参照する」は持たない。

### 3.4 設定ダイアログのブックマークパネル

`src/presentation/dialogs/settings_dialog/category/panel_bookmark.rs`。設定ダイアログ内で登録フォルダーを
CRUD・並べ替えする。

| ボタン | 動作 |
| --- | --- |
| 追加 | Win32 `IFileOpenDialog`（フォルダー選択）でパスを選び追加 |
| 削除 | 選択行を削除 |
| 上へ / 下へ | 選択行の並び順を入れ替え |
| 階層メニューで展開（チェック） | 選択行の `cascade` を切り替える（#1359）。未選択なら無効。展開する行は一覧の末尾に ` ▸` |
| エイリアス（テキスト欄） | 選択行の `alias` を編集する（#1461）。未選択なら無効。打鍵中は `check_alias` で検証だけしてバルーンで知らせ、フォーカスを外したとき・OK のときに `set_alias` で保存する。拒否された綴りは保存せず欄を保存値へ戻す。設定した行は一覧に ` /alias` を添える（` ▸` の手前） |
| フォルダーバーを表示する（チェック） | `window.show_folder_bar`（#1431）。表示パネル（`panel_display`）は満杯なので、登録フォルダーの置き場であるこのパネルに置く。他の部品と違い保持源が manager でなく `config`（OK で `config.window.show_folder_bar` へ書く） |

OK 確定時に `config.registered_folders = manager.to_vec()` を設定へ反映し、設定リポジトリ経由で保存する。

### 3.5 フォルダーバー（#1431）

登録フォルダーをヘッダー帯の 3 行目に 1 件 1 ボタンで常時並べる常設バー。クリックでアクティブペインを移動し、ファイルのドロップでそのフォルダーへコピー / 移動する。ボタンの並びと同期（`generation` / `snapshot` を使った世代照合）、`notify_changed` を呼ぶ変更経路、ドロップの宛先 `DropDestination::RegisteredFolder` は [フォルダーバー仕様](../ui/folder_bar.md) を参照。

---

## 4. 関連ドキュメント

- [キーボードショートカット](keyboard.md) — アドレスバーのキー操作
- [フォルダーバー](../ui/folder_bar.md) — 登録フォルダーの常設バー（#1431）
- [アドレスバー UI 仕様](../ui/address_bar.md) — §12 にフォルダーエイリアス（`/alias`・`/$ラベル`・`~`、#1461）の展開規則
