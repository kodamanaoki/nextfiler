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
├── navigation.rs      # Enter / Backspace / Tab / Esc の特殊段 (dispatch から呼ぶ)
├── search.rs          # インクリメンタルサーチの特殊段 (dispatch から呼ぶ)
├── tab_ops.rs         # タブ操作の実装
├── cheat_sheet.rs     # F1 のショートカット一覧の内容モデル (#906)
├── global_hotkey.rs   # 前面化グローバルホットキー (RegisterHotKey) の chord 解釈・検証 (#1441)
├── key_mapping.rs     # ナビゲーションキー判定 / 横取り判定 (should_handle_in_list_view)
├── binding.rs         # chord→Command ID 束縛テーブル (単一ソース) + 実効表の解決
├── binding/
│   ├── parse.rs       # chord 文字列 ("Ctrl+Shift+N") ⇔ Chord の相互変換
│   ├── merge.rs       # config [keybindings] を既定表へ重ねて実効表を作る (#41)
│   └── keymap_draft.rs  # キーバインド編集パネルの編集状態 (Win32 非依存, #1409)
├── handlers.rs        # KeyHandler / KeyboardStateProvider トレイト定義 + サブモジュール宣言
└── handlers/          # KeyHandler 実装 (フォーカス先ごとの前段)
    ├── global.rs
    ├── list_view.rs
    ├── tree_view.rs
    ├── address_bar.rs
    ├── filter_input.rs    # Omnibar の Filter / Search / Mark モード
    ├── command_input.rs   # Omnibar の Command / Tabs モード
    ├── preview.rs         # プレビューペイン本文 / 検索バーのキー処理 (#1362)
    └── test_support.rs    # #[cfg(test)]。記録用プロバイダーと Outcome (#895)
```

（モジュール定義は `module.rs` + `module/` 規約どおり `keyboard.rs` / `binding.rs` / `handlers.rs`
が担う。`mod.rs` は使わない。）

### 各ファイルの役割

| ファイル | 役割 |
|---|---|
| `constants.rs` | `u16` 仮想キーコード定数を集約。新しいキーはここに追加する。 |
| `handler.rs` | `KeyboardHandler::dispatch` が転送されたキーイベントを受け取り、特殊段（Omnibar 起動・検索・Enter/Esc/Tab/Backspace）を順に通したのち、束縛テーブルで Command ID を引いて `CommandHandler::handle` を直接呼ぶ（#1896。`WM_COMMAND` を送り返すと `&mut WindowState` の排他参照が二重になるため）。特殊段の実体は `search.rs` / `navigation.rs` にある。 |
| `navigation.rs` | `Enter` / `Backspace` / `Tab` / `Esc` の特殊段（`handle_navigation`）。Omnibar 各モード連携・アドレス入力の正規化・SMB 接続・D&D 中止・フォーカス巡回などのフォーカス文脈カスケードを持つ。`Tab` の巡回順（アドレスバー → コマンドバー → ツリー → ペイン群 → プレビュー。`Shift+Tab` は逆回り。#827 / #1532 / #1362）は `TabCycle` が唯一の定義元。 |
| `search.rs` | インクリメンタルサーチの特殊段（`handle_search`）と、前方 / 後方への再ジャンプ。 |
| `tab_ops.rs` | タブの追加 / クローズ / 切替の実処理。`Ctrl` 併用のタブ操作コマンドの実行先。 |
| `binding.rs` | **キー割当の単一ソース**。既定表 `BINDINGS`、コマンド名の引き当て `command_for_name`、chord の引き当て `command_for` / 横取り判定 `intercept_in_view`・`intercept_shift_in_view`・`intercept_ctrl_in_view`・`intercept_alt_in_view`、実効表の解決 `init_from_config` / `table()`。コマンドごとの `scope` / `category` は `command_registry` が持つ（#1530）。 |
| `binding/parse.rs` | chord 文字列 ⇔ `Chord` の相互変換と、予約キー判定 `is_reserved`。 |
| `binding/merge.rs` | `config.toml` の `[keybindings]` を既定表へ重ねて実効束縛表を作る（`build_effective`）。バリデーションと警告。 |
| `key_mapping.rs` | 「コントロール既定へ素通しするキー」（`is_navigation_key` / `is_tree_navigation_key`。完全一致の割当があれば `intercept_pass_through_key` が横取りへ回す・#1575）と、「そのキーをコマンドとして横取りするか」（`should_handle_in_list_view`、束縛テーブルから導出。修飾なし・`Shift`・`Ctrl` の 3 レーンを引く）の判定。 |
| `cheat_sheet.rs` | `F1`（`IDM_HELP_SHORTCUTS`）で開くショートカット一覧ダイアログの「カテゴリ → 行」を組み立てる、Win32 に触れない内容モデル（#906）。 |
| `global_hotkey.rs` | 前面化のグローバルホットキー（`RegisterHotKey`, #1441）の chord の解釈・検証と、Win32 の 2 つの表現との変換。受け付ける集合は `[keybindings]` と同じパーサ・予約述語に、「`Ctrl` か `Alt` を含む」条件を足したもの。 |
| `binding/keymap_draft.rs` | キーバインド編集パネル（#1409）の編集状態（`KeymapDraft`）。いま効いている束縛表を複製して割当・削除・既定へ戻すを当て、衝突の判定と置き換えを決める。保存するのは既定表との差分だけ。 |
| `handlers.rs` | `KeyHandler`（キーイベント処理の共通インターフェース）と `KeyboardStateProvider`（フォーカス / キー状態の注入点。テストで差し替える）のトレイト定義。 |
| `handlers/` | `KeyHandler` を実装したフォーカス先ごとの前段。`KeyEventFilter` がフォーカスから 1 つ選んで呼ぶ。`preview.rs` はプレビューペインにフォーカスがある間だけ働き、一覧のキーは奪わない（#1362）。 |

---

## キーバインディング解決フロー

```
WM_KEYDOWN  /  WM_SYSKEYDOWN（Alt 併用キー, #1037）
    ▼
