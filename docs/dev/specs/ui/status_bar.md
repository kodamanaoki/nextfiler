# StatusBar 仕様

## 1. 概要

`StatusBar` はウィンドウ下部に現在の状態を表示するコモンコントロール（`STATUSCLASSNAMEW`）のラッパーです。区画（パート）は 2 つで、左側にテキスト情報（項目数・選択・ディスク空き容量）、右端にクラウドサービスの接続状態アイコンをオーナードローで描きます。

- **ウィンドウクラス:** `STATUSCLASSNAMEW`（`WS_CHILD | WS_VISIBLE | CCS_NORESIZE`）
- **コントロール ID:** `id::STATUS_BAR`
- **高さ:** `theme.scale(layout::STATUS_BAR_HEIGHT)`（96dpi 基準 32px）。配置は `MainWindowLayout::layout_status_bar` が行う
- **実装ファイル:** `src/presentation/components/status_bar.rs`

### 1.1 表示・非表示（#1505）

「表示」メニューの「ステータスバー」・コマンドパレット（`toggle-status-bar`）・設定ダイアログの
「表示 › レイアウト」から隠せます。状態は `LayoutState::show_status_bar` が持ち、
`window.show_status_bar`（既定 `true`）へ永続化します。既定キーは配っていません。

- `MainWindowLayout::layout_status_bar` が `ShowWindow(SW_HIDE)` し、**占有高さ 0 を返します**
  （`layout::status_bar_band_height`）。コンテンツはその分だけ下へ伸びます。
- 右端のクラウド接続状態アイコンは本コントロールのオーナードロー区画なので、一緒に隠れます。
- トースト通知の下端余白（`ToastManager::set_bottom_offset`）も 0 になります。占有高さと同じ
  判断（`status_bar_band_height_dip`）から引くので、隠したのにトーストだけ浮く、が起きません。
- **インクリメンタルサーチの打鍵中クエリ（`status-search`）はここにしか出ません。** 隠している
  あいだは入力中の文字列が見えません（仕様。利用者が明示的に隠したときだけ起きる）。
- 切り替えの入口は `LayoutController::apply_bar_visibility` を通します。

---

`CCS_NORESIZE` は #817 で追加しました。これが無いとステータスバーは自身の `WM_SIZE` でフォント高さ由来の固有高さへ自己再配置し、レイアウトが指定した高さを無視します。その差分がリスト／ツリー下端との隙間になります。`SBARS_SIZEGRIP` は指定していません。

---

## 2. 構造体

