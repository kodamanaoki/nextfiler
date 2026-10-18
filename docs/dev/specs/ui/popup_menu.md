# ポップアップメニュー（#678 / #853）

コンテキストメニュー・ドロップダウン・オーバーフローなど、**同期で開いて選ばれた項目の id を返す**
ポップアップの仕様。実装は `src/presentation/components/menu_builder.rs`（組み立て）と
`src/presentation/components/popup_menu/`（自前描画・操作）。

## 1. 2 つの表示経路

`MenuBuilder` は 1 つの組み立て API から**2 通りの姿**を出す。

| 経路 | 使うもの | いつ |
| --- | --- | --- |
| 自前ポップアップ（#853） | `popup_menu::track` — 独自ウィンドウクラス `NextFilerPopupMenu` | `with_style` でテーマを与えたとき（通常はこちら） |
| 標準メニュー | `TrackPopupMenu(TPM_RETURNCMD)` | `with_style` を与えていない／ポップアップの生成に失敗したとき |

戻り値の意味論は両者で同一（**0 = 何も選ばれなかった**）。呼び出し側が結果を `WM_COMMAND` へ
回すなり自分で解釈するなりする点も変わらない。

## 1.1. 開くのは `popup_host` だけ（#1725）

どちらの経路も**閉じるまで戻らないモーダルループ**で、自分が消費しないメッセージを
`DispatchMessageW` する（標準メニューは OS の中で同じことをする）。つまりメニュー表示中に
`ListDirComplete` のような通常の `AppMessage` が main の `wnd_proc` へ**再入**し、
`GWLP_USERDATA` から別の `&mut WindowState` が作られる。**ポップアップを回している間、
`WindowState` の排他参照を 1 つも生かしておけない**（重なれば Rust 上は未定義動作）。

そこで `MenuBuilder::show_popup` を呼ぶのは
`src/presentation/windows/window_state/popup_host.rs` の 1 か所だけにし、メニューを出したい側は
次のどちらかを使う。

| 入口 | いつ |
| --- | --- |
| `popup_host::open(menu, owner, at)` | `WindowState` を一切持たない経路（ドライブバーのドロップダウンと右クリックメニュー〔取り外し / マウント解除 / 切断〕・右ドラッグのドロップメニュー） |
| `popup_host::with_state(window, build, act)` | `WindowState` を触る経路。借用を「開く前 / メニュー中 / 閉じた後」の 3 区間へ割る |

`with_state` は `build` に `&mut WindowState` を渡してメニューを組ませ、**借用を閉じてから**開き、
閉じた後に `GWLP_USERDATA` から**取り直して** `act` を呼ぶ（ループ中に窓が壊れていれば userdata が
null になり、そこで止まれる）。`act` は「後でやること」をクロージャで返す——`WM_COMMAND` の送出や
`IContextMenu::InvokeCommand` は**それ自体がまた再入する**ので、`act` の借用が閉じてから実行する。

コマンド（`WM_COMMAND`）から開くメニューは、ディスパッチ経路が `&mut WindowState` を各ハンドラーへ
渡すため直に開けない。`AppMessage::ShowPopupMenu` で**投函**してから、借用ゼロのアームが開く。
開くアプリの選択メニュー（#1919）も同じ理由で投函するが、バリアントは
`AppMessage::ShowOpenWithMenu` と別にしてある——あちらは**種別だけ**を運んで開く側が中身をその場で
組み直すのに対し、こちらは**候補の並びと対象パスを値で運ぶ**必要がある（受信側で設定を引き直すと、
開いている隙に設定が変わったときに選んだのと違うものが起動する）。

**モーダルダイアログも同じ理由で投函する**（`AppMessage::ShowModalDialog(ModalDialogKind)`,
#1940 / #1942）。`DialogHelper::run_modal_loop` もポップアップと同じく自分が消費しないメッセージを
配送するため、ディスパッチ経路の `&mut WindowState` を握ったまま開けない。配送先は
`&mut WindowState` を引数に**取らず**、`popup_host::state_of` で借用を
「開く前 / モーダル中 / 閉じた後」の 3 区間へ割る
——引数に取った時点で呼び出し元が握ったままになるので閉じない。

