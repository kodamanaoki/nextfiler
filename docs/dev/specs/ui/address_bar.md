# AddressBar 仕様

## 1. 概要

`AddressBar` は編集可能なコンボボックスです。当初はパス表示・編集専用でしたが、Omnibar 化（#644）により**アドレスバー行の単一 COMBOBOX を複数の入力モードで共有**する形になりました。既定の姿は COMBOBOX ではなくパンくず（#676）で、同じ矩形に重なる `BreadcrumbBar` と入れ替わりで可視になります。

| モード（[`OmnibarMode`](../../../../src/presentation/components/omnibar.rs)） | COMBOBOX | 起動 | 確定（Enter） |
| --- | :---: | --- | --- |
| `Breadcrumb`（既定, #676） | 隠れる | — | — |
| `Edit`（パス編集） | 可視 | パンくずの空白部クリック / `Tab` 巡回（#1532） / パレット `focus-address-bar` | パスとしてナビゲート（登録済みエイリアスの完全一致だけはユーザー定義コマンドを起動, §10 / #1538。`/名前` `/$ラベル` `~` で始まる入力はフォルダーエイリアスとして展開してからナビゲート, §12 / #1461）。打ちかけの入力に応じてサブフォルダー補完の候補を出す（§11 / #1377）。空欄・スキーム名の打ちかけには手で打てるリモートスキームを説明付きで出す（§11.9 / #1493） |
| `Filter`（即時フィルター, #642） | 可視 | `/`（ツリー以外にフォーカスがあるとき） | 打鍵ごとに適用（Enter でリストへ）。`Shift+Enter` で今の照合語を保持へ移す（保持フィルター、#1347）。保持中はフォルダーを照合から免除して常に表示する（入力中は従来どおりフォルダーも絞る、#2229。保持はフォルダー移動をまたぐので、フォルダーが見えないと配下へ辿れない） |
| `TreeFilter`（ツリー絞り込み, #1447） | 可視 | `/`（ツリーが表示中でツリーにフォーカスがあるとき。振り分けは `OmnibarController::activate_for_focus`）/ コマンド `IDM_TREE_FILTER`（メニュー・パレットからはフォーカスの振り分けを通さず直接入る） | 打鍵ごとにツリーのノードを絞り込む（一致ノードとその祖先だけを表示）。照合規則・器・打鍵の扱いは `Filter` と同じ。`Enter` / `Shift+Enter` は絞り込みを維持したままツリーへフォーカスを移す（保持はしない）。一覧の起点（`omnibar_origin`）を持たない——ツリーは窓に 1 本の共有ビューで、ペインを移っても畳まない |
| `Command`（コマンドパレット, #42） | 可視 | `:` | 選択候補（未選択なら先頭）の `WM_COMMAND` を送出 |
| `Search`（検索, #649） | 可視 | `S` | 入力語を `SearchQuery::parse_omnibar_text` で解釈し `VirtualPath::Search` へナビゲート（#482） |
| `Mark`（パターン一括マーク, #860） | 可視 | `G` | 該当行をまとめてマーク |
| `Tabs`（タブの一覧, #1392） | 可視 | `Ctrl+↓` / パレット `tab-list` | 選択候補（未選択なら先頭）のタブへ切り替え／閉じたタブを開き直す |
| `Go`（場所へ移動, #1425） | 可視 | パレット `go-to-place`（既定キーなし） | 選択候補（未選択なら先頭）の場所へアクティブペインを移動（§13） |

どちらを可視にするかは `OmnibarMode::uses_edit_control()` が単独で決め、モード遷移は `OmnibarController::set_mode` の 1 箇所を通ります。モードごとの調停ロジックは [`omnibar_controller.rs`](../../../../src/presentation/windows/window_state/omnibar_controller.rs) 側の責務で、本コンポーネントは「COMBOBOX を操作する手段」だけを提供します。

- **ウィンドウクラス:** `COMBOBOX`（`WS_CHILD | WS_VISIBLE | WS_BORDER | WS_VSCROLL | CBS_DROPDOWN`）
- **実装ファイル:** [`src/presentation/components/address_bar.rs`](../../../../src/presentation/components/address_bar.rs)
- **公開インターフェース:** `AddressBarOperation` トレイト（[`src/presentation/components/specs.rs`](../../../../src/presentation/components/specs.rs)）

`CBS_DROPDOWN` により編集フィールドとドロップダウンリストの両方を持ちます（`CBS_DROPDOWNLIST` と異なり直接入力が可能です）。ドロップダウンの中身は普段はパス履歴＋登録フォルダーで、`Command` / `Tabs` モードの間だけ候補へ差し替わり、モードを抜けるときに `rebuild_history_items()` で作り直されます。`Edit` モードでサブフォルダー補完の候補を出している間も同じドロップダウンが候補へ差し替わります（§11 / #1377）。

検索モードの確定は `search://{base}?q={語}` の形になりますが、`type:` / `after:` / `before:` / `size:` / `attr:` / `content:` / `empty:` / `tag:` に加え、検索範囲を決める `in:` / `exclude:`（#1400）とメタデータ条件（`width:` / `taken:` / `title:` など、#2572）のトークン（#650 / #1356 ほか。一覧は [features.md §3](../features.md#3-search-and-filtering)）も追加のクエリ引数として載ります。`base` は現在フォルダーで、現在地が既に検索結果なら元の `base` を引き継ぎます（`search://` の入れ子回避）。

---

## 2. 構造体

