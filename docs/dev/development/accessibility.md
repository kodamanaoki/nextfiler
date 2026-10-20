# アクセシビリティ（支援技術への公開）

スクリーンリーダー（ナレーター / NVDA）が NextFiler の中身を読めるようにするための仕組み。
**ファイル一覧・フォルダーツリーの行**（#802 / #1223）と**自前描画バーの項目**（#1222）、
**自前ポップアップメニューの項目**（#853）を要素として公開し、各コントロールに名前を付けている。

公開の経路は 2 つあり、`WM_GETOBJECT` の object id で分かれる。

| object id | 実装 | 対象 |
| --- | --- | --- |
| `OBJID_CLIENT` | MSAA（`IAccessible`） | 一覧・ツリーの行、バー 4 本の項目、詳細ペインのタブとタグ（#2612）、自前ポップアップメニューの項目（#853） |
| `UiaRootObjectId` | UI Automation ネイティブプロバイダー | 一覧・ツリー（行・列セル・列ヘッダー） |

両者は**併存**する。バー 4 本・詳細ペイン・ポップアップメニューは MSAA だけを持ち、UIA クライアントからは OS の MSAA-UIA ブリッジ
越しに見える。

## なぜ独自の対応が要るのか

NextFiler の主要なコントロールは Win32 の標準コントロールではなく、自前描画の独自ウィンドウ
クラスである。標準コントロールなら OS が中身（項目・状態）を支援技術へ公開してくれるが、
独自クラスにはそれが無い。

| 表示 | 実体 | クラス |
| --- | --- | --- |
| ファイル一覧 / フォルダーツリー | 自前描画・行は子ウィンドウを持たない | `NextFilerItemListView` |
| コマンドバー | 自前描画・ボタンは子ウィンドウを持たない | `NextFilerCommandBar` |
| タブバー | 同上 | `NextFilerTabBar` |
| パンくず | 同上 | `NextFilerBreadcrumbBar` |
| ドライブバー | 同上（ドロップダウンは自前ポップアップ） | `NextFilerDriveBar` |
| フォルダーバー（#1431） | 同上 | `NextFilerFolderBar` |
| 詳細ペイン（プレビューホストの［詳細］タブ） | 同上（タブ帯・タグのチップを自前描画） | `NextFilerPreviewHost` |
| ポップアップメニュー（#853） | 自前描画・項目は子ウィンドウを持たない。`WS_EX_NOACTIVATE` | `NextFilerPopupMenu` |
| ホームビュー（#681） | 自前描画のカード。`WM_GETOBJECT` を持たず、カードは公開していない（ウィンドウ名だけ `set_accessible_name`） | `NextFilerHomeView` |
| アドレスバー | 標準 `COMBOBOX` | — |
| ステータスバー | 標準 `msctls_statusbar32` | — |
| ダイアログ | 標準 `BUTTON` / `EDIT` / `STATIC` / `SysListView32` | — |

標準コントロールを使っている箇所（アドレスバー・ステータスバー・ダイアログ）は OS の既定実装で
中身が公開される。**ダイアログのラベル対応付けも対応不要**で、`ControlBuilder` が
「STATIC ラベル → 入力欄」の順に生成しているため、MSAA 既定の「直前の兄弟 STATIC を名前にする」
規則がそのまま成立している。この順序は入力欄の名前を決めているので、崩さないこと。

## MSAA と UIA の使い分け

MSAA の `IAccessible` は、子を **整数 ID（child id）** だけで表せる。オブジェクトを 1 つも増やさずに
行を公開できるので、数万件を全件 materialize せずに描く仮想ビューと噛み合う。#802 で先にこちらを
実装したのはそのためで、バー 5 本（#1222 の 4 本と、フォルダーバー #1431）と詳細ペイン（#2612）は今もこれだけを持つ。