**`DialogService` 越しに開くもの**（削除確認・改名・一括リネーム・圧縮 / 展開 / 分割 / 結合・
複製名・転送先・重複検索や同期プレビューの結果）も同じ形へ寄せてある（#1942）。こちらは
**戻り値が実行中の操作の続きを駆動する**ので、`&mut WindowState` を外すだけでは済まない
——門番と承認の判断は投函の前に残し、**ダイアログとその後始末だけ**を配送先へ移す。判断まで
配送先へ動かすと「何を確かめてから開いたのか」が経路ごとに散る。

> **門番**: `tests/popup_state_borrow_test.rs` が、(1) `.show_popup(` が `popup_host.rs` の外に
> 現れないこと、(2) ポップアップを開く関数から**呼び出しを遡った推移閉包**に `WindowState` を
> 参照で受け取る関数が無いこと、の 2 つを走査で固定している。関数 1 つを直しても呼び出し元が
> 握っていれば借用は閉じないため、1 段だけの検査では足りない。同じ族の別種——**ポップアップを
> 介さず自窓へ `WM_COMMAND` / `WM_SIZE` を同期送信する形**（#1896）と、**ダイアログの
> `DialogHelper::run_modal_loop`**（#1940 / #1942。`run_modal_loop` もポップアップと同じく自分が
> 消費しないメッセージを配送する）——は `tests/self_send_reentrancy_test.rs` /
> `tests/modal_dialog_borrow_test.rs` が同じ走査器（`tests/common/fn_scan.rs`）で見張る。
> 詳細は [非同期メッセージフロー](../../architecture/async_message_flow.md) を参照。

### なぜ `HMENU` を残しているのか

`MenuBuilder` の各 `add_*` は `HMENU` への `AppendMenuW` と項目モデル（`PopupItem`）への追加を
**両方**行う「二重帳簿」になっている。`HMENU` を捨てられないのは 2 つの理由による。

1. **シェルの `IContextMenu`（#797）が `HMENU` へ直接項目を埋める。** オーナードロー項目と遅延生成の
   サブメニューは、メニューモーダルループが配る `WM_INITMENUPOPUP` / `WM_DRAWITEM` /
   `WM_MEASUREITEM` に依存していて、自前ウィンドウでは供給できない。
2. **メニューバー**（`menu::create_menu`）は `SetMenu` に `HMENU` そのものを渡す。

そのため「その他のオプション」サブメニューだけは `MenuBuilder::mark_os_populated` で印を付け、
`PopupItemKind::OsSubmenu` として**開くときに `TrackPopupMenu` へ委ねる**。Windows 11 自身も
「その他のオプションを表示」で従来メニューへ落とすので、見た目の系譜もこれで揃う。

> **落とし穴**: 片方だけ直すと「見た目は正しいのに実行される id が違う」形で静かにずれる。
> `menu_builder` の `the_item_model_mirrors_the_hmenu_for_every_kind_of_item` が、同じ builder
> 呼び出しから `HMENU` とモデルが同じ並び・同じ id・同じ可否になることを実 `HMENU` で固定している。

## 2. 見た目

Windows 11 のコンテキストメニュー実測に合わせた寸法トークンを `layout::Metrics` が持つ
（96 DPI 基準の論理値。`Metrics::for_dpi` が唯一の作り方）。

| 要素 | 値 |
| --- | --- |
| 外形の角丸 | 8px（DWM の `DWMWCP_ROUND`） |
| 背景素材 | Acrylic（`DWMSBT_TRANSIENTWINDOW` ＋クライアント全面へのフレーム延長）。`style.backdrop` が真のときだけ（下の注） |
| ショートカット列 | 文言の `\t` 以降を右端の列に描く（下の「ショートカット列」） |
| 項目 1 段 | 32px |
| ホバー/選択バックプレート | 角丸 4px・左右 4px インセット |
| アイコン列 | 16px グリフ、項目左端から 12px |
| テキスト開始 | 項目左端から 40px |

