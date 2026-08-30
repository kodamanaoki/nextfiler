# 自前描画ビューの行を外から叩く

一覧もツリーも Win32 の `SysListView32` / `SysTreeView32` ではなく、オーナードロー統一ビュー
`NextFilerItemListView`（[listview.md](../specs/ui/listview.md) / [treeview.md](../specs/ui/treeview.md)）
です。したがって外部プロセスから行を選ぶ・展開するときに `LVM_*` / `TVM_*` は使えず、
**クライアント座標を自分で計算して `WM_LBUTTONDOWN` を Post する**か、**Win32 のフォーカスを
移してキーを Post する**しかありません。

このページは、その座標を推測せずに出す手順（#1573 で確立）をまとめます。スクリプトは
[`tools/probe_tree_rows.ps1`](../../../tools/probe_tree_rows.ps1)。

```powershell
pwsh -NoProfile -File tools/probe_tree_rows.ps1
pwsh -NoProfile -File tools/probe_tree_rows.ps1 -Expand keys -GroundTruthCsidl 10
pwsh -NoProfile -File tools/probe_tree_rows.ps1 -AttachPid 1234 -TreeRow 0 -Expand click
```

主なパラメーター:

| | 既定 | 意味 |
| --- | --- | --- |
| `-Exe` | `target/debug/nextfiler.exe` | 起動する実行ファイル |
| `-AttachPid` | （なし） | 起動中のインスタンスへ接続する（起動も終了もしない） |
| `-TreeRow` | `-1` | 対象のツリー表示行（0 始まり）。負値は末尾から |
| `-TreeLevel` | `0` | 対象行の階層。`-Expand click` では**対象行に合わせる**（後述） |
| `-Expand` | `none` | `keys`（フォーカス＋キー）／`click`（座標クリック） |
| `-GroundTruthCsidl` | （なし） | OS 側の件数を展開の**前後で挟んで**突き合わせる（10 = ごみ箱） |
| `-Capture` | （なし） | `PrintWindow` の PNG 書き出し先 |

`-AttachPid` で使うインスタンスは**別に起こしてから**渡します。`-KeepOpen` で起動しっぱなしに
すると、アプリが呼び出し元の標準出力を継承したままになり、**シェルはアプリが終わるまで戻り
ません**（`Start-Process -RedirectStandardOutput <file>` で起こせばこれを避けられます）。

## 1. 3 つの座標系を混ぜない

ここでいつも間違えます。**`PrintWindow` の画像はクライアント領域ではなく window rect を
写す**ので、画像座標の原点は**メイン窓の `GetWindowRect` 左上（スクリーン座標）**です。

| 座標系 | 原点 |
| --- | --- |
| 画像（`PrintWindow` の出力） | メイン窓の **window rect** 左上 |
| メイン窓のクライアント座標 | メイン窓の **client rect** 左上（＝枠とタイトルバーのぶん内側） |
| 子窓（ツリー・一覧）のクライアント座標 | その子窓の client rect 左上 |

つまり「ツリーの原点はメイン窓クライアントの `(0, 102)`」といった値を画像座標から引いても
合いません。実測（144dpi・非最大化）では非クライアント枠が `(11, 75)` あり、そのぶん縦に
ズレます。**正しい変換は 1 本道です。**

```
画像(ix, iy) → スクリーン(ix + mainWindowRect.L, iy + mainWindowRect.T)
             → ScreenToClient(対象の子窓)
```

逆向き（クライアント → 画像）は `ClientToScreen` してから `mainWindowRect` の左上を引きます。
子窓の `GetWindowRect` は**スクリーン座標**で返るので、実測なしにこの変換が組めます
（スクリプトは各子窓の screen rect と image rect を並べて出します）。

## 2. 行の座標はソースの定数から起こす

キャプチャを判読して行位置を読むと「見えているから合っている」型の誤読が入ります。
論理値は [`item_list_view.rs`](../../../src/presentation/itemviews/item_list_view.rs) の定数
（96 DPI 基準）で、`GetDpiForWindow` の値で `v * dpi / 96` にスケールされます。

| | 96 DPI | 144 DPI |
| --- | --- | --- |
| `ROW_HEIGHT` | 20 | 30 |
| `INDENT_PER_LEVEL`（ツリー 1 階層） | 16 | 24 |
| `CHECKBOX_SIZE`（展開トグル glyph の一辺） | 13 | 19 |
| `HEADER_HEIGHT` | 24 | 36（**ツリーは 0**） |
| `CELL_PADDING` | 4 | **4**（後述） |

