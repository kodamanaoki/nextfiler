# ToastNotification 仕様

## 1. 概要

`ToastManager` は操作結果（コピー完了・エラー等）をウィンドウ左下にポップアップ通知します。複数のトーストはスタック表示され、一定時間後に自動消去されます。クリックで即座に閉じることもできます。クリック時に URI を開くこともできます（#803 の更新通知でリリースページへ誘導するのに使用）。

- **ウィンドウクラス:** カスタム `NextFilerToast`（クラススタイル `CS_DROPSHADOW`、クラスカーソル `IDC_ARROW`〔#1746、§9〕）
- **ウィンドウスタイル:** `WS_POPUP` / 拡張スタイル `WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`
- **実装ファイル:** `src/presentation/components/toast_notification.rs`

`WS_EX_NOACTIVATE` と表示時の `SW_SHOWNA` により、トーストが出てもアクティブウィンドウとフォーカスは移りません（入力中に通知が挟まっても打鍵は奪われない）。`WS_EX_TOOLWINDOW` はタスクバー / Alt+Tab に現れないようにするためのもので、`WS_EX_TOPMOST` は最前面へ置いて背後に隠れないようにするためのものです。

配色はカラートークン（#671）から導出し、テーマ（ライト / ダーク / ハイコントラスト）に追随します（§4）。`CS_DROPSHADOW` を付けているのは、テーマ由来の地と枠が背面の面と数階調しか離れないため、浮いている感じを配色ではなく OS のドロップシャドウで出すためです（#1108）。同型の自前ポップアップである InfoTip（#896）と同じ扱いです。

---

## 2. 構造体