- **角丸は `DWMWCP_ROUND`（8px）で、Issue 本文の `DWMWCP_ROUNDSMALL`（4px）ではない。** 受け入れ
  条件の「角丸 8px」を採った。Windows 10 以前は属性が未知で失敗するだけ（直角のまま）。
- **Acrylic は属性を立てるだけでは効かない。** 素材が出る場所（非クライアント領域）を持たない
  `WS_POPUP` なので、`DwmExtendFrameIntoClientArea(-1)`（シート オブ グラス）でクライアント全面を
  延長フレームにして初めて透ける。どちらかが失敗したら不透明で描く側へ落ちる（`window::apply_acrylic`）。
- **ハイコントラストでは角丸も Acrylic も張らない**（#905 の規約）。地・文字・選択はシステム配色。
- **Acrylic を張るかは `style.backdrop`（`MenuPopupStyle`）が決める。** 値は `Theme::backdrop_requested`
  （`backdrop_allowed && !high_contrast`）で、メインウィンドウの Mica と同じ 1 つの判定。
  `[theme] backdrop` の手動 OFF（#1421）でも張らない（`window.rs` が `style.backdrop && apply_acrylic(hwnd)` で
  判定し、ハイコントラストを `colors.high_contrast` と二重に見ない）。

### ショートカット列（#2372）

項目の文言に `\t` があれば、`\t` 以降をショートカット表記として `layout::split_shortcut` で分け、
名前の右側ではなく**右端の列**に描く。`\t` が無い、または `\t` 以降が空なら表記なし。分けずに 1 本で
描くと `DrawText` がタブを詰めて `新しいフォルダーK` のように貼り付いて見える。名前と表記の最小の
間隔は `SHORTCUT_GAP`（32、DPI でスケール）。現在の利用者はコマンドバーの「…」メニューと、
ドライブバーのドロップダウンの空き容量（[drive_bar.md](drive_bar.md) §6）。

### アルファの扱い（`render.rs`）

Acrylic が効いているとき、クライアントは**アルファ 0 の箇所に素材が透ける**面になる。ここで欲しい
アルファは塗りが書く値と一致しない（GDI の `FillRect` はアルファを書かず、GDI+ の塗りは 255 で
書く）ため、塗ったあとに `GlassBuffer::set_alpha_round_rect` で狙った値を置く。色はあらかじめ
前乗算しておく。どの描画がアルファを書くかは `glass_buffer` のモジュール doc が正典。

| 部分 | アルファ |
| --- | --- |
| 地 | `TINT_ALPHA`（素材を透かしつつ、地の色を薄く重ねる） |
| 外周 1px の枠 | 255（全面を 255 → 内側 1px を `TINT_ALPHA` と 2 回塗って輪にする） |
| ホバー/選択バックプレート | 255（素材の上の不透明な島） |
| スクロール矢印の帯 | 255（透けたままだと下の項目と重なって見える） |
| 文言・アイコン | `DrawThemeTextEx(DTT_COMPOSITED)` が自分で書く |

Acrylic が効いていない経路（非対応 OS・ハイコントラスト・属性拒否）では地を不透明で塗るが、
**テキストを描く前に地のアルファを 255 にしておく**必要がある。`DTT_COMPOSITED` は前乗算済みの面を
前提に混ぜるので、ここを飛ばすとアンチエイリアスの縁が黒ずむ。

### アクセラレータ表記

文言は i18n カタログどおり `開く(&O)` の形。測定・描画とも `LABEL_TEXT_FLAGS`（`DT_HIDEPREFIX` を
含む）を使い、`&` は**消して**描く（Windows 11 の標準メニューも既定では下線を出さない）。
**測定と描画で同じフラグを使うこと** —— 片方だけ `DT_NOPREFIX` にすると `&` 1 文字ぶん幅がずれ、
末尾が省略記号で切れる。

**この形はカタログ側の規約で、全ロケールが従う**（#1666。検査は `i18n.rs` と `components::menu`）。
インライン形式（`&Network`）だと `&` が消えるだけになり、手がかりは下線の有無だけになる——ここは
`DT_HIDEPREFIX` 固定なので **Alt を押しても下線は出ない**。打鍵自体は `layout::mnemonic` が `&` を
読むので効くが、画面には何も出ない状態になる。逆に、キーボードキュー（`WM_UPDATEUISTATE` /
`SPI_GETKEYBOARDCUES`）に従って下線を出す道は採らない——`(&O)` 形式では `(O)` と下線が二重になる。

