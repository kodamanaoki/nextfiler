# キーバインディング拡張ガイド

`src/presentation/keyboard/` 配下の構造と、キー割当の仕組み・新しいコマンドの追加手順を
説明します。キー入力は **chord → Command ID（`IDM_*`）束縛テーブル**（#878）で解決され、
そのテーブルは `config.toml` の `[keybindings]` でカスタマイズできます（#41）。

---

## ディレクトリ構造

```
src/presentation/keyboard/
├── constants.rs       # 仮想キーコード定数 (KEY_K, KEY_C, …)
├── handler.rs         # KeyboardHandler::dispatch (エントリポイント)
├── key_mapping.rs     # ナビゲーションキー判定 / 横取り判定 (should_handle_in_list_view)
├── binding.rs         # chord→Command ID 束縛テーブル (単一ソース) + 実効表の解決
├── binding/
│   ├── parse.rs       # chord 文字列 ("Ctrl+Shift+N") ⇔ Chord の相互変換
│   └── merge.rs       # config [keybindings] を既定表へ重ねて実効表を作る (#41)
├── search.rs          # インクリメンタルサーチの実装
├── tab_ops.rs         # タブ操作の実装
└── handlers/          # KeyHandler トレイト実装 (address_bar / global / list_view / tree_view)
    ├── address_bar.rs
    ├── global.rs
    ├── list_view.rs
    └── tree_view.rs
```

### 各ファイルの役割

| ファイル | 役割 |
|---|---|
| `constants.rs` | `u16` 仮想キーコード定数を集約。新しいキーはここに追加する。 |
| `handler.rs` | `KeyboardHandler::dispatch` が全キーイベントを受け取り、特殊段（Omnibar 起動・検索・Enter/Esc/Tab/Backspace）を処理したのち、束縛テーブルで Command ID を引いて `WM_COMMAND` を送る。 |
| `binding.rs` | **キー割当の単一ソース**。既定表 `BINDINGS`、コマンド名カタログ `COMMAND_CATALOG`、引き当て `command_for` / 横取り判定 `intercept_in_view`、実効表の解決 `init_from_config` / `table()`。 |
| `binding/parse.rs` | chord 文字列 ⇔ `Chord` の相互変換と、予約キー判定 `is_reserved`。 |
| `binding/merge.rs` | `config.toml` の `[keybindings]` を既定表へ重ねて実効束縛表を作る。バリデーションと警告。 |
| `key_mapping.rs` | ナビゲーションキー判定と、「そのキーをコマンドとして横取りするか」の判定（束縛テーブルから導出）。 |
| `handlers/` | `KeyHandler` トレイトを実装した個別ハンドラー。ウィジェット固有の前処理に使用。 |

---

## キーバインディング解決フロー

```
WM_KEYDOWN  /  WM_SYSKEYDOWN（Alt 併用キー, #1037）
    │           └ KeyEventFilter が binding::intercept_alt_in_view で横取り判定し、
    │             リスト / ツリーにフォーカスがあるときだけ転送する
    ▼
KeyboardHandler::handle_app_key_event   (handler.rs)
    │  KeyEventContext を構築 (vkey / ctrl / shift / alt / is_tree_focused)
    │
    ▼
dispatch()  特殊段 → 束縛テーブル の順
    │
    ├─ 特殊段（固定 chord→command に馴染まないもの。テーブルには載せない）
    │    ├ '/'・':'・'S'    Omnibar 起動（即時フィルタ / コマンドパレット / 検索モード）
    │    ├ インクリメンタルサーチ（英字のテキスト入力）
    │    └ Enter / Esc / Tab / Backspace（モード遷移・テキスト消費）
    │
    └─ 束縛テーブル（#878）
         chord = {vkey, ctrl, shift, alt} と scope = {List, Tree} を作り、
         binding::command_for(chord, scope) で Command ID を引く。
         見つかれば SendMessageW(WM_COMMAND, id) を送り、
         CommandHandler の 5 段ディスパッチへ合流する。
         未束縛（ツリーでの E/P/U 等）は LRESULT(0) で消費のみ＝「握り潰し」。
```

`command_for` はフォーカス文脈（scope）専用 → `Any` の順で完全一致を引き、無ければ修飾を
段階的に外して再試行する（完全一致 → Shift 除去 → Ctrl 除去 → 両方除去）。**`Alt` は外しません**
（外すと `Alt`+英字がメニューバーのニーモニックを奪うため）。詳細は `binding.rs` の doc コメント参照。