```rust
pub struct AddressBar {
    handle: HWND,
    theme: *mut ComboTheme, // ダーク配色データ（サブクラスへ dwRefData で渡す。#833）
    pending_set_text: RefCell<Option<String>>, // set_path の未照合の控え（#1377）
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | `CBS_DROPDOWN` スタイルの `COMBOBOX` ハンドル |
| `theme` | `*mut ComboTheme` | ダーク時の背景ブラシ・文字/背景色（#833）。COMBOBOX サブクラスへ `dwRefData` として渡すため生存が安定な生ポインタで保持する。アプリ生存＝コントロール生存のため明示解放せず OS へ委ねる |
| `pending_set_text` | `RefCell<Option<String>>` | `set_path()` で書き込んだが、まだ `edit_changed_by_user()` に照合されていない文字列（§11.5）。照合 1 回で使い切る |

---

## 3. 公開メソッド

いずれも `AddressBarOperation`（`components/specs.rs`）のメソッドです。`UIComponents` は本トレイトの trait object として保持するため、UI 層からの呼び出しはすべてここを通ります。

Omnibar 化で後から追加されたメソッドには**トレイト側に既定実装**があります（多くは no-op、`get_cur_sel` は `None` を返し、`add_history_display` は `add_history` へ委譲）。多くのモードではテスト用の `MockAddressBar` が既定実装のままで足り、モックを増改築せずにモードを追加できます。例外はパス補完（§11）で、モックは `get_cur_sel` / `show_dropdown_keeping_text` / `is_dropdown_open` / `edit_changed_by_user` を本物と同じ控えの扱いで上書きしています（揃えないと控えの照合の退行をテストが見逃すため）。

### 3.1 パス表示・入力

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す。フォーカス判定（`IsChild` で EDIT 子まで含める）や配置に使う |
| `set_focus()` | フォーカスを移す |
| `set_path(path)` | 編集フィールドのテキストを設定する（`SetWindowTextW`）。現在パスの同期は `StatusUiController::refresh_address_drive_bar` が行い、入力中の上書きは `force` 引数で抑止する（#531） |
| `get_path()` | 編集フィールドの現在テキストを返す（`GetWindowTextW`）。`Filter` / `TreeFilter` / `Command` / `Search` / `Mark` / `Tabs` モードでは**パスではなく照合語**が返る |
| `select_all()` | 編集フィールド内のテキストを全選択する。EDIT 子へ `EM_SETSEL(0, -1)` を送る（§4.3 と同じ送り先。#1547） |
| `set_caret_to_end()` | 選択を解いてキャレットを末尾へ置く。EDIT 子へ `EM_SETSEL(len, len)` を送る。即時フィルターのプリセット（#1356）がトークンを足した後に呼び、`activate` の全選択のまま次の 1 打で足した分ごと消えないようにする |
| `delete_word_backwards()` | 直前のパスセグメントを削除する（Ctrl+Backspace、§4） |

**表示した文字と遷移先の対（#2420）。** `refresh_address_drive_bar` が書く文字は `VirtualPath::from_string` で元の場所へ戻るとは限りません（Shell の「デスクトップ」、セクションのローカライズ名、`OneDrive` / `SharePoint` など）。そのため、書いた文字とそれが指す場所を `UIComponents::address_text_origin` に対で控えます。`Edit` の Enter は、生の文字が控えの文字と完全に一致すれば控えた場所へ移動します（`KeyboardHandler::address_input_target`）。1 文字でも違えば手入力として従来どおり `from_string` で解釈します。未変更の Enter はエイリアスの打鍵即実行（§10）の対象からも外します（表示名が同名のエイリアスに当たって、再読込のつもりがコマンド起動にならないように）。履歴項目が表示と遷移先を分けて持つ `add_history_display`（§3.2）と同じ考え方です。表示名を**別の場所から**打って移動する名前解決（Explorer の「デスクトップ」入力）は持ちません。

### 3.2 ドロップダウン項目

| メソッド | 説明 |
| --- | --- |
| `add_history(path)` | 履歴を追加する。実装は `add_history_display(path, path)` へ委譲する |
| `add_history_display(display, nav)` | **表示テキストと遷移先を分けて**先頭へ追加する。`display` はドロップダウンに出す文字列（ホーム/セクションノード #656 はローカライズ名）、`nav` は `VirtualPath::from_string()` でパースできる文字列で、`CB_SETITEMDATA` に `Box<String>` として持たせる。重複排除は `nav` 基準（表示名が同じでも遷移先が違う項目を誤削除しない） |
| `add_plain_item(text)` | itemdata を持たない素の項目を**末尾へ**追加する（#42 コマンド候補） |
| `clear_items()` | 項目を全消去する。itemdata の `Box<String>` もここで解放する |
| `get_selected_history()` | 選択項目の**遷移先**を返す。itemdata に `nav` があればそれを、無ければ項目テキストをフォールバックで返す |
| `get_cur_sel()` | 現在の選択インデックス（未選択は `None`）。`Command` モードで実行するコマンドの決定に使う |
| `show_dropdown()` | ドロップダウンを開く（#42 コマンド候補の表示） |
| `close_dropdown()` | ドロップダウンを閉じる。`Filter` / `TreeFilter` / `Search` / `Mark` 中は履歴表示が照合語入力と意味衝突するため抑止する |
| `show_dropdown_keeping_text()` | ドロップダウンを開いたまま EDIT の文字列を保つ（サブフォルダー補完、§11 / #1377）。`CB_SHOWDROPDOWN` は開く拍子に EDIT の文字列で前方一致する行を選び、その行の文字列で EDIT を上書きするため、`CB_SETCURSEL(-1)` で自動選択を外してから、開く前の文字列と `EM_GETSEL` で控えた選択を戻す。既定実装は `show_dropdown()` そのもの |
| `is_dropdown_open()` | ドロップダウンが開いているか（`CB_GETDROPPEDSTATE`）。既定 `false` |
| `edit_changed_by_user()` | 直前の `CBN_EDITCHANGE` が利用者の打鍵によるものか（`true`）、プログラムの書き換え（履歴・登録フォルダーの循環、`Esc` の復元）によるものか（`false`）。`set_path()` が書いた未照合の控え `pending_set_text` と今の文字列を比べ、控えは照合 1 回で使い切る（通知の有無ではなく文字列で比べるため `SetWindowTextW` が通知を出すかどうかに依らない。使い切らないと、利用者が打鍵でたまたま同じ文字列へ戻ったときまで書き換えと誤認する）。既定 `true` |

### 3.3 モード表示・外観・レイアウト

| メソッド | 説明 |
| --- | --- |
| `set_visible(visible)` | 可視/不可視を切り替える（#676）。`OmnibarMode::uses_edit_control()` の値で `BreadcrumbBar` と排他に切り替わる。**パンくず化の核** |
| `set_cue_banner(text)` | プレースホルダ（cue banner）を設定/解除する（#644 のモード表示）。COMBOBOX 自体は `EM_SETCUEBANNER` を受けないため、実装は `GetComboBoxInfo` で得た EDIT 子（`hwndItem`）へ転送する。文言は Fluent の `omnibar-*-placeholder` |
| `apply_font(font)` | フォントを適用する |
| `set_item_height(index, height)` | ドロップダウンアイテムの高さを設定する。`index = -1` で編集フィールドの高さを決める |
| `apply_field_theme(is_dark, field)` | システム COMBOBOX をテーマへ追随させる（#833）。`is_dark` は非クライアントのダーク化、`field: Option<(文字色, 地の色)>` は EDIT／リストの配色。ライトでも `Some` を渡し、編集時の地をパンくずの島（#2609）と同じ色にそろえる。`None`（ハイコントラスト）はシステム既定の描画に任せる。既定は何もしない。詳細は §8 |
| `visible_height()` | 選択フィールド（可視部）の実高さ（px, #2609）。`CB_SETITEMHEIGHT` 後の COMBOBOX は指定値どおりの高さにならないため、重ねるパンくずの高さをこれに合わせ、編集モードへの切り替えで跳ばないようにする。取れないときは `None`（既定） |
| `apply_accessible_name()` | 支援技術向けの名前を現在のロケールで載せ直す（#1667）。既定は no-op。名前は `SetWindowTextW`（ウィンドウテキストは表示中のパスそのもの）ではなく動的アノテーション（`IAccPropServices`）で持つ |
| `invalidate()` | 再描画をスケジュールする。**現状の呼び出し元なし** |

配置は `main_window_layout` が `get_handle()` を `DeferWindowPos` へ渡して行います（`resize()` は呼び出し元が無く #1194 で廃止）。

---

## 4. 単語削除（Ctrl+Backspace）

Windows の EDIT 既定は Ctrl+Backspace を単語削除にしないため、`delete_word_backwards()` が独自に実装します（#1139）。

### 4.1 キー経路

`AddressBarKeyHandler`（`keyboard/handlers/address_bar.rs`）が Ctrl+Backspace を**その場で処理し切ります**。履歴/登録フォルダー循環中ならモードを通常へ戻したうえで `delete_word_backwards()` を呼び、`true` を返してキーを消費します。メインウィンドウへも COMBOBOX の既定処理へも渡しません。

したがってこのキーが届くのは、`KeyEventFilter` が `ActiveControl::AddressBar` と判定するとき＝Omnibar が `Edit` / `Breadcrumb` モードのときだけです（振り分けは [keybindings_guide.md](../../development/keybindings_guide.md) を参照）。`Filter` / `TreeFilter` / `Search` / `Mark` / `Command` / `Tabs` の各モードは別ハンドラーへ渡るため、単語削除は起きません。

### 4.2 削除範囲

範囲の算出は純関数 `word_delete_range(text, sel_start, sel_end) -> Option<(from, to)>`（`components/address_bar.rs`）が持ちます。本番の `AddressBar` と `MockAddressBar` の双方がこれを呼ぶため、規則はここ 1 か所にしかありません。

- **選択があるとき**（`sel_start != sel_end`）は選択部分だけを削除します。手前の語まで巻き込むと、入力中のテキストが飛び飛びに欠けます。
- **選択が無いとき**はキャレット直前の区切り文字を読み飛ばしてから、その手前のセグメント先頭まで遡ります。区切り文字は `\`・`/`・`:`・空白・タブです。`C:\Users\user\` → `C:\Users\` → `C:\` と 1 段ずつ浅くなります。
- キャレットが先頭にある、テキストが空、のいずれかなら `None` を返し何もしません。`EM_GETSEL` の返す位置がテキスト長を超えていても長さでクランプします。

### 4.3 送信先（EDIT 子への転送）

`EM_GETSEL` / `EM_SETSEL` は EDIT 向けメッセージで、COMBOBOX 本体は受け取りません。EDIT 子（`hwndItem`）の取得は私有ヘルパー `AddressBar::edit_child()`（`GetComboBoxInfo`）に集約してあり、`set_cue_banner()` / `delete_word_backwards()` / `select_all()` の 3 か所が共用します。取得に失敗した場合は何もしません。

`select_all()` がここに含まれるのは #1547 の修正です。以前は COMBOBOX 本体への `CB_SETEDITSEL` に `LPARAM(-1)` を渡していましたが、このメッセージは LOWORD＝開始位置・HIWORD＝終了位置で、**LOWORD が `-1` だと選択解除**になります。`LPARAM(-1)` は両ワードとも `0xFFFF` のため意図と逆に倒れ、編集モードへ入っても選択されず（`EM_GETSEL` が `10..10` のようにキャレット末尾を返す）、そのまま打つと現在パスへの追記になっていました。`EM_SETSEL` は位置が 32bit で `-1`＝末尾の一義です。

テキストの書き戻しだけは `set_path()` と同じく COMBOBOX 本体への `SetWindowTextW` で行います（EDIT 子へ反映されます）。この書き換えでキャレットは先頭へ戻るため、そのあとに `EM_SETSEL` で削除開始位置へ置き直します。

---

## 5. Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `CB_INSERTSTRING` | 履歴/登録フォルダー項目を**先頭へ**挿入（`add_history_display`） |
| `CB_ADDSTRING` | 素の項目を**末尾へ**追加（`add_plain_item`＝コマンド候補） |
| `CB_SETITEMDATA` / `CB_GETITEMDATA` | 履歴項目の遷移先文字列（`Box<String>` の生ポインタ）の格納・取得 |
| `CB_GETCOUNT` | 項目数の取得（重複排除・全消去の走査） |
| `CB_DELETESTRING` | 項目の削除（重複排除・`clear_items`） |
| `CB_GETCURSEL` | ドロップダウン選択インデックス取得 |
| `CB_SETCURSEL` | 補完候補を開いた拍子の自動選択を外す（`-1`。EDIT も空にするので直後に文字列を戻す。§11.5） |
| `WM_COMMAND`（`CBN_EDITCHANGE` の投函） | 単語削除の後に補完へ入力の変化を知らせる（`PostMessageW` で親へ。§11.5） |
| `CB_GETLBTEXTLEN` / `CB_GETLBTEXT` | 項目テキスト取得（itemdata が無いときのフォールバック） |
| `CB_SETITEMHEIGHT` | アイテム高さ設定 |
| `CB_SHOWDROPDOWN` | ドロップダウンの開閉（`show_dropdown` / `close_dropdown` / `show_dropdown_keeping_text`） |
| `CB_GETDROPPEDSTATE` | ドロップダウンが開いているか（`is_dropdown_open`。§11 の候補開閉判定に使う） |
| `EM_SETCUEBANNER` | プレースホルダ設定。COMBOBOX ではなく EDIT 子（`hwndItem`）へ送る |
| `EM_GETSEL` / `EM_SETSEL` | 単語削除の選択範囲取得・キャレット再配置（§4）、全選択（`select_all`＝`EM_SETSEL(0, -1)`）、補完候補を開いたときの選択の復元（`show_dropdown_keeping_text`、§11）。いずれも EDIT 子（`hwndItem`）へ送る |
| `WM_SETFONT` | フォント適用 |
| `WM_CTLCOLOREDIT` / `WM_CTLCOLORLISTBOX` | サブクラスで受け、`apply_field_theme` が渡された配色（ライト／ダーク。ハイコントラストでは持たない）のブラシ・文字色を返す（#833、§8） |
| `WM_NCDESTROY` | サブクラスを解除する（`RemoveWindowSubclass`） |

補足：

- `CB_RESETCONTENT` は**使いません**。リストと EDIT の両方を消すため、コマンドモードの候補再構築で入力中の照合語まで失われます。`clear_items()` は末尾から `CB_DELETESTRING` を繰り返します。
- `set_path` / `get_path` はメッセージではなく `SetWindowTextW` / `GetWindowTextLengthW` + `GetWindowTextW` を使います（COMBOBOX に送ると編集フィールドが対象になります）。
- EDIT 子・ドロップダウンリストの `HWND` は `GetComboBoxInfo`（`hwndItem` / `hwndList`）で取得します。

---

## 6. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/ui_components.rs` | `UIComponents` 内で `Option<Box<dyn AddressBarOperation>>` として保持（#983。本物は実 HWND を要求するため、テストでは `MockAddressBar` を差し込む） |
| `window_state/omnibar_controller.rs` | モード遷移の唯一の入口（#644 / #676）。可視切替・cue banner・候補投入・履歴復元をここから呼ぶ |
| `window_state/status_ui_controller.rs` | `set_path` による現在パス同期。`force` 引数で入力中の上書きを抑止する（#531） |
| `command_handler/control.rs` | COMBOBOX の通知（`CBN_EDITCHANGE` / `CBN_DROPDOWN` / `CBN_KILLFOCUS` 等）を受けて `OmnibarController` へ振り分ける |
| `keyboard/handlers/address_bar.rs` | アドレスバーにフォーカスがある間の ↑/↓（履歴・登録フォルダー循環、サブフォルダー補完の候補が開いている間は COMBOBOX へ素通し。§11 / #1377）と Enter/Esc の前処理。Ctrl+Backspace は転送せずここから `delete_word_backwards()` を呼ぶ（§4） |
| `window_state/omnibar_path_completion.rs` | サブフォルダー補完（§11 / #1377）とスキームの入力補助（§11.9 / #1493）の状態と非同期列挙。`OmnibarController` への `impl` として実装され、`Edit` モード中だけ動く |
| `components/path_completion.rs` | 補完の純粋な規則（入力の分割・補完してよい親の判定・候補の順位付け、§11 / #1377）。I/O を持たない |
| `components/scheme_completion.rs` | スキームの入力補助（§11.9 / #1493）の純粋な規則（出す入力の判定・行の文字列・確定の文字列）。候補は `REMOTE_SCHEMES` から引く |
| `windows/main_window_layout.rs` | 配置（`get_handle()` + `DeferWindowPos`）とアイテム高さの決定 |
| `presentation/dark_mode` | `allow_dark_mode_for_window`（#833） |
| `presentation/theme` | フォント・配色（`text_primary` / パンくずの島と同じ `BreadcrumbColors::field_bg`＝`input_field_fill`）の供給元。`layout_controller` 経由で渡る |