KeyEventFilter::process_keydown   (key_event_filter.rs)  ← 横取り段
    │  ⓪ 二段ストロークの 2 打目待ち（#1351）: UIState.pending_prefix が立っている間は、
    │       WM_SYSKEYDOWN 分岐・インラインリネーム・プレビュー検索・グローバル段より手前で
    │       pending_key_action を見る。一覧 / ツリーへの打鍵（修飾キー単独と VK_PROCESSKEY を除く）
    │       は dispatch へ転送し、それ以外（アドレスバー等）なら待ちを解除して通常処理へ進む。
    │  ① GlobalKeyHandler（フォーカス非依存で最初に走る）
    │       binding::FOCUS_INDEPENDENT_COMMANDS（F1 など 8 件。#906 ほか）はテーブルから引いて送る。
    │       Tab と Ctrl+タブ操作はメインウィンドウへ転送。1〜3（表示モード）も転送するが、
    │       メッセージがリストビュー由来のときだけ。この 1〜3 は束縛テーブルから
    │       導出されない固定条件なので、既定キーを増減したら手で追随させる（#1526 で 4 を撤去）。
    │  ② フォーカス先（ActiveControl）を判定して 1 つの KeyHandler へ委譲
    │       ListView / TreeView / AddressBar / FilterInput / CommandInput /
    │       Preview / PreviewFind（プレビュー本文と検索バー, #1362）
    │       各ハンドラーは「素通し / 転送 / 消費のみ」の 3 択に振り分ける。
    │       リスト・ツリーは is_(tree_)navigation_key を先に見て、intercept_exact_in_view
    │       （chord + scope の完全一致, #1575）が引ければ転送・引けなければ素通しする。
    │       残りを should_handle_in_list_view（束縛テーブル由来）で横取りする。
    │       ここは修飾でレーンが分かれ、intercept_in_view（修飾なし）と
    │       intercept_shift_in_view（Shift 押下時のみ, #1494）と
    │       intercept_ctrl_in_view（Ctrl 押下時のみ, #1574）の 3 つを引く。
    │       テーブル外の併記は特殊段が実際に処理する '/' ':' 'S' Esc と、
    │       インクリメンタルサーチの起動キー（binding::isearch_direction が引ける英字 chord,
    │       #1380）・検索中の英字だけ（#1576 で Insert / F4 の「抑止のみ」併記を撤去）。
    │  ※ WM_SYSKEYDOWN はどちらのハンドラーへも渡さず、手前で打ち切る。フォーカス判定だけは
    │     使い、リスト / ツリーにフォーカスがあるときだけ横取りして直接転送する
    │     （Omnibar のフィルター系モードでは Alt+↓/↑ の履歴ドロップダウンを抑止するのみ）。
    │     素通し集合のキー（矢印/PageUp/PageDown/F10）は Alt 押下の有無に依らず
    │     intercept_exact_in_view、それ以外は Alt 押下時のみ intercept_alt_in_view（#1575）
    │     か、起動修飾に Alt を含む設定でのインクリメンタルサーチの起動キー（#1380）。
    │     引けなければ既定処理（メニューバー起動 / WM_CONTEXTMENU / Alt メニュー）へ委ねる。
    │
    │  転送 = send_key_event_via → WM_APP_DISPATCH(AppMessage::KeyEvent)
    ▼
KeyboardHandler::handle_app_key_event   (app_messages.rs 経由で handler.rs へ)
    │  KeyEventContext を構築 (vkey / ctrl / shift / alt / is_tree_focused)
    │
    ▼