行 `n` の矩形は
[`Layouter::row_rect`](../../../src/presentation/itemviews/layouter.rs) より

```
y = header_height + n * row_height - scroll_offset
```

この式そのものは、`row_rect` が表示順 → 行番号を解いてから呼ぶ内部の `rect_of_row` にあります。
`rect_of_row` は private なので、ソースを引くときの入口は `row_rect` です。

展開トグル glyph はチェックボックスと同じ矩形
（[`renderer::checkbox_rect`](../../../src/presentation/itemviews/item_list_view/renderer.rs)）で、
ツリーの名前列は `col_x = 0` なので

```
left = CELL_PADDING + indent
top  = y + (row_height - glyph) / 2
```

**`CELL_PADDING` はここでは DPI スケールされません。** 同じ定数がグリッドの
`grid_label_rect` では `scale(CELL_PADDING)` として使われているので、「全部スケールされている」
と仮定すると 144dpi で 2px ずれます。144dpi・level 0 のトグルは `x = 4..23` です。

**インデントは `level * indent_per_level` そのものではなく、頭打ちになります（#1907）。**
名前セルの右端は名前列の幅で止まる（ツリーは横スクロールを持たず `sync_tree_column_width` が
`col_width = client_width` を入れる）ので、頭打ちが無いと深い階層で名前テキストの残り幅が 0 以下に
なり、`draw_name_text` が `right <= left` で描画そのものを打ち切ります。

```
indent     = min(level * indent_per_level, max_indent)
max_indent = col_width - CELL_PADDING - fixed - min_text
fixed      = CELL_PADDING + glyph + CELL_PADDING + icon + CELL_PADDING   # 96dpi:41 / 144dpi:55
min_text   = NAME_MIN_TEXT_WIDTH(40) * dpi / 96
```

`min_text` の定数は [`renderer.rs`](../../../src/presentation/itemviews/item_list_view/renderer.rs) の
`NAME_MIN_TEXT_WIDTH` です（値は `COL_MIN_WIDTH` を借りた 40 ですが、`COL_MIN_WIDTH` の側は
**列ドラッグの下限幅**で用途が別。頭打ちを追うなら前者を引きます）。

この 2 つから、**名前列そのものの下限幅**が導かれます（`renderer::name_col_min_width` /
`item_list_view::col_min_width`・#1911）——`CELL_PADDING + fixed + min_text` は `max_indent` が
0 になる境界そのもので、96dpi なら 85px・144dpi なら 119px です。詳細表示ではここが列ドラッグ・
保存値の復元・オートフィットの下限になります。**ツリーは `col_width = client_width` なので
この下限を掛けられません**。そこは `name_text_right` が `right = max(right, left)` で反転だけを
防ぎます——潰れた側は幅 0 の矩形になり、名前は 1px も描かれず、インラインリネームの `EDIT` は
`2 * EDIT_PAD_X`（96dpi で 4px）まで縮みます。**「出ない」ではなく「読めない大きさで出る」**
（負の幅を `CreateWindowExW` へ渡さないことだけが保証です）。

144dpi・ツリー幅 318px なら `max_indent = 318 - 4 - 55 - 60 = 199`、つまり **level 9 から頭打ち**
（level 8 の 192 までは素の値）。修正前は level 10 が「…」だけ・level 11 以降は名前が 1px も
描かれず、level 13 では**展開トグル自体が画面の外**でした（同条件で実測）。

`tools/probe_tree_rows.ps1` はこの式を写しており、頭打ちに掛かると `note:` を出します。
**深い階層の行を叩くときに `level * indent_per_level` を手で計算すると glyph の右を押します。**

当たり判定（[`input::click_in_expander`](../../../src/presentation/itemviews/item_list_view/input.rs)）は
描画と同じ矩形を共有するので、この式で出した点をクリックすれば必ず当たります。

**`level` は外から観測できないので、呼び出す側が知っている必要があります**（`-TreeLevel`）。
起動直後のツリーにも、ピン留め・ドライブ・クラウド・WSL の配下が展開済みの `level 1` として
並んでいます。144dpi なら `level 0` の glyph は `x = 4..23`、`level 1` は `x = 28..47` で重なりが
無いため、階層を 1 つ間違えるとトグルの外＝**行本体**を押します。