ただし MSAA-UIA ブリッジが運べるのは名前・ロール・状態までで、**選択集合・展開折りたたみ・列と
いった「パターン」で表される情報は落ちる**。ナレーター / NVDA は UIA クライアントなので、一覧・
ツリーについては #1223 でネイティブプロバイダーを足した。要素 1 つにつきプロバイダーオブジェクトが
要るという UIA の前提は、**要求された要素だけをその場で作る**ことで仮想ビューと両立させている
（下記「UIA ネイティブプロバイダー」）。

## 実装

### 行の公開（`item_list_view/accessible.rs`）

`WM_GETOBJECT`（`OBJID_CLIENT`）に応答して `IAccessible` を返す。

- **child id の規約**: `CHILDID_SELF`（0）がビュー自身。子は **行番号 + 1**。グループ表示（#880）
  していなければ行番号＝表示順インデックスなので、値は「表示順インデックス + 1」と同じ。
  変換は `target_of` / `child_id_of` が単一の定義元。
- **ロール**: コンテナは List / Outline、行は ListItem / OutlineItem（`ViewMode` で決まる）、
  グループ見出しは `Grouping`。
- **名前**: `ItemRoles.name`（ファイル名）。グループ見出しは画面に描いているのと同じ
  「ラベル (件数)」で、描画と同じ `group_header_text` を通す。
- **説明**: 種類・サイズ・更新日時を連結。区切り文字は i18n（`acc-detail-separator`）。
- **状態**: 選択 / フォーカス / チェック / 展開・折りたたみ / 画面外 / 非表示。
  グループ見出しは `FOCUSABLE` と `EXPANDED` / `COLLAPSED` を持ち、**`SELECTABLE` は持たない**
  （選択集合に入らないので、立てると支援技術が「選べる」と誤解する）。
- **操作**: `accSelect`（フォーカス・選択の変更。一覧ではチェックも連動、#2231）、`accDoDefaultAction`（Enter 相当の「開く」／
  グループ見出しは折りたたみ状態の反転）。

**グループ見出しは行の兄弟**（#1292）。MSAA の単純要素（child id で表す子）は自分の子を持てないので、
見出しを「配下の行を含むコンテナ」にはできない。見出しは行と同じ並びに交ざる。UIA 側も同じ形にして
ある（同じビューの同じ見出しが支援技術ごとに別の構造で見えないようにする）。

公開する COM オブジェクトは **HWND だけ**を持ち、呼ばれるたびに `GWLP_USERDATA` から
`ViewState` を読み直す。`WM_DESTROY` が `ViewState` を解放して `GWLP_USERDATA` を 0 にするため、
ビュー破棄後に生き残ったオブジェクトへの呼び出しは `E_FAIL` を返せばよく、**ビューの寿命を
COM 参照カウントに縛られない**。

### UIA ネイティブプロバイダー（`item_list_view/uia.rs` ＋ `uia/`）

`WM_GETOBJECT`（`UiaRootObjectId`）に応答して `IRawElementProviderSimple` /
`IRawElementProviderFragment` / `IRawElementProviderFragmentRoot` を返す。公開する木は詳細表示
（List）だけが表形式になる。

```text
Root (List / Tree)
├─ Header            ← 詳細表示のみ
│  └─ HeaderItem × 列数
├─ GroupHeader       ← グループ表示中（#880）だけ。行の並びに挟まる
└─ Row × 件数
   └─ Cell × 列数     ← 詳細表示のみ
```

| 要素 | コントロール型 | パターン |
| --- | --- | --- |
| Root | `List`（ツリーは `Tree`） | Selection / Scroll ＋ Grid・Table（詳細表示のみ） |
| Header / HeaderItem | `Header` / `HeaderItem` | なし |
| GroupHeader | `Group` | ExpandCollapse / Invoke / ScrollItem |
| Row | `ListItem`（ツリーは `TreeItem`） | SelectionItem / Invoke / ScrollItem ＋ ExpandCollapse（ツリー）・Toggle（一覧。`..` を除く） |
| Cell | `Text` | GridItem / TableItem / Value（読み取り専用） |