```rust
pub struct StatusBar {
    handle: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | `STATUSCLASSNAMEW` コントロールハンドル |

---

## 3. 区画構成

`set_parts(widths)` で区画数と各区画の右端 X 座標を設定します。最後の要素に `-1` を渡すと残り幅をすべて使用します。

```rust
// 例: 左から 200px・300px・残り全部 の 3 区画
status_bar.set_parts(&[200, 300, -1]);
```

実際の構成は 2 区画です。生成直後（`MainWindowInitializer`）は `set_parts(&[-1])` の 1 区画で、レイアウトが走るたびに `MainWindowLayout::layout_status_bar` が組み直します。

```rust
// main_window_layout.rs::layout_status_bar（要点のみ）
let grip = GetSystemMetricsForDpi(SM_CXVSCROLL, theme.dpi);
let icon_area = CloudStatusIcons::required_width_px(theme.dpi) + grip;
let pt0 = (width - icon_area).max(100);
sb.set_parts(&[pt0, -1]);
sb.set_part_owner_draw(1);
```

- 右端に確保するアイコン領域の幅はアイコン数から `CloudStatusIcons::required_width_px(dpi)` が算出します。
- `SBARS_SIZEGRIP` を指定していなくても、最終パートの `SB_GETRECT` が返す `right` は右端よりサイズグリップ幅ぶん内側になります。`SM_CXVSCROLL` を上乗せして確保しないと最左のアイコンが見切れます。
- Part 1 はレイアウトのたびにオーナードローへ設定し直します（`set_parts` で区画を作り直すため）。

---

## 4. 表示内容

### Part 0（テキスト）

`StatusUiController::update_status_info` が組み立てます（#680）。ネイティブのくぼみ枠を持つマルチパートではなく、1 パートへ空白 4 個区切りでフラットに合成します（#670 Fluent 方針）。

| 条件 | 表示 | メッセージ ID |
| --- | --- | --- |
| インクリメンタルサーチ中（#2315） | クエリ（一致方式・マークサーチの一時切り替え中はその旨を添える。他のセグメントは出さない） | `status-search` / `status-search-tagged` |
| 二段ストロークの 2 打目待ち（#1351） | 1 打目のキー表記と取り消し方（他のセグメントは出さない。検索中の次、処理中より優先。タイムアウトを持たないので待っているあいだ見せ続ける） | `status-key-prefix-pending` |
| バックグラウンドジョブ実行中 | 処理中（他のセグメントは出さない） | `status-processing` |
| 上記以外は常時 | 項目数（`..` を除く） | `status-items` |
| 即時フィルター中（#642） | 可視 / 全件（項目数の代わり） | `status-items-filtered` |
| 保持フィルター中（#1347） | 保持している照合語（件数の直後。アクティブタブが保持しているときだけ）。操作にも適用する設定（#2229）で、実際に操作へ渡るマスクがあるときは別の文言 | `status-held-filter` / `status-held-filter-scoped` |
| 選択 1 件以上・ファイルを含む | 選択件数と合計サイズ | `status-selection` |
| 選択 1 件以上・フォルダーのみ | 選択件数のみ | `status-selection-simple` |
| フォルダーサイズを計算したとき（#39） | 走査中は「計算中... + 途中経過」、完了後は合計 | `status-folder-size-computing` / `status-folder-size` / `status-folder-size-partial` |
| 〃（マスク付き、#2229） | 上と同じ出し分けに「（マスク …）」を添える。マスク付きは但し書きより優先する専用文言で、「一部読み取れず」はその文言へ添える | `status-folder-size-masked` / `status-folder-size-masked-computing` / `status-folder-size-masked-partial` |
| ディスク使用量を計算したとき（#1481） | 上と同じ文言の `{$size}` を「論理（ディスク上 占有）」へ差し替える。ハードリンクの重複を除いたら件数も添える | `folder-size-with-allocated` / `folder-size-with-allocated-dedup` |
| ローカルドライブ配下 | 空き / 全体 | `status-disk` |
| 自動更新の一時停止中（#1375） | 停止中だけ出す（ウィンドウ全体の状態なので場所にまつわる列を割らず末尾側） | `status-auto-update-paused` |
| 継続的パス同期がオン（#1432） | オンのときだけ出す（同上） | `status-nav-sync` |

セグメントの並びは 件数 → 保持フィルター → 選択 → フォルダーサイズ → ディスク → 一時停止 → パス同期 です（`build_status_segments` と `push_nav_sync_segment`）。

表の「選択」は**操作の対象**と同じ集合です（`Pane::get_selected_file_items` と同じ規則, #2424）。マーク（チェック）が 1 件でもあればマークした行、無ければカーソル行の 1 件を数え、`..` は数えません。ハイライトではありません——ハイライトは実質カーソル行の 1 件なので、数えると何行マークしても「1 個選択」と出て、コピー・削除で実際に操作される件数と食い違います。カーソルが `..` にありマークも無いときは、選択のセグメント自体を出しません。

フォルダーサイズ（#39）は「選択の合計」ではなく **直前に計算した結果** です。選択が動いても消さず、別の場所へ移動するか次の計算を始めるまで残ります（`FolderSizeController` が `UIState::folder_size` を落とす）。

**出るのは投入元のペイン・タブを見ているときだけ**です（`folder_size_segment`）。Part 0 の他のセグメントはすべてアクティブペインのアクティブタブの話なので、そこへ別の場所の合計を混ぜると、右ペインの件数の隣に左ペインのフォルダーサイズが並びます。別ペインへの切り替えとタブ切り替えでは**破棄せず非表示**にします——戻れば同じ場所の話に戻るうえ、対象ごとの値はそのタブのサイズ列に残っているため、合計だけ消えると辻褄が合いません。タブ切り替えは `active_tab_index` を変えて `refresh_pane`（`NavKind::Replace`）するだけなので、ナビゲーション側の破棄（`moves_elsewhere`）には掛かりません。選択セグメントの直後に置くのは、選択の合計サイズがファイルぶんしか数えていないのに対しこちらは配下まで数えた値で、並べて見えるほうが違いが分かるためです。読めなかった枝や辿らなかった reparse point があった結果は `status-folder-size-partial` で必ずその旨を添えます——但し書き無しで小さい数字を出すと、読めなかった枝ごと数えた値に見えます。中断（移動・再計算）ではセグメントごと消えます。途中までの合計を残すと、実際より小さい数字が最終値の顔で残るためです。

ディスク使用量の計算（#1481）は同じセグメントを使い、`{$size}` に渡す文字列だけを `folder-size-with-allocated(-dedup)` で組み直します（マスク・計算中・但し書きの出し分けはそのまま。キーの組み合わせを増やさない）。占有を取れず論理サイズで代用したファイルがあるときも `-partial` の但し書きを出します（`FolderSizeTotals::alloc_unknown`）。この条件は表示だけのもので、`is_partial()`（キャッシュの可否）には含めません。

ディスク容量の問い合わせ（`GetDiskFreeSpaceExW`）は、選択変更のたびではなく `StatusUiController::update_status_bar` を通る節目（ナビゲーション完了・ファイル操作完了・ディレクトリ監視の変更通知など）でのみ起こします。状態は `UIState::disk_space`（`window_state/disk_space.rs` の `DiskSpaceState`）が持ちます。

`status-disk` の整形 `utils::format_disk_free_total` と、背景問い合わせ `utils::spawn_disk_free_total`（`disk_free_total` を `with_fail_critical_errors` 付きで `thread::Builder` のワーカーへ出す）は、ドライブバーの空き容量表示（#881・[drive_bar.md](drive_bar.md) §6）と共有する単一ソースです。ステータスバーは**現在ドライブ**ぶんだけを出し、ドライブごとの比較はドライブバーのドロップダウンが担います。

#### 背景問い合わせと遅延表示（#1192）

**`GetDiskFreeSpaceExW` は速いとは限りません。** マップネットワークドライブでは接続中かつコールドのとき実測 5,841ms（ウォームは 1ms、ローカル固定ディスクは 0ms）で、`local_disk_query_path` が通す `std::path::Prefix::Disk` にはマップネットワークドライブも入ります。UI スレッドで同期に呼ぶと、コールドな `L:\...` へ移動しただけでアプリが数秒固まりました。

そこで問い合わせは背景スレッドへ出し、**UI スレッドは待ちません**。結果は `AppMessage::DiskSpaceProbed`（[async_message_flow.md](../../architecture/async_message_flow.md)）で UI スレッドへ戻り、`StatusUiController::handle_disk_space_probed` が Part 0 を組み直します。ドライブバー（#881）はキャッシュを次のユーザー操作で読むだけで足りますが、ステータスバーはナビゲーション直後にその場で出すものなので、戻りの通知が要ります。容量は秒単位で変わる値ではないため、1 テンポ遅れて出て困ることはありません。

- **表示値を捨てるのはドライブが変わったときだけ**です。同じドライブ内でフォルダーを移動するたびに消してから出し直すと、遅いドライブでは「容量が消えては戻る」を繰り返します。逆に別ドライブへ移ったときに残すと**別ドライブの数字**を出してしまうため、そこでは必ず捨てます。
- **問い合わせ先はドライブルートへ丸めません。** `GetDiskFreeSpaceExW` は与えたパスを含むボリュームを見るので、ディレクトリマウントポイント（`C:\mnt\data` に別ボリュームをマウント）では丸めると別ボリュームの容量になります。
- **同じパスへの問い合わせは同時 1 本**に絞ります（`ProbeTicket`。`Drop` で印が下りるので、スレッドを起こせなかったときも取り残されません）。ディレクトリ監視の変更通知は連打で届くため、絞らないと遅いドライブでスレッドが積み上がります。
- **問い合わせ中に移動していたら結果は捨てます**（受信時の現在パスと照合）。5.8 秒級のドライブでは「返ってきた頃には別の場所にいる」が普通に起きます。移動先では新しい問い合わせが走っているので、正しい値はそちらが運びます。
- **受信ハンドラーから `refresh_disk_space` を呼んではいけません。** 新しい問い合わせが起きて再び戻ってくるため、問い合わせが止まらなくなります（更新は Part 0 の再合成だけで足ります）。
- **インクリメンタルサーチ中も描き直してかまいません。** 検索中の Part 0 は合成が検索表示を返すので、入力中のクエリ表示は消えません（下記）。

#### インクリメンタルサーチ中の表示（#2315）

**Part 0 を書くのは `update_status_info` の 1 か所だけ**で、検索中かどうかは合成（`status_part0_text`）が見て、検索中なら `SearchController::search_status_text` を返します。サーチ側（`keyboard/search.rs`）も直接は書かず、クエリを変えるたびに `update_status_info` を呼ぶだけで、検索表示の文字列は `SearchController::search_status_text`（`search_controller.rs`）が組み立てます。検索の終了（`end_search`）も自分で `update_status_info` を呼んで件数表示へ戻します（呼び出し元それぞれの後始末に任せない）。

かつてはサーチ側が `set_text` で直接書き、他の書き手には遠慮させていました（`may_repaint_status_part0`）。これは「サーチ自身が起こす選択変更通知より後に書くので勝つ」前提に立っていましたが、一覧ビューは選択の変化を**次のメッセージ（実測では `WM_PAINT`）の出口**でまとめて `ILVN_COMMAND_TARGET_CHANGED` として送るため、通知はサーチが書いた**後**に届きます。一致項目へカーソルが動く検索では毎回、件数表示がクエリ表示を上書きしていました（#2315）。書き手ごとに遠慮させる形は、書き手が増えるたびに漏れるので、合成側の優先順位 1 つへ置き換えています。検索表示はバックグラウンドジョブの処理中表示より優先します（打鍵中の利用者が見たいのはクエリで、処理件数は検索の終了＝最後の検索操作からリセットタイマーの 3 秒で戻る）。

### Part 1（オーナードロー）

`CloudStatusIcons` がクラウドサービスの接続状態アイコンを右詰めで描きます。管理するのは M365 / OneDrive（個人）/ Google Drive / Dropbox / Box の 5 サービスで、接続済みのものだけを描画します。ツールチップには接続ユーザー名を出し、取得できないときは「接続済み」とだけ表示します（`status-*-connected` / `status-*-connected-anonymous`）。

---

## 5. 公開メソッド

| メソッド | 定義 | 説明 |
| --- | --- | --- |
| `new(parent, id)` | 固有 | コントロールを生成する。`id` はコントロール ID（`id::STATUS_BAR`）で `HMENU` として渡す |
| `get_handle()` | 固有 / trait | `HWND` を返す。位置・サイズは `windows/main_window_layout.rs` がこのハンドルを `DeferWindowPos` へ渡して与える（#1194 でコントロール側の `resize()` は廃止） |
| `set_parts(widths)` | 固有 / trait | 区画幅の配列を設定する |
| `set_part_text(part, text)` | 固有 / trait | 指定区画のテキストを設定する |
| `set_text(text)` | 固有 / trait | 区画 0 のテキストを設定する |
| `set_part_owner_draw(part)` | 固有 | 指定区画をオーナードローにする（§6） |
| `get_part_rect(part)` | 固有 | 指定区画の矩形（クライアント座標）を返す |
| `apply_font(font)` | trait のみ | `WM_SETFONT` でフォントを適用する |

「trait」は `components/specs.rs` の `StatusBarOperation` を指します。

現状の呼び出し実態には次のずれがあります。

- **フォントは `apply_font` を通りません。** `UIComponents::status_bar` は trait object ではなく具象型 `Option<StatusBar>` で保持されるため、実際のフォント適用は `LayoutController::apply_theme_all` が `HWND` へ直接 `WM_SETFONT`（Caption フォント）を送っています。`apply_font` の呼び出し元はありません。
- **`get_part_rect` の呼び出し元もありません。** Part 1 の矩形取得は `cloud_status_icons.rs` が同等の私的ヘルパーを別に持っています。
- ライブラリクレート（`src/lib.rs` が各モジュールを `pub` 公開）のため、これらは `dead_code` として検出されません。

---

## 6. オーナードロー

`set_part_owner_draw(part)` は `SB_SETTEXTW` の `WPARAM` に `SBT_OWNERDRAW`（`0x1000`）を OR して送ります。以降その区画の描画はコントロール自身ではなく、親ウィンドウへ届く `WM_DRAWITEM` で行います。

```
MainWindowLayout::layout_status_bar
  └─ sb.set_part_owner_draw(1)          Part 1 をオーナードロー化
       ↓ （区画の再描画時）