## 3. 操作（`session.rs`）

`TrackPopupMenu` が OS の中で回していたモーダルループを自前で持つ。開いているポップアップを親から
子へ積んだ `levels` として持ち、入力を「どの階層のどの項目か」へ翻訳する。

- **フォーカスは奪わない**（`WS_EX_NOACTIVATE`）。標準メニューと同じ。
- そのためキーボードメッセージの宛先は呼び出し元のビューのままなので、**キーとマウスはループの中で
  直接解釈し、`DispatchMessage` へ配らない**。配ると ↑↓ が一覧のカーソル移動として食われ、
  アプリのキーフィルター（#838）やアクセラレータにも横取りされる。
- **ただし `on_key` が使わなかったキーだけは `TranslateMessage` を通す**（#1410）。`WM_CHAR` を
  作るのはこの API だけなので、`WM_KEYDOWN` を消費するだけだと下の「文字」の行——アクセラレータ
  ——は**実行時に一度も呼ばれない**。#1410 の実機検証で見つかるまで、この表に載っているのに
  文字キーは効いていなかった（↑↓ + Enter は `on_key` の中で完結し、`find_by_mnemonic` には
  単体テストがあったので、どちらの側からも見えなかった）。
  翻訳を「使わなかったキー」に絞るのは、Enter / Space が実行で階層を畳んだ後に `WM_CHAR` を
  **キューへ置き去る**のを避けるため——置き去った分はループを抜けた後に下のビューへ配送される。
  形は `session.rs` の `keys_that_navigation_did_not_consume_are_translated_to_wm_char` が縛る。
- マウスはルートへ `SetCapture` して集める。**捕捉を奪われたら閉じる**（`WM_CAPTURECHANGED` は
  WndProc へ `SendMessage` されてループには現れないので、毎周 `GetCapture` を見る）。
- **カーソルは開く直前に矢印へ戻す**（#1741）。やるのは `MenuBuilder::show_popup`——自前と標準
  `TrackPopupMenu` の両方が通る唯一の入口なので、メニューの種類ごとに写経しないで済む
  （`tests/popup_state_borrow_test.rs` が「合流点がリセットを呼んでいること」と「メニューを出す
  前に置いてあること」を縛る）。
  これが無いと**メニューは開く直前のカーソル形をそのまま引き継ぐ**: 右ボタンドラッグのドロップ
  メニューは OLE が設定した「移動」カーソルのまま（OLE が元へ戻すのは `DoDragDrop` が復帰する
  とき＝メニューを閉じた後）、列境界で開いた列ヘッダーメニューは列幅変更カーソルのままになる。
  **クラスカーソル（`hCursor`）では代われない。** マウスはルートへ `SetCapture` されるので
  `WM_SETCURSOR` が来ず、`DefWindowProc` がクラスカーソルを引く機会が無い（#1741 の実測: クラス
  カーソルだけ入れた対照では、実カーソルをメニューの上へ運んでも列幅変更カーソルのまま）。
  クラス側にも `IDC_ARROW` を持たせてあるが、これは捕捉が外れた状態で `WM_SETCURSOR` を受けた
  ときの戻り先という位置づけ。

| 入力 | 動き |
| --- | --- |
| ↑ / ↓ | 選択を送る。区切り線と無効項目は飛ばし、端で回り込む |
| Home / End | 選べる最初 / 最後の項目 |
| → | サブメニューを開いて先頭を選ぶ |
| ← / Esc | サブメニューを畳む（ルートなら Esc で閉じる） |
| Enter / Space | 実行 |
| 文字 | アクセラレータ（`&` の直後の文字）。候補が 1 つならその場で実行、複数なら次の候補へ送る |
| 項目の上でボタンを離す | 実行（押したまま項目へ移って離すドラッグ選択も同じ） |
| 外側でボタンを押す | 閉じる。押下は消費し、下のウィンドウへは通さない |
| 外側でボタンを離す | **何もしない**（閉じない）。パディング・スクロール矢印の上も同じ |
| ホイール | 画面に収まらないメニューをスクロール |
| サブメニューを持つ項目の hover | 300ms（`SUBMENU_DELAY_MS`）の猶予タイマーを張り、経ってから開く（通り過ぎただけで開かない）。サブメニューを持たない項目では張らない |