- **要素は要求されたぶんだけ作る**。各プロバイダーが持つのは HWND と要素識別子（行番号・列番号）
  だけで、値は呼ばれるたびに `ViewState` を読み直す。木を保持しないので、30,000 件のフォルダーでも
  先頭の要素と末尾の要素で 1 要素あたりの費用が変わらない（実測 0.19 ms/要素、末尾行への直接
  アクセス 2.9 ms）。
- **世代で古い要素を無効化する**。要素は表示順インデックスと列番号で自分を指すが、その添字が何を
  指すかは**行の並び**と**列構成**で変わる。生成時の値を焼き込み、呼び出しのたびに突き合わせて
  食い違えば `UIA_E_ELEMENTNOTAVAILABLE` にする。素通しすると、クライアントが握ったままの要素を
  操作して**別のファイルを開く**／**別の列の値を読む**。

  | 軸 | 由来 | 動く条件 | 依存する要素 |
  | --- | --- | --- | --- |
  | 行の並び | `SelectionManager::structure_epoch` | 並べ替え・フィルター・差し替え・グループ基準の切替・畳み替え | Row / GroupHeader / Cell |
  | 列構成 | `column_signature`（`metrics.columns` から導出） | 可視カラムの切替（#836）・「場所」列（#653）の増減・表示モード切替 | Header / HeaderItem / Cell |

  依存しない軸は見ない（列を 1 つ隠しただけで全行が作り直しになるのを避ける）。どの要素がどの軸を
  見るかは `Element::depends_on` が単一の定義元で、ランタイム ID の作りと突き合わせてテストする。

  列構成の版数を「変えた側に進めさせる」形にはしない。列を差し替える経路は 7 箇所あり、覚えさせる
  方式では増えるたびに漏れる。並びの版数と同じく**現在の状態から導出する**。

  安定 ID による再解決は採らない——`ItemModel::visible_index_of` は線形走査で、数万件では 1 要素
  あたり O(n)（走査全体で O(n²)）になるうえ、ツリーモデルは `ItemModel::stable_id` を上書きして
  いない。
- **ランタイム ID** は `[UiaAppendRuntimeId, 種別, 世代…, 添字…]`。先頭の予約値を落とすと別
  ウィンドウの同じ行と衝突する。世代はその要素が依存する軸のぶんだけ混ぜて、指す先が変われば別の
  要素として扱われるようにする。ルートは自前の ID を持たず、ホストプロバイダー
  （`UiaHostProviderFromHwnd`）の HWND ベース ID を使う。
- **列ヘッダーも要素として公開する**。`ITableProvider::GetColumnHeaders` /
  `ITableItemProvider::GetColumnHeaderItems` はヘッダー**要素そのもの**を返す契約で、ここを空に
  すると Table パターンを名乗っても支援技術は列に名前を付けられず、「12 KB」がどの列の値か
  分からないまま読み上げられる。
- **グループ見出しは配下の行を含まない**（#1292）。UIA の一般的なグループ表現は
  `List → Group → ListItem` の入れ子だが、このビューの見出しは幾何・入力の両方で「行の一種」
  でしかなく（#880: 折りたたみは可視 index から項目を落とす射影で、見出しは `Layouter` だけが
  知る追加行）、入れ子にすると Row の親が「先頭の `..` は Root・それ以外は見出し」と動的に変わる。
  MSAA 側は単純要素が子を持てないので**そもそも入れ子にできない**——両者で木の形を変えると、
  同じ見出しが支援技術ごとに別の構造で見えることになる。
- **行の補足情報（種類・サイズ・更新日時）は、セルの無いモードでだけ** `FullDescription` に載せる。
  詳細表示では同じ値がセルとしても並ぶので、載せると二重に読み上げられる。