MainWindow::wnd_proc  WM_DRAWITEM
  └─ DRAWITEMSTRUCT.hwndItem == status_bar.get_handle() か判定
       └─ CloudStatusIcons::draw(dis)   背景塗り + 接続済みアイコン描画
            → LRESULT(1) を返す
```

判別に `CtlType` を使わないのは、コモンコントロールのステータスバーが `CtlType = 0` を送ってきて `ODT_STATUS`（5）と一致しないためです。`hwndItem` で比較します。

アイコンの配置は `CloudStatusIcons::update_state` が `SB_GETRECT`（Part 1）で得た矩形を基準に右から左へ計算し、`InvalidateRect` で再描画を促します。

---

## 7. Win32 メッセージ

| メッセージ | 送信元 | 用途 |
| --- | --- | --- |
| `SB_SETPARTS` | `set_parts` | 区画数と各区画の右端 X を設定 |
| `SB_SETTEXTW` | `set_part_text` | 指定区画のテキスト設定 |
| `SB_SETTEXTW` + `SBT_OWNERDRAW` | `set_part_owner_draw` | 指定区画をオーナードローに設定 |
| `SB_GETRECT` | `get_part_rect`（呼び出し元なし）/ `cloud_status_icons.rs` の私的ヘルパー | 指定区画の矩形取得 |
| `WM_SETFONT` | `apply_font`（呼び出し元なし）/ `LayoutController` | フォント適用 |
| `WM_DRAWITEM` | （親ウィンドウが受信） | オーナードロー区画の描画要求 |

---

## 8. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/ui_components.rs` | `UIComponents` 内で `Option<StatusBar>`（具象型）として保持 |
| `components/specs.rs` | `StatusBarOperation` を実装する |
| `windows/main_window_initializer.rs` | 生成と初期区画設定 |
| `windows/main_window_layout.rs` | 高さ・幅の配置と 2 区画への組み直し |
| `window_state/status_ui_controller.rs` | Part 0 のテキスト更新、Part 1 の状態更新 |
| `window_state/disk_space.rs` | Part 0 のディスク空き容量の取得状態（背景問い合わせ・表示値の保持、#1192） |
| `components/cloud_status_icons.rs` | Part 1 のアイコン描画とツールチップ |
| `windows/main_window.rs` | `WM_DRAWITEM` を `CloudStatusIcons::draw` へ振り分ける |
| `window_state/layout_controller.rs` | ダークモード適用とフォント適用 |
| `keyboard/search.rs` | クエリが変わるたびに `update_status_info` を呼ぶ（Part 0 を書くのは `update_status_info` の 1 か所だけ。検索表示の文字列は `SearchController::search_status_text`。非表示中は見えない、#1505） |
| `window_state/search_controller.rs` | 検索中の Part 0 の文字列 `search_status_text`（#2315） |
| `window_state/layout_controller.rs` | 表示・非表示の反映（`apply_bar_visibility`、#1505） |

---

## 9. リソース管理

- `handle` は親ウィンドウの破棄に伴い自動破棄されます。
- Part 1 を描く `CloudStatusIcons` は別コンポーネントで、`HICON`（5 個）とツールチップウィンドウを自身の `Drop` で解放します。