```rust
pub struct ToastManager {
    parent: HWND,
    bottom_offset: i32,
    dpi: u32,
    colors: ToastColors,
    active_toasts: Vec<HWND>,
    pending: Vec<ToastOptions>,
    history: NotificationHistory,
}

pub struct ToastOptions {
    pub message: String,
    pub kind: ToastKind,
    pub duration_ms: Option<u32>,
    pub click_uri: Option<String>,
}

pub enum ToastKind { Info, Success, Warning, Error }

pub struct ToastColors {
    pub bg: COLORREF,
    pub text: COLORREF,
    pub border: COLORREF,
    pub info: COLORREF,
    pub success: COLORREF,
    pub warning: COLORREF,
    pub error: COLORREF,
    pub high_contrast: bool,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `parent` | `HWND` | 親ウィンドウハンドル（位置計算に使用） |
| `bottom_offset` | `i32` | ステータスバー等の高さ（96dpi 基準 px） |
| `dpi` | `u32` | 現在の DPI。生成時に `GetDpiForWindow(parent)` から採り、以後は `WM_DPICHANGED` が `update_dpi` で差し替える |
| `colors` | `ToastColors` | 現在のテーマから導出した配色。`apply_theme` で差し替える |
| `active_toasts` | `Vec<HWND>` | 表示中のトーストウィンドウハンドル一覧 |
| `pending` | `Vec<ToastOptions>` | 主窓が画面に無い間に来た通知。非表示（#2200）と最小化（#2206）の両方。画面へ戻ったときに来た順に出す。§11 |
| `history` | `NotificationHistory` | 出した通知の控え（#1411）。§10 |

---

## 3. レイアウト定数（96dpi 基準）

| 定数 | 値 | 説明 |
| --- | --- | --- |
| `TOAST_WIDTH` | 320px | トースト幅 |
| `TOAST_HEIGHT` | 56px | トーストの最小の高さ（文言が 2 行までならこの高さ。3 行目から伸びる） |
| `TOAST_MARGIN` | 16px | 左端からの余白 |
| `TOAST_SPACING` | 8px | トースト間の間隔 |
| `TOAST_ACCENT_WIDTH` | 6px | 左端アクセントバー幅 |
| `TOAST_TEXT_VERTICAL_PADDING` | 12px | 折り返した文言の上下の余白（2 行 32px + 上下 12px = 最小の高さ 56px） |
| `TOAST_MAX_TEXT_LINES` | 8 行 | 窓が伸びる上限の行数 |
| `TOAST_TEXT_LEFT_PADDING` | 16px | 左端〜テキスト左端（= `TOAST_ACCENT_WIDTH` 6px + 余白 10px）。ハイコントラストでは 34px（グリフ左余白 10px + グリフ 16px + 間隔 8px） |
| `TOAST_TEXT_RIGHT_PADDING` | 10px | テキスト右端の余白 |
| `TOAST_GLYPH_SIZE` | 16px | ハイコントラストの種別グリフの一辺 |
| `TOAST_GLYPH_LEFT_PADDING` | 10px | ハイコントラストのグリフ左余白 |
| `TOAST_GLYPH_TEXT_GAP` | 8px | ハイコントラストのグリフとテキストの間隔 |
| `TOAST_DEFAULT_DURATION_MS` | 3000ms | デフォルト表示時間 |

テキスト左余白は `text_left_padding(high_contrast)` が返します（ハイコントラストではアクセントバーを描かず、その位置にグリフを置くため右へ寄ります）。

メッセージはタイプランプの Caption（Segoe UI Variable Small 12px, #673）で、左右の余白を引いた幅の中に折り返して描きます（#2772）。書式は `TOAST_TEXT_FORMAT` で、測る側（`measure_message`）と描く側（`paint_toast`）が同じものを使います。

- `DT_WORDBREAK`: 幅で折り返す。日本語は空白が無くても文字単位で折れる。
- `DT_EDITCONTROL`: 空白の無い長い語（パス・URL）を幅の中で折る。`DT_WORDBREAK` だけだと語は折れず矩形の右へはみ出す。
- `DT_NOPREFIX`: 名前の `&` を下線の指示として食わない。

`DT_END_ELLIPSIS` は描く側だけで足します。測る側に付けると、`DT_CALCRECT` が折り返す代わりに省略した形の矩形を返しうるためです。

窓の高さは折り返した文言から決めます。2 行までは最小の高さ（`TOAST_HEIGHT` 56px）、3 行目から 1 行ずつ伸び、`TOAST_MAX_TEXT_LINES`（8 行）で頭打ちです。上下に `TOAST_TEXT_VERTICAL_PADDING` を取り、文字の帯は窓の縦中央に置きます。8 行を超えた分は最終行の末尾が `…` になります。全文は通知履歴（#1411、§10）で読めます。

---

## 4. 色仕様

配色は `ToastColors::from_tokens(&ColorTokens)` がカラートークン（#671）から導出します。ハードコードした色値は持ちません（#1108）。

| `ToastColors` | 由来トークン | 用途 |
| --- | --- | --- |
| `bg` | `solid_background_base` | 本体背景。一覧の上に浮くのでコンテンツレイヤーではなく最下層の地を使う（InfoTip と同じ扱い） |
| `text` | `text_primary` | メッセージ、およびハイコントラストの種別グリフ |
| `border` | `control_stroke_default` | 外周 1px の枠線 |
| `info` | `system_fill_attention` | `ToastKind::Info` のアクセント |
| `success` | `system_fill_success` | `ToastKind::Success` のアクセント |
| `warning` | `system_fill_caution` | `ToastKind::Warning` のアクセント |
| `error` | `system_fill_critical` | `ToastKind::Error` のアクセント |
| `high_contrast` | `high_contrast` | 真ならアクセントバーを描かず種別グリフへ切り替える |

### `ToastKind` の区別

| テーマ | 区別の手段 | 実効値（既定アクセント時） |
| --- | --- | --- |
| ライト | 左端アクセントバーの色 | Info `#005FB8` / Success `#0F7B0F` / Warning `#9D5D00` / Error `#C42B1C` |
| ダーク | 同上 | Info `#60CDFF` / Success `#6CCB5F` / Warning `#FCE100` / Error `#FF99A4` |
| ハイコントラスト | 左端の**グリフの形** | Info `InfoSolid` / Success `CompletedSolid` / Warning `Warning` / Error `StatusErrorFull` |

ハイコントラストで色をやめるのは、その配色が「見える／見えない」の 2 値で組まれていて 4 色に塗り分けられないためです。`ColorTokens::high_contrast` は `SystemFillColor*` の 4 本を `COLOR_HOTLIGHT` へ潰しており（色で分けようとしても分かれない側へ倒してある）、区別はグリフが担います。グリフは `text`（= `COLOR_WINDOWTEXT`）で描きます。