dispatch()  段 00（2 打目待ち）→ 特殊段 → 束縛テーブル の順
    │
    ├─ 段 00: KeyPrefixController::take（window_state/key_prefix_controller.rs）が
    │    保留中の 1 打目を取り出し、pending_outcome で Cancel（Esc）/ Run（2 打目が引けた）/
    │    Undefined（トースト）に振り分けて終わる。単打の段へは流さない。
    │
    ├─ 特殊段（固定 chord→command に馴染まないもの。テーブルには載せない）
    │    ├ '/'        即時フィルター起動（#642）
    │    ├ ':'        コマンドパレット起動（#42）
    │    ├ 英字       インクリメンタルサーチ（search.rs）
    │    ├ 'S'        検索モード起動（#649）
    │    └ Enter / Backspace / Tab / Esc（navigation.rs。モード遷移・テキスト消費）
    │
    └─ 束縛テーブル（#878）
         chord = {vkey, ctrl, shift, alt} と scope = {List, Tree} を作り、
         binding::command_for(chord, scope) で Command ID を引く。
         1 打目になるキー（binding::is_prefix）は KeyPrefixController::begin で待ちを始め、
         ステータスバー Part 0 に表示して終わる（段 3）。
         見つかれば CommandHandler::handle を直接呼び（#1896）、
         CommandHandler の 5 段ディスパッチへ合流する。
         未束縛（ツリーでの E/P/U 等）は LRESULT(0) で消費のみ＝「握り潰し」。
