# アクセシビリティ（支援技術への公開）

スクリーンリーダー（ナレーター / NVDA）が NextFiler の中身を読めるようにするための仕組み。
**ファイル一覧・フォルダーツリーの行**（#802）と**自前描画バーの項目**（#1222）を要素として
公開し、各コントロールに名前を付けている。

## なぜ独自の対応が要るのか

NextFiler の主要なコントロールは Win32 の標準コントロールではなく、自前描画の独自ウィンドウ
クラスである。標準コントロールなら OS が中身（項目・状態）を支援技術へ公開してくれるが、
独自クラスにはそれが無い。

| 表示 | 実体 | クラス |
| --- | --- | --- |
| ファイル一覧 / フォルダーツリー | 自前描画・行は子ウィンドウを持たない | `NextFilerItemListView` |
| コマンドバー | 自前描画・ボタンは子ウィンドウを持たない | `NextfilerCommandBar` |
| タブバー | 同上 | `NextfilerTabBar` |
| パンくず | 同上 | `NextfilerBreadcrumbBar` |
| ドライブバー | 同上（ドロップダウンは `TrackPopupMenu`） | `NextfilerDriveBar` |
| アドレスバー | 標準 `COMBOBOX` | — |
| ステータスバー | 標準 `msctls_statusbar32` | — |
| ダイアログ | 標準 `BUTTON` / `EDIT` / `STATIC` / `SysListView32` | — |

標準コントロールを使っている箇所（アドレスバー・ステータスバー・ダイアログ）は OS の既定実装で
中身が公開される。**ダイアログのラベル対応付けも対応不要**で、`ControlBuilder` が
「STATIC ラベル → 入力欄」の順に生成しているため、MSAA 既定の「直前の兄弟 STATIC を名前にする」
規則がそのまま成立している。この順序は入力欄の名前を決めているので、崩さないこと。

## MSAA（`IAccessible`）を選んだ理由

UI Automation のネイティブプロバイダは、要素 1 つにつきプロバイダオブジェクト
（`IRawElementProviderFragment`）を必要とする。ファイル一覧は数万件を全件 materialize せずに
描く仮想ビューなので、行ごとに COM オブジェクトを作る前提とは噛み合わない。

対して MSAA の `IAccessible` は、子を **整数 ID（child id）** だけで表せる。オブジェクトを 1 つも
増やさずに行を公開できるため、こちらを採る。ナレーター / NVDA は UIAutomationCore の
MSAA-UIA ブリッジ経由でこの内容を読む。

UIA ネイティブ化（Selection / Table / ExpandCollapse パターンの実装）は #1223 の課題。

## 実装

### 行の公開（`item_list_view/accessible.rs`）

`WM_GETOBJECT`（`OBJID_CLIENT`）に応答して `IAccessible` を返す。

- **child id の規約**: `CHILDID_SELF`（0）がビュー自身。行は **表示順インデックス + 1**。
  変換は `target_of` / `child_id_of` が単一の定義元。
- **ロール**: コンテナは List / Outline、行は ListItem / OutlineItem（`ViewMode` で決まる）。
- **名前**: `ItemRoles.name`（ファイル名）。
- **説明**: 種類・サイズ・更新日時を連結。区切り文字は i18n（`acc-detail-separator`）。
- **状態**: 選択 / フォーカス / チェック / 展開・折りたたみ / 画面外 / 非表示。
- **操作**: `accSelect`（フォーカス・選択の変更）、`accDoDefaultAction`（Enter 相当の「開く」）。

公開する COM オブジェクトは **HWND だけ**を持ち、呼ばれるたびに `GWLP_USERDATA` から
`ViewState` を読み直す。`WM_DESTROY` が `ViewState` を解放して `GWLP_USERDATA` を 0 にするため、
ビュー破棄後に生き残ったオブジェクトへの呼び出しは `E_FAIL` を返せばよく、**ビューの寿命を
COM 参照カウントに縛られない**。

### バーの項目の公開（`accessibility/bar.rs` ＋ 各バーの `accessible.rs`）