### Alt 併用キー（#1037）

`Alt` 併用キーは `WM_KEYDOWN` ではなく **`WM_SYSKEYDOWN`** で届くため、`WM_KEYDOWN` 用の
横取り判定（`intercept_in_view` → `should_handle_in_list_view`）には載せません。代わりに
`binding::intercept_alt_in_view` を `KeyEventFilter` が直接引き、リスト / ツリーにフォーカスが
あるときだけメインウィンドウへ転送します。

転送時は `DefWindowProc` へ 1 度だけ通してから消費します。user32 は「`Alt` 押下後に他キーの
`WM_SYSKEYDOWN` が `DefWindowProc` を通ったか」でメニューバー活性化の要否を決めるため、黙って
飲み込むと `Alt` を離した瞬間にメニューバーが開いてしまうからです（`TranslateMessage` は通さない
ので、未対応ニーモニックの `WM_SYSCHAR` 警告音は鳴りません）。

---

## 束縛テーブルの構造

`binding.rs` の 2 つの const が正典です。

- **`BINDINGS: &[Binding]`** — 既定のキー割当。`Binding { chord: Chord{key, ctrl, shift, alt}, scope, command: IDM_* }`。
- **`COMMAND_CATALOG: &[CommandSpec]`** — `CommandSpec { name, scope, command: IDM_* }`。
  `name` は設定ファイルでユーザーが書く安定したコマンド名（snake_case）。

`scope` は `List` / `Tree` / `Any`（フォーカス非依存）。同じキーがフォーカスで別コマンドに
なるのは `I` / `A` / `T`（リスト版 `info`/`properties`/`timestamp` と ツリー版
`tree_info`/`tree_attributes`/`tree_timestamp`）だけです。

`BINDINGS` と `COMMAND_CATALOG` の整合はテスト（`catalog_covers_every_default_binding` 等）が
保証します。片方を編集したらもう片方も対応させてください。

---

## 新しいコマンドを追加する手順

例として「選択アイテムのハッシュ値を表示」するコマンドを `G` キーに割り当てます。

### ステップ 1: Command ID を用意する

`src/presentation/components/menu.rs` の `define_menu_ids!` ブロック内に `IDM_*` を採番します
（`IDM_*` の定義はここが正典。マクロの外に `pub const` で書くと重複検査から漏れます）。
既存のメニュー/コマンドに相当するものがあれば再利用します。**採番は `ALL_MENU_IDS` の最大値 + 1**
にしてください。欠番（102-103 / 105-110 / 117-120 / 127 / 153-154 など、2026-07-25 時点）を埋めても
構いません。`0x8000` 以降はシェルコンテキストメニュー用の帯なので使いません。

値の重複はコンパイルでは検出されませんが、`menu` モジュールの `menu_ids_are_unique` テストが
`define_menu_ids!` の生成する `ALL_MENU_IDS` 全件を検査して落とします（#1015。#862 では
`IDM_EDIT_CUT` との衝突が実機で Shift+Delete の誤動作として現れました）。`command_registry` の
`ids_are_unique` はレジストリへの重複掲載のみを見ます。

### ステップ 2: 仮想キーコード定数を追加する

[src/presentation/keyboard/constants.rs](../../src/presentation/keyboard/constants.rs) に定数を追加します。

```rust
pub const KEY_G: u16 = 0x47;
```

### ステップ 3: 束縛テーブルへ登録する

[src/presentation/keyboard/binding.rs](../../src/presentation/keyboard/binding.rs) の
`BINDINGS` に既定割当を、`COMMAND_CATALOG` にコマンド名を追加します。

```rust
// BINDINGS へ:
b(Chord::plain(KEY_G), Scope::List, menu::IDM_FILE_HASH),
// COMMAND_CATALOG へ:
c("file_hash", Scope::List, menu::IDM_FILE_HASH),
```

既定キーを持たせない（メニュー / コマンドパレット専用にする）場合は、`BINDINGS` にも
`COMMAND_CATALOG` にも載せません。カタログは「既定表に現れるコマンド」の一覧である
（`catalog_entries_all_appear_in_defaults` が強制）ため、既定キーの無いコマンドは
`config.toml` の `[keybindings]` でも割り当てられません。例:
`IDM_BATCH_RENAME`・`IDM_COPY_PARENT_PATH`。