- **操作は利用者の操作と同じ経路へ流す**。展開はキー操作と同じ `input::on_tree_toggle`（子が未
  ロードなら遅延ロードが要るため、可視状態だけを変える `expand_node` では中身が空のまま開く）、
  実行は Enter と同じ `ILVN_ITEM_ACTIVATED`、チェックは `ItemListController::on_toggle_check`、
  選択（MSAA の `accSelect` も同じ）はクリックと同じ規約でチェックを連動させる
  `ItemListController::on_accessible_select`（#2231。対応表は listview.md「支援技術からの選択」）。
  支援技術専用の実行経路は持たない。とくにチェックは、`SelectionManager` を直接触ると
  `..`（親フォルダー）の保護規約（`controller::is_protected`）を迂回して、支援技術からだけ
  親フォルダーを操作対象にできてしまう。
- **公開した契約と操作を食い違わせない**。ツリーはルートの `CanSelectMultiple` が偽なので、他の
  ノードが選ばれている状態の `AddToSelection` は `UIA_E_INVALIDOPERATION` で断る（結果が単独選択に
  一致する場合だけ受理する）。素通しすると、単一選択と言いながら `GetSelection` が 2 件返す。
- **スレッド**: UIA は既定でワーカースレッドからプロバイダーを呼ぶ。`ViewState` は UI スレッド単一・
  非再入なので、`ProviderOptions_UseComThreading` を立てて COM のアパートメント（UI スレッドの
  STA）へ寄せてもらう。これを落とすとデータ競合になる。
- **「該当なし」は失敗 HRESULT で返す**。UIA の規約では「そのパターンは持たない」「その方向に要素は
  無い」は本来 S_OK ＋ 出力 NULL だが、windows-rs 0.62.2 の `#[implement]` は戻り値が `Result<I>` で
  NULL を表現できず、`Err` のとき**出力へ何も書かずに**その HRESULT を返す。ここでコード 0 の
  `Error::empty()` を返すと「S_OK なのに出力が未初期化」になり、[out] は呼び出し元が初期化しない
  前提の COM 規約に反する（呼び出し元がごみポインタを COM インターフェースとして使い得る）。
  代わりに `E_NOTIMPL` を返す——失敗時に [out] を読むことは規約で禁じられているので安全側に倒れ、
  UIAutomationCore から見た結果は S_OK ＋ NULL と同じになる（実測で確認）。

### バーの項目の公開（`accessibility/bar.rs` ＋ 各バーの `accessible.rs`）

コマンドバー・タブバー・パンくず・ドライブバー・フォルダーバー、詳細ペイン、自前ポップアップメニューも、行と同じく
`WM_GETOBJECT` に応答して項目を child id で公開する。技術はどれも同じなので、COM の作法・child id の規約・WinEvent の送出は
`accessibility/bar.rs` が持ち、各バーの `accessible.rs` は「今どんな項目が、どんな状態で
並んでいるか」を `BarSnapshot` として数え上げるだけにしてある。

| バー | コンテナ | 項目 | 既定アクション |
| --- | --- | --- | --- |
| コマンドバー | `TOOLBAR` | `PUSHBUTTON`（「…」は `BUTTONDROPDOWN`） | 押す |
| タブバー | `PAGETABLIST` | `PAGETAB` | 切り替える |
| パンくず | `TOOLBAR` | セグメントは `PUSHBUTTON`、シェブロンは `BUTTONMENU`（`HASPOPUP`, #825） | 移動する / 展開する |
| ドライブバー | `COMBOBOX`（`HASPOPUP`） | `LISTITEM` | 移動する |
| フォルダーバー（#1431） | `TOOLBAR` | 登録フォルダーは `PUSHBUTTON`、末尾の「»」は `BUTTONMENU`（`HASPOPUP`） | 移動する / 展開する |
| 詳細ペイン（#2612） | `PANE` | タブは `PAGETAB`、タグのチップ・「×」・「＋」は `PUSHBUTTON` | 切り替える / 開く / 押す |
| ポップアップメニュー（#853） | `MENUPOPUP` | `MENUITEM`（区切りは `SEPARATOR`、サブメニューを持つ項目は `HASPOPUP`、チェック付きは `CHECKED`） | 押す / 展開する（サブメニューを持つ項目） |