### テーマ変更の反映

`LayoutController::apply_theme_all` が `ToastManager::apply_theme` へ新しい配色を配ります。**表示中のトーストは作成時の配色を凍結**したまま寿命（既定 3 秒）を終え、次に出るトーストから新しい配色になります。ダイアログ群（#903）の「開いている窓は作成時のモードを凍結する」方針と同じです。

---

## 5. 公開 API

| メソッド | 説明 |
| --- | --- |
| `ToastManager::new(parent, bottom_offset, colors)` | `ToastManager` を生成する |
| `set_bottom_offset(bottom_offset)` | ウィンドウ下端から除外する高さ（96 DPI 論理px）を差し替える。ステータスバーの表示切替（#1505）で `LayoutController::apply_bar_visibility` から呼ぶ。表示中のトーストは動かさず、次に出すものから新しい位置になる |
| `update_dpi(dpi)` | DPI 変更時に呼び出す |
| `apply_theme(colors)` | テーマ変更時に配色を差し替える（`LayoutController::apply_theme_all` から） |
| `ToastColors::from_tokens(&ColorTokens)` | カラートークンからトースト配色を導出する |
| `show(options)` | トーストを表示する。主窓が非表示か最小化中なら表示を保留する（§11） |
| `flush_pending()` | 保留した通知を来た順に出す。主窓の `WM_SHOWWINDOW`（非表示からの復帰）と `WM_SIZE(SIZE_RESTORED\|SIZE_MAXIMIZED)`（最小化からの復帰）から `AppMessage::ToastsFlushRequested` 経由で呼ばれる（§11） |
| `has_pending()` | 保留中の通知があるか。主窓の `WM_SIZE` の腕が投函する前に見る（§11） |
| `history()` | 出した通知の履歴を返す（#1411）。§10 |
| `ToastOptions::info(msg)` | Info トーストのオプションを生成する |
| `ToastOptions::success(msg)` | Success トーストのオプションを生成する |
| `ToastOptions::warning(msg)` | Warning トーストのオプションを生成する |
| `ToastOptions::error(msg)` | Error トーストのオプションを生成する |
| `options.with_duration(ms)` | 表示時間を上書きする |
| `options.with_click_uri(uri)` | クリック時に既定のハンドラーで開く URI を設定する（未設定ならクリックは閉じるだけ） |

---

## 6. Win32 メッセージ（WndProc: `NextFilerToast`）

| メッセージ | 処理 |
| --- | --- |
| `WM_NCCREATE` | `lpCreateParams`（`Box<ToastState>` ポインタ）を `GWLP_USERDATA` に保存 |
| `WM_PAINT` | 背景・アクセントバー（ハイコントラストでは種別グリフ）・枠線・テキストを描画 |
| `WM_TIMER` | タイマー満了時に `KillTimer` + `DestroyWindow` |
| `WM_LBUTTONUP` | `click_uri` があれば `external_open::open_uri` で開いてから `KillTimer` + `DestroyWindow`（閉じる前に開く。閉じた後では親ウィンドウが無効になるため）。URI は開く**前に** `ToastState` から取り出す（`ShellExecuteW` は内部でメッセージを処理しうるため、その間に `WM_TIMER` や 2 度目のクリックが再入して `ToastState` が解放されうる） |
| `WM_DESTROY` | `GWLP_USERDATA` を 0 に戻してから `Box::from_raw` で `ToastState` を再構築して `drop` |

---

## 7. スタック表示の仕様

複数のトーストは左下から上へ積み上がります。`show()` 呼び出し時に `active_toasts` 内の破棄済みウィンドウを `IsWindow` で検出して除去し、残存トーストそれぞれの実際の高さ（`GetWindowRect`）+ 間隔の合計で新しいトーストの Y 座標を計算します（トーストの高さは文言で変わるため、件数 × 固定高では求まりません）。

```text
┌────────────────┐  ← 3枚目（最新）
└────────────────┘
┌────────────────┐  ← 2枚目
└────────────────┘
┌────────────────┐  ← 1枚目（最初）
└────────────────┘
[StatusBar]
```

---