これだけで横取り判定（`intercept_in_view`）とディスパッチ（`command_for`）の両方に反映されます。
かつて必要だった `is_command_key` / `should_handle_in_list_view` / 用途別 `match` への個別登録は
不要です（#878 で束縛テーブル 1 か所へ集約済み）。

### ステップ 4: `CommandHandler` に実装を配線する

`WM_COMMAND(IDM_FILE_HASH)` を受ける先を `src/presentation/command_handler/` の該当サブモジュールへ
追加します。実際の IO は `application/` 層が担当します。

### ステップ 5: i18n 文字列 / パレット掲載（任意）

ユーザーへ表示する文字列は Fluent ファイル（`assets/i18n/{en,ja}/nextfiler.ftl`）へ追加し、
`crate::fl!("...")` で参照します。コマンドパレット等へ載せる場合は
`src/presentation/command_registry.rs` の `COMMANDS` に定義を追加します。

---

## 設定ファイルによるカスタマイズ（#41）

ユーザーは `config.toml` の `[keybindings]` で既定割当を上書きできます。

```toml
[keybindings]
"F3"     = "rename"     # "chord" = "コマンド名"
"Delete" = "delete"
"J"      = ""           # 空文字で無効化
```

- 起動時に [`binding::init_from_config`](../../src/presentation/keyboard/binding.rs) が
  `merge::build_effective` で既定表へ config を重ね、実効表を `OnceLock` へ格納します。
  `command_for` / `intercept_in_view` はこの実効表（未初期化時は `BINDINGS`）を引きます。
- chord 文字列の書式とコマンド名一覧は [`config.toml.example`](../../config.toml.example) と
  [keyboard.md](../specs/operations/keyboard.md#キーバインディングのカスタマイズ41) を参照。
- 不正なコマンド名・パース不能な chord・予約キーへの割当は `log::warn!` してスキップし、
  既定へフォールバックします（起動は妨げません）。
- ホットリロードは無く、変更は再起動で反映されます。

### 設計上の注意

- **予約キー**: 割り当てても効かないため `parse::is_reserved` が warn します。4 系統:
  (A) 特殊段が消費する `/`・`:`・`S`（単独）・`Ctrl`+英字・`Enter`/`Esc`/`Tab`/`Backspace`、
  (B) per-control ハンドラが素通しする単独の `PageUp`/`PageDown`（`Ctrl` 版はタブ操作の実束縛
  なので対象外）と `F5`（修飾非依存）、(C) `GlobalKeyHandler` がテーブルを経由せず固定コマンドを
  送る `F11`（プレビュー）・`Shift+Q`（クラウド管理、単独 `Q` は束縛可）、(D) OS がウィンドウ操作に
  使う `Alt+F4`・`Alt+Space`。
- **物理配列依存の刻印**: `:`(`VK_OEM_1`) / `^`(`VK_OEM_7`) / `\`(`VK_OEM_5`) は JIS 配列前提の
  刻印です。束縛テーブルが持つのは仮想キーコードで、UI/設定で刻印を提示する際は配列差に注意。
- **同一キーのフォーカス別動作**: 既定の `I`/`A`/`T`（リスト/ツリーで別コマンド）を*カスタム*で
  再現することはできません（フラットな chord→command マップのため。別キーへは割当可能）。

---

## 注意事項

- **検索モードとの競合**: アルファベットキーは検索モード中に文字入力として扱われます。
  束縛テーブルのキーは横取りされますが、`S` のように特殊段で使うキーは `handler.rs` の
  特殊段が優先します。
- **ビルド確認**: 変更後は必ず `cargo check` と `cargo test` でエラーが無いことを確認して
  ください（束縛テーブルとカタログの整合はテストが検証します）。
- **テストの所在**: 「chord × フォーカス状態 → Command ID」は `handler.rs` の
  `chord_and_focus_resolve_to_command_id_table`、既定表全件の引き当ては `binding.rs` の
  `every_default_binding_resolves_to_itself`、「どのキーを横取りしてメインウィンドウへ送るか」は
  `handlers/*.rs` 各ファイルの `*_key_routing_table` が表として持ちます（#895）。キーを増やしたら
  該当する表へ 1 行足してください。