**外側の離しで閉じないのは標準メニュー（`TrackPopupMenu`）と同じ**（#2556）。押下で開く呼び出し元（ドライブバーの
ドロップダウン）では、開いた押下の離しがポップアップの外で起きる——離しで閉じると開いた直後に消える
（#1304 以来そうなっていた。実機の main で離した約 12ms 後に消えるのを測った）。標準の扱いは調べた
実装で揃っている: Wine `track_menu` はメニュー外の離しを `TPM_POPUPMENU` なら追跡継続、Win32
COMBOBOX は離しでマウスの捕捉を一覧へ渡すだけ、Chromium `MenuController::OnMouseReleased` は項目外の
離しを無視する（WPF ComboBox は一覧に一度入るまで無視）。この PC の実機でも `TrackPopupMenu` は
押下で開いてその場・外側で離しても開いたまま、外側の押下で閉じた。

標準と違うのは**閉じた押下を下へ通さない**点。ドライブバーでは都合がよい——開いている間にバーを
押すと閉じるだけで、開き直さない（通すと閉じた直後に同じ押下で開き直る。Chromium は
`closing_event_time_` でこれを防いでいる）。形は `session.rs` の
`release_outside_the_popup_does_nothing` が縛る。

### 配置と除外矩形（#2558）

ルートは anchor の右下へ置き、右／下で作業領域を越えるときは反対側へ**反転**する（`layout::place_root`。
単に内側へ寄せるとカーソルがメニューの下に隠れる）。反転しても収まらないときは作業領域の内側へクランプする。

押したコントロールの下端へ出すドロップダウンは、そのコントロールの画面矩形を**除外矩形**として渡す
（`MenuBuilder::with_exclude`。`TrackPopupMenuEx` の `TPMPARAMS.rcExclude` 相当）。上へ反転するときの
基準が anchor ではなく除外矩形の上端になり、高さの上限も除外矩形の上下の広い側に絞る
（`layout::root_max_height`。収まらないぶんはスクロール）——上限を作業領域の高さのままにすると、
高いメニューはクランプで結局コントロールを覆う。標準メニューで出す経路も同じ矩形を
`TrackPopupMenuEx`（`TPM_VERTICAL`）へ渡す。