## 8. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/state.rs` | `UIState` が `Option<ToastManager>` として保持（親 `HWND` の確定後に初期化するため。未設定の間は `ErrorPresenter` がダイアログへフォールバックする） |
| `presentation/theme` | `ColorTokens`（配色の単一ソース）と `typography`（メッセージの Caption フォント） |
| `window_state/layout_controller.rs` | `apply_theme_all` が `apply_theme` へ配色を配る |
| `presentation/text_draw.rs` | メッセージ描画（`draw_text_wide`）。空文字列を `DrawTextW` へ渡すとプロセスごと落ちるため、直接呼ばずここを通す（#1073） |
| `presentation/glyph_icon.rs` | ハイコントラストの種別グリフ（`icon_font` + `DrawTextW`。1 文字の配列リテラルなので空になり得ず、`text_draw` は経由しない） |
| `infrastructure/external_open.rs` | `click_uri` を既定のハンドラーで開く（`ShellExecuteW`） |
| `components/notification_history.rs` | 出した通知の控え（#1411）。`show()` が積み、`NotificationHistory` が直近 50 件を保持する |
| `dialogs/notification_history_dialog.rs` | 控えを一覧に出す読むだけのダイアログ（#1411） |

---

## 9. リソース管理

- 各トーストの `HWND` は `WM_TIMER` またはクリックで `DestroyWindow` が呼ばれ破棄されます。
- `ToastManager` の `Drop`（メインウィンドウ終了時）では、`active_toasts` に残るハンドルを `IsWindow` で確認して `DestroyWindow` します（`ToastManager` 側からまとめて閉じるのはこの経路だけです）。
- `GWLP_USERDATA` に格納した `Box<ToastState>` ポインタは `WM_DESTROY` 内で `Box::from_raw` により再構築・解放します。
- カスタムウィンドウクラス `"NextFilerToast"` は `std::sync::Once` で一度だけ登録します。
- クラスカーソルは `IDC_ARROW` です（#1746）。`hCursor` が NULL の窓は `DefWindowProc` が `WM_SETCURSOR` で `SetCursor` を呼ばず、カーソルは直前の形のままです。トーストは窓の左下に出るので、窓幅によってはツリー境界帯（`IDC_SIZEWE`）と x 範囲が重なり、境界帯から降りると左右リサイズカーソルがトースト内へ持ち込まれます。クリックで URI を開く実マウス対象のため、InfoTip（#896）のように `HTTRANSPARENT` で透過させることはできません。

---

## 10. 通知履歴（#1411）

トーストは既定 3 秒で自動消去されるため、見逃した通知を後から確かめる手段がありませんでした。`ToastManager` は表示と同時に **種別・本文・発生時刻** の組を [`NotificationHistory`](../../../../src/presentation/components/notification_history.rs) へ控え、[通知履歴ダイアログ](../../../../src/presentation/dialogs/notification_history_dialog.rs)（メニューバー「ツール > 通知履歴」／コマンドパレット `notifications`）が新しい順に一覧へ出します。

| 事項 | 決め |
| --- | --- |
| 保持件数 | 固定 50 件（`NOTIFICATION_HISTORY_CAPACITY`）。溢れたら最古から落とす |
| 永続化 | しない（セッション内のみ）。プロセスを終えれば消える |
| 記録点 | `ToastManager::show()` の先頭 1 か所 |
| 既定キー | 持たない。`[keybindings]` で任意に割り当てられる |
| 一覧からの操作 | 無い（読むだけ。履歴の消去も持たない） |

### 記録点が 1 つで足りる理由

トーストのウィンドウを作るのは private の `present()` の `CreateWindowExW` だけで、ウィンドウクラス `NextFilerToast` もこのモジュールに閉じています。`present()` を呼ぶのは `show()`（主窓が表示中）と `flush_pending()`（§11 の保留分。すべて `show()` が履歴へ積んだうえで `pending` に置いたもの）の 2 か所だけ、呼び出し元はすべて `show()` を通るため、記録は `show()` 1 か所で足ります。入口の数だけ記録を散らすと、次に足された呼び出し元が黙って履歴から漏れます。テスト `a_toast_window_is_created_only_inside_present` がこの形を固定しています。

記録は **ウィンドウの生成可否より前** に行います。`CreateWindowExW` が失敗した通知こそ利用者は一度も見ていないので、成功したものだけ残すのは逆向きです。