```

特殊段の**並び順には意味があります**。`S` は Omnibar 起動キーですが英字なので、`/`・`:` と違って
インクリメンタルサーチより**後**に判定します（先に置くと検索中の `s` 入力が照合語へ届かず、
検索モードが起動してしまう）。`/`・`:`・`S` はいずれも `Shift` を見ません（`key_mapping` が修飾
なしで横取りするため、`Shift` 限定にすると `Shift+S` が死にキーになる）。なお既定では `Shift`+英字が
インクリメンタルサーチの起動キー（#2585）なので、`Shift+S` はこの特殊段より手前でサーチの起動として処理される。

`command_for` はフォーカス文脈（scope）専用 → `Any` の順で完全一致を引き、無ければ修飾を
段階的に外して再試行する（完全一致 → Shift 除去 → Ctrl 除去 → 両方除去）。**`Alt` は外しません**
（外すと `Alt`+英字がメニューバーのニーモニックを奪うため）。詳細は `binding.rs` の doc コメント参照。

### 横取りの 5 レーン

横取り判定は**押している修飾でレーンが分かれます**（最後の 1 つだけは対象キーで分かれます）。
どのレーンも束縛テーブルから導出するので、`BINDINGS` を編集すればそのまま追随します。

| レーン | 判定 | 引く場所 |
| :--- | :--- | :--- |
| 修飾なし | `binding::intercept_in_view` | `should_handle_in_list_view` |
| `Shift` 併用 | `binding::intercept_shift_in_view` | 同上（**`Shift` 押下時のみ**, #1494） |
| `Ctrl` 併用 | `binding::intercept_ctrl_in_view` | 同上（**`Ctrl` 押下時のみ**） |
| `Alt` 併用 | `binding::intercept_alt_in_view` | `KeyEventFilter`（`WM_SYSKEYDOWN` の `KF_ALTDOWN` 側） |
| 素通し集合のキー（**修飾段に依らず**） | `binding::intercept_exact_in_view` | per-control ハンドラー（素通しの手前）と `KeyEventFilter`（`WM_SYSKEYDOWN` 全体） |

`[keybindings.list]` / `[keybindings.tree]` の節由来の割当（`Binding::strict_scope`）は、
レーンの判定で `Binding::lane_applies` が**書いた文脈のビューでだけ**当たりにします。既定表と平らな
`[keybindings]` は従来どおり両ビューで横取りします（この非対称は既定の挙動を変えないための意図的なもの）。
二段ストロークの 1 打目は、1 打目の chord でレーンを判定します。

レーンを分ける理由は、**修飾専用の割当が単独押下を奪わないようにする**ためです。`Ctrl` 束縛を
修飾なしのレーンへ混ぜると、`Ctrl+PageUp`（タブ切替）の存在だけで単押しの `PageUp` が
コントロール既定のページ移動を失います。逆にレーンが無いと、その修飾専用の割当がそのキーに
他の束縛が無い限り届きません（#1574 で塞いだ穴。`Alt` は最初から専用レーンがあったため
効いており、非対称になっていました）。`Shift` レーンも同じ理由で #1494 に分けました——既定の
`Shift+F4`（ターミナルをここで開く）が単押しの `F4` を飲み込まないようにするためで、`F4` は
#1576 で素通しへ戻したばかりでした。

**修飾なしのレーンは `Shift` 押下時にも引きます。** ここまで絞ると修飾フォールバックが横取りの
手前で切れます——`F2` だけを割り当てた状態で `Shift+F2` を押したとき、`command_for` は `Shift` を
外して `F2` へ落とせるのに、そこへ届く前に素通しになります。したがって `Shift` レーンが実際に
効くのは**単押し側が空いているキー**だけです。

`Ctrl` レーンは今も **vkey 単位で `Shift` を見ません**。`Ctrl+Shift+F6` だけを割り当てると
`Ctrl+F6` も横取り対象になり、未束縛のまま飲み込まれます（`Shift` 段が #1494 以前に持っていた
のと同じ穴。既定表に `Ctrl+Shift` の束縛は無いので、`[keybindings]` に書いたときだけ現れます）。

**5 つ目だけは chord + scope の完全一致です**（#1575）。対象は素通し集合のキー
（矢印 / `PageUp` / `PageDown` / `F10`）。ここでフォールバックを許すと、`Up` を割り当てた瞬間に
`Shift+↑` の範囲選択が失われ、しかも `Shift+↑` は未束縛なのでフォールバックで `Up` のコマンドが
動く、という形になります。コントロール既定そのものが本体のキーではこの粗さを許容できないため、
**押している修飾とフォーカスに対して明示的に書かれた 1 件があるときだけ**奪います。予約キー
（`Tab` / `Enter` / `Backspace`）が紛れ込まないのは、`merge` が予約を表へ入れないためです。

**このレーンは修飾段で分かれません。** 素通し集合のキーは `Alt` 併用も上 4 つではなくここで
判定します。`Alt` レーンへ渡すと約束が `Alt` 段でだけ破れるためで、`"Alt+PageUp"` の割当が
`Shift+Alt+PageUp` まで巻き込み、一覧専用の割当がツリー側の同じキーを飲み込みます。既定の
履歴移動（`Alt+←` / `Alt+→` は `Scope::Any`）は完全一致で引けるので無傷ですが、`Shift+Alt+←` の
ようなフォールバック経由の打鍵は効かなくなります。**`intercept_alt_in_view` がいま実際に引くのは、
利用者が `Alt` 併用を割り当てた非素通しキーだけ**です。

### Alt 併用キー（#1037）

`Alt` 併用キーは `WM_KEYDOWN` ではなく **`WM_SYSKEYDOWN`** で届くため、`WM_KEYDOWN` 用の
横取り判定（`intercept_in_view` / `intercept_ctrl_in_view` → `should_handle_in_list_view`）には
載せません。代わりに `binding::intercept_alt_in_view` を `KeyEventFilter` が直接引き、
リスト / ツリーにフォーカスがあるときだけメインウィンドウへ転送します。

横取りしたメッセージはそのまま消費して構いません（`DefWindowProc` へ通す必要はない）。「`Alt`
併用キーを飲み込むと `Alt` 解放でメニューバーが開くのでは」という懸念は実機で否定済みで、
Windows はメニュー活性化の要否を入力キュー側で追跡しており、他キーの打鍵自体で解除されます。
`TranslateMessage` も通らないため、未対応ニーモニックの `WM_SYSCHAR` 警告音も鳴りません。

---

## 束縛テーブルの構造

正典は 2 か所です。

- **`binding.rs` の `BINDINGS: &[Binding]`** — 既定のキー割当。
  `Binding { chord: Chord{key, ctrl, shift, alt}, scope, command: IDM_* }`。
- **`command_registry.rs` の `COMMANDS: &[Command]`** — コマンド定義。`scope` と `category` を
  各コマンドが持ちます（#1530）。設定ファイルでユーザーが書くコマンド名は `Command::name`
  と `Command::aliases`（#1355 / #1528）で、引き当ては `binding::command_for_name` が行います
  （区切りの `-` / `_` と大文字小文字を無視し、名前 → エイリアスの順で引き、#1355 以前の旧名は
  `DEPRECATED_COMMAND_NAMES` で受けます）。

`scope` は `List` / `Tree` / `Any`（フォーカス非依存）。同じキーがフォーカスで別コマンドに
なるのは `I` / `A` / `T`（リスト版 `information`/`attributes`/`timestamp` と ツリー版
`folder-information`/`folder-attributes`/`folder-timestamp`）だけです。`I` はシェルのプロパティ
シート、`A` は独自の属性変更ダイアログで、コマンド名は #1528 でこの実体に合わせました。

**キーを割り当てられるのはレジストリの全コマンド**です（#1530）。既定キーの有無は関係なく、
`batch-rename` のようにメニュー / パレット専用のコマンドも `[keybindings]` から割り当てられます。
かつては `binding.rs` に `COMMAND_CATALOG` という別表があり、そこへ載せたコマンドしか
割り当てられませんでした（レジストリ 104 のうち 49 が割当不可）。

`BINDINGS` の `scope` がレジストリの宣言と食い違っていないことは
`default_bindings_agree_with_the_declared_scope` が保証します。

---

## 新しいコマンドを追加する手順

例として「選択アイテムのハッシュ値を表示」するコマンドを `H` キーに割り当てます（`H` は
`BINDINGS` にも `constants.rs` にも現れない空きキーです。既存キーを選ぶと `BINDINGS` の
重複になるため、先に空きであることを確かめてください）。

> **これは手順の説明のための例です。** 既定のキー割当は「使用頻度で選び、空いているからでは配らない」
> 原則（#1379。[コマンド仕様](../specs/operations/commands.md) の `swap-panes` の項、
> [キーボード仕様](../specs/operations/keyboard.md) の「予約キーの見直しの結論（#1351）」を参照）に従う。
> 実在のコマンドに既定キーを足すかどうかは、空きがあるかではなくこの原則で決める。既定キーを持たせない
> コマンドは、レジストリへの登録だけで利用者が `[keybindings]` から割り当てられる（ステップ 3 の末尾）。

### ステップ 1: Command ID を用意する

`src/presentation/components/menu.rs` の `define_menu_ids!` ブロック内に `IDM_*` を宣言します
（`IDM_*` の定義はここが正典。マクロの外に `pub const` で書くと重複検査から漏れます）。
既存のメニュー/コマンドに相当するものがあれば再利用します。**値は書きません**——意味の近い並びへ
`IDM_FILE_HASH;` のように 1 行足すだけで、マクロが宣言順に採番します（#1158）。

手書きの「最大値 + 1」をやめたのは、**並行 PR で破れる**ためです。各 PR は自分のブランチで最大値を
見るので全員が同じ番号を採り、それぞれのブランチでは緑のまま、マージ後に初めて衝突します
（#1156 では 3 本の PR が揃って同じ id を採り、`origin/main` 由来の全ブランチの CI が赤くなりました）。
宣言順の自動採番なら、別々の位置へ追記したブランチ同士がマージされても値は自動的に一意になります。

途中へ挿入すると後続の id の値はずれますが、値はどこにも永続化していない（設定の `[keybindings]` は
コマンド**名**で引く）うえ参照はすべて定数経由なので影響しません。生の数値直書きは
`command_registry` の `registry_ids_are_defined_in_menu` が禁じています。値の重複自体は
`menu_ids_are_unique`、採番方式の崩れは `menu_ids_are_a_contiguous_block_from_base` が落とします
（#1015 / #1158。#862 では `IDM_EDIT_CUT` との衝突が実機で Shift+Delete の誤動作として現れました）。
`command_registry` の `ids_are_unique` はレジストリへの重複掲載のみを見ます。

### ステップ 2: 仮想キーコード定数を追加する

[src/presentation/keyboard/constants.rs](../../../src/presentation/keyboard/constants.rs) に定数を追加します。

```rust
pub const KEY_H: u16 = 0x48;
```

### ステップ 3: 束縛テーブルへ登録する

[src/presentation/keyboard/binding.rs](../../../src/presentation/keyboard/binding.rs) の
`BINDINGS` へ既定割当を 1 行足します。

```rust
b(Chord::plain(KEY_H), Scope::List, menu::IDM_FILE_HASH),
```

`scope` と `category` はコマンドレジストリ（`command_registry::COMMANDS`）側の登録が持つので、
**そちらへの登録が先に要ります**。`scope` は既定束縛と一致していなければならず
（`default_bindings_agree_with_the_declared_scope`）、`category` は `F1` のショートカット一覧
（#906）でこのコマンドを載せる見出しです。一覧はレジストリと実効束縛表から自動生成されるので、
**キーを割り当てれば一覧にも自動で載ります**（各カテゴリ内の並びはレジストリの宣言順）。
コマンド名の付け方は
[コマンド仕様 § コマンド名の体系](../specs/operations/commands.md#コマンド名の体系コマンド名--エイリアス--機能名)
に従ってください。`config.toml.example` は名前の一覧を持たない（`commands.md` を参照する）ため
追随は不要です。
メニューやパレットへ出さないキーボード専用コマンドなら `in_palette: false` / `menu_key: None` で登録してください。

> **コマンドバーのツールチップと「…」オーバーフローメニューのキー表記は、実効束縛表から自動で
> 導かれます（#2372、`command_registry::shortcut_label`）。** キーを動かしても表記の手入れは
> 不要で、`[keybindings]` での再割当にも追随します（#855 で `V` を手放したときのような取り残しは
> 起きません）。束縛表を経由せずに効くキー（`IDM_NAV_UP` の `Backspace`）だけは、
> `command_registry` の `KEYS_OUTSIDE_TABLE` へ理由付きで載せます。

既定キーを持たせない（メニュー / コマンドパレット専用にする）場合は `BINDINGS` に載せません。
レジストリへの登録だけで**利用者は `[keybindings]` から割り当てられます**（#1530。例:
`batch-rename` / `copy-parent-path` / `toggle-hidden`）。「既定キーを外す」ことは
「二度と割り当てられなくする」ことではありません。

これだけで横取り判定（[§ 横取りの 5 レーン](#横取りの-5-レーン)）とディスパッチ（`command_for`）の
両方に反映されます。かつて必要だった `is_command_key` / `should_handle_in_list_view` / 用途別
`match` への個別登録は不要です（#878 で束縛テーブル 1 か所へ集約済み）。

> **注意: 素通し集合に載っているキーは、既定表へ足しても普通には効きません（#1044）。**
> `key_mapping.rs` の `is_navigation_key` / `is_tree_navigation_key` に載るキーは、
> `ListViewKeyHandler` / `TreeViewKeyHandler` が横取り判定より**手前**で `false` を返して
> コントロール既定へ素通しさせます。ここに載ったキーは 3 レーン（`intercept_in_view` /
> `intercept_shift_in_view`（#1494）/ `intercept_ctrl_in_view`）へ届かないため、`BINDINGS` に足しても無反応になります。実際に `F5` が
> この状態で、「更新が効かない」不具合として現れました（#1044 で素通し集合から外して解決）。
> **束縛を足したら、そのキーが素通し集合に載っていないことも確認してください**
> （`free_keys::no_default_binding_lands_on_a_pass_through_key` が既定表について見張っています）。
> 逆に、コントロール既定（`↑`/`↓`/`PageUp`/`PageDown` 等）を残したいキーはここへ載せます。
>
> **ただし「二度とコマンドにならない」ではありません（#1575）。** 素通しの手前には完全一致レーン
> （`intercept_exact_in_view`）があり、**利用者が押している修飾と scope に完全一致する割当を
> 書いたときだけ**素通しをやめます。`is_(tree_)navigation_key` は正確には
> 「**完全一致の割当が無いかぎり譲るキー**」の集合です。既定表がここへ載せてはいけないのは、
> 完全一致でしか効かない＝他の修飾段だけ既定が残る非対称が生まれるためです。

### ステップ 4: `CommandHandler` に実装を配線する

`WM_COMMAND(IDM_FILE_HASH)` を受ける先を `src/presentation/command_handler/` の該当サブモジュールへ
追加します。分岐は `dispatch_commands!`（`command_handler.rs`）で宣言します。実際の IO は
`application/` 層が担当します。

```rust
dispatch_commands! {
    FileOpsHandler(window, state, id_val);
    menu::IDM_FILE_HASH => {
        FileOperationController::handle_file_hash(state, window);
    }
}
```

`Some(LRESULT(0))` の return はマクロが付けるのでアームには書きません。マクロは同じ入力から
そのハンドラーが処理する id の一覧 `HANDLED_IDS` も生成し、`every_command_id_reaches_a_handler`
（#1197）が「定義済みの `IDM_*` がすべてどれかのハンドラーへ到達すること」を見張ります。
**このステップを飛ばすと `cargo test` が落ちます**——かつては落ちず、メニューには項目が出るのに
押しても無反応、という形で実機でだけ現れました（#1183 の `IDM_HELP_ABOUT`）。

意図的にコマンドを発火させない id（無効項目として掲載するだけ、など）は
`command_handler/tests.rs` の `UNDISPATCHED_ON_PURPOSE` へ**理由付きで**載せます。

### ステップ 5: i18n 文字列 / パレット掲載（任意）

ユーザーへ表示する文字列は Fluent ファイル（`assets/i18n/{en,ja}/nextfiler.ftl`）へ追加し、
`crate::fl!("...")` で参照します。`src/presentation/command_registry.rs` の `COMMANDS` への
登録は**任意ではありません**（順序としてはステップ 3 より前に済ませます）——一意なコマンド名
（#1355）・ショートカット一覧の表示名・`scope` / `category`（#1530）がここにしか無いためで、
`in_palette` はパレットに載せるかどうかだけを決めます。

---

## 設定ファイルによるカスタマイズ（#41）

ユーザーは `config.toml` の `[keybindings]` で既定割当を上書きできます。

```toml
[keybindings]
"F3"      = "rename"     # "chord" = "コマンド名"（パレットに併記される名前と同じ）
"Delete"  = "delete"
"J"       = ""           # 空文字で無効化
"Shift+F8" = "win-merge"  # [[user_commands]] の alias（#1344）
```

- 起動時と設定ダイアログの OK（`SettingsChanged`）で
  [`binding::reload_from_config`](../../../src/presentation/keyboard/binding.rs)（`init_from_config` は
  その別名）が `merge::build_effective` で既定表へ config を重ね、実効値（束縛表・ユーザーコマンドの
  名指し slot・ジェスチャ・ダブルクリック・インクリメンタルサーチの修飾）を 1 つの `Runtime` として
  `RwLock<Option<Arc<Runtime>>>` へ差し替えます。
  `command_for` と横取りの 5 レーンはこの実効表（未初期化時は `BINDINGS`）を引きます。
- chord 文字列の書式は [`config.toml.example`](../../../config.toml.example) と
  [keyboard.md](../specs/operations/keyboard.md#キーバインディングのカスタマイズ41)、
  値に書けるコマンド名の一覧は [commands.md](../specs/operations/commands.md) を参照
  （#1530 以降は**全コマンド**が対象）。
- 不正なコマンド名・パース不能な chord・予約キーへの割当は `log::warn!` してスキップし、
  既定へフォールバックします（起動は妨げません）。
- ファイル監視によるホットリロードは無く、手で書き換えた分は設定ダイアログの OK か再起動で反映されます。
- **GUI エディター（#1409）**: 設定ダイアログの「カスタマイズ › キーバインド」（`panel_keybindings.rs`、追加は
  `keybinding_edit_dialog.rs`）が編集 UI です。編集状態は Win32 非依存の `KeymapDraft`
  （`keyboard/binding/keymap_draft.rs`）が持ち、既定表との差分を `[keybindings]` へ書き戻します
  （無変更なら書かない。効いていなかった手書き行は残らない）。符号化の詳細は
  [keyboard.md § GUI エディター](../specs/operations/keyboard.md#gui-エディター1409)。
- **文脈別の節（#1351）**: `keybindings` は `BTreeMap<String, KeybindingEntry>`
  （`KeybindingEntry::Command(String)` か `Section(BTreeMap<String, String>)`、`#[serde(untagged)]`）です。
  平らな chord は全文脈で再定義し、`[keybindings.list]` / `[keybindings.tree]` はその scope だけを
  置き換えます（適用順は平ら → list → tree で節が勝つ）。`Any` の既定束縛を節で置き換えるときは
  反対側の scope へ付け替えて残し、空値はその scope だけ無効化します。反対側専用のコマンドと
  list / tree 以外の節名は warn して無視します。節由来の束縛は `strict_scope` を持ち、
  書いた文脈のビューでだけ横取りします。
