# キーバインディング拡張ガイド

`src/presentation/keyboard/` 配下の構造と、新しいコマンドを追加する手順を説明します。

---

## ディレクトリ構造

```
src/presentation/keyboard/
├── constants.rs       # 仮想キーコード定数 (KEY_K, KEY_C, …)
├── handler.rs         # KeyboardHandler: dispatch ロジック (エントリポイント)
├── key_mapping.rs     # is_navigation_key / should_handle_in_list_view などの判定関数
├── navigation.rs      # Return / Space / Home / Tab / Escape / L / \ の実装
├── file_ops.rs        # K / N / E / I / B / X / P / U / T / D / Del / C / M / R / A / Q の実装
├── tab_ops.rs         # Ctrl+Insert / Ctrl+F4 / Ctrl+PageUp / Ctrl+PageDown の実装
├── view_mode.rs       # 1 / 2 / 3 / 4 の実装
├── search.rs          # インクリメンタルサーチの実装
├── tree_ops.rs        # ツリービューフォーカス時の操作
└── handlers/          # KeyHandler トレイト実装 (address_bar / global / list_view / tree_view)
    ├── mod.rs
    ├── address_bar.rs
    ├── global.rs
    ├── list_view.rs
    └── tree_view.rs
```

### 各ファイルの役割

| ファイル | 役割 |
|---|---|
| `constants.rs` | `u16` 仮想キーコード定数を集約。新しいキーはここに追加する。 |
| `handler.rs` | `KeyboardHandler::dispatch` がすべてのキーイベントを受け取り、6 段階でサブモジュールへ振り分ける。 |
| `key_mapping.rs` | リストビュー・ツリービュー・検索モードでの「そのキーをコマンドとして扱うか」の判定ロジック。 |
| `navigation.rs` | パス移動・フォーカス切り替えなどのナビゲーション系コマンド実装。 |
| `file_ops.rs` | ファイル作成・コピー・削除などのファイル操作コマンド実装。 |
| `tab_ops.rs` | タブの新規作成・閉じる・切り替え。 |
| `view_mode.rs` | シングル/デュアル表示・ツリー表示・アドレスバーフォーカスの切り替え。 |
| `handlers/` | `KeyHandler` トレイトを実装した個別ハンドラー。ウィジェット固有の前処理に使用。 |

---

## キーバインディング解決フロー

```
WM_KEYDOWN
    │
    ▼
KeyboardHandler::handle_app_key_event   (handler.rs)
    │  KeyEventContext を構築 (vkey / ctrl / shift / is_tree_focused)
    │
    ▼
dispatch()  6 段階の優先順序で処理
    │
    ├─1─ handle_search()         検索モードのキー処理
    │         マッチしなければ検索を終了
    │
    ├─2─ tab_ops::handle()       Ctrl+Insert / Ctrl+F4 / Ctrl+PageUp/Down
    │
    ├─3─ handle_view_mode()      1 / 2 / 3 / 4
    │
    ├─4─ handle_navigation()     Return / Space / Home / Tab / Escape / L / \
    │
    ├─5─ handle_tree_ops()       ツリーフォーカス時専用操作
    │         ツリー非対応コマンドはここでブロック
    │
    └─6─ handle_file_ops()       K / N / E / I / B / X / P / U / T / D / Del / C / M / R / A / Q
```

`handle_file_ops` は `FileOperationController` / `FileExecuteController` / `FilePropertiesController`
へ処理を委譲し、実際の IO は `application/` 層が担当します。

---

## 現在のキーバインド一覧

### ファイル操作 (`file_ops.rs`)

| キー | コマンド |
|---|---|
| `K` | ディレクトリ新規作成 |
| `N` | ファイル新規作成 |
| `C` | コピー |
| `M` | 移動 |
| `D` / `Del` | 削除 |
| `R` | 名前変更 |
| `B` | 複製 |
| `E` | エディタで開く |
| `X` | 実行 |
| `P` | 圧縮 (ZIP) |
| `U` | 展開 (ZIP) |
| `T` | タイムスタンプ変更 |
| `I` | ファイルプロパティ表示 |
| `A` | 属性の変更 |
| `Q` | 登録フォルダーのトグル |

### ナビゲーション (`navigation.rs`)

