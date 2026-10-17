# DriveBar 仕様

## 1. 概要

`DriveBar` は利用可能なドライブ（`C:\` 等）を選択する**自前描画コントロール**です。編集はできず選択のみ可能で、`Toolbar`（コマンドバー #677）に組み込まれています。

以前は素の `WC_COMBOBOX`（`CBS_DROPDOWNLIST`）でしたが、ヘッダー帯へ Mica を広げた（#822）結果、システム COMBOBOX の描画がグラス面で退色したため、コマンドバー（#677）／パンくず（#676）と同じ流儀の自前描画ウィンドウへ置換しました（#832）。Mica 帯上で「不透明の島」（角丸フィールド）として描かれます。

- **ウィンドウクラス:** 自前登録 `NextFilerDriveBar`（`WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS`）
- **実装ファイル:** `src/presentation/components/drive_bar.rs` ＋ `drive_bar/{state,layout,renderer,event_handler,capacity,accessible}.rs`（`accessible.rs` は支援技術への公開、#1222。[アクセシビリティ](../../development/accessibility.md)）

---

## 2. 構造体

```rust
pub struct DriveBar {
    handle: HWND,
    state: Box<DriveBarState>,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | 自前ウィンドウクラス `NextFilerDriveBar` のハンドル |
| `state` | `Box<DriveBarState>` | `GWLP_USERDATA` 経由で `wnd_proc` と共有する可変状態 |

`DriveBarState` はドライブ一覧・選択・hover・フォーカス・配色・DPI・Mica 可否・フォント・空き容量ツールチップ（#881）を保持します。トレイトメソッドが `&self` のため、`drives` / `tooltip`（`RefCell`）と `selected` 他（`Cell`）は内部可変で持ちます（単一 UI スレッドで描画と更新が入れ子にならないため借用は競合しません）。

---

## 3. 公開メソッド

### トレイト `DriveBarOperation`

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す |
| `set_focus()` | フォーカスを移す |
| `invalidate()` | 再描画をスケジュールする |
| `resize(x, y, w, h)` | 位置・サイズを変更する（島はフィールド高。ドロップダウンは別窓） |
| `add_drive(drive)` | ドライブ文字列を追加する。渡るのは `FileSystem::list_drives()` の返り値そのままで、ローカルでは `"C:\"` 形式（末尾区切り付き） |
| `clear_drives()` | 一覧を全消去し選択を解除する（ホットプラグ再構築 #661） |
| `get_selected_drive()` | 選択中のドライブ文字列を返す |
| `select_drive_from_path(path)` | パスからドライブを抽出して選択する（通知は送らない） |
| `set_cur_sel(index)` | 選択インデックスを設定する（通知は送らない） |
| `set_item_height(index, height)` | 自前描画のため no-op（互換のため残置） |
| `apply_font(font)` | 描画フォントを設定する |
| `apply_accessible_name()` | 支援技術向けの名前を現在のロケールで載せ直す（#1667）。既定は no-op。呼び出し側が `Toolbar::get_drive_bar()` 越しに呼ぶ |

### 固有メソッド（`Toolbar` から呼ばれる）

| メソッド | 説明 |
| --- | --- |
| `apply_theme(colors, menu_style, dpi, font)` | `DriveBarColors`・ドロップダウンの自前ポップアップ（#853）用テーマ `MenuPopupStyle`・DPI・フォントを反映する。`menu_style` は開くたびに読むので、テーマ切替は次に開いた時点で反映される |
| `set_mica_active(active)` | Mica 帯延長の可否（#822）を反映する |

---

## 4. パス解析の仕様

`select_drive_from_path(path)` は純粋関数 `drive_index_for_path` に委ね、`std::path::Path::components()` で `Prefix::Disk` からドライブレターを抽出し、一覧を大文字小文字無視で照合します。ディスク配下でないパス（ホーム/セクション/クラウド、UNC）や一致なしでは選択を変えません（従来の `CB_FINDSTRING` と同じ意味論）。

照合は**項目側の末尾区切り（`\` / `/`）を落としてから**行います。一覧の項目は `list_drives()` の `"C:\"` 形式である一方、パスから作れるのは `"C:"` なので、素の完全一致では永久に噛み合いません（#972）。自前描画化（#832）以前は `CB_FINDSTRING` の**前方一致**が両者を噛み合わせており、完全一致へ置き換えた時点でこの正規化が必要になっていました。

---

## 5. 選択とナビゲーション

ユーザーがフィールドを**押す**（`WM_LBUTTONDOWN`。または下矢印 / F4 / Space / Enter）と、自前ポップアップ（#853。`popup_host::open` → [popup_menu.md](popup_menu.md)）でドライブ一覧を島の直下に開きます（現在選択にチェック、各項目に空き容量を併記 → §6）。押下で開くので、その押下の離しはポップアップの外（島の上）で起きます。ポップアップは外側の離しでは閉じない（OS 標準メニューの `TrackPopupMenu` と同じ）ので開いたまま残り、押したまま項目へ移って離せばその項目を選べます（#2556。以前は離しで閉じ、開いた直後に消えていました）。下に収まらないときは島の**上端より上**へ反転します——島の画面矩形を除外矩形として渡す（`MenuBuilder::with_exclude`、#2558）ので、反転したポップアップが島に重なることはありません。重なると、開いた押下の離しがそのまま最下段の項目の上に落ちて、押しただけでそのドライブへ移動します（ウィンドウを作業領域の下端近くへ寄せた配置で実測。詳細は [popup_menu.md](popup_menu.md) §3「配置と除外矩形」）。項目が選ばれると選択を更新し、システム COMBOBOX と同じ **`WM_COMMAND(id, CBN_SELCHANGE)`** を親へ送って既存のナビゲーション経路（`command_handler/control.rs`）へ合流します。`select_drive_from_path` / `set_cur_sel` は表示同期のみでこの通知を送りません。

**現在選択中の項目が選ばれた場合も通知します**（#972）。これはシステム COMBOBOX の意味論（選択が変わらなければ `CBN_SELCHANGE` を送らない）からの意図的な逸脱です。選択は現在パスのドライブへ追随するため `C:\Windows` を表示中は `C:` が選択済みですが、そこで `C:` を選ぶ操作の意図は「ドライブ直下へ戻る」ことであり、送らないとこの導線が無反応になります。同じ理由でパンくずの最終セグメント（現在ディレクトリ自身）もクリック可能です。再描画だけは選択が実際に変わったときに限ります。

**右クリック（`Shift+F10` / アプリケーションキー）は、バーが表示している選択中のドライブが取り外し可能なとき**「ドライブの安全な取り外し」1 項目のポップアップを出します（#1495。`subst` のドライブは下の段落）。取り外し可否は背景スレッドが調べたキャッシュ（`removable_drives::is_ejectable_drive`）の読みだけで、UI スレッドで I/O はしません。キーボード由来（`lparam` が `(-1, -1)`）はドロップダウンと同じ島の下端左へ出します。選ばれたら `GetAncestor(GA_ROOT)` のトップレベル窓へ `AppMessage::EjectDriveRequested { drive }` を投函し、`EjectController::start` に合流します（バーは `WindowState` を持たないため。`WM_COMMAND` は id しか運べず、アクティブペインの現在ドライブが対象になってしまうので使いません）。取り外せない・未選択のときは何も出さず `WM_CONTEXTMENU` を握りつぶします（従来も親へ転送されて何も出なかったので挙動は変わりません）。

**選択中のドライブが `subst` で張られたもの（#1414）なら、代わりに「マウント解除」を出します。** 判定は `dos_device::subst_target`（`QueryDosDeviceW` は I/O をしない）。実体側のドライブが取り外し可能でも subst の行では取り外しを出しません（ツリーと同じ）。選ばれたら `AppMessage::UnmountDriveRequested { letter }` を投函し、`DriveMountController::unmount` に合流します。出す項目は純関数 `context_actions` が決めます。

**選択中のドライブがネットワークドライブ（#1378）なら「ネットワークドライブの切断」を出します。** 判定は `network_drive::drive_connection`（`WNetGetConnectionW` はリダイレクターの接続情報を引くだけ。開発機の実測で接続中の NAS のドライブでも初回 2.9ms・以後 0.1ms 未満）で、接続中に加えてサーバーへ繋がっていない永続割り当て（1201）も対象です。`subst` の判定が先です。選ばれたら `AppMessage::DisconnectNetworkDriveRequested { letter, force: false }` を投函し、`NetworkDriveController::disconnect` に合流します。

---

## 6. 空き容量の表示（#881）

`drive_bar/capacity.rs` が担い、表示先は 2 か所です。

| 表示先 | 内容 | 問い合わせ契機 | UI スレッドの待ち |
| --- | --- | --- | --- |
| ドロップダウン項目 | `C:\` + `\t` + 「空き 120.5 GB / 全体 465.8 GB」 | ドロップダウンを開くたび | 最大 `PROBE_BUDGET`（400ms） |
| 島（フィールド）のツールチップ | `drive-bar-tooltip`（`{$drive} — {$capacity}`） | hover 開始・選択変更 | **なし**（投げっぱなし＋キャッシュ表示） |

- **容量は項目の文言へ `\t` で併記します。** 自前ポップアップは項目ごとのツールチップを持たず（`popup_menu/` にツールチップの実装は無い）、`\t` 以降を右端の列に描きます（`popup_menu/layout.rs` の `split_shortcut`、[popup_menu.md](popup_menu.md) §2）。「各ドライブの容量を一覧で比べられる」という要件は、ステータスバー（#680 は現在ドライブぶんしか出せない）ではなくここが満たします。
- **取得できないドライブ**はドロップダウンではドライブ名のみ、ツールチップは**空文字＝出さない**（容量が無ければ島のラベルと同じ内容しか残らず、hover のたびに同じ文字列を出すだけのノイズになるため）。
- **一度取れたドライブが取れなくなったら、キャッシュから消します**（`finish_probe`）。更新しないだけだと、切断・メディア排出・一時エラーの後も旧容量を出し続け、上記の契約が破れます。
- **ドライブ構成の作り直し（ホットプラグ #661 の `clear_drives`）ではキャッシュを捨て、世代を進めます**（`clear_cache`）。同じドライブ文字が別デバイスへ再割り当てされうるためです。世代は進行中のワーカーが開始時に持ち歩き、完了時に一致するときだけ結果を反映します。これが無いと、**遅いドライブの問い合わせ中に再構築が起きたとき、旧デバイスの容量がクリア後に復活します**。進行中の印も同時に流すので、新しい問い合わせは旧ワーカーの完了を待たずに始められます（旧ワーカーは世代が合わないので、その新しい印を下ろすこともできません）。
- 容量取得 `disk_free_total`、背景問い合わせ `spawn_disk_free_total`、文言整形 `format_disk_free_total` は `presentation/utils.rs` にあり、ステータスバー（#680 / #1192・[status_bar.md](status_bar.md) §4）と共有する単一ソースです。容量バーの視覚表示はホーム画面のドライブカード（#681）側の担当で、ここには持ちません。

### UI スレッドを塞がないこと（実測値）

**`GetDiskFreeSpaceExW` は速いとは限りません。** 実機のマップネットワークドライブ（`\\NAS\Share`）で **接続中かつコールドのとき 5,841ms**（ウォームは 1ms）を計測しました。ローカル固定ディスクとメディア無しの光学ドライブはいずれも 0ms（後者は `ERROR_NOT_READY` で即失敗）です。

`with_fail_critical_errors`（`infrastructure/drives_root_filesystem.rs`）が抑えるのは「ディスクを挿入してください」ダイアログと**切断済み**ドライブの待ちだけで（切断中の同 NAS は 390µs で `ERROR_NOT_READY` を返す。包まないと何十秒も返らない）、**接続中のドライブの遅さは抑えられません**。`list_drives()` は `GetLogicalDrives()` の全ドライブを返すため、素直に同期で回すとドロップダウンを開いた瞬間にアプリが数秒固まります。

そこで問い合わせは**背景スレッドへ出し、待つとしても上限を切ります**。結果は共有キャッシュ（`DriveBarState::capacities`）に溜まり、表示はそこから作ります。

- **ドロップダウンだけが待ちます**（`PROBE_BUDGET` = 400ms）。メニュー文字列はその場で確定させる必要があるためです。間に合わなかったドライブは今回は容量を出さず、遅れて返った値は**次に開いたときに出ます**。容量は秒単位で変わるものではないので、1 回遅れて困ることはありません。
- **ツールチップの契機（hover 開始・選択変更）は一切待ちません**（予算 `Duration::ZERO` ＝ ワーカーを投げるだけ）。hover は島をマウスが素通りするだけでも起きるので、ここで数百 ms でも待つと通過のたびにカクつきます。表示にはその時点のキャッシュを使い、取り直した値は次回に反映されます。初回 hover でも値が出るのは、起動時の選択確定（`select_drive_from_path`）が同じ問い合わせを先に投げているからです。
- **`resize` ではスレッドも起こしません。** ドラッグ中に連続で飛ぶため、キャッシュを読んで文字列と矩形を張り替えるだけです。
- 打ち切られた／投げっぱなしのスレッドは放置してよい設計です（結果はキャッシュ経由でしか読まないため）。ワーカーの起こし方は `utils::spawn_disk_free_total` に集約しています。`with_fail_critical_errors` は**スレッドごと**のエラーモードを触るのでワーカーの中で呼び（呼び出し元スレッドで包んでも効きません）、スレッド生成は `thread::Builder` で行って失敗を値として受けます（`thread::spawn` は失敗時に panic し、UI スレッドの `wnd_proc` からの呼び出しではプロセスごと落ちるため）。
- **同じドライブへの問い合わせは同時 1 本に絞ります**（`begin_probe` / `finish_probe`）。hover は島からの離脱・再進入のたびに走るため、絞らないと 5.8 秒級のリモートドライブ上でマウスを往復させるだけでスレッドが際限なく積み上がります。副次的に、遅れて返った古い結果が新しい結果を上書きする（世代の逆転）ことも防げます。

---

## 7. 描画（Mica 対応）

`WM_PAINT` はダブルバッファリングで島を描きます。

- **Mica 有効時（#822）:** 32bpp DIB（`GlassBuffer`）へ描画し、島の外周を塗らず Mica を透かす。描画後に `GlassBuffer::opacify_round_rect` で**島の角丸領域のアルファを 255 に立てて不透明化**する（角丸の 4 隅はアルファ 0 のまま Mica を透かす）。GDI+ の塗りはアルファ 255 を自分で書くのでこの呼び出しは通常経路では冗長だが、GDI+ が使えない環境のフォールバック（GDI の `FillRect`）は書かない（延長フレームでは DWM に透明扱いされて消える）ため、経路によらず島が不透明になることをここで保証する。ドライブ名とシェブロンは `TextTheme`（`DrawThemeTextEx` の `DTT_COMPOSITED`）でアルファ付きに載せる。どの描画がアルファを書くかは `glass_buffer` のモジュール doc が正典（実測をテストで固定してある）。
- **Mica 無効時（非対応 OS）:** 従来どおり DDB＋不透明背景（島の外周は帯地 `band_bg` で塗る）へフォールバックし、劣化しない。

### Z オーダー（重要）

DriveBar とコマンドバーは**同じ親サーフェス上に重なる兄弟**で、コマンドバーは `WS_CLIPSIBLINGS`
で「自分より**上位**の兄弟」だけを避けて帯を塗る。したがって DriveBar が上位でないと、コマンド
バーの塗り（グラス commit 含む）が島を上書きして消す。`resize` は `SetWindowPos(HWND_TOP, …)`
で毎回 DriveBar を兄弟の最前面へ置き直す（旧 COMBOBOX が生成順で最前面だったのと同じ前提）。

配色 `DriveBarColors` は `theme.rs` でカラートークンから導出（島=`input_field_fill`、hover 時の島=`input_field_hover_fill`、枠=`control_stroke_default`、文字=`text_primary`、シェブロン=`text_secondary`）。島の面と hover はアドレスバーのパンくずの島・編集時の COMBOBOX と同じトークンです（#2609 でアドレスバーと揃えた。[address_bar.md](address_bar.md)）。ライト/ダーク切替・DPI 変更は `LayoutController::apply_theme_all` → `Toolbar::apply_theme` 経由でこの 1 点に追従します。

ハイコントラスト（#905）では Mica 自体が無効になるため常に不透明経路を通り、島の角丸は 0 になります。hover は面ではなく**枠の色**（`field_border` → `hover_stroke`）で示します。ハイコントラストの面はシステム配色の 2 値しかなく、hover 用の中間色を作れないためです。

hover の出入りは短いフェードで繋ぎます（#682。入場 167ms / 退場 83ms）。島はグラス上でもアルファ 255 で塗るため地の色が分かっており、`field_bg` → `field_hover_bg` の補間で足ります。ハイコントラストでは（枠の色は補間してもフェードにならないので）即時切替のままです。詳細は[テーマ 5.5](theme.md)。

---

## 8. Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `WM_PAINT` / `WM_ERASEBKGND` | 島の自前描画（背景消去は抑止） |
| `WM_MOUSEMOVE` / `WM_MOUSELEAVE` | hover 追跡。hover 開始で空き容量ツールチップを張り替える（#881） |
| `WM_TIMER`（ID 1） | hover フェードのコマ送り（#682）。進行中だけ張る |
| `WM_LBUTTONDOWN` | ドロップダウンを開く |
| `WM_CONTEXTMENU` | 選択中のドライブが `subst` なら「マウント解除」（#1414）、ネットワークドライブなら「ネットワークドライブの切断」（#1378）、どちらでもなく取り外し可能なら「ドライブの安全な取り外し」（#1495）のメニューを出す。どれでもなければ何も出さない |
| `WM_KEYDOWN` / `WM_GETDLGCODE` | 下矢印 / F4 / Space / Enter でドロップダウンを開く |
| `WM_GETOBJECT` | 支援技術（MSAA）への公開（#1222）。`OBJID_CLIENT` のときだけ `accessible::on_get_object` が答える。`wnd_proc` は処理の後に `accessible::notify_changes` を呼ぶ。詳細は [アクセシビリティ](../../development/accessibility.md) |
| `WM_SETFOCUS` / `WM_KILLFOCUS` | フォーカス枠の表示 |

---

## 9. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `components/toolbar.rs` | `Toolbar` 内で `Option<DriveBar>` として保持し、配置・配色・Mica 可否を伝播 |
| `gdiplus::AaCanvas` | 島の角丸不透明塗り・枠 |
| `glass_buffer::{GlassBuffer, TextTheme}` | Mica 面への 32bpp DIB 描画とアルファ付きテキスト |
| `components/menu_builder.rs` | ドロップダウン（自前ポップアップ #853。[popup_menu.md](popup_menu.md)） |
| `window_state/popup_host.rs` | ドロップダウンと右クリックメニューを開く入口 `popup_host::open`（#1725。モーダルループ越しの借用の区間割りを持つ） |
| `components/tooltip.rs` | 島の空き容量ツールチップ（矩形単位・ツール 1 個 #881） |
| `presentation/utils.rs` | 容量取得 `disk_free_total` と文言整形 `format_disk_free_total`（#881） |
| `infrastructure/drives_root_filesystem.rs` | 各ワーカースレッドで容量問い合わせを包む `with_fail_critical_errors`（#881） |

---

## 10. リソース管理

- `state` は `GWLP_USERDATA` へ生ポインタで登録し、`Drop` で切り離してから `DestroyWindow` する（破棄後に `wnd_proc` が dangling を触らないため）。
- `handle` は自前ウィンドウとして `Drop` で破棄します。
- ツールチップは `state` が持つため、`DriveBar` の `Drop`（島の `DestroyWindow`）より**後**に破棄されます。ツールチップは親を共有する別のトップレベル窓なので順序に依存しません。