---

## 7. リソース管理

- `handle` は親ウィンドウの破棄に伴い自動破棄されます。
- `theme`（`ComboTheme`）は生ポインタで保持しつつ明示解放しません（アプリ生存＝コントロール生存で、プロセス終了時に OS が回収）。サブクラスの `WM_NCDESTROY` と Drop の二重解放を避けるための割り切りです。背景ブラシは `apply_field_theme` がテーマ変更のたびに旧ブラシを破棄して作り直します。
- 履歴項目の itemdata は `Box<String>` を `Box::into_raw` した生ポインタです。解放するのは `add_history_display` の重複排除と `clear_items()` の 2 箇所だけで、ウィンドウ破棄時には回収しません（`theme` と同じくプロセス終了に委ねる割り切り）。項目を削除する経路を増やすときは、`CB_DELETESTRING` の前に `CB_GETITEMDATA` で取り出して `Box::from_raw` する手順を必ず踏んでください。

---

## 8. Mica ヘッダー帯上の編集モードとダーク追随（#822 / #833）

`AddressBar`（システム COMBOBOX）は既定のパンくず表示（#676）と同じ矩形に重なり、編集系モード（`Edit` / `Filter` / `TreeFilter` / `Command` / `Search` / `Mark` / `Tabs`）でのみ可視になります。ヘッダー帯へ Mica を広げた（#822）ことで、この編集 COMBOBOX に 2 つの課題が生じ、#833 で対処しました。

### 8.1 退色（案A：編集中はフレーム延長を 0 に畳む）

延長フレームのグラス面では、システム COMBOBOX が GDI で描く箇所がアルファ 0 のまま残り退色します。親（`WS_CLIPCHILDREN`）が子コンボ矩形をクリップするため背後に不透明バックプレートを描けません。そこで**編集系モードの間だけヘッダー帯のフレーム延長を 0 に畳んで帯を不透明化**します（編集中は Mica を諦める）。

- 実効値は `WindowState::header_mica_effective()`＝`header_mica_active && !omnibar_mode.uses_edit_control()`。フレーム延長量・親 WM_PAINT の帯クリア・子（パンくず／コマンドバー／ドライブバー）の glass 描画切替をこの 1 箇所から導きます。
- 全モード遷移が通る `OmnibarController::set_mode` から `LayoutController::apply_header_backdrop` を呼び、編集の出入りでフレーム延長（0↔帯高さ）・子の glass 切替・帯再描画を一括適用します。ダーク／バックドロップ属性は変えないため軽く、ちらつきも生じません。
- 非対応 OS（`header_mica_active == false`）では実効値が常に false のため延長 0・不透明のまま変化せず、従来表示を保ちます。

### 8.2 ダーク追随（A'：COMBOBOX をサブクラス化して WM_CTLCOLOR で暗色を返す）

案Aで帯を不透明化しても、システム COMBOBOX 自体はダークモード未適用だとダークテーマで白背景黒文字のまま悪目立ちします。`apply_field_theme(is_dark, field)` で追随させます。

- COMBOBOX 本体・ドロップダウンリストには `AllowDarkModeForWindow` ＋ `SetWindowTheme(DarkMode_CFD)` を当て、非クライアント（ドロップダウンボタン／枠／スクロールバー）を暗くします。
- **EDIT 子にはテーマを当てません**。`DarkMode_CFD` を当てるとテーマ描画が `WM_CTLCOLOREDIT` の送出を抑止し、暗色ブラシを返せなくなるためです（実測）。EDIT の背景・文字色は `WM_CTLCOLOREDIT` が返す暗色ブラシで与えます。
- システム COMBOBOX は内部 EDIT／リストが送る `WM_CTLCOLOREDIT` / `WM_CTLCOLORLISTBOX` を自身で処理し親へ転送しないため、**COMBOBOX 自体を `SetWindowSubclass` でサブクラス化**して捕捉します（メインウィンドウでは受け取れません）。
- 配色はパンくずの島（#2609）と同じ `BreadcrumbColors::field_bg`（＝`input_field_fill`、背景）／`text_color`（文字）です。`LayoutController::apply_theme_all` がパンくずと同じ導出（`Theme::breadcrumb_colors()`）から渡すので、編集モードへの切り替えで面の色が跳びません。DriveBar の島（[drive_bar.md](drive_bar.md) §7）とも同じトークンです。
- **ライトでも塗ります。** `field` は `Some` で渡り、ブラシはライトでも作ります。`None` になるのはハイコントラスト（`BreadcrumbColors::high_contrast`）だけで、そのときだけブラシを持たずシステム既定の描画に任せます。

---

## 9. パンくずの当たり判定とフライアウト（#676 / #825）

`BreadcrumbBar` は子ウィンドウを持たない自前描画なので、クリック位置の意味は `HitZone` の 4 値で
決まります（`breadcrumb_bar/state.rs`）。

| ゾーン | 位置 | 動作 |
| --- | --- | --- |
| `Segment(i)` | セグメントのラベル／バックプレート上 | その階層へ移動（`BreadcrumbSegmentClicked`）。**右クリックはコンテキストメニュー**（#1714、§9.3） |
| `Chevron(i)` | セグメント `i` の**直後**のシェブロン上 | `i` の子フォルダーをフライアウト（#825） |
| `Overflow` | 幅不足で畳んだことを示す「…」の上 | 畳まれた祖先をフライアウト（#825） |
| `Blank` | 上記以外 | 編集モードへ（`BreadcrumbEditRequested`） |

- **シェブロンは全セグメントの直後に置きます**（末尾＝カレントも含む）。カレントのシェブロンは
  現在フォルダーの子、その 1 つ前は現在フォルダーの**兄弟**を出します（Explorer と同じ）。
- ゾーンを混ぜてはいけません。シェブロンを `Blank` に含めると、押すたびに編集モードへ入ります
  （#676 のレビュー指摘）。
- ホバーのバックプレートは短いフェードで出入りします（#682。入場 167ms / 退場 83ms）。Mica 帯（#822）では地を塗らずグラスを透かすため、コマンドバーと同じく `AaCanvas::fill_round_rect_alpha` の ARGB 塗りで重ねます。押下は手応えなのでフェードしません。詳細は[テーマ 5.5](theme.md)
- ホバー／押下のバックプレートはセグメント・シェブロン・「…」の 3 つとも持ちます（押せるものは
  押せるように見せる）。角丸・ハイコントラスト時の枠描画は `draw_backplate` の 1 箇所です。

### 9.1 子一覧の取得は非同期

子フォルダーの列挙は FS への I/O（クラウドなら HTTP）なので、UI スレッドで回すと押した瞬間に
固まります。ツリー展開と**同じジョブ・同じ Concurrent レーン・同じ通知経路**へ相乗りし、宛先だけを
`ExpansionTarget::BreadcrumbFlyout` で区別します（[async_message_flow.md](../../architecture/async_message_flow.md) §2）。