**そしてこの外し方は、行数だけ見ると成功に見えます。** 行本体のクリックは `on_row_click` で
選択＋ナビゲーションになり、そのナビゲーションに**ツリーが追随して別のノードを展開する**ため
行数が増えるからです。ピン留めの「ドキュメント」行（`level 1`）で実測した対照:

| `-TreeLevel` | 増分 | アドレスバー | 実際に起きたこと |
| --- | --- | --- | --- |
| `0`（誤り） | +17 | `C:\` → `C:\Users\user\Documents` | 行を選択 → 遷移 → 追随で `C:\` の配下が展開された |
| `1`（正しい） | **+29** | `C:\` のまま | トグルが効いた（29 = ドキュメントの可視サブフォルダー数） |

判定に使うのは増分ではなく**アドレスバーが変わっていないこと**です。トグルのクリックは選択を
動かさない（`on_tree_toggle` の `select = false`）ので、変わっていたら glyph を外しています。
スクリプトはこれを検出して警告します。

逆に、**増分 0 を「クリックが外れた」と読んではいけません**。子を持たないフォルダーでも
▶ は出る（`expandable` は中身を見ずに決まる）ので、トグルが正しく効いても増分は 0 です
（デスクトップで実測）。対象行は**子を持つことが分かっているもの**を選びます。

## 3. 行数は `GetScrollInfo` で読む

ビューは `update_scrollbar` で縦スクロールバーへ `nMax = content_height()` を入れており、
行ベース（Detail / Tree）では `content_height() = 総行数 × 行高` です。`GetScrollInfo` は
ポインタを運ばないので**クロスプロセスで読めます**。

```
可視行数 = GetScrollInfo(hwnd, SB_VERT).nMax / row_height
scroll_offset = 同 .nPos
```

これが**展開結果の機械可読な観測点**になります。ツリーのノードを展開したときに増えた行数が
そのまま子の件数なので、キャプチャを数えずに済みます。展開ジョブは Concurrent レーンの
ワーカーで走るため、固定 sleep ではなく「増えて、かつ変化が止まる」までポーリングします。

**`nPage` をビューポート高として使ってはいけません。** `SetScrollInfo` は `nPage` を範囲サイズ+1
へ丸めるので、内容が窓より短いときは実寸より小さい値が返ります（実測: クライアント高 528px に
対し `nPage = 451`）。高さが要るときは `GetClientRect` から採ります（ツリーはヘッダーが無いので
クライアント高がそのまま行領域の高さです）。

## 4. 対象行を可視範囲へ入れてからクリックする

`row_rect` は**画面外の `y` を返し得る契約**です（スクロール量を引いた値なので負にも下方にも
なる）。総行数の範囲内であることを確かめただけでクリックを送ると、**窓の外を押して no-op に
なります**。no-op はアドレスバーも行数も動かさないため、どの判定にも引っかからず「任意の行を
展開できた」ような出力だけが残ります。

スクロールは `WM_VSCROLL` の `SB_LINEUP` / `SB_LINEDOWN` で行います。`handle_vscroll` が 1 通ごとに
ちょうど行高ぶん動かすので、必要段数は計算できます。

```
目標 nPos = min(row * row_height, max(nMax - クライアント高, 0))
段数     = |目標 nPos - 現在の nPos| / row_height
```

必要段数をまとめて Post したあと `GetScrollInfo` で読み直し、`0 <= row_y` かつ
`row_y + row_height <= クライアント高` を満たすまで繰り返します。スクリプトはこれを
`Set-RowVisible` で行い、入らなければ**クリックを送らずに落とします**（黙って外すより落とす）。

実測（ごみ箱を展開して 485 行にした状態で行 400 を狙う）: `nPos` が `12000`（= 400 × 30）まで
動いて行 400 が可視域の先頭に来ます。同じ行に対して

| `-TreeLevel` | 増分 | アドレスバー | |
| --- | --- | --- | --- |
| `0`（誤り） | +15 | `C:\` → `…\$Recycle.Bin\…\$RNXM63N` | 行本体を押した（WARNING） |
| `1`（正しい） | +1 | `C:\` のまま | トグルが効いた |

`scroll_offset` は行の `y` に効くので、対象行を計算する前に必ず読み直します。

## 5. キー経路と座標経路の使い分け

| | できること | 観測点 |
| --- | --- | --- |
| キー（`AttachThreadInput` → `SetFocus` → `WM_KEYDOWN` を Post） | 選択が動くので**ペインがナビゲートする** | 行数＋アドレスバー（ctrl id 1）・ステータスバー（ctrl id 3） |
| 座標クリック（トグル glyph へ `WM_LBUTTONDOWN`/`UP`） | 展開だけ。**選択は動かずナビゲートしない** | 行数＋「アドレスバーが変わっていないこと」 |

トグル glyph のクリックが選択を変えないのは仕様です
（`on_tree_toggle(..., select = false)` が選択を元のノードへ戻す）。**アドレスバーが変わらない
ことを「クリックが届いていない」と読み違えない**こと。逆にアドレスバーが変わっていたら、
行数が増えていてもトグルは押せていません。

`SetFocus` の結果は `GetFocus()` の戻り値で必ず確かめます。フォーカスが移っていなければキーは
1 つも届きません。

**ツリーへ `ESC` を送ってはいけません。** 外から Post した `WM_KEYDOWN` でも、フォーカスが
ビューに載っていればアプリのキーボード層まで届きます。ツリーの `ESC` は
[`TreeViewKeyHandler`](../../../src/presentation/keyboard/handlers/tree_view.rs) が特殊段へ転送する
ため、`#32770` のタイトル `確認`（終了確認）が出ます（実測）。ここへ `ENTER` が続くとアプリが
終了します。インライン編集の取り消しは編集用の `Edit` へ直接送ってください。