実行は既存の経路（`WM_COMMAND(IDM_*)` / `AppMessage::TabSelected` /
`AppMessage::BreadcrumbSegmentClicked` / `AppMessage::BreadcrumbFlyoutRequested` /
`AppMessage::FolderBarActivated` /
`WM_COMMAND(id, CBN_SELCHANGE)`）へ流すだけで、支援技術専用の実行経路は持たない。

行と違ってバーの項目は多くて 20 個程度なので、`ViewState` を直接読む代わりに**呼び出しごとに
スナップショットを作る**。COM オブジェクトへ状態の借用を渡さずに済むぶん、再入で借用が競合する
余地が消える。

**画面に出ていない項目も並べる**のが要点で、意味は 2 通りある。

- 幅不足で落ちたコマンドバーのボタンは `OFFSCREEN` ＋ `UNAVAILABLE`。「…」のオーバーフロー
  メニューに載るのは `commands::OVERFLOW` の固定リストで、落ちた主ボタンはそこに含まれない
  ＝**どこからも実行できない**ため、アクションも報告しない。
- 入りきらず「»」へ回ったフォルダーバーの登録フォルダーも `OFFSCREEN`（実行は登録の index で送るので開ける。「»」は溢れがあるときだけ有効）。
- 溢れて省略されたパンくずの祖先と、閉じたドロップダウンの中のドライブは `OFFSCREEN` のみ。
  移動は絶対インデックスで送るので**画面に出ていなくても実行できる**。ここを落とすと「画面が
  狭いときだけ祖先へ戻れない」という支援技術側の制約になる。
- **同じ帯でも要素ごとに分かれる**。パンくずのシェブロン（#825）は矩形からフライアウトを開く位置を
  起こすので、畳まれた祖先のシェブロンは `OFFSCREEN` ＋ `UNAVAILABLE` でアクションも報告しない
  （祖先そのものはセグメント項目から移動できる）。可否が帯の幅で動くぶん、`BarSignature.states` に
  可否列を入れて `EVENT_OBJECT_STATECHANGE` を出す必要がある。

child id はどのバーも表示順 + 1 だが、**コマンドバーだけは「配置順」ではなく「宣言順」**
（`commands::PRIMARY` の並び + 「…」）で通す。配置（`layouts`）の添字は帯の幅で動くため、それを
child id にするとウィンドウ幅を変えただけで支援技術のキャッシュが別のボタンを指す。配置との
対応は `layout_index_of` / `item_index_of` が写し、両者は幅が足りているときしか一致しない
（`overflow_index` が `buttons.len()` とずれるのと同じ理由）。

**パンくずは 1 セグメントにつき 2 項目**（セグメント本体とその直後のシェブロン, #825）を、
`2i` / `2i+1` の順で公開する。写像の定義元は `breadcrumb_bar/accessible.rs` の `item_kind_of` 1 つで、
数え上げ（`snapshot`）と実行（`do_default_action`）の両方がここを通る。片方だけ直すと「移動する」の
つもりでフライアウトが開く。

**詳細ペイン（#2612）はプレビューホストと同じ HWND** に自前描画しているので、自前の provider を
返すのは**［詳細］タブの間だけ**にしている。［プレビュー］タブのホストは本文の EDIT・検索バー・
ハンドラーの holder を子ウィンドウに持ち、`OBJID_CLIENT` を自前で返すとそれらが MSAA の木から
消える。子を自前で継ぎ足すと、ワーカースレッド所有の holder への問い合わせが UI スレッドで走り、
ハンドラーが固まったときに UI まで止まる（#1363 の隔離が崩れる）。そのため［プレビュー］の間は
`DefWindowProcW` に任せ、タブの切替時に `EVENT_OBJECT_REORDER` だけを送って木を引き直させる
（［プレビュー］の間はタブ帯の 2 タブは公開されない。詳細へは `toggle-info-pane` で戻れる）。