- **二段ストローク（#1351）**: `"X K"` のように空白区切りの chord を 2 つまで書けます。
  1 打目は予約不可・完全一致（修飾フォールバックなし）、2 打目は `Esc` 以外なら何でも可で、
  単打と同じ修飾フォールバックがあります（`Alt` は外さない）。束縛は `Binding::then` /
  `is_prefix` / `sequence_command` が扱い、`command_for` は二段束縛を見ません。
  状態は `UIState.pending_prefix`（`Cell<Option<PendingPrefix>>`）で、書き手は
  `window_state/key_prefix_controller.rs` だけです。待ちはタイムアウトを持たず、
  `Esc`・一覧 / ツリー外への打鍵・一覧 / ツリー / ホームのフォーカス獲得・非アクティブ化で解除します。
- サブテーブルを書いた `config.toml` を旧バージョンで開くと設定全体の読み込みに失敗し、
  既定で起動します（原本は `config.toml.invalid` へ退避）。

### ユーザー定義コマンドの名指し（#1344）

内蔵コマンド名で引けなかった値は、`[[user_commands]]` の `alias` として
`command_registry::user_entries::find_by_alias` で解決します。

**束縛値に登録の並び順 index（`USER_CMD_FIRST + index`）を焼き込んではいけません。**
実効表は設定ダイアログの OK のたびに作り直されるうえ、登録の並べ替えもできるので、同じ index が別の登録を
指し、キーが黙って別のコマンドを起動します。そこで `merge::build_effective` は名指しされた
エイリアスを `Effective::user_aliases` へ積み、その **slot** を `menu::USER_ALIAS_CMD_FIRST` 帯の
id として束縛します。押下時の流れは次のとおりです。