コマンドバー・タブバー・パンくず・ドライブバーも、行と同じく `WM_GETOBJECT` に応答して項目を
child id で公開する。技術は 4 つとも同じなので、COM の作法・child id の規約・WinEvent の送出は
`accessibility/bar.rs` が持ち、各バーの `accessible.rs` は「今どんな項目が、どんな状態で
並んでいるか」を `BarSnapshot` として数え上げるだけにしてある。

| バー | コンテナ | 項目 | 既定アクション |
| --- | --- | --- | --- |
| コマンドバー | `TOOLBAR` | `PUSHBUTTON`（「…」は `BUTTONDROPDOWN`） | 押す |
| タブバー | `PAGETABLIST` | `PAGETAB` | 切り替える |
| パンくず | `TOOLBAR` | `PUSHBUTTON` | 移動する |
| ドライブバー | `COMBOBOX`（`HASPOPUP`） | `LISTITEM` | 移動する |

実行は既存の経路（`WM_COMMAND(IDM_*)` / `AppMessage::TabSelected` /
`AppMessage::BreadcrumbSegmentClicked` / `WM_COMMAND(id, CBN_SELCHANGE)`）へ流すだけで、支援技術
専用の実行経路は持たない。

行と違ってバーの項目は多くて 20 個程度なので、`ViewState` を直接読む代わりに**呼び出しごとに
スナップショットを作る**。COM オブジェクトへ状態の借用を渡さずに済むぶん、再入で借用が競合する
余地が消える。

**画面に出ていない項目も並べる**のが要点で、意味は 2 通りある。

- 幅不足で落ちたコマンドバーのボタンは `OFFSCREEN` ＋ `UNAVAILABLE`。「…」のオーバーフロー
  メニューに載るのは `commands::OVERFLOW` の固定リストで、落ちた主ボタンはそこに含まれない
  ＝**どこからも実行できない**ため、アクションも報告しない。
- 溢れて省略されたパンくずの祖先と、閉じたドロップダウンの中のドライブは `OFFSCREEN` のみ。
  移動は絶対インデックスで送るので**画面に出ていなくても実行できる**。ここを落とすと「画面が
  狭いときだけ祖先へ戻れない」という支援技術側の制約になる。

child id はどのバーも表示順 + 1 だが、**コマンドバーだけは「配置順」ではなく「宣言順」**
（`commands::PRIMARY` の並び + 「…」）で通す。配置（`layouts`）の添字は帯の幅で動くため、それを
child id にするとウィンドウ幅を変えただけで支援技術のキャッシュが別のボタンを指す。配置との
対応は `layout_index_of` / `item_index_of` が写し、両者は幅が足りているときしか一致しない
（`overflow_index` が `buttons.len()` とずれるのと同じ理由）。

### 変化の通知（WinEvent）

公開内容が正しくても、変化したことを通知しなければ読み上げは起きない。行もバーも
`notify_changes` が**毎メッセージ後に現在値を導出して前回と比べる**方式でイベントを送る
（`ILVN_COMMAND_TARGET_CHANGED` と同型）。

| 変化 | 送るイベント |
| --- | --- |
| 並び（差し替え・並べ替え・フィルタ・ツリー構造／バーの項目列） | `EVENT_OBJECT_REORDER` |
| 選択集合（行） | `EVENT_OBJECT_SELECTIONWITHIN` |
| 選択（タブ・ドライブ） | `EVENT_OBJECT_SELECTION` |
| 項目の可否（コマンドバー） | `EVENT_OBJECT_STATECHANGE` |
| フォーカス行／項目、またはコントロールがフォーカスを得た | `EVENT_OBJECT_FOCUS`（行はさらに `EVENT_OBJECT_SELECTION`） |

バーの選択は**フォーカスと独立に**送る。タブは別ペインの操作でも切り替わり、ドライブは
ナビゲーションに追随するため、フォーカスと連動させるとその変化が無音になる。

コマンドバーの可否は名前も並びも変えずに入れ替わるので、`REORDER` では捉えられない。可否だけを
別の版数（`BarSignature::states`）で見て `STATECHANGE` を送る。`REORDER` に混ぜると「項目が
並び替わった」という別の意味になってしまう。