ペイン自身の名前は**映しているタブに合わせて切り替える**（#2618）。［詳細］は `acc-name-info-pane`
（「詳細ペイン」）、［プレビュー］は `acc-name-preview-pane`（「プレビュー」）。［プレビュー］の間は
タブ帯が公開されないので、どちらを映しているかを伝えるのはこの名前だけになる。生成・`set_tab`・
ロケール切替（#1667）の 3 本は `PreviewHost::apply_accessible_name_to` の 1 点を通り、名前が実際に
変わったときだけ `EVENT_OBJECT_NAMECHANGE`（`OBJID_CLIENT` / `CHILDID_SELF`）を送る。ロケール切替で
固定のキーへ載せ直すと、［詳細］表示中に言語を変えただけで「プレビュー」へ戻る。

- child id は**宣言順**（タブ 2 枚 → タグごとにチップ、外せるタグはその直後に「×」 → 「＋」）。
  チップの配置はペインの幅で折り返しが動くので、配置順にするとコマンドバーと同じずれが起きる。
- 収まらず配置から落ちたチップと「×」は `OFFSCREEN` のみ。開く・外すはタグ ID で投函するので、
  画面に出ていなくても実行できる（パンくずの祖先と同じ分類）。
- `FOCUSABLE` はキーの停止点（チップ本体と「＋」, #2611）だけに立てる。「×」は `Delete` で外す
  ので停止点ではない。チップの選択を矢印キーで動かすと `EVENT_OBJECT_FOCUS` が出る。
- 支援技術の `accSelect(SELFLAG_TAKEFOCUS)` は、指定のチップ／「＋」へ選択位置を移してからホストへ
  フォーカスを渡す（`BarAccess::focus_item`）。停止点でない項目（タブ・「×」・落ちたチップ）は
  `E_INVALIDARG`。項目単位の選択位置を持たない他のバーは `None` で、従来どおりバーへフォーカスを移すだけ。

**自前ポップアップメニュー（#853）** は `components/popup_menu/accessible.rs`。標準の `TrackPopupMenu` なら
OS が公開していた中身を、自前描画に替えたことで自分で公開している。コンテナは `MENUPOPUP`、項目は
`MENUITEM`（区切りは `SEPARATOR`）。サブメニューを持つ項目は `HASPOPUP` ＋「展開する」、チェック付きは
`CHECKED`、実行できない項目にはアクションを付けない。実行は自分のウィンドウへ `WM_POPUP_INVOKE` を投げ、
モーダルループに拾わせる。ポップアップは `WS_EX_NOACTIVATE` で Win32 のフォーカスを取らないので
`bar::has_focus` は常に偽になるが、開いている間の入力を受けているのはこのポップアップなので、
`focus_authority: Some(true)` でコンテナを「フォーカスを持っている」と報告する（偽のままだと選択中の項目が
`FOCUSED` を主張できず、読み上げ位置が伝わらない）。

### 変化の通知

公開内容が正しくても、変化したことを通知しなければ読み上げは起きない。行もバーも
**毎メッセージ後に現在値を導出して前回と比べる**方式でイベントを送る
（`ILVN_COMMAND_TARGET_CHANGED` と同型）。

一覧・ツリーは公開経路が 2 つあるので、**差分は 1 度だけ採って両方へ配る**
（`accessible::pending_events` → `accessible::notify_changes` ＋ `uia::notify_changes`）。
差分（`PendingEvents`）は「何が変わったか」の記述で、送出手段には依らない。