```
キー押下 → command_for() → USER_ALIAS_CMD_FIRST + slot
        → binding::user_command_alias(id) → "win-merge"
        → UserCommandController::run_by_alias() → その時点の config から index を解決
```

slot の並びは表を作り直すたびに変わりうるため（`reload_from_config`）、束縛表・ジェスチャ・
ダブルクリックとエイリアス表は `Runtime` として**同じ版を一括で差し替えます**（別の版のエイリアス表を
引くと別のコマンドが起動する）。同じ理由で帯の id は版をまたいで運びません。実行を投函で後回しにする
マウスジェスチャ・ダブルクリックは、投函する前にエイリアスへ解決して `AppMessage::RunUserCommandAlias`
で運びます（`gesture::run_command`）。
同じエイリアスを複数の chord へ割り当てても slot は 1 つにします（別 slot にすると、同じ
コマンドを指す id が複数できて `command_for` の戻り値どうしを比較できなくなります）。

### 設計上の注意

- **予約キー**: 割り当てても効かないため `parse::is_reserved` が warn します。4 系統:
  (A) 特殊段が消費する `/`・`:`・`S`（単独）・インクリメンタルサーチの起動キー
  （`[incremental_search]` の正方向 / 逆方向の修飾 + 英字の完全一致。既定は `Shift`+英字と
  `Ctrl+Shift`+英字、#1380 / #2585）・`Enter`/`Esc`/`Tab`/`Backspace`、
  (B) 旧カテゴリ（`GlobalKeyHandler` がテーブルを経由せず固定コマンドを送っていた `Shift+Q`。
  #2585 で直書きごと撤去したので、いまこの系統に載るキーは無い）、(C) OS がウィンドウ操作に
  使う `Alt+F4`・`Alt+Space`、(D) `Ctrl+Alt`+英字（AltGr。設定に依らず常に予約）。
  判定の本体は起動修飾を引数に取る `parse::is_reserved_with` で、`merge::build_effective` は
  グローバルの初期化前に走るので config から作った値でこちらを直に呼びます。起動修飾の予約帯に
  入った**既定**の束縛（`Ctrl` を選んだときの `Ctrl+K` など）も、ここで実効表から外します。`F11`（プレビュー）は #1531 で (B) から外れ、既定では未割当です。
  単独の `PageUp`/`PageDown` はかつて「per-control ハンドラーが素通しする」系統として予約して
  いましたが、#1575 の完全一致レーンで割当可能になり、この系統ごと無くなりました。
