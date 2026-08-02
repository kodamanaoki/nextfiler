# アクセシビリティ（支援技術への公開）

スクリーンリーダー（ナレーター / NVDA）が NextFiler の中身を読めるようにするための仕組み。
現状は #802 Phase 1（監査と最小対応）の範囲で、**ファイル一覧・フォルダーツリーの行公開**と
**各コントロールの名前付け**を行っている。

## なぜ独自の対応が要るのか

NextFiler の主要なコントロールは Win32 の標準コントロールではなく、自前描画の独自ウィンドウ
クラスである。標準コントロールなら OS が中身（項目・状態）を支援技術へ公開してくれるが、
独自クラスにはそれが無い。

| 表示 | 実体 | クラス |
| --- | --- | --- |
| ファイル一覧 / フォルダーツリー | 自前描画・行は子ウィンドウを持たない | `NextFilerItemListView` |
| コマンドバー / ドライブバー / タブバー / パンくず | 自前描画・項目は子ウィンドウを持たない | `NextfilerCommandBar` ほか |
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

### 変化の通知（WinEvent）

公開内容が正しくても、変化したことを通知しなければ読み上げは起きない。`notify_changes` が
**毎メッセージ後に現在値を導出して前回と比べる**方式でイベントを送る
（`ILVN_COMMAND_TARGET_CHANGED` と同型）。

| 変化 | 送るイベント |
| --- | --- |
| 並び（差し替え・並べ替え・フィルタ・ツリー構造） | `EVENT_OBJECT_REORDER` |
| 選択集合 | `EVENT_OBJECT_SELECTIONWITHIN` |
| フォーカス行、またはビューがフォーカスを得た | `EVENT_OBJECT_FOCUS` ＋ `EVENT_OBJECT_SELECTION` |

**変化させた側に通知を覚えさせない**のが要点。経路が増えるたびに送出漏れが生まれるのを構造的に
防ぐ。ビューの外から状態を変える経路（`set_model` 等）も再描画のため `invalidate()` を通るので、
続く `WM_PAINT` でこのフックに乗る。

並びの変化は**件数ではなく `SelectionManager::structure_epoch`** で見る。件数を比べるだけだと、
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

名前は i18n カタログの `acc-name-*` に置く。画面には出ないが翻訳対象。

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

Phase 1 で公開しているのは上表のとおり。以下は**未対応**（後続 Issue）。

- コマンドバーのボタン・タブバーのタブ・パンくずのセグメント・ドライブバーの項目は、帯そのものに
  名前が付くだけで**個々の項目は要素として存在しない**。→ #1222
- Tab キーによるフォーカス巡回は「ツリー ↔ 各ペイン」のみ（メインループに `IsDialogMessageW` が
  無いため `WS_TABSTOP` は効かない）。バー類はキーボードで到達できない。→ #827
- UIA ネイティブプロバイダ化（Selection / Table / ExpandCollapse などのパターン対応）。→ #1223