### 履歴に載らないもの

**トーストとして出なかったものは履歴にも載りません。** 履歴は「消えたトーストの控え」であって、通知の全記録ではありません（Undo 対象外の操作まで含む永続的な操作ログは #1449 の担当）。載らないものは 2 種類あります。

**(a) そもそもトーストを使わない経路。** `toast_manager` の状態に関わらず、常にモーダルです。

| 経路 | 見せ方 | 履歴 |
| --- | --- | --- |
| `ErrorPresenter::notify_parts`（`ErrorSeverity::Blocking`） | 常にモーダルダイアログ（§5 の severity 分岐） | 載らない |
| `ErrorPresenter::show_error` / `show_error_with_default_title` | 常にモーダルダイアログ | 載らない |

**(b) `toast_manager` の初期化前。** 親 `HWND` の確定後に初期化されるため、それより前の通知は `show()` を通りません。

| 経路 | `toast_manager` 未設定時の振る舞い | 履歴 |
| --- | --- | --- |
| `ErrorPresenter::notify_parts`（`Notice` / `Recoverable`） | モーダルダイアログへフォールバック | 載らない |
| 更新通知（#803） | `log::info!` だけ残して返る | 載らない |
| 設定フォールバック通知（#1290） | `log::warn!` だけ残して返る | 載らない |

(b) は起動直後のごく短い窓で、実際の 2 件（#803 / #1290）はどちらも `AppMessage` として `ToastManager` の初期化後に届くため、通常はトースト＝履歴へ載ります。

### 本文は記録時のロケールで凍る

控えるのは解決済みの文字列で、メッセージキーと引数は持ちません（`ToastOptions` が受け取るのが `String` のため）。表示中のトーストが作成時の配色を凍結する（§4）のと同じ扱いで、ロケールを切り替えても既に積んだ行の言語は変わりません。次に出る通知から新しいロケールになります。

### クリック先は控えない

`ToastOptions::click_uri`（§5）は記録しません。更新通知（#803）はリリースページ、設定フォールバック通知（#1290）は退避先フォルダーをクリックで開きますが、**履歴からはそこへ行けません**——読めるのは本文だけです。

### 時刻の書式

`%Y/%m/%d %H:%M:%S`。アプリ全体の日時表示（更新日時の列・プロパティ・プレビュー）は `%Y/%m/%d %H:%M` で揃えてありますが、ここだけ **秒まで** 出します。同じ 1 分の中に複数のトーストが出るのは普通で、分までだと同時刻の行が並んで前後関係が読めなくなるためです。

---

## 11. 主窓が画面に無いときの保留（#2200 / #2206）

トレイ格納中（#1441 の `hide_to_tray`）と `--tray` の隠し起動（#2191）では主窓が画面にありません。その間に `show()` を呼ぶと、オーナーが隠れていても owned popup は画面に出る（実測: `IsWindowVisible=1`、画面 DC の `GetPixel` で見える。`start_hidden` で `WS_VISIBLE` を外して建てた場合も、表示後に `SW_HIDE` した場合も同じ）ため、隠れた主窓の `GetWindowRect` を基準にした位置——利用者から見れば何も無い場所——にトーストだけが浮いていました。起動時に積まれる `ResidentApplyFailed` / `ConfigLoadFailed` / `UpdateAvailable` がその典型ですが、格納中に完了した背景ジョブの通知も同じです。

