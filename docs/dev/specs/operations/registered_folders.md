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
}
```

| フィールド | 型 | 既定 | 保存 |
| --- | --- | --- | --- |
| `path` | `String` | （必須） | 常に出力 |
| `label` | `Option<String>` | `None` | `None` なら省略 |
| `cascade` | `bool` | `false` | `false` なら省略（`true` のときだけ `cascade = true`） |

- `path` を欠く（または空白だけの）エントリは読み込み時に**そのエントリだけ**が捨てられる（#1289）。
  設定ファイル全体や他のエントリは巻き添えにならない。詳細は
  [設定ファイル仕様](configuration.md#エラーハンドリング方針)。
- `display_label()` は `label` があればそれを、無ければ `path` の末尾コンポーネントを返す。HTTPS URL の
  場合は URL デコードして人が読みやすい形にする。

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
]
```

エントリ数が増えても設定ファイルが冗長にならないよう、各エントリはインラインテーブルの
配列としてまとめて書き出される。`config_repository` の保存時に `toml_edit` で整形している
（`toml::to_string` 既定のテーブル配列 `[[registered_folders]]` ではない）。読み込み側は
serde のデシリアライズで両書式を区別なく扱うため、旧来のテーブル配列形式の設定ファイルも
そのまま読み込める。

保存先は実行ファイル（`nextfiler.exe`）と同じディレクトリの `config.toml`。`src/main.rs` が
`current_exe()` の親ディレクトリに `config.toml` を結合してパスを決め、`ConfigRepository` へ渡す。
詳細は [設定仕様](configuration.md) を参照。

---

## 2. RegisteredFolderManager

`src/application/registered_folder_manager.rs`。登録フォルダーの状態をスレッドセーフに管理する
アプリケーション層のコンポーネント。

```rust
pub struct RegisteredFolderManager {
    folders: Mutex<Vec<RegisteredFolder>>,
    registered_cursor: Mutex<usize>,  // アドレスバー循環時のカーソル位置
}
```

| メソッド | 役割 |
| --- | --- |
| `add(path)` | 同一パスが未登録なら追加（ラベルは `None`） |
| `add_with_label(path, label)` | ラベル付きで追加 |
| `get()` | 全登録フォルダーのリストを取得（複製） |
| `remove(path)` | 指定パスを削除（無ければ何もしない） |
| `rename(path, label)` | 指定パスのラベルを変更（`None` で削除） |
| `move_up(index)` / `move_down(index)` | 並び順を 1 つ上/下へ入れ替え |
| `load_state(...)` | 設定から状態をロードし、既存内容を置き換え |
| `to_vec()` | 現在の状態を `Vec<RegisteredFolder>` で返す（設定保存用） |
| `next_registered()` / `prev_registered()` | カーソルを進め/戻し、対応するパスを返す（端で循環）。登録 0 件なら `None` |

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

- リストボックス + 「実行」「閉じる」ボタンで構成
- `1`〜`9` キーで直接選択、Enter またはダブルクリックで確定
- 戻り値は `(Option<String>, bool)` = （選択パス, 変更有無）

### 3.3 設定ダイアログのブックマークパネル

`src/presentation/dialogs/settings_dialog/category/panel_bookmark.rs`。設定ダイアログ内で登録フォルダーを
CRUD・並べ替えする。

| ボタン | 動作 |
| --- | --- |
| 追加 | Win32 `IFileOpenDialog`（フォルダー選択）でパスを選び追加 |
| 削除 | 選択行を削除 |
| 上へ / 下へ | 選択行の並び順を入れ替え |

OK 確定時に `config.registered_folders = manager.to_vec()` を設定へ反映し、設定リポジトリ経由で保存する。

---

## 4. 関連ドキュメント

- [キーボードショートカット](keyboard.md) — アドレスバーのキー操作
- [アドレスバー UI 仕様](../ui/address_bar.md)