1. シェブロン押下 → `BreadcrumbFlyoutRequested { segment_index: Some(i), x, y }` を**投函**
   （他の子ウィンドウ起点の通知と違い同期送信しない。親が待機中のシェブロン表示のためにバーの
   状態を書き換えるので、同期だと `wnd_proc` の `&mut BreadcrumbState` と二重借用になる）
2. `OmnibarController` が `Navigator::resolve_fs`（＝`FileSystemRouter`）で FS を解決し、
   `request_tree_expansion` を投入。**待っている間はそのシェブロンを押下状態で描く**（UI は
   止めないので、これが唯一の手掛かり）
3. 完了 → `job_id` 一致・同じセグメントが同じ場所を指す・まだパンくずモード の 3 点を確かめて
   自前ポップアップ（#853）を開く（`popup_host::with_state` の中で `MenuBuilder` を組む。
   `omnibar_controller.rs` の `show_flyout_menu`）。閉じるまで戻らないモーダルループで同期という点は
   変わらず、`WindowState` の借用は開く前 / メニュー中 / 閉じた後の 3 区間に
   割る（#1725。[popup_menu.md §1.1](popup_menu.md#11-開くのは-popup_host-だけ1725)）
4. 選択 → `NavigationController::navigate_to_path`

- FS 解決を `Navigator` に委ねるのは、セクション疑似ルート（`drives://` 等）・クラウド・アーカイブ・
  接続型が 1 経路で揃うためです。ツリー側の `populate_tree_children` はノードハンドル前提の分岐なので
  使えません。未ログインのクラウドはツリーと同じログイン確認へ誘導します。
- 「…」のフライアウトは**同期**です。畳まれた祖先はラベルも移動先もセグメント列が持っているため、
  列挙は要りません。
- 項目は最大 100 件（`FLYOUT_ITEM_LIMIT`）。超過分は無効項目で残り件数を示します（黙って切ると
  「全部出ている」と誤読されます）。0 件のときも無効項目で「サブフォルダーはありません」と出します。
- **列挙が失敗したときは空一覧として開きません**。アクセス拒否や通信断を「サブフォルダーは
  ありません」と出すと、読めなかっただけのフォルダーを空だと偽って伝えることになるため、
  `ErrorPresenter` へ回します。
- 項目のアイコンは Fluent の `Folder` グリフを `MenuBuilder::add_icon_item` で載せます（#678 と同じ
  経路。ハイコントラストではアイコンなし, #1110）。
- 既知フォルダー（デスクトップ・ダウンロードなど）の項目名は、パンくずと同じローカライズ名で並べます
  （#2429。`known_folder_names::localized_name` を `flyout_children` へ渡す）。

### 9.2 支援技術への公開（#1222 / #825）

シェブロンもセグメントと交互に項目として公開します（公開順 `2i` がセグメント `i`、`2i+1` がその
シェブロン。写像の定義元は `accessible.rs` の `item_kind_of`）。公開しないと支援技術からフライアウトへ
到達する手段が無くなります。

- シェブロンのロールは `ROLE_SYSTEM_BUTTONMENU` ＋ `STATE_SYSTEM_HASPOPUP`、既定アクションは
  「展開する」。
- **矩形を持たないシェブロン（畳まれた祖先・右端で潰れた分）は無効**にし、既定アクションも
  持たせません。開く位置が決まらず、実行しても何も起きないためです（祖先そのものへはセグメント
  項目から移動できます）。
- 可否は帯の幅で変わるので、`BarSignature.states` にシェブロンの可否列を入れて
  `EVENT_OBJECT_STATECHANGE` を出します。ここを固定値にすると「押せます」と言ったままのシェブロンが
  支援技術側に残ります。
- 「…」は項目にしません。その役目（畳まれた祖先へ移動する）は `OFFSCREEN` で並ぶセグメント項目が
  果たしています。

### 9.3 セグメントの右クリックメニュー（#1714）

セグメントを右クリックすると、**そのセグメントが指すフォルダー**を対象にしたメニューが出ます。
Files v4.1.5 のパンくず右クリックに倣ったもので、現在地へ移動しないまま祖先や現在フォルダーを
別の場所へ送れます。

| 項目 | 動作 |
| :--- | :--- |
| 新しいタブで開く | アクティブペインのバックグラウンドタブ。#1418 の `tab_ops::open_path_in_background_tab` へ合流（設定 `window.new_tab_find_existing`（#1712）もそのまま効く） |
| もう一方のペインで開く | `NavigationController::open_path_in_other_pane`。**単一ペイン表示なら 2 ペインにしてから開きます**（#1496。初版は #869 の同期・#1393 の交換に倣って警告トーストで止めていましたが、あちらは逆ペインの中身を材料に取るのに対しこちらは対象を呼び出し側が渡しており、足りないのは器だけなので作れます）。一覧 / ツリーの右クリックとコマンド `open-in-other-pane` も同じ合流点です |

- **出すのは `Segment(i)` の上だけです。** シェブロン・「…」・空白にはそれぞれ左クリック固有の
  意味があり、対象のフォルダーも決まりません。押下と離上が同じセグメントであることまで見るのは
  左クリックと同じ規律で、判定は `event_handler::context_menu_segment` の 1 か所です。
- 押下バックプレートは描きません（コンテキストメニューの呼び出しは手応えを出さない）。押下位置の
  記録先も左とは別の `right_pressed` で、1 つに混ぜると左で押して右で離した組でゾーンが一致し、
  押していないボタンの動作が走ります。
- 通知は `BreadcrumbContextMenuRequested` を**投函**します（ポップアップは閉じるまで戻らない
  モーダルループなので、同期にするとバーの `wnd_proc` の内側・マウスキャプチャを握ったまま回る）。
  開くのはフライアウトと同じく `popup_host::with_state` の自前ポップアップ（#853）です。
- 実行は `WM_COMMAND` を親へ回さず、**メニューが閉じた後の戻り値で直接分岐**します（シェブロンの
  フライアウトと同じ形）。対象は `OmnibarController::on_breadcrumb_context_menu_requested` の
  スコープに居るので、`IDM_TAB_OPEN_IN_NEW_TAB`（`last_focused_pane` から対象を選ぶ）に乗せると
  押したセグメントではなくフォーカス行が開いてしまいます。
- パンくずは `set_focus` を持たないマウス専用のため、キーボード（`Shift+F10` / メニューキー）からの
  呼び出しはありません。支援技術への公開（§9.2）も既定アクションは移動・展開のままです。

### 9.4 パンくずの島（#2609）

パンくずは編集モードの COMBOBOX と同じ矩形に重なるため、編集に入る・出るときに見た目が跳ばないよう、
帯全体を**入力欄と同じ見た目の島**として描きます（`breadcrumb_bar/renderer.rs` の `draw_field`）。

- **島の矩形と形。** クライアント全面（編集モードの COMBOBOX と同じ矩形、`field_layout`）に、面を
  `BreadcrumbColors::field_bg`（＝`input_field_fill`）、縁を `field_border`（＝`control_stroke_default`）の
  1px 枠で描きます。角丸は `BREADCRUMB_FIELD_RADIUS`（4px、DPI スケール）で、ハイコントラスト（#905）は 0。
  セグメントなどの矩形は、枠 1px＋余白 1px ぶん縦に内側へ寄せます（`field_inset`、最低 2px）。
  Mica 帯（#822）の上でもアルファ 255 で載るよう、GDI+ の角丸塗りを使い、描画後に
  `opacify_round_rect` で角丸領域を不透明化します。
- **編集モードの面と揃える。** 編集時の COMBOBOX の地は `LayoutController::apply_theme_all` が同じ導出
  （`Theme::breadcrumb_colors()` の `field_bg`）から `apply_field_theme` へ渡します（§8.2）。別々に選ぶと
  片方だけ直したときに切り替えで面の色が跳びます。
- **帯全体の hover。** カーソルが帯の上にあるあいだ、位置に依らず島の面を hover 色へ寄せます
  （`BreadcrumbState::field_hover`。出入りは短いフェード、`WM_TIMER` の ID 2＝`FIELD_HOVER_FADE_TIMER_ID`）。
  セグメント単位の hover（ID 1）とはタイマーを分けています。非ハイコントラストでは面を `field_bg` から
  `field_hover_bg`（`input_field_fill` と `input_field_hover_fill` の中間）へ補間し、ハイコントラストでは
  面を変えず、hover 中だけ枠を `hover_stroke` にします（面の中間色を作れないため。DriveBar と同じ規則）。
  セグメント・シェブロン・「…」のバックプレートは島の面の上に載るので、`hover_bg`（＝`input_field_hover_fill`）・
  `pressed_bg`（＝`input_field_pressed_fill`）は島の面に合成した値です。
- **当たり判定は縦を帯全体で見る。** セグメントなどの矩形は縦に内側へ寄っていますが、`hit_test` の縦は
  矩形でなくクライアント全体（`0..client_height`）で判定します。枠の位置のクリックが `Blank`（＝編集モード
  へ入る）に落ちないようにするためです。帯の外（`SetCapture` 中に外で離した位置）は従来どおり `Blank` です。

---

## 10. ユーザー定義コマンドの打鍵即実行（#1538）