除外矩形が無いと、反転したポップアップの下端がコントロールの下端に揃って重なる。押下で開くドライブバー
では、外側の離しを無視するようになった（上の節）ことで、**開いた押下の離しが重なった最下段の項目を
実行する**——実機の main で、ウィンドウを作業領域の下端近くへ寄せ、島を押してその場で離すだけで `C:\`
から最下段の `P:\` へ移動するのを測った。カーソル位置へ出すメニュー（右クリック等）は除外矩形を
渡さない（カーソルの上へ反転する従来の形のまま）。押下で開く呼び出し元は今のところドライブバーだけで、
パンくずのフライアウトとコマンドバーの「…」は離しで開くので、重なっても項目は実行されない。

画面より高いメニューは上下に矢印帯を出してスクロールする（`TrackPopupMenu` の自動スクロールの
代わり）。キーボードで選択を送ったときは `layout::scroll_to_reveal` が見える位置まで送り、**両端では
上下パディングぶん余分に送って端へ吸着させる**（縁でちょうど止めると「まだ先がある」ように見える）。

### 遅延サブメニュー（#1359）

中身を**開くときに**引くサブメニュー（`PopupItemKind::LazySubmenu { key }`）。フォルダー階層のように、
開くまで中身が決まらず、しかも取得が遅い（NAS・クラウドで数十秒）ものに使う。中身は
`MenuBuilder::with_lazy_source` で渡した供給側（`LazySubmenuSource`）から引く。

- 開くたびに `request(key, notify)`（冪等）と `snapshot(key)` を呼び、**いまの中身ですぐ開く**
  （取得中なら「読み込み中」を含む仮の姿）。モーダルループの中で取得を待たない（#1087）。
- 供給側は揃ったら `notify`（ルートのポップアップ）へ `WM_POPUP_LAZY_READY`（`wParam` = `key`）を
  **投函**する。セッションはその `key` の階層が開いていれば同じ場所へ開き直し、選択位置を保つ。
  開いていなければ何もしない（次に開くときに引く）。
- 階層の経路（表示順 index の列）で遅延項目の下を辿れるよう、セッションは開いたときに引いた中身を
  `materialized` に持つ。開き直しで差し替えるのは、その階層より深いものを閉じてから。
- 標準の `TrackPopupMenu` へ落ちたとき（スタイル無し・窓を作れない）は、`HMENU` 側では
  `fallback_id` のコマンド項目になる（その項目自身を選ぶことだけはできる）。標準メニューで後から
  中身を差し込むには `WM_INITMENUPOPUP` で同期に埋めるしかなく、遅い FS で UI が止まるため。

## 4. 支援技術（`accessible.rs`）

標準メニューは OS が中身を公開していた。自前描画に替えると、そのままでは「空のウィンドウ」に
しか見えない。`accessibility::bar` の共通プロバイダーへ載せ、`ROLE_SYSTEM_MENUPOPUP` のコンテナと
`ROLE_SYSTEM_MENUITEM` / `ROLE_SYSTEM_SEPARATOR` の項目として公開する。

- コンテナ名はウィンドウタイトル（`acc-name-menu`）。枠の無いポップアップなので画面には出ない。
- **`bar_focused` は常に真として報告する。** Win32 のフォーカスは取らないが、開いている間の入力を
  受けているのはこのポップアップで、ここを偽にすると選択中の項目が `STATE_SYSTEM_FOCUSED` を
  主張できず読み上げ位置が伝わらない。
- 帯の外にある項目（スクロールで隠れている）は矩形を持たず `OFFSCREEN`。
- サブメニューを持つ項目には `STATE_SYSTEM_HASPOPUP` を立てる。
- チェック済みの項目（`add_check_item`、描画のチェックマーク）には `STATE_SYSTEM_CHECKED` を立てる
  （#2255）。可否とは独立で、外せない必須列のように `UNAVAILABLE` と同時に立つこともある。公開するのは
  MSAA の `accState` だけで、UIA のネイティブプロバイダーは持たない。UIA クライアントから
  Toggle パターン／`ToggleState` として見えるかは未検証（この環境では UIA クライアント側の検証が
  成立しない, #802 / #1222）。
- 既定アクションはモーダルループへ**私用メッセージ `WM_POPUP_INVOKE` を Post** して頼む。
  ループの状態はスタック上にあって直接触れないため。宛先の HWND で階層が決まるので、深い
  サブメニューの項目でも正しい階層へ届く。

## 5. 関連ファイル

| ファイル | 役割 |
| --- | --- |
| `components/menu_builder.rs` | 組み立て（`HMENU` ＋項目モデル）と表示経路の選択 |
| `components/popup_menu.rs` | 公開型（`MenuPopupStyle` / `PopupItem` / `PopupItemKind`）と配色 `MenuColors` |
| `components/popup_menu/layout.rs` | 寸法・配置・キーボード送り（HWND も DC も出てこない純粋ロジック） |
| `components/popup_menu/window.rs` | クラス登録・生成/破棄・DWM 属性・`WM_PAINT` の受け口 |
| `components/popup_menu/render.rs` | 1 枚の `WM_PAINT` の中身 |
| `components/popup_menu/session.rs` | モーダルループ（捕捉・入れ子・スクロール・OS サブメニュー） |
| `components/popup_menu/accessible.rs` | MSAA 公開 |
| `itemviews/shell_context_menu.rs` | シェル `IContextMenu` の合成（#797） |

関連仕様: [theme.md](theme.md)（配色トークン） / [listview.md](listview.md)（コンテキストメニューの出所） /
[drive_bar.md](drive_bar.md)（ドロップダウン）