| 変化 | MSAA（WinEvent） | UIA |
| --- | --- | --- |
| 並び（差し替え・並べ替え・フィルター・ツリー構造／バーの項目列） | `EVENT_OBJECT_REORDER` | `StructureChanged(ChildrenInvalidated)` |
| 列構成（可視カラムの切替・「場所」列の増減・表示モード切替） | —（MSAA は列を公開しない） | `StructureChanged(ChildrenInvalidated)` |
| 選択集合（行） | `EVENT_OBJECT_SELECTIONWITHIN` | `Selection_Invalidated` |
| チェック（一覧の行の操作対象, #2237） | 変わった行ごとに `EVENT_OBJECT_STATECHANGE` | 変わった行ごとに `ToggleState` のプロパティ変化 |
| 選択（タブ・ドライブ） | `EVENT_OBJECT_SELECTION` | —（バーは MSAA のみ） |
| 項目の可否（コマンドバーのボタン、パンくずのシェブロン） | `EVENT_OBJECT_STATECHANGE` | 同上 |
| フォーカス行／項目、またはコントロールがフォーカスを得た | `EVENT_OBJECT_FOCUS`（行はさらに `EVENT_OBJECT_SELECTION`） | `AutomationFocusChanged`（行はさらに `SelectionItem_ElementSelected`） |

UIA 側は `UiaClientsAreListening()` が偽なら何も作らずに帰る。行が数万件あるビューでは、毎メッセージ
ごとに COM オブジェクトを作る費用が無視できない。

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

一覧のチェックは選択と別の集合なので、`SELECTIONWITHIN` では伝わらない。**行の状態**
（`STATE_SYSTEM_CHECKED` / `ToggleState`）が変わったので、行を指して送る（#2237）。判定は
変わった行を**常時記録するログ**（`SelectionManager::take_check_changes`、上限は #1695 と同じ
64 件）を使う（`accessible::check_events`）。

ログは「触れた行」ではなく「**実際に反転した行**」だけを返す。行ごとに**最初に触れた時点の値**
を控えておき、取り出し時に現在値と差し引く——毎マウス移動で `clear_checks` → `set_checked` を
やり直すラバーバンドや、`clear_checks` → `extend_checks_over_range` で張り直す Shift 範囲選択の
ように、同じメッセージ内で何度も触れた末に最終的な値が変わっていない行を、誤って通知しない
ための設計（版数による縮退には頼らない。記録漏れが構造的に起きないことを、総当たりの操作列と
突き合わせるテスト `check_changes_are_exact_under_random_ops` で縛っている）。

- 並びも変わったときは送らない（`REORDER` / `ChildrenInvalidated` で木ごと引き直させる）。
- ログに行が載っていれば、`..` のような保護行を除いてその行ごとに送る。UIA の旧値は新値の反転
  （ログに載る行は必ず反転している）。
- 上限を超えた（全チェック・パターンマーク・丸ごとの置き換え）ときだけ、**フォーカス行 1 行**
  （保護行なら送らない）へ縮退する。UIA の旧値は `VT_EMPTY`（不明）。数万件を全チェックしても
  行ごとのイベントを大量に送らずに済む。
- UIA は Toggle パターンを名乗らない行（ツリー・`..`）へは送らない。グループ表示で折りたたまれて
  表示順から消えた行（`accessible::child_id_of` が `None`）も、MSAA 側の絞り込みと揃えて飛ばす。

**変化させた側に通知を覚えさせない**のが要点。経路が増えるたびに送出漏れが生まれるのを構造的に
防ぐ。ビューの外から状態を変える経路（`set_model` 等）も再描画のため `invalidate()` を通るので、
続く `WM_PAINT` でこのフックに乗る。

行の並びの変化は**件数ではなく `SelectionManager::structure_epoch`** で見る。件数を比べるだけだと、
同じ件数のフォルダーへ移動した場合・並べ替えた場合・フィルターで件数が偶然一致した場合を取りこぼし、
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