| 事項 | 決め |
| --- | --- |
| 判定 | `show()` が `IsWindowVisible(parent) && !IsIconic(parent)` を見る。偽なら窓を建てず `pending` へ積んで返す（履歴 §10 には積む——格納中でも履歴ダイアログは開ける）。`IsIconic` を足すのは最小化（#2206）——トレイ格納が無効（既定）なら `SC_MINIMIZE` は `DefWindowProc` へ落ちて普通に最小化し、最小化中の窓は `WS_VISIBLE` を保ったまま `GetWindowRect` が `(-32000,-32000)` 基準になる。その間に建てた owned popup は可視のまま画面外（実測: `(-31984,-32061)`）に出て、復元後もそこに残る |
| 復帰 | 主窓の `WM_SHOWWINDOW(wParam != 0)`（非表示からの復帰）と `WM_SIZE(SIZE_RESTORED \| SIZE_MAXIMIZED)`（最小化からの復帰。`has_pending()` が真のときだけ——ドラッグリサイズ中にも毎フレーム届く）が `AppMessage::ToastsFlushRequested` を**投函**し、その腕が `flush_pending()` を呼ぶ。`flush_pending()` は画面にあることを再確認してから `pending` を来た順に `present()` する（投函から処理までの間に再び隠れていたら持ち続ける）。最小化中に `WM_CLOSE` で格納した窓（非表示かつ最小化）は `SW_SHOW` の `WM_SHOWWINDOW` では最小化のままなので持ち続け、続く `SW_RESTORE` の `WM_SIZE` で流れる |
| 合流点 | 主窓を戻す側は `resident::bring_to_front` / `show_hidden_windows` の 2 か所だが、`ShowWindow` / `SetWindowPlacement` / `SWP_SHOWWINDOW` のどれで戻しても `WM_SHOWWINDOW` へ同期に合流するので受け口は 1 つ（`placement::center_window_on_primary` の `SW_RESTORE` は最大化／最小化中だけで、隠れた窓——`showCmd == SW_HIDE`——では通らない）。最小化からの復元は `WS_VISIBLE` が変わらないので `WM_SHOWWINDOW` は届かない。復元する側はタスクバー／システムメニュー（`SC_RESTORE`）・`ShowWindow(SW_RESTORE)`（`bring_to_front` / `center_window_on_primary`）・`SetWindowPlacement` の 3 系統だが、どれでも `WM_SIZE(SIZE_RESTORED)` へ同期に合流する（下表。`WM_SYSCOMMAND(SC_RESTORE)` はタスクバー経路にしか届かないので、そちらで受けると IPC 経由の復帰を取りこぼす）。`WM_SIZE` が届いた時点で `IsIconic` は偽・矩形は復元済み |
| 投函にする理由 | (1) `WM_SHOWWINDOW` は `ShowWindow` の中で同期に届き、その `ShowWindow` を呼ぶ `bring_to_front` の呼び手（IPC の腕）は `&mut WindowState` を握っている。腕の中で `state_ptr` から借り直すと借用が重なる（#1940 の族）。(2) このメッセージは表示される**直前**に届くので、その場で `IsWindowVisible` を見ても偽のまま——投函して 1 段外へ出すことで `flush_pending()` の可視再確認が真になる |
| 上限 | 設けない。表示中の積み上げは 3 秒で自然消滅するが、保留は復帰まで 1 件も減らないので性質は同じでない——N 件溜まれば復帰時に N 枚が同時に縦積みで出て同時に消える（`next_position` は窓の上端を越えても止まらない）。現状のトースト発生源は利用者起点（ジョブ完了・起動時の 3 種）で件数が小さく、履歴（50 件）で後から辿れるため、上限は足していない。格納中に多数の通知が積まれる使い方が出てきたら、そのときに上限か要約を決める |
| 対象外 | 表示中に出したトーストは主窓を `SW_HIDE` しても連鎖で隠れない（実測）が、数秒で自然消滅するので手当てしない。表示中に最小化した場合は逆に、システムが owned popup を隠し、復元で再表示する（実測: 最小化で `IsWindowVisible=0`、復元で 1 に戻る）。3 秒タイマーは隠れている間も進むので、復元が遅ければ隠れたまま消え、早ければ残り時間だけ再び見える。どちらも手当てしない |

最小化→復元で主窓に届くメッセージ（Python+ctypes で実測、2026-09-21）:

| 復元経路 | `WM_SHOWWINDOW` | `WM_SYSCOMMAND(SC_RESTORE)` | `WM_SIZE(SIZE_RESTORED)` |
| --- | --- | --- | --- |
| タスクバー／システムメニュー（`SC_RESTORE`） | 届かない | 届く | 届く |
| `ShowWindow(SW_RESTORE)` | 届かない | 届かない | 届く |
| `SetWindowPlacement(SW_SHOWNORMAL)` | 届かない | 届かない | 届く |
| `ShowWindow(SW_SHOW)` | 届かない | 届かない | 届かない（最小化のまま） |