キー経路は `End` で末尾ノードへ一発で行けます。ツリーのトップレベルは
[`MainWindowInitializer::build_tree_roots`](../../../src/presentation/windows/main_window_initializer.rs)
（private）が組み立てており、**最後のルートがごみ箱**です
（その手前がネットワーク）。

## 6. 期待値は OS 側から採り、動いていないことまで確かめる

アプリの表示だけを見ても「全部落としている」型の不具合は検出できません。ごみ箱なら
`Shell.Application` の `NameSpace(10)` が独立した観測点になります。ツリーに出るのは
`file_type.is_dir()` の項目だけ（削除されたフォルダーのみ。削除されたファイルは
`FileType::ShellNamespace`）なので、突き合わせる相手は `IsFolder` の件数です。

**別々のタイミングで採った数字を比べてはいけません。** ごみ箱の中身は分単位で変わります
（#1573 の検証中、40 分ほどの間にフォルダーが 440 → 443 → 446 → 470 と動きました）。

しかも**アプリが列挙した瞬間と OS を数えた瞬間は必ずずれます**。非同期展開の完了を待ってから
数えるので、その間に対象が増えれば正しい実装でも不一致になり、**減れば不具合を偶然隠します**。
片側だけで採った数字は、一致しても不一致でも根拠になりません。

そこで ground truth は**入力を送る直前と展開完了の直後で挟み**、両端が一致したときだけ判定します。
動いていたらスクリプトは `match=INDETERMINATE` を出します——判定できるふりをせず、対象が静止
している状態で採り直すのが正しい対応です。

## 7. 検証の型（#1573 の実績）

`SFGAO_*` と `FILE_ATTRIBUTE_*` のビット衝突でごみ箱が 0 項目になる不具合（#1564）について、
一覧側は修正時に実証済みでしたが、ツリー側は未確認のまま残っていました。上の手順で確かめた
結果が次です（144dpi・非最大化）。

| ビルド | 経路 | 展開前 | 展開後 | 増分 | OS 側（同時刻） |
| --- | --- | --- | --- | --- | --- |
| 修正版 | キー | 15 行 | 458 行 | **+443** | 443 |
| 修正版 | 座標クリック | 15 行 | 458 行 | **+443** | 443 |
| 対照 | キー | 15 行 | 15 行 | **0** | 446 |
| 対照 | 座標クリック | 15 行 | 15 行 | **0** | 446 |

**対照ビルドは「広いマスク＋SFGAO 生載せ」の組ごと戻します。** `sfgao_to_file_attributes` を
恒等に戻すだけの対照は緑になってしまいます——`SFGAO_QUERY_MASK` が絞られたままだと
`SFGAO_CANMOVE`(0x2) がそもそも返らないためです。**対照が症状を再現しなかったら、まず対照の
作り方を疑う**こと。「直っている」証拠ではありません。

修正版のキー経路では、展開後に `→` をもう一度送って先頭の子へ移ると、アドレスバーが
`C:\$Recycle.Bin\S-1-5-21-…\$RZ1LO1X` を返します。件数とは独立した 2 本目の観測点です。