| キー | コマンド |
|---|---|
| `Enter` | アドレスバー確定 / フォルダを開く |
| `Space` | 選択トグル + 次アイテムへ移動 |
| `Home` | 全選択トグル |
| `Tab` | ペイン / ツリービュー切り替え |
| `Escape` | アプリ終了確認 |
| `L` | パス入力ダイアログ |
| `Shift+L` | 登録フォルダーダイアログ |
| `\` | ドライブルートへ移動 |

### 表示切り替え (`view_mode.rs`)

| キー | コマンド |
|---|---|
| `1` | シングルペイン表示 |
| `2` | デュアルペイン表示 |
| `3` | ツリービューのトグル |
| `4` | アドレスバーにフォーカス |

### タブ操作 (`tab_ops.rs`)

| キー | コマンド |
|---|---|
| `Ctrl+Insert` | 新規タブ |
| `Ctrl+F4` | タブを閉じる |
| `Ctrl+PageUp` | 前のタブへ |
| `Ctrl+PageDown` | 次のタブへ |

---

## 新しいコマンドを追加する手順

ここでは例として「選択アイテムをクリップボードへパスとしてコピー」するコマンドを
`V` キーに割り当てるケースで説明します。

### ステップ 1: 仮想キーコード定数を追加する

[src/presentation/keyboard/constants.rs](../../src/presentation/keyboard/constants.rs) に定数を追加します。

```rust
pub const KEY_V: u16 = 0x56;
```

Windows 仮想キーコードは `VK_*` 定義 (0x41 = A … 0x5A = Z) に対応します。

### ステップ 2: `is_command_key` に登録する

[src/presentation/keyboard/handler.rs](../../src/presentation/keyboard/handler.rs) の
`is_command_key` 関数に追加します。ツリービューフォーカス時にこのキーをリストビューへ
流すかどうかの判定に使われます。

```rust
pub fn is_command_key(vkey: u16) -> bool {
    use constants::*;
    matches!(
        vkey,
        KEY_K | KEY_N | /* … 既存 … */ | KEY_V   // ← 追加
    )
}
```

### ステップ 3: `should_handle_in_list_view` に登録する

[src/presentation/keyboard/key_mapping.rs](../../src/presentation/keyboard/key_mapping.rs) の
`should_handle_in_list_view` 関数に追加します。検索モード中などでコマンドとして
処理するかの判定に使われます。

```rust
pub fn should_handle_in_list_view(vkey: u16, ctrl_pressed: bool, is_alpha: bool, is_searching: bool) -> bool {
    if vkey == VK_SPACE.0
        || /* … 既存 … */
        || vkey == KEY_V   // ← 追加
    {
        return true;
    }
    // …
}
```

### ステップ 4: `handle_file_ops` でキーをディスパッチする

[src/presentation/keyboard/file_ops.rs](../../src/presentation/keyboard/file_ops.rs) の
`match vkey` に追加します。

```rust
KEY_V => {
    // ハンドラーを呼び出す
    FileOperationController::handle_copy_path_to_clipboard(state, active_idx);
}
```

コマンドの性質によって呼び出し先を選択してください。

| 性質 | 呼び出し先 |
|---|---|
| ファイルの作成・削除・コピー等 | `FileOperationController` |
| ファイルの実行・エディタで開く | `FileExecuteController` |
| プロパティ・属性・タイムスタンプ | `FilePropertiesController` |

### ステップ 5: `command_handler/` にハンドラーを実装する

[src/presentation/command_handler/file_ops.rs](../../src/presentation/command_handler/file_ops.rs)
または適切なサブモジュールに実装を追加します。

```rust
impl FileOpsHandler {
    pub fn handle_copy_path_to_clipboard(state: &mut WindowState, pane_idx: usize) {
        // 選択アイテムのパスを取得してクリップボードへ書き込む
        // …
    }
}
```

### ステップ 6: i18n 文字列を追加する

ユーザーへ表示する文字列がある場合は Fluent ファイルへ追加します。

**[assets/i18n/en/nextfiler.ftl](../../assets/i18n/en/nextfiler.ftl)**
```
op-copy-path = Copy path to clipboard
```

**[assets/i18n/ja/nextfiler.ftl](../../assets/i18n/ja/nextfiler.ftl)**
```
op-copy-path = パスをクリップボードにコピー
```

コード内では `crate::fl!("op-copy-path")` マクロで参照します。

---

## 注意事項

- **ツリービューへの流し込み制御**: `handler.rs` の dispatch ステップ 5 で、ツリービューフォーカス時に
  コマンドをリストビューへ転送するかどうかを `KEY_K | KEY_N | KEY_X | KEY_B` の条件で制御しています。
  新しいコマンドをツリービューフォーカス中にも有効にする場合はここも更新してください。

- **検索モードとの競合**: アルファベットキーは検索モード中に文字入力として扱われます。
  `Q` キーのように修飾なしでも常にコマンドとして扱う場合は `should_handle_in_list_view` で
  `is_searching` の値に関わらず `true` を返す必要があります。

- **ビルド確認**: 変更後は必ず `cargo check` でコンパイルエラーがないことを確認してください。