`Edit` モードで確定した文字列が `[[user_commands]]` の `alias`（#1344）と一致したとき、その登録を
起動します。Total Commander の Alias 相当で、`np` と打って `Enter` すればエディターが開きます
（一覧から選ぶのではなく打鍵で確定する。エイリアスの決めごとは
[commands.md](../operations/commands.md#ユーザー定義コマンド1344)）。

### 10.1 起動する条件（誤爆の抑止）

任意の入力が外部プロセス起動につながらないよう、条件は 3 つとも満たす場合だけです。判定は
`command_registry::user_entries::address_input_command` の 1 か所にあります。

| 条件 | 内容 |
| :--- | :--- |
| 語形 | `is_well_formed_word`（`^[a-z0-9]+(-[a-z0-9]+)*$`）に一致すること。`\` `/` `:` `.` `%` `~`・空白・大文字を含む入力は構造的に対象外 |
| 完全一致 | 引き当ては `find_by_alias`＝パレット・`[keybindings]` と同じ規則。パレットの前方一致・部分一致スコアリングは通さない |
| 登録済み | エイリアスを書くこと自体がこの機能への同意（`alias` は任意欄）。書いていなければ何も起きない |

**「パスとして解決できなかったから起動する」のではなく「パスの形をしていないから起動する」**
のが要点です。解決の失敗を材料にすると、打ち間違えたパスがそのまま外部プロセス起動へ落ちます。

判定は渡された文字列を**整えません**（前後の空白すら落としません）。門の手前で入力を作り変えると、
「対象外」の集合が呼び出し側の正規化と食い違います（PR #1647 レビュー P2）。`np ` は語ではなく
パスとして扱われます。

同名のフォルダーが実在すればそちらを優先する、という判定は**入れていません**。実在確認
（`Path::exists` 等）は到達不能なネットワークドライブで UI スレッドを数十秒止めるためです
（#881 / #1192）。パス優先は形で決めます。

### 10.2 順序と入口

判定は `handle_return_key` が `normalize_address_input` を通した**あと**に置きます。1 文字の入力は
ドライブレター補完（`n` → `N:\`）を先に受けて語形から外れるため、ドライブレターを打つ従来の操作が
エイリアスに食われません（`a_single_letter_alias_loses_to_the_drive_letter` が順序を固定）。

**前後の空白を落とすのは判定より後**です（#1894）。`handle_return_key` は `address_bar_inputs()` から
「語形の判定に渡す値（未整形）」と「場所として解決する値（前後の空白を落としたもの）」の 2 つを受け取り、
門には前者を渡します。落としたものを渡すと `np ` が語形に入り、**外部プロセス起動の分岐が空白の有無で
広がります**。順序を文の並びに委ねず戻り値で分けてあるのは、`WindowState` を要する `handle_return_key`
の中に置くとテストから測れないためです（#1538 は対照ビルドを実機で走らせて確かめています）。空白を落とす
理由そのものは [path_handling.md](../filesystem/path_handling.md#43-drive-letter-completion-issue-102) 側。

**打鍵即実行を許す入口はここ（Omnibar の `Edit`）だけ**です。移動先（Goto）ダイアログ・argv / IPC・
履歴ドロップダウンは「場所」を受け取る入口なので通しません。入口を足したときに落ちる方向
（起動しない）が安全側になります。

実行の前にモードを畳んでペインへフォーカスを戻し（パレットの `execute_selected_command` と同じ順）、
起動そのものは `UserCommandController::run_by_alias` に委ねます。マクロの値が揃わないときの
トーストも共通です。ナビゲートしないのでパス履歴には残りません。

設定の読み込み（`ConfigRepository::load` はキャッシュを持たない）は語形の門を通ったあとに 1 度
だけ走ります。`address_input_command` が設定をクロージャで受け取るのはこのためで、パスを打つ
たびに `config.toml` を解析することはありません。

---

## 11. サブフォルダーの入力補完（#1377）

`Edit` モードでパスを打っている間、打ちかけの末尾セグメントに合わせて子フォルダー名の候補を
ドロップダウンへ出します。純粋な規則は
[`components/path_completion.rs`](../../../../src/presentation/components/path_completion.rs)、
状態と非同期列挙は
[`window_state/omnibar_path_completion.rs`](../../../../src/presentation/windows/window_state/omnibar_path_completion.rs)
（`OmnibarController` への `impl`）が持ちます。移動先ダイアログなど別の入力欄へも、同じ純粋な規則
（`components/path_completion.rs`）をそのまま使って広げてあります（§11.7、#2317）。

### 11.1 入力の分け方と補完する親

入力は最後の区切り（`\` / `/`）で「親の綴り」と「打ちかけの部分」に分けます（`split_input`）。
`scheme://` の内側（ホスト名を打っている途中など）は分けません——分けると存在しない親を
列挙しようとします。

補完するのは**名前を継ぎ足せば辿れる場所**だけです（`parent_location`）。

| 対象 | 判定 |
| --- | --- |
| 絶対の物理パス | ドライブのルート以下（`C:\`）、または共有名まで揃った UNC（`\\nas\share\`）。相対パスと `\\server\` 止まり（共有の列挙）は対象外 |
| SFTP / FTP / WebDAV / S3 | ホストが埋まっていること（`sftp://host/`）。ホストの入力途中は対象外 |
| Seafile | ホストが埋まっており、かつ**ライブラリの中**（path が空でない）のときだけ。ルート（ライブラリ一覧）の子は表示名がライブラリ名で、境界パスの区間は repo_id なので、名前を継ぐと repo_id でない区間を組んで 404 になる（#2537）。ライブラリ内は名前と区間が一致する |
| MEGA | **全階層で対象外**。`mega://<ログイン名>/<ノードハンドル>/…` は authority 全体がログイン名で、区間は常にノードハンドル（表示名ではない。同じフォルダーに同名が並びうるため）。名前を継ぐとハンドルでない区間を組んでしまう（#2536） |
| WPD（`wpd://`） | 補完の対象外（デバイス名はフレンドリ名で `devices://` の一覧から開く。デバイス内のパスは `wpd://<デバイス名>/<ストレージ>/…`、ルートの親は `devices://` 見出し。#1401） |
| 対象外 | ID ベースのクラウド（Google Drive / Box。名前を継いでもどこも指さない、#1366 と同じ理由）、URL 型クラウド、シェル、検索結果、書庫（`archive://`） |

書庫を外すのは、書庫の FS は**解決そのもの**が書庫を開く（入れ子なら内側を一時ファイルへ展開する）
同期処理だからです。解決は UI スレッドで行うので、区切りを打つたびに画面が止まります。

### 11.2 候補の並び

打ちかけの部分で子フォルダー名を照合します（`rank`。大文字小文字は無視）。

- 打ちかけが空 … 全部。
- 1 文字 … 前方一致だけ（1 文字の部分一致はほぼ全件に当たって絞れない）。
- 2 文字以上 … 前方一致を先に、続けて部分一致。

群の中は名前の大文字小文字を無視した順で並べ、最大 `CANDIDATE_LIMIT`（500）件で切ります。
超過分を示す「他 N 件」の行は置きません。COMBOBOX の行は選ぶとそのまま EDIT へ書き写るため、
そのような行があると選べる偽の候補になってしまいます。打ち足せば絞り込めるので、上限に達した
まま出すだけで十分です。

候補の文字列は**利用者が打った親の綴り＋フォルダー名**で作ります（`candidate_text`）。
表示形（`address_bar_path` が組む見た目）へ組み直さないのは、利用者の綴りを書き換えずに済むから
です。ただし URL 型の親（`sftp://` など）では解析がセグメントをパーセントデコードするため、名前を
表示形の書き出しと同じ `encode_segment` で符号化してから継ぎます。生で継ぐと、`a%20b` という名前の
フォルダーが `a b` を指してしまいます。物理パスは生のまま継ぎます。

### 11.3 非同期の列挙と照合

子の列挙は FS への I/O（クラウドなら HTTP）なので、パンくずのシェブロンフライアウト（#825）と
**同じジョブ・同じ Concurrent レーン・同じ通知経路**に相乗りし、宛先だけを
`ExpansionTarget::PathCompletion` で区別します（[async_message_flow.md](../../architecture/async_message_flow.md) §2）。

- 同じ親への打鍵は取得済みの一覧を絞り直すだけで、再列挙しません（`PathCompletionState::parent_text`
  が変わったときだけ列挙を投げ直す）。取得中に打ち進めた分は、到着時点の入力で絞ります。
- 列挙に失敗した親（アクセス拒否・通信断）も**空の一覧として持ちます**。打っている最中の入力欄へ
  エラーを割り込ませる必要はなく、`Enter` で移動すればそこで通常のエラーとして出ます。
- FS の解決はフライアウトと同じくアクティブペインの `Navigator::resolve_fs` に委ねます。未ログイン
  のクラウド・未接続の接続先など解決に失敗する場合も**黙って補完しません**（打鍵のたびにログイン
  確認を出すわけにはいかないため）。
- 到着時（`on_path_completion_ready`）は、投入した要求か（`job_id` 一致）・まだ `Edit` モードか・
  今の入力の親が同じ綴りかの 3 点を確かめてから候補を出します。合わなければ捨てます。
- 隠しフォルダーの扱いは一覧・ツリー・フライアウトと同じ解決（`DirectoryListingController::resolve_visibility`、
  #835 / #1457）です。

### 11.4 キーと通知

候補が開いている間（`OmnibarController::path_completion_open`）は次のキー・通知の意味が変わります。

| キー / 通知 | 候補が開いている間 | 候補が閉じているとき |
| --- | --- | --- |
| `↑` / `↓` | COMBOBOX へ素通しして候補選択（移動しない） | 履歴・登録フォルダー循環（従来） |
| `Tab` | 選んだ候補（無ければ先頭）を確定（`accept_path_completion`）。末尾へ親と同じ区切りを足し、次の階層の補完を続けて始める | フォーカス巡回（従来） |
| クリック（`CBN_SELENDOK`） | `Tab` と同じ確定 | 何もしない（履歴・登録フォルダーへの移動は下の `CBN_SELCHANGE` 側、従来） |
| `Esc` | 候補だけを閉じる（パス編集は続ける）。もう一度押すと従来どおりパス編集自体を終える | 従来どおり（モードを畳んでパンくずへ戻る） |
| `Enter` | 既存経路のまま（EDIT の文字列、＝選んだ候補があればその文字列）へナビゲート | 従来どおり |
| `CBN_SELCHANGE`（矢印での選択変更） | 飲み込む（履歴ナビゲートへ落とさない） | 履歴ナビゲート（従来） |

「選んだ候補」は**EDIT の文字列がその行と一致しているときだけ**採ります。COMBOBOX は開いた拍子に
EDIT の文字列で前方一致する行を自動選択するため、選択行だけを見ると打っていない候補で確定して
しまいます（`show_dropdown_keeping_text` が開いた直後にこの自動選択を戻すのも同じ理由）。

### 11.5 プログラムの書き換えとの区別

`set_path()` による書き換え（履歴・登録フォルダーの循環、`Esc` の復元）は補完を起動しません。
`edit_changed_by_user()` が `set_path()` の書いた未照合の控えと今の文字列を比べて判定します
（通知の有無ではなく文字列で比べるため、`SetWindowTextW` が `CBN_EDITCHANGE` を出すかどうかに
依りません）。控えは**照合 1 回で使い切ります**。残し続けると、`Tab` で確定した直後の文字列へ
打鍵で戻ったとき（`zz` と打って一致なしで候補が閉じ、Backspace で戻す）まで書き換えと誤認します。

単語削除（`Ctrl+Backspace`、§4）は `set_path()` を通らない利用者の編集なので、削除の後に
`CBN_EDITCHANGE` を自分で親へ**投函**します。`SetWindowTextW` が通知を出すかどうかに依らず補完が
追従し、本物の通知も来た場合は同じ入力を 2 度絞り直すだけで害はありません（送ると、キー処理が
`&WindowState` を握ったまま親の `wnd_proc` へ入るため投函にしています）。

候補を開くとき（`show_dropdown_keeping_text`）は、開いた拍子の自動選択を `CB_SETCURSEL(-1)` で
外してから文字列と選択を戻します。選択が残ると、最初の `↓` が 2 行目へ進んで先頭候補を飛ばします。

`Edit` モードを抜ける全経路（確定・`Esc`・フォーカス喪失・他モードへの遷移）は
`OmnibarController::set_mode` の 1 箇所を通るため、ここで `cancel_path_completion`
（取得中の列挙を取り消し・候補を閉じ・`rebuild_history_items()` でドロップダウンを履歴へ戻す）
を呼べば後始末が漏れません。

### 11.6 未対応の入口

補完を持つのは Omnibar の `Edit` と、移動先・宛先ダイアログ（§11.7）の入力欄だけです。リネーム・
新規作成・名前入力など、フォルダーの場所を打つのではない入力欄には広げていません。

### 11.7 移動先・宛先ダイアログへの拡張（#2317）

移動先（Goto、`L`）ダイアログ、コピー / 移動の宛先ダイアログ（1 ペイン・#1403 の 2 ペイン確認・
別名コピー / 移動）、展開先ダイアログ、リンク作成の宛先ダイアログ（いずれも
[`dialogs/file_operation_dialog.rs`](../../../../src/presentation/dialogs/file_operation_dialog.rs)、
`FileOperationDialog::with_path_completion` でオプトイン）にも同じ補完を付けています。
リネーム・名前入力などフォルダーの場所を打たない用途は対象外です。

Omnibar は COMBOBOX のドロップダウンをそのまま使えますが、これらのダイアログの入力欄は単一の
`EDIT`（§4）なので構成が分かれます。

- **規則**は §11.1〜11.3 と同じ
  [`components/path_completion.rs`](../../../../src/presentation/components/path_completion.rs)
  を共用します。補完する親の判定（絶対の物理パス・共有名つき UNC・SFTP/FTP/WebDAV/S3、ライブラリ内の Seafile。MEGA は全階層で対象外。
  Google Drive/Box・書庫・シェル等は対象外）も変わりません。
- **状態機械**は Win32 を持たない新規
  [`components/path_completion_session.rs`](../../../../src/presentation/components/path_completion_session.rs)
  （`PathCompletionSession`）が打鍵・候補・選択を管理し、画面へ反映すべき効果を値で返します。
- **候補の窓**は新規
  [`dialogs/path_completion_popup.rs`](../../../../src/presentation/dialogs/path_completion_popup.rs)
  の `CandidatePopup`（`WS_EX_NOACTIVATE` の `WS_POPUP` + `LISTBOX` 1 枚）が担います。入力欄の
  直下（入らなければ上）へ最大 10 行を出し、ダイアログの配色に合わせます。**フォーカスを取りません**
  ——打鍵は入力欄が受け続ける必要があり、候補窓が activate すると入力欄の `WM_KILLFOCUS` で候補を
  閉じる規則と衝突するためです。クリックでの確定は既定のフォーカス移動を経由せず、指した行を
  `WM_NF_PATH_COMPLETION_PICK` でダイアログへ知らせます。
- **列挙の投入・完了の受け取り**は主窓側の新規
  [`windows/window_state/dialog_path_completion.rs`](../../../../src/presentation/windows/window_state/dialog_path_completion.rs)
  の `DialogPathCompletionController` が持ちます。ダイアログはモーダル中で主窓の状態を持たないため、
  `AppMessage::DialogPathCompletion`（`Start` / `Cancel`、同期送信）で要求し、アドレスバーの補完
  （#1377）と同じ `request_completion_listing`（`ExpansionTarget::DialogPathCompletion` の
  `TreeExpansionJob`）で列挙を投げます。完了は `TreeExpandComplete` で主窓へ届き、控え
  （`UIComponents::dialog_path_completion`。モーダルは同時に 1 枚なので 1 本）と照合してから、
  借用を閉じたうえで `WM_NF_PATH_COMPLETION_LISTING`（`SendMessageW` の同期送信、`LPARAM` は
  `DialogPathListing` へのポインタ）でダイアログへ転送します。詳細は
  [async_message_flow.md](../../architecture/async_message_flow.md) §2 を参照。
- **キー**は候補が開いている間だけ ↑↓＝候補選択（選んだ行の文字列を入力欄へ写す）、
  `Tab`＝確定して次の階層の補完を続けて始める、`Esc`＝候補だけを閉じる（ダイアログは閉じない）、
  `Enter`＝表示中の文字列のまま OK。`Tab` と `Esc` は、モーダルダイアログのメッセージポンプ
  （`IsDialogMessageW`）がこの 2 キーを先取りしてしまうため、`WM_GETDLGCODE` へ候補が開いている間
  だけ `DLGC_WANTMESSAGE` を返して自前で受けます。候補が閉じていれば従来どおり ↑＝履歴・
  ↓＝登録フォルダーの循環（`DialogMode`）、`Tab`＝フォーカス巡回、`Esc`＝ダイアログの取り消しです。
- **閉じる契機**は、入力欄のフォーカス喪失（`WM_KILLFOCUS`）・ダイアログの移動（`WM_MOVE`）・
  非活性化（`WM_ACTIVATE` の `WA_INACTIVE`）、ダイアログの破棄（取得中の列挙も取り消す）です。
- 利用者の打鍵（プログラムの書き換えでない `EN_CHANGE`）は、履歴・登録フォルダーの循環モード
  （`DialogMode::History` / `DialogMode::RegisteredFolder`）を `DialogMode::Normal` へ戻します。
  循環中の確定は入力欄の文字列ではなく循環で選んだ履歴・登録フォルダーの場所を返すので、
  戻さないと打った（補完で確定した）文字列が捨てられてしまうためです（登録フォルダーの循環は
  [registered_folders.md](../operations/registered_folders.md) §3.1 も参照）。

### 11.8 フォルダーエイリアスの親（#1461）

**確定でもエイリアスを展開する入口（`Edit`・移動先ダイアログ・コピー / 移動 / 展開 / リンクの宛先ダイアログ、§12.4）だけ**、
親が `/名前\`・`/名前/sub/`・`~\` の形（`is_alias_parent_form`）のときは、§12 の規則で展開した先を
列挙の親にします（`path_completion::resolve_parent`。通常の親の判定 `parent_location` で決まらなかった
ときだけ展開を試します）。候補の文字列は**展開後ではなく利用者の綴り**（`/proj\src`）のまま作ります。
展開は列挙する場所を決めるためだけに使い、確定（Enter）でもう一度展開されます。

- `/$ラベル\` は**補完しません**。ラベルの照合はドライブへの問い合わせ（ボリュームの列挙）を伴い、
  打鍵を引き金にしてドライブを叩くことになるためです。`//srv\`（UNC 風）・`/` 単独・`~user\` も対象外です。
- 展開できない親（未登録の名前、残りを継げない場所）は、エラーを出さずに候補を出さないだけです。
  打っている最中の入力欄へエラーを割り込ませない方針は §11.3 と同じです。
- **補完で展開するのは、確定でも展開する入口に限ります。** 確定でエイリアスを展開しない入口で補完だけ
  展開すると、候補に出た `C:\p\src` と確定で開く `\proj\src`（ルート相対）が別の場所になるためです。
  入口ごとの切り替えは `FileOperationDialog::with_location_aliases`（移動先ダイアログと 4 種の宛先
  ダイアログが付ける。#2706 で宛先へ広げた）→ `PathCompletionSession::with_location_aliases` → 要求の
  `location_aliases` → `request_completion_listing` の引数、と運びます（Omnibar は常に真）。
- 移動先・宛先ダイアログの状態機械（`PathCompletionSession`）は登録一覧を持たないため、
  `is_alias_parent_form` が真なら**形だけで**主窓へ列挙を頼みます。展開できるかは主窓側が決め、
  できなければ列挙を投げません（要求は応答のないまま残り、候補は出ません）。

### 11.9 スキームの入力補助（#1493）

`Edit` モードで空欄やスキーム名の打ちかけを入力すると、手で打てる接続型スキーム
（`sftp://` / `ftp://` / `ftps://` / `webdav://` / `davs://` / `s3://` / `s3http://` / `seafile://` /
`seafilehttp://` / `mega://`）を説明付きで同じドロップダウンへ並べます。規則は
[`components/scheme_completion.rs`](../../../../src/presentation/components/scheme_completion.rs)
が持ちます。

- **候補の出どころ**は `domain::virtual_path::REMOTE_SCHEMES` です。パーサー（`VirtualPath::from_string`）・
  表示の書き出し・接続一覧のプロトコル表示名も同じ表を引くので、スキームを足せば候補にも並びます。
  説明の文言だけは `fl!` がリテラルのキーしか取れないため種別ごとに引き（`address-scheme-*`）、
  網羅 `match` で種別の追加をコンパイルで止めます。
- **出す入力**は、前後の空白を除いて空か、`英字 英数字* (":" "/"?)?` の形のときだけです。
  空欄は全件、`s` は名前の前方一致（大文字小文字は区別しない）です。`:` まで打つと名前の完全一致
  だけになるので、`d:`（ドライブレターの打ちかけ）には出ません。`sftp://` まで打てば対象外になり、
  ホストのあとの区切りからは §11.1 のサブフォルダー補完に切り替わります。`C:\`・`/名前`・`~` は
  形が合わないので出ません。`sftp:/` は `split_input` では `/` で分かれてしまうため、スキームの
  判定をサブフォルダー補完より先に行います。
- **表から同期で絞る**ので列挙ジョブはありません（`PathListing::Schemes`）。サブフォルダーの列挙中に
  スキームの入力へ戻れば、取得中の列挙は取り消します。
- **行の文字列と確定の文字列を分けて持ちます**（`CompletionRow`）。行は `sftp://  —  説明`
  （区切りはコマンドモードの行、#1355 と同じ）で、矢印で選ぶとこの文字列が EDIT へ写ります。
  確定（`Tab`・クリック）では `sftp://` を書き、キャレットを末尾へ置いてホスト名の入力へ移ります。
- **`Enter`** は、EDIT の文字列がスキームの行と一致しているとき（矢印で選んだとき）だけ確定で、
  ナビゲートしません（`OmnibarController::accept_scheme_on_enter`）。写った行の文字列は開ける場所では
  ないためです。判定は EDIT の文字列だけで行い（`scheme_completion::accept_for_row`）、候補が今
  並んでいるかは見ません。矢印で選んでから `Esc` で候補だけを閉じても、COMBOBOX は写った行を
  EDIT に残すからです。行と一致しない入力（`c` と打っただけ等）は従来どおりナビゲートするので、
  ドライブレター補完（`c` → `C:\`）は候補に奪われません。フォルダーの行は写った文字列がそのまま
  開けるパスなので、`Enter` は従来どおり移動します。
- `↑` / `↓`・`Esc`・`CBN_SELCHANGE` の扱いと、`Edit` を抜けるときの後始末は §11.4 / §11.5 と同じです。
  候補が開いている間は `↑` / `↓` が履歴の循環でなく候補の選択に、`Tab` がフォーカス巡回でなく
  確定になる点も同じです。空欄やスキーム名の 1 文字（`s` / `d` など）でも候補が開くので、その間の
  `Tab` は次の立ち寄り先へ移らず `sftp://` などを書きます（`Esc` で候補を閉じれば従来の巡回）。
- 対象外: クラウドのルート（`gdrive://root` 等）・セクションの疑似ルート（スキームではなく場所で、
  ツリーやホームから辿れる）、UNC の `\\`、移動先・宛先ダイアログ（§11.7）の入力欄。

---

## 12. フォルダーエイリアス（#1461）

`Edit` モード・移動先（Goto、`L`）ダイアログ・コピー / 移動 / 展開 / リンクの宛先ダイアログ（#2706）に
打った場所を、**登録フォルダーの別名・内蔵フォルダー名・ボリュームラベル・ホーム**へ展開してから開きます
（宛先ダイアログでは宛先として使います）。短い名前で決まった場所へ飛ぶ操作です。規則（文字列の
変換）は [`application/location_alias.rs`](../../../../src/application/location_alias.rs)
（`expand` / `is_valid_alias` / `BuiltinFolder`）、実機の情報の差し込みは
[`presentation/location_alias_sources.rs`](../../../../src/presentation/location_alias_sources.rs)
（`AppAliasSources`）にあります。規則は登録一覧・既知フォルダー・ボリューム列挙を
`AliasSources` トレイト越しに受け取る純粋関数で、application 層は infrastructure に依存しません
（列挙の実体は presentation 側が差し込む）。

### 12.1 書式と解決順

| 入力 | 展開先 |
| --- | --- |
| `/名前[\残り]` | 登録フォルダーの `alias`、無ければ内蔵名 |
| `/$ボリュームラベル[\残り]` | ラベルが一致するドライブのルート（§12.2） |
| `~[\残り]` | ホームフォルダー（`FOLDERID_Profile`） |

- 区切りは `\` と `/` の両方、名前・ラベルの照合は大文字小文字を無視します。
- `/名前` の解決順は、**登録フォルダーの `alias`（登録順の先頭）→ 内蔵名 → エイリアスではない**です。
  内蔵名は `home` `desktop` `documents` `downloads` `music` `pictures` `videos`（既知フォルダー。
  `home` は `~` と同じホーム）で、ユーザー定義が内蔵より優先されます（同名の `alias` を付ければ内蔵を
  上書きできる）。
- どちらでもなければ**入力のまま**（`AliasOutcome::NotAlias`）です。`/foo` は従来どおりルート相対として
  解釈されます。ただし宛先ダイアログはここでエラーにします（§12.4。形の判定は `alias_form_name`）。
- **内蔵名と登録した `alias` は、同じ綴りのルート相対パスより優先します。** 例えば作業ツリーが
  `C:\home\…` にあっても、`/home/workspace` は `C:\home\workspace` ではなくホームの下へ展開されます。
  ルート相対で書きたいときは `\home\workspace` と `\` で始めます（展開の対象は `/` 始まりだけ）。
- 候補にしない形: `//srv/share`（UNC 風）・`/` 単独・`/\x`・`/$` 単独、そして `~user`（`~` の直後が
  終端か区切りのときだけホーム）。
- 内蔵フォルダーの実パスは存在確認をしません。NAS へリダイレクトされた既知フォルダーで確定が止まらない
  ようにするためで、存在の確認は展開後の通常のナビゲーションが行います（§10.1 が `Path::exists` を
  使わない理由と同じ、#881 / #1192）。

### 12.2 ボリュームラベル（`/$ラベル`）

`/$` で始まるときだけ、ローカルドライブのラベルを列挙して引きます
（[`infrastructure/volume_labels.rs`](../../../../src/infrastructure/volume_labels.rs) の `local_volumes`）。

| 一致 | 結果 |
| --- | --- |
| 1 件 | そのドライブのルート（`E:\`）に残りを継ぐ |
| 0 件 | `AppError::VolumeLabelNotFound`（`error-volume-label-not-found`） |
| 2 件以上 | `AppError::VolumeLabelAmbiguous`（`error-volume-label-ambiguous`）。候補のドライブを列挙して知らせ、先頭を黙って選ばない |

列挙するのは固定・リムーバブル・CD-ROM・RAM ディスクだけで、次は**外します**。

- **ネットワークドライブ**: ラベルの取得（`GetVolumeInformationW`）が共有先へ触り、到達不能な NAS では
  UI スレッドを数十秒止めるためです（開発機の `L:` で最悪 47 秒）。種別の判定（`GetDriveTypeW`）は
  I/O を伴わないので先に見て、外すドライブにはラベルを問い合わせません。したがって
  **ネットワークドライブのラベルでは引けません**。
- **subst のドライブ**: 実体のボリュームのラベルをそのまま返すため、同じラベルの文字が増えて `/$` が
  いつも「複数あります」になるためです。
- メディアの無いリムーバブル・CD は `SEM_FAILCRITICALERRORS` の下で問い合わせて即失敗させ、
  「ディスクを挿入してください」を出さずに列から落とします。即失敗するのは**メディアが無い**ときだけで、
  ディスクの入った光学ドライブや休止中の USB HDD ではスピンアップを待ちます（UI スレッドで数秒）。
  確定 1 回ごとの待ちなので受け入れています。

列挙は `/$ラベル` を**確定したときだけ**で、打鍵ごとには走りません（§11.8 で補完しない理由も同じ）。
`/$` 以外の入力では `AliasSources::volumes()` は呼ばれません。

### 12.3 残りの継ぎ足し

展開先に `\残り` が付いているときは、展開先の種類で継ぎ方が違います（`join_rest`）。残りが空
（`/proj` `/proj\` `/proj/`）なら展開先そのものです。

| 展開先 | 継ぎ方 |
| --- | --- |
| 物理パス・UNC | `\` で連結（残りの `/` は `\` に直す）。ドライブルート `E:\` でも `E:\sub` になる |
| SFTP / FTP / WebDAV / S3 / Seafile（ライブラリ内のみ） | セグメントを `encode_segment` で符号化して `/` で連結（解析がパーセントデコードするため。§11.2 と同じ）。Seafile のサーバールート（ライブラリ一覧）は直下の区間がライブラリ名でなく repo_id（#2537）なので、§11.1 の補完と同じく「それ以外」に入る |
| それ以外（MEGA を含む。区間がノードハンドルのため名前を継げない） | `AppError::AliasSubpathUnsupported`（`error-alias-subpath-unsupported`） |

「それ以外」は Google Drive / Box / https などの ID ベース・URL 型クラウド（名前から子を指せない、#1366 と
同じ理由）、疑似ルート（`home://` 等。`\` で継ぐと `home:\sub` という別物になる）、`shell:` の解析名です。
黙って連結すると別の場所を開いてしまうので、残りが付いたときだけエラーにします（残りが無ければ展開先を
そのまま開けます）。

### 12.4 入口と順序

展開は次の 3 種の入口だけです。どれも**前後の空白を落とした値**（#1894）を展開に渡します。

| 入口 | 位置 |
| --- | --- |
| Omnibar `Edit` の Enter | `handle_return_key` の中で、§10 のユーザー定義コマンド判定の**後**・UNC の事前確認（`preflight_unc`）の**前** |
| 移動先（Goto、`L`）ダイアログ | `open_goto` の中で `normalize_goto_input` の**直後**。展開結果は絶対の場所なので、相対名を現在地へ `join` する分岐に落ちない（一致しない `/foo` は従来どおり相対扱い） |
| コピー / 移動・リンク作成・展開（書庫まるごと・書庫の中から）の宛先ダイアログ（#2706） | 4 つの確定経路（`open_transfer_destination` / `open_create_links` / `open_whole_archive_extract` / `open_partial_extract`）が共通の `dest_location_or_warn` を通る。展開 → `VirtualPath` への解析 → 合成ビューの拒否の順 |

宛先ダイアログは、移動先と次の 2 点で扱いが違います（規則は `expand_dest_input`）。

- **一致しないエイリアスの形はエラーで止めます**（`AppError::LocationAliasNotFound`、
  `error-location-alias-not-found`）。対象は `/名前…`（§12.1 で候補になる形）と、ホームを解けないときの
  `~`・`~\…` です。宛先は書き込みを伴い、コピー / 移動・書庫の展開のジョブは無い宛先を親ごと作るため、
  ルート相対へ落とすと `/nosuch` がプロセスのカレントドライブのルートに、`~` がカレントディレクトリの下に
  黙って作られます。ルート相対で書きたいときは `\` で始めます。`/$` 単独はラベルの書き忘れとして
  `VolumeLabelNotFound` で知らせ、`~` には「`\` で始めて」の案内を付けません（`error-location-alias-not-found`。
  `/名前` は `error-location-alias-not-found-root-hint`）。
  なお一致した側にも同じ性質があり、§12.1 の「内蔵名はルート相対より優先」は宛先でも同じなので、
  `/home/work` はホームの下を指し、無ければそこに作られます。
- **空白を落とすのは展開の判定にだけです。** 宛先の欄は前後の空白を落とさない契約のまま（宛先の名前は
  空白を持てる）なので、エイリアスでなければ入力をそのまま解析へ渡します。

- **§10 のコマンド判定が先**です。コマンドのエイリアスは語形（`^[a-z0-9]+(-[a-z0-9]+)*$`）にしか合わず、
  `/` `~` `$` を含むフォルダーエイリアスの書式とは重ならないので、取り合いません。コマンド判定には
  従来どおり空白を落とす**前**の値を渡し続け（#1894。`np ` が語形に入って外部プロセス起動の分岐が広がる
  のを避ける）、展開には落とした**後**の値を渡します。
- **展開は UNC・接続先・書庫の分岐より前**です。展開結果（登録フォルダーが `\\nas\share\x` なら UNC）は
  以降を通常の入力と同じく通るので、SMB の事前確認や書庫の解決もそのまま効きます。
- **未変更の Enter（#2420）は対象外**です。文字を変えない Enter は控えた場所（`address_text_origin`）で
  解決する経路で、§10.2 のコマンド判定と同じ条件（`typed`）でだけ展開します。
- **エラー時はアドレス欄を畳みません。** `show_navigation_error` で知らせ、入力欄に綴りを残して直せる
  ようにします。
- **エラー時**、宛先ダイアログは投入せずに知らせて閉じます（ダイアログは確定で既に閉じている）。
- **対象外の入口**: argv / IPC、履歴ドロップダウン。

### 12.5 登録と設定 UI

エイリアスは登録フォルダー（[registered_folders.md](../operations/registered_folders.md)）の任意項目
`RegisteredFolder.alias: Option<String>` です。`None` は保存時にキーごと省略するので、既存の
`config.toml` の見た目は変わりません。

- 設定は `RegisteredFolderManager::set_alias`。**使えない綴り**と、**大文字小文字を無視した他の行との
  重複**は拒否します（`AliasRejection::Invalid` / `Duplicate`）。`/名前` は登録順の先頭を取るため、重複を
  許すと後ろの行が黙って到達不能になるためです。内蔵名と同じ名前は**許可**します（ユーザー定義が
  優先されるので、それが内蔵を上書きする手段）。`None`・空白だけは解除です。
- 綴りの規則（`is_valid_alias`）: 空でない・64 文字以下・空白/制御文字/`\`/`/`/`:` を含まない・先頭が
  `$` でも `~` でもない。区切りと `:` は入力側の分割・ドライブ表記と衝突し、`$` `~` 始まりは
  ボリュームラベル・ホームの記法と衝突します。空白は入口が前後を落とすので名前に持てません。
  日本語などは使えます。
- 設定ダイアログの「移動 › 登録フォルダー」パネルに［エイリアス:］欄があります。打鍵中（`EN_CHANGE`）は
  **検証だけ**して、使えない綴り・重複をバルーンで知らせます。保存は**フォーカスを外したとき**
  （`EN_KILLFOCUS`）と OK のとき（`Enter` での OK は欄からフォーカスが外れないため）で、打ちかけの
  綴り（`my docs` を打つ途中の `my`）は残りません。受け付けない綴りは保存せず欄を保存値へ戻すので、
  画面に残るのは常に保存された値です。一覧の行には ` /alias` を添えます。
- 設定ファイルを手で編集した値も、読み込み（`RegisteredFolderManager::load_state`）で同じ規則に通します。
  前後の空白は落とし、使えない綴りと先の行と重複する名前は捨てます（警告をログへ出す）。詳細は
  [registered_folders.md §3.4](../operations/registered_folders.md#34-bookmarks-panel-of-the-settings-dialog)。

---

## 13. 場所へ移動（#1425）

コマンド `go-to-place`（別名 `places` / `jump`、Navigation、パレット掲載）で開く `OmnibarMode::Go`。登録フォルダー・ピン留め・ドライブ・定番フォルダー・訪問履歴を 1 つの候補一覧に合流させ、絞り込んで移動する。器はタブの一覧（`Tabs`, #1392）と同じ Omnibar のドロップダウンで、純粋モデルは [`goto_list.rs`](../../../../src/presentation/windows/window_state/goto_list.rs)、候補源の収集と確定は `omnibar_controller.rs` の `activate_go` / `gather_go_sources` / `on_go_query_changed` / `execute_selected_go` / `deactivate_go` が担う。コマンドの説明は [commands.md](../operations/commands.md#場所へ移動)。

### 13.1 候補源と並び

- グループ順は「登録フォルダー → ピン留め → ドライブ → 定番フォルダー → 訪問履歴」。グループ内は各候補源の順（登録・ピンは利用者の並べた順、ドライブは文字順、定番は `BuiltinFolder::ALL`＝home / desktop / documents / downloads / music / pictures / videos の順、履歴は新しい順）。
- 行は `接頭辞: 名前  —  表示パス`。接頭辞は ja で 登録 / ピン / ドライブ / 定番 / 履歴。
- 定番フォルダーの表示名は Explorer のローカライズ名。英語名（`/downloads` と同じ綴り）でも引ける。登録フォルダーはエイリアス（§12 / #1461）でも引ける。

### 13.2 重複

同じ場所（正規 URL）の行は先のグループだけを残す（登録済みのフォルダーが履歴にも載っていれば、名前を持つ登録の行が勝つ）。落とした候補の名前とキーワード（定番のローカライズ名・英語名、登録のラベル・エイリアス）は残る行の検索語へ引き継ぐので、ホームをピン留めしても `home` で引ける。ドライブ行は「そのドライブで最後に居た場所へ入る」（#1350、`navigate_to_drive`）別の動作なので、同じルートを指すパスの行と重ねても落とさない。最終訪問先を表示パスとして併記する。

### 13.3 照合

名前・表示パス・キーワード（エイリアス、定番フォルダーの英語名）それぞれへの `fuzzy_score` の最大値の降順で並べる。安定ソートなので同点はグループ順のまま。行は開いたときに 1 度だけ組み、打鍵ごとに再収集しない。UI スレッドで応答待ちを起こす問い合わせ（ボリュームラベル、ピンのシェル表示名）はしない。

### 13.4 確定と畳む条件

- `Enter` / クリックで、モードを畳んでからアクティブペインをその場所へ移動する。`Esc` で畳む。
- 開き方は既存の入口に揃える。ピン留めの行はホームのピン留め一覧と同じ `open_pinned_listing_item`（サービスルートのログイン確認・ドライブのルートの #1350 入場）。それ以外のパスの行は ID ベースのクラウドで未ログインなら `KeyboardHandler::confirm_id_based_login`（アドレス欄の Enter と共有）でログイン確認を挟む。ドライブ行に併記する場所は確定時と同じ `drive_entry_target` で求める（記憶が無効・今そのドライブに居るときはルートなので併記しない）。
- ペインを移ると畳む（`ModeBinding::Pane`。`Command` / `Tabs` と同じ）。
- 打鍵の扱いは `CommandInputKeyHandler` を共用する（`Tabs` と同じ）。
- `Ctrl+B` の登録フォルダー一覧は管理 UI と転送先の選択を兼ねるので、置き換えずに残す。

### 13.5 範囲外

自由入力のパス確定とサブフォルダー補完の統合（パス入力は `L` と `Edit` モードが担う）、タブごとの戻る / 進むスタックを候補源にすること、ボリュームラベルの表示。