- **物理配列依存の刻印**: `:`(`VK_OEM_1`) / `^`(`VK_OEM_7`) / `\`(`VK_OEM_5`) は JIS 配列前提の
  刻印です。束縛テーブルが持つのは仮想キーコードで、UI/設定で刻印を提示する際は配列差に注意。
- **同一キーのフォーカス別動作**: 既定の `I`/`A`/`T`（リスト/ツリーで別コマンド）に当たる
  「同じ chord がリストとツリーで別コマンド」は、#1351 以降 `[keybindings.list]` と
  `[keybindings.tree]` に同じ chord を別々に書けば再現できます（平らな `[keybindings]` は
  全文脈で 1 コマンドのままです）。
- **プレフィックス優先で既定の単打が消える**（#1351）: `"X K"` を書くと、同じ 1 打目の単打
  （既定の `X` など）は `merge` の `sweep_prefix_conflicts` が掃除して単独では動かなくなります。
  二段と単打の共存（タイムアウトで単打に落とす等）は採りません。
- **未定義の 2 打目は単打へ流し直さない**（#1351）: トーストを出して終わります。流し直すと、
  打ち間違いが別のコマンドとして実行されてしまうためです。

---

## 注意事項

- **検索モードとの競合**: 英字キーの意味はインクリメンタルサーチの状態で変わります。
  - **非検索中**: 束縛テーブルに非 `Ctrl` 束縛のある英字だけが横取りされてコマンドになります
    （`S` は束縛ではなく特殊段で Omnibar の検索モードを起動）。残りの英字はリストでは消費のみ、
    ツリーでは素通しで、どちらでも何も起きません（先頭文字ジャンプは無い。#2348）。
  - **検索中**: 修飾なしの英字は照合語へ追加されます（起動キーは次候補 /
    前候補。既定では `Shift`+英字が起動キーなので、`Shift` だけの英字が追加になるのは
    `forward = "Ctrl"` などの設定のときです。`Ctrl` を含む起動キー以外の英字は検索を終えて束縛表へ渡ります。`Alt` 併用は
    `WM_SYSKEYDOWN` で届き、起動キーでも `Alt` 束縛のあるキーでもなければ横取りされないので、
    検索は続いたままメニューのニーモニックへ流れます）。`dispatch` の検索段（`search.rs` の
    `handle_search`）が `S` の特殊段より手前で `Some` を返して消費するため、`S` も `K` のような
    コマンドキーも**この間はコマンドとして働きません**（`s` は検索語の 1 文字として届きます）。
    コマンドを使いたいときは検索を終えてから打ちます。
  - インクリメンタルサーチの起動キー（既定は `Shift`+英字 / `Ctrl+Shift`+英字）は常に検索
    （開始 / 次候補 / 前候補）に予約されており、コマンドへは割り当てられません
    （`parse::is_reserved`）。起動修飾は `[incremental_search]` で変えられ、判定は
    `binding::isearch_direction`（修飾の完全一致）1 か所が持ちます（#1380）。
- **ビルド確認**: 変更後は必ず `cargo check` と `cargo test` でエラーが無いことを確認して
  ください（束縛テーブルとレジストリ宣言の整合はテストが検証します）。
- **テストの所在**: 「chord × フォーカス状態 → Command ID」は `handler.rs` の
  `chord_and_focus_resolve_to_command_id_table`、既定表全件の引き当ては `binding.rs` の
  `every_default_binding_resolves_to_itself`、「どのキーを横取りしてメインウィンドウへ送るか」は
  `handlers/` の `global.rs` / `list_view.rs` / `tree_view.rs` / `filter_input.rs` /
  `command_input.rs` にある `*_key_routing_table` が表として持ちます（#895。`address_bar.rs` だけは
  履歴走査など状態を持つ操作が主なので、表ではなく個別のテストです）。素通し集合は
  `key_mapping.rs` の `test_f5_is_not_a_navigation_key` などが押さえます。キーを増やしたら該当する
  表へ 1 行足してください。