`STATECHANGE` は `CHILDID_SELF` ではなく **child id ごと**に送る。`NotifyWinEvent` の `idChild` は
イベントを起こした要素を指すので、コンテナを指して送るとクライアントが読み直すのもコンテナに
なるが、コンテナの `get_accState` に項目の可否は含まれない。既に子の状態をキャッシュした
スクリーンリーダーには古い「押せる／押せない」が残る。どの項目が変わったかまでは持たず、変化時に
全項目へ送る——特定するには版数をビットマスクにして「項目は 64 個まで」という前提を作ることに
なり、バーの項目数（高々 20 個程度）に対して割に合わない。

**変化させた側に通知を覚えさせない**のが要点。経路が増えるたびに送出漏れが生まれるのを構造的に
防ぐ。ビューの外から状態を変える経路（`set_model` 等）も再描画のため `invalidate()` を通るので、
続く `WM_PAINT` でこのフックに乗る。

行の並びの変化は**件数ではなく `SelectionManager::structure_epoch`** で見る。件数を比べるだけだと、
同じ件数のフォルダーへ移動した場合・並べ替えた場合・フィルタで件数が偶然一致した場合を取りこぼし、
支援技術が child id と項目の対応を古いままキャッシュする。この版数は `set_count` / `remap` だけが
進める。並びを変える経路は選択を追従させるために必ずどちらかを通るので、**構造を変える側に通知を
覚えさせずに**取りこぼしを防げる。

フォーカスを**失った**ときは送らない。フォーカス先のコントロールが自分で送るため。

### 名前付け（`presentation/accessibility.rs`）

名前の載せ方は 2 通りあり、**ウィンドウテキストを画面に描くかどうか**で使い分ける。

- `set_accessible_name`: 自前描画のコントロール向け。`SetWindowTextW` を呼ぶだけ。これらの
  ウィンドウプロシージャはウィンドウテキストを描画しないので、見た目は変わらず名前だけが載る。
- `annotate_accessible_name`: 標準コントロール向け。アドレスバーの `COMBOBOX` はウィンドウ
  テキストが可視の内容（現在パス）そのものなので `SetWindowTextW` は使えない。動的アノテーション
  （`IAccPropServices`）で表示に触れず名前プロパティだけを差し替える。

名前は i18n カタログの `acc-name-*` に置く。画面には出ないが翻訳対象。項目の既定アクション名
（`acc-action-*`）も同じ扱い。

## 検証

`tools/dump_accessibility_tree.ps1` が、起動中のアプリの公開内容を実出力で確認する。

```bash
pwsh -NoProfile -File tools/dump_accessibility_tree.ps1 -Detail
```

```bash
pwsh -NoProfile -File tools/dump_accessibility_tree.ps1 -WatchEvents 10
```

前者は各コントロールの名前・ロール・状態・子要素を、後者は WinEvent の送出を出す。

**UI Automation クライアントで検証しないこと**。.NET の `UIAutomationClient`
（`AutomationElement`）はこの環境で MSAA ブリッジを適用せず、**本物の `msctls_statusbar32` や
`ComboBox` ですら `Pane`・子なしに潰れる**。独自コントロールが `Pane` に見えても、それは
クライアント側の制約であって公開内容の不備とは限らない。判定材料にしないこと。

## 現状の範囲と未対応

公開しているのは上表のとおり。以下は**未対応**（後続 Issue）。

- Tab キーによるフォーカス巡回は「ツリー ↔ 各ペイン」のみ（メインループに `IsDialogMessageW` が
  無いため `WS_TABSTOP` は効かない）。バー類はキーボードで到達できないため、パンくずとドライブ
  項目には `FOCUSABLE` を立てていない（立てると支援技術がフォーカスを移せると誤解する）。→ #827
- タブの×ボタンは項目として公開していない（タブ本体のみ）。
- コマンドバーの「…」とドライブバーのドロップダウンは `TrackPopupMenu` なので、**開いている間**の
  項目は OS が公開する。閉じている間の中身は、ドライブだけ `COMBOBOX` の子として並べている。
- UIA ネイティブプロバイダ化（Selection / Table / ExpandCollapse などのパターン対応）。→ #1223