公開経路が 2 つあるので、**ツールも 2 つある**。片方だけ見ても回帰は捕まらない。

### MSAA（`tools/dump_accessibility_tree.ps1`）

```bash
pwsh -NoProfile -File tools/dump_accessibility_tree.ps1 -Detail
```

```bash
pwsh -NoProfile -File tools/dump_accessibility_tree.ps1 -WatchEvents 10
```

前者は各コントロールの名前・ロール・状態・子要素を、後者は WinEvent の送出を出す。バー 4 本と詳細ペインは
MSAA だけを持つので、そちらの確認はこれで行う。

### UIA（`tools/dump_uia_tree.ps1`）

```bash
pwsh -NoProfile -File tools/dump_uia_tree.ps1 -Detail -MaxChildren 3
```

```bash
pwsh -NoProfile -File tools/dump_uia_tree.ps1 -Measure
```

前者は一覧・ツリーのコントロール型・名前・対応パターンと、Selection / Grid / Table / Scroll
パターンの実際の値を出す。後者は走査の費用を測る（数万件のフォルダーで実行すること）。

**「UI Automation クライアントでは検証できない」は #802 時点の話**。当時 .NET の
`UIAutomationClient`（`AutomationElement`）が**本物の `msctls_statusbar32` や `ComboBox` ですら
`Pane`・子なしに潰した**のは、この環境で MSAA-UIA ブリッジが効かなかったため。ネイティブ
プロバイダーはブリッジを通らないので、この制約は掛からない（2026-08-02 実測）。逆に言うと、
**MSAA だけの要素（バー 4 本・詳細ペイン・ポップアップメニュー）は今も UIA クライアントからは正しく見えない**。

## 現状の範囲と未対応

公開しているのは上表のとおり。

Tab キーによるフォーカス巡回は「アドレスバー → コマンドバー → フォルダーバー（表示中だけ。#1431） → ツリー → ペイン群 → プレビュー」
（#827 / #1532 / #1362）で、`Shift+Tab` は逆回り。表示されていない要素は並びから抜けるだけで、
末尾から先頭へ折り返す。メインループに `IsDialogMessageW` が無いため `WS_TABSTOP` は効かず、
`keyboard/navigation.rs` の `TabCycle` が独自に巡る。**`FOCUSABLE` を立ててよいのはここに載っている要素だけ**で、立てると支援技術は
そこへフォーカスを移せると解釈する。

以下は**未対応**（後続 Issue）。

- **残りのバー 3 本（パンくず・ドライブ・タブ）はキーボードで到達できない**。そのためパンくずと
  ドライブ項目には `FOCUSABLE` を立てていない（コマンドバーのボタンは巡回に載ったので立てている）。
- タブの×ボタンは項目として公開していない（タブ本体のみ）。
- コマンドバーの「…」とドライブバーのドロップダウンは自前ポップアップ（#853）なので、**開いている間**の
  項目は OS ではなく自前の MSAA（上記「バーの項目の公開」）が公開する。閉じている間の中身は、
  ドライブだけ `COMBOBOX` の子として並べている。
- **ホームビュー（`NextFilerHomeView`, #681）のカードは公開していない**。`WM_GETOBJECT` を持たず、
  ウィンドウの名前だけを `set_accessible_name` で付けている。
- **バー 4 本の UIA ネイティブ化**。項目が高々 20 個で遅延生成の動機が無いため #1223 の対象外に
  した。UIA クライアントからは MSAA ブリッジ越しに見えるので、ブリッジが効かない環境では
  読めない（上記「検証」）。
- 列ヘッダーのソート方向は公開していない。UIA の標準プロパティに該当するものが無く、ヘッダーの
  クリックは「押す」ではなく「昇順・降順の切り替え」なので Invoke パターンも名乗っていない。
