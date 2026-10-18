# 列・ロールシステム — 拡張ガイド（#887）

アイテム一覧（`ItemListView`）の**列**・**表示ロール**・**行の描画属性**（色・オーバーレイ）を、
固定スキーマではなくデータ駆動の拡張点として持つための基盤。列を 1 種足す／拡張子別に色を付ける／
状態バッジを重ねる、といった追加が「レジストリへ 1 行」「デコレータを 1 つ差し込む」で完結する。

対象となる下流機能: タグ（#641 / #1317）／拡張子別色分け（#865）／状態オーバーレイ（#479）／
フォルダー比較マーク（#861）／可視カラム（#836）／クラウド同期状態の「状態」列（#1105）／
`Zone.Identifier` の「ゾーン」列（#1373）／メタデータ列（#1385）。

## 全体像

```text
Application（ビュー非依存のデータ層）
  ItemRoles (struct)               src/application/item_model.rs
    └── 1 アイテムの表示ロール一式（主なもの: 名前/サイズ/種別/更新日時/場所テキスト・アイコン・
        text_color・overlays。ほかに created_text / tags_text / modified_color / created_color /
        dimmed / level / expandable など。網羅は `ItemRoles` の定義を正典とする）。
        **FileItem から同期的に導ける値だけ**を持つ。
  RowOverlay / OverlayKind / OverlayCorner
    └── 行に重ねるバッジの純粋な描画記述子（Win32 非依存）。
  RowDecorator (trait)             src/application/item_model.rs
    └── decorate(&FileItem, &mut ItemRoles)。色・オーバーレイを後付けで解決する拡張点。
  FileItemModel                    src/application/item_model.rs
    └── set_decorators(Vec<Arc<dyn RowDecorator>>) で装飾器を差し込む（複数可・渡した順）。
        data() が基本ロールを組んだ後に順に decorate を通す。
  roles_updater                    src/application/roles_updater.rs
    └── RoleKind / RoleValue / RoleResolver と可視範囲ベースの投入管理。
        1 アイテム単位の I/O が要る値（アイコン #898・サムネイル #534・
        クラウド同期状態 #1105）はここを通って非同期に解決される。
  icon_tuning                      src/application/icon_tuning.rs
    └── アイコンを実体から引くか簡易（属性ベース）で済ませるかの判定（#1374）。
        取得は system_icon::resolve_icon の 1 本だけで、実パスをシェルへ渡す
        get_file_icon はモジュール外から呼べない（判定の迂回を可視性で止める）。
  overlay_provider                 src/application/overlay_provider.rs
    └── OverlayProvider / OverlaySession / OverlayProviderRegistry（★状態バッジの提供元）。
        1 ディレクトリ単位で状態を集める（#479）。実行は背景スレッド。

Presentation（ピクセル幾何・Win32 描画）
  columns (module)                 src/presentation/itemviews/columns.rs
    └── ColumnId / ColumnDef / BUILTIN_COLUMNS レジストリ（★列追加はここに 1 行）。
  ColumnSpec                       src/presentation/itemviews/layouter.rs
    └── 幾何用の 1 列定義（column: ColumnId + 幅 + 右寄せ）。
  ViewState の解決済みサイドテーブル  src/presentation/itemviews/item_list_view.rs
    └── icon_overrides: HashMap<安定ID, IconRef>            （アイコン）
        cell_overrides: HashMap<(安定ID, ColumnId), String> （非同期解決のセルテキスト）
        どちらも set_model でクリアし、差分適用（apply_diff）で該当アイテム分を無効化する。
  renderer                         src/presentation/itemviews/item_list_view/renderer.rs
    └── draw_rows / draw_grid_cell が text_color を尊重し、draw_overlays でバッジを描く。
        セルテキストは effective_cell_text() が列種別で引き分ける（同期値は ItemRoles、
        非同期値は cell_overrides）。アイコンの effective_icon() と対をなす。
```

## 列レジストリ（列種の拡張軸）

列は `columns::ColumnDef` の静的テーブル [`BUILTIN_COLUMNS`] で定義する。各列は次を 1 レコードに持つ:

| フィールド | 意味 |
| --- | --- |
| `id: ColumnId` | 安定 ID。`&'static str` を包む。config 永続化文字列・列幅マップキーを兼ねる。 |
| `label_key` | i18n メッセージ ID。動的キーのため `fl!` ではなく `tr()` で解決する。 |
| `default_width` | 既定幅（96dpi 論理 px）。DPI スケールは呼び出し側。 |
| `right_aligned` | テキスト右寄せ（サイズ列など）。 |
| `sort_role` | クリックソートのロール。ソート不可（状態列・ゾーン列・タグ列・場所列の 4 列）は `None`。 |
| `value: fn(&ItemRoles) -> &str` | 行データから当該列のセルテキストを引く。`resolved_role` が `Some` の列では使われないため `\|_\| ""` にしておく。 |
| `toggleable` | ヘッダーメニューでトグルできる基本列か（#836）。場所列は自動軸のため `false`。 |
| `default_visible` | 保存済み設定が無いフォルダーで最初から表示するか（#1105）。`toggleable` が真でもこれが偽なら、ユーザーがメニューで足すまで出ない。 |
| `resolved_role: Option<RoleKind>` | 値を非同期のロール解決で埋める列か（#1105）。`None` は `value` が同期的に供給する従来の列。`Some(kind)` はビュー側 `cell_overrides` から引く。 |
| `hide_priority: Option<u8>` | ペインの幅が足りないときに隠す順序（#1422）。**値が小さいほど先に隠す**。`None` は隠さない列（名前列のみ）。値は列間で重複させない（`every_hideable_column_has_a_priority_except_name` が書き忘れと重複を落とす）。 |

`ColumnId` は `&'static str` ラッパーのため `Copy`/`Hash`/`Eq` を満たし、そのまま `HashMap` キー・
config 文字列（`as_str()`）として使える。旧 `Column` enum は撤廃した。列の識別・ラベル・値供給・
ソート・幅は**すべてこのレジストリが単一の真実源**で、散在する `match` は無い。

### トグル可否と既定表示は別軸（#1105）

`toggleable` と `default_visible` を分けているのは、「メニューには並ぶが既定では出さない」列を
持てるようにするため（「状態」列は 1 アイテムごとにシェルのプロパティストアを開くので既定 OFF）。
参照関数も 2 つに分かれる:

- `columns::toggleable_columns()` — ヘッダーの列選択メニューに並ぶ集合
- `columns::default_columns()` — 保存済み設定が無いときの可視集合

**`normalize_visible_columns`（`item_list_view.rs`）の 2 分岐で走査元が違う点に注意**:
`None`（未設定）は既定集合を返し、`Some(set)` は**トグル可能列全体**を走査元にして絞る。
後者を既定集合にすると、既定非表示の列はユーザーが選んでも一生出てこない。

### 列を 1 種追加する手順（値が同期的に引ける場合）

1. `columns.rs` の [`BUILTIN_COLUMNS`] へ `ColumnDef` を 1 行足す（並び順がトグル可能列の正準順）。
   必要なら公開定数（`pub const FOO: ColumnId = ColumnId("foo");`）も足す。`hide_priority` は
   既存の列と重ならない値を選び、[一覧ビュー仕様の優先度表](../specs/ui/listview.md#列の自動非表示1422)
   も更新する。
2. `value` クロージャが参照する値が `ItemRoles` に無ければ、`ItemRoles` にフィールドを 1 つ足し、
   `file_item_roles`（`item_model.rs`）でそれを埋める。**列挙で得られない（＝ FS 外の）値なら
   この手順ではなく次節の非同期解決経路を使う**。後述の「FileItem メタデータの拡張方針」も参照。
3. i18n: `assets/i18n/{en,ja}/nextfiler.ftl` に `label_key` のメッセージを足す。
4. トグル可能にするなら、メニュー ID（`menu.rs`）・`columns::toggle_command_id` の 1 アーム・
   コマンド分岐（`command_handler/view.rs`。`dispatch_commands!` がリテラル id を要求する）を足す。
   ヘッダーメニュー自体は `toggleable_columns()` を走査して組むので（#1317）手で並べる必要はない。
5. 新しい `SortRole` を伴うなら、`as_config_str` / `from_config_str` と `SortKey`（比較用の
   事前計算値）、`grouping.rs` の `group_key_of` / `group_label`、`tree_item_model` の
   `compare_items` も足す。**`SortRole` は `_ =>` を持たない enum なので、これらの `match` は
   コンパイルエラーで漏れが出る**。ロールをグループ化のポップアップ（#2570）へ載せる分だけは
   `match` で守れないため、`command_registry` の `every_sort_role_has_a_group_menu_command` と
   `group_menu` の `every_sort_role_has_an_entry_in_the_group_popup`（テスト内の網羅 `match` の
   `group_command_for` がコンパイルエラーで漏れを出す）が受け持つ。
   主キー・副キーとして選ぶコマンド（`sort-by-*` #1480 / `sort-then-by-*` #1462）も同じで、
   `sort_role_radios_match_the_exhaustive_mapping` と `every_sort_role_has_a_then_by_command`
   が受け持つ（テスト内の網羅 `match` の `sort_command_for` / `then_command_for` がコンパイル
   エラーで漏れを出す）。並べ替えポップアップ（`sort_menu.rs` の `LAYOUT` / `THEN_LAYOUT`）への
   掲載は手で足す。

renderer・layouter・config 永続化・ソートインジケータは**変更不要**（レジストリ経由で自動追従）。

**実例（#1500「作成日時」列）**: レジストリ 1 行 + `toggle_command_id` 1 アーム + メニュー ID +
コマンド分岐 + i18n 1 キーで列が出る。手間が掛かったのは列側ではなく**値の供給**で、
`FileItem` に `created` を足し（次節の方式 A）、値を出せる FS だけが `with_created()` を呼ぶ形にした。

### 値が非同期解決になる列を足す手順（#1105）

1 アイテムごとに I/O（シェル API・ネットワーク等）が要る値は `ItemRoles` に載せられない。
`ItemRoles` は `data()` が描画のたびに `FileItem` から組み直すため、そこへ I/O を挟めないし、
組んだ結果を保持もしない。この場合は**アイコン解決と同じ経路**に載せる:

1. `columns.rs` へ `ColumnDef` を 1 行（`resolved_role: Some(RoleKind::Xxx)` / `value: |_| ""`）。
   既定表示にするかは `default_visible` で決める（I/O を伴う列は既定 OFF が既定方針）。
2. `roles_updater.rs` に `RoleKind::Xxx`（`ALL_ROLE_KINDS` にも追加）と `RoleValue::Xxx` を足す。
   `ALL_ROLE_KINDS` への追加漏れは、差分削除時に古いキーが残る形でバグになる。
3. `RoleResolver` の実装を infrastructure に置き、`WindowServices` へ登録して
   `roles_controller.rs` の `RoleResolvers::for_kind` の分岐に足す。
4. **投入ゲート**: 列側で `resolved_role: Some(kind)` を書けば、ゲートは
   `roles_controller::column_roles_wanted` が可視列の `resolved_role` から自動で導き、
   `roles_updater::set_column_roles` へ置く（#1373）。**追随箇所への追加は不要**——ゲートは
   `ViewState.column_roles: Vec<RoleKind>` という汎用の集合で、`active_kinds()` が `Icon` 常時 +
   （サムネイルゲート ON なら）`Thumbnail` + `column_roles` の各要素を返す。ただし
   `column_roles_wanted` の**呼び出し側**（可視列を読んで `set_column_roles` を呼ぶ経路）自体は
   ロール種別が増えても変わらない。追随している経路は 5 か所ある: ナビ完了
   （`seed_roles_updater_for_pane`）／**ストリーミング列挙の初回バッチ**（`handle_list_dir_partial`）
   ／列トグル（`toggle_column`）／表示モード切替（`toggle_content_view_mode`）／表示段の適用
   （`set_display_ladder`）。**初回バッチを忘れると、旧フォルダーのゲートが列挙完了まで残る**
   （列が無いのに I/O が走り続ける／列があるのに空セルのまま）。
5. `RolesController::handle_role_resolved` で `lv.apply_resolved_cell_text(index, COLUMN, text)` を
   呼ぶ。キーは**安定 ID**（表示 index ではない。ソート・差分で行が動いても正しい行へ載せるため）。
   空文字は「値なし」＝エントリを作らない扱いで、空セルになる。
6. i18n（列ラベル＋値のラベル）。値のラベルも動的キー解決のため、ftl の定義漏れはビルドを
   通ってしまう。ftl 本文にキーがあることを直接見るテストを添える。

2 例目はゾーン列（#1373。`RoleKind::ZoneId`・`infrastructure::zone_identifier::ZoneIdResolver`）。
本節手順 4 の汎用ゲート化（同 Issue）の後に足した最初の非同期解決列で、上記手順 4 が言うとおり
**ゲート追随箇所への変更はゼロだった**——`ColumnDef.resolved_role: Some(RoleKind::ZoneId)` を
書いただけで、5 か所の呼び出し側（`seed_roles_updater_for_pane` ／ストリーミング初回バッチ／
`toggle_column` ／ `toggle_content_view_mode` ／ `set_display_ladder`）は無改修のまま追随した。

3 例目はメタデータ列（#1385。`RoleKind::Metadata`・`infrastructure::item_metadata::MetadataResolver`）。
**6 列が 1 つのロール種別を共有する**最初の例で、プロパティストアを開くコスト（値の数ではなく開く回数で
決まる）を 1 項目 1 回に抑えるため、1 回の解決で読んだ `ItemMetadata` を
`roles_controller::apply_metadata_cells` が 6 列すべてのセルへ配る。複数の列が同じ種別を要求するので、
`column_roles_wanted` は重複を除く（除かないと可視列の数だけ同じ種別が並ぶ）。
並べ替えもできる非同期解決列はこれが最初で、次節の「表示と並べ替えは別の入れ物へ配る」の 2 例目になる。

renderer は `effective_cell_text()` が引き分ける汎用実装のため**変更不要**。
無効化（`set_model` でのクリア、差分適用時の該当アイテム破棄）も `cell_overrides` 側で共通に効く。

### 引き分けの規則（#1105 / #39）

`effective_cell_text()` の優先順は次のとおりで、**`cell_overrides` に値があればどの列でも勝つ**。

1. `cell_overrides` に `(安定 ID, 列)` のエントリがある → その値
2. 無く、`resolved_role` が `Some` の列 → 空セル（解決前は無表示。仮の文字列は「同期していない」と読める）
3. 無く、`resolved_role` が `None` の列 → `ItemRoles` から同期的に引く

`cell_overrides` を「状態」列専用にしていないのは、**行データから同期的に導ける値を後から上書きしたい列**が
あるためです（#39）。フォルダーサイズ計算はサイズ列の ` <dir>` を求めた値へ差し替えます。行データ優先の
ままだと、フォルダー行の `size_text` は常に ` <dir>` なので計算結果を出す先がありません。上書きは意図して
書いたときにだけ載り、再列挙と差分適用で消えるので、行データと食い違ったまま残ることはありません。

### 表示と並べ替えは別の入れ物へ配る（#1426）

**並べ替えは `cell_overrides` を見ません。** サイドテーブルが持つのは書式化済みの文字列（`"12,345"`）で、
比較に使える値ではないためです。計算結果を並べ替えへ届けるには、同じ 1 回の走査から**もう一方の入れ物**
——モデル側の比較キー `SortKey.measured_size`（`FileItem::size` の代わりに `SortRole::Size` が見る値）——
へも配ります（`ItemListView::apply_measured_sizes`）。片方だけでは、文字列は並べ替えられず、数値だけでは
フォルダー行の ` <dir>` が残ります。

比較キーへ載せる（サイドテーブルにしない）のは、背景ソート（#540 経路B）が `SortSnapshot` として持ち出すのが
`keys` だからです。別のテーブルに置くと、ワーカーだけが計算前の順序を返します。載せる側の作法は 2 つ:

- **並べ替えはモデル自身が行う**（`FileItemModel::set_measured_sizes`）。キーだけ書き換えて呼び出し側の
  再ソートに委ねると、忘れた経路で「`order` は現在のロールで整列済み」という不変条件が黙って破れ、次に
  届いた監視差分の二分探索が誤った位置へ挿入します。戻り値は**並べ替えた事実ではなく結果の差**
  （旧 `order` との比較）です——動いていないのに真を返すと、ビューが後始末（インラインリネームの
  取り消しを含む）へ進んでしまいます。
- **反映のたびにタブの `sort_generation` を進める**。飛行中の背景ソートは計算前のキーで並べており、
  据え置くと完了通知が世代一致と見なされて計算を反映しない `order` が被さります（自然順切替と同じ扱い）。

無効化は両者で揃えます。`cell_overrides` は差分適用で捨て、比較キーは `SortKey` を作り直すことで落ちる
（`update_item` / `rename_item` は `SortKey::from_item` で作り直し、そこでは必ず `None`）ので、
「列は空なのに並びだけが古い合計を主張する」状態にはなりません。

**2 例目はメタデータ列（#1385）。** 違いは値の集め方で、フォルダーサイズは利用者が押した対象だけを
測るのに対し、メタデータは**ソート指定にメタデータのロールが入ったときに未走査の全ファイルを読む**
（可視範囲の解決だけでは画面外の行に値が無く、並べられない）。比較キー `SortKey.metadata` は
「未走査」と「走査済みで値なし」を区別し（`MetadataKey`）、差分で作り直すと未走査へ戻る。走査結果は
`set_item_metadata` で比較キーへ、`apply_metadata_cells` でセル表示へ、同じ 1 回の結果から配る。
入口・取り消し・値の無い項目を末尾に置く規則は [一覧ビュー仕様](../specs/ui/listview.md#メタデータ列の並べ替え1385)。

## 行の描画属性（色・オーバーレイの拡張軸）

`ItemRoles` は表示テキスト・アイコンに加えて次の描画属性を持つ:

- `text_color: Option<u32>` — 行テキスト色の上書き（`0x00BB_GGRR` の `COLORREF` 生値）。`None` は
  既定パレット。List/Grid 双方の renderer が尊重する。
- `modified_color: Option<u32>` — **更新日時列だけ**の文字色の上書き（#1416）。`None` は他の列と
  同じ既定色。列を持たないグリッド表示では使われない。`text_color` と別フィールドなのは、経過時間の
  色分けが拡張子別色分け・偽装名の警告と**同じ行で同時に出る**ため（1 つの `text_color` を共有すると
  どちらかが静かに消える）。どの列がどのロールを使うかは `renderer::cell_text_color` が 1 か所で決める。
- `created_color: Option<u32>` — **作成日時列だけ**の文字色の上書き（#1438）。帯の色表は
  `modified_color` と共用するが、フィールドは分ける。同じ行で更新と作成の帯が違うのは普通で、
  1 つのフィールドを共有すると後から入れたほうが前を消す。設定でも別々に切り替えられる。
- `overlays: Vec<RowOverlay>` — アイコン枠の隅へ重ねるバッジのリスト。既定は空。

> **`ItemRoles::name` は「表示用の文字列」ではなく実名**（#1987）。この値はインラインリネームの
> 原本（`state.inline.original`）・即時フィルターの照合対象（`MarkPatternSpec::matches`）・
> D&D の判定材料を兼ねている。表示の都合で加工したくなったら——双方向制御文字の可視化が
> まさにそれ——**装飾器ではなく描く直前で行う**（`item_list_view::display_name`）。ここへ
> 引き上げると F2 で開いた名前をそのまま確定した瞬間にファイルが別名になり、フィルターは
> 画面に無い綴りで照合する。門番は `item_model.rs` の
> `roles_keep_the_real_name_even_when_it_carries_bidi_controls`。

既定（無装飾）では現行描画と**完全に一致**する（回帰なし）。装飾は `RowDecorator` が後付けで解決する:

```rust
pub trait RowDecorator: Send + Sync {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles);
}
```

`FileItemModel::set_decorators(vec![Arc::new(MyDecorator)])` で差し込むと、`data()` が返す各
`ItemRoles` は基本ロールを組んだ後に各装飾器の `decorate` を**渡した順に**通る。装飾器の実装は
presentation 層に置いてテーマ色を参照してよい（trait は application、実装はどの層でもよい）。

> **装飾器は複数差せる**（#865 で `Option<Arc<_>>` から `Vec<Arc<_>>` へ広げた）。現在は
> 拡張子別色分けと経過時間の色分け（#865 / #1416 の `FileColorDecorator`）・切り取り薄表示（#872 の `CutDecorator`）・
> ファイルタグ（#1317 の `TagDecorator`）・状態オーバーレイ（#479 の `OverlayDecorator`）の
> 4 つが載っている。束ねているのは
> `directory_listing_controller.rs` の `RowDecorators` で、**装飾器を足すときはそこだけを直せば**
> `build_list_model` の全呼び出しに行き渡る。
>
> `decorate` は同期呼び出しなので、値の取得に I/O が要るものはここでは解決できない。
> 列のセル値なら非同期解決経路（`roles_updater`）へ、状態バッジなら次節の
> `OverlayProvider` へ載せ、`decorate` は**組み終わった表を引くだけ**にする。
>
> **同じフィールドを奪い合う装飾は、装飾器を分けずに 1 つの中で解決する**。偽装ファイル名の
> 警告色（#1372）と属性による色分け（#1438）は拡張子別色分けと同じ `text_color` を上書きするため、
> `FileColorDecorator` の中で優先度（警告 > 属性 > 拡張子）を付けてある。別の装飾器に切り出すと
> 「警告が後」という不変条件が `RowDecorators::into_vec` の並び順に埋もれ、並べ替えた瞬間に
> 警告が静かに消える。
> 逆に、触るフィールドが重ならない装飾（`overlays` だけ・`dimmed` だけ）は分けてよい。
> 経過時間の色分け（#1416 / #1438）は同じ `FileColorDecorator` の中にあるが
> `modified_color` / `created_color` を触るので、拡張子色・警告色・属性色とは**優先度という関係を
> 持たない**（乗る列が違い、同じ行に両方出る）。
> 「同じ装飾器の中にある」ことと「優先度がある」ことは別。
>
> **同じ列を奪い合う軸を増やすと、使える色相が先に尽きる**（#1438）。名前列には既に 6 つの
> 拡張子グループ + 警告の 7 色相が乗っており、どの既存色からも 40°（`MIN_WARNING_HUE_DISTANCE`）
> 離せる隙間は**実測で 1 本しか残っていない**。属性ごとに色相を割り当てる設計はここで詰むので、
> 属性の規則は順序付きの表にして**色は 1 つの枠**に載せてある（既定の 2 規則は同じ色。分けたい
> 利用者は規則ごとに色を書く）。新しい色の軸を名前列へ足すときは、先に色相の隙間を測ること。

### 下流機能をこの基盤で実装するには

- **拡張子別色分け（#865）**: `decorate` で `item.path.extension()` を見て `roles.text_color` を
  設定する `RowDecorator` を 1 つ実装し、モデル構築時に差し込むだけ。
- **経過時間の色分け（#1416 / #1438）**: 上と同じ装飾器の中で `item.last_modified` /
  `item.created` から帯を決め、`roles.modified_color` / `roles.created_color` を設定する。
  **表に「今」を畳み込まない**——色表はテーマ再適用でしか
  作り直されないので、時刻を持たせると開きっぱなしのウィンドウで凍る。判定は `decorate` の中で
  現在時刻から行い、無効なときは `SystemTime::now()` すら呼ばない（`decorate` は可視行ごと・
  再描画ごとに走る）。2 つの列は色表を共用するが**門は別に持つ**（片方だけ有効にできる）ので、
  色表を組むのは `FileColorTable::build` で 1 回だけ——列ごとに組み直すと、壊れた上書きの
  警告ログが 2 度出る。
- **属性による色分け（#1438）**: 同じ装飾器の中で `item.attributes`（Win32 の
  `FILE_ATTRIBUTE_*`）を順序付きの規則表と突き合わせ、最初に当たった規則の色を
  `roles.text_color` へ入れる。規則を順序付きの表にしてあるのは、#1474 の評価式基盤が入ったとき
  `attr = "readonly"` を `when = "<式>"` へ置き換えるだけで伸ばせるようにするため。
  **`attributes == 0` に当たらない形で書く**——属性を持たない FS（クラウド・書庫・SFTP / FTP）は
  0 を入れるので、`&` の結果が 0 でないことで判定しないと一覧が丸ごと染まる。
  **ビットが立っている＝その言葉の意味とは限らない**。`FILE_ATTRIBUTE_READONLY` はフォルダーでは
  「カスタム表示あり（`desktop.ini`）」の印で、実測でユーザープロファイル直下の 62 フォルダー中
  13（Desktop / Documents / Downloads ほか）に立っている。属性を材料にする機能を足すときは、
  **その属性がディレクトリでも同じ意味かを先に測る**（#1571 / #1564 と同じ形の取り違え）。
- **状態オーバーレイ（#479）／フォルダー比較マーク（#861）**: `decorate` で `roles.overlays` に
  `RowOverlay { kind: OverlayKind::Dot { color }, corner, label_key }` を積む。renderer が
  List/Grid ともアイコン枠の隅へ描く。新しい見た目が要るときは `OverlayKind` にバリアントを足し、
  `draw_overlays` の `match` に 1 アーム加える。**`label_key` は省略しない**——色だけで意味を
  伝えると、色を区別しづらい利用者に手掛かりが残らない（インフォチップ #896 がここを読む）。
  値そのものを集める側は次節。

  **`label_key` を持てないバッジは、別の口で文字を残す**（#1317）。タグの名前は利用者が付ける
  ので静的なメッセージ ID では表せず、`label_key` は `None` になる。代わりに `tags_text` を
  埋め、インフォチップがそこから 1 行出す。色だけで終わらせないという規則は同じで、
  満たし方が違うだけ。

  **同じ隅に複数のバッジが来たら、renderer が少しずつずらして重ねる**（#1317。Finder の
  リスト表示と同じ見え方）。ただしアイコン枠に収まる個数までしか描かない——詳細表示の枠は
  16 論理 px しかなく、横に並べると隣の領域へはみ出す。全体を伝える責任は列とチップにある。
  隅は提供元どうしでぶつけないこと（Git 状態は右下、タグは右上）。
- **クラウド同期状態（#1105）はここではなく列で実装した**。#898 の実測で、Windows 11 の
  OneDrive 同期状態は**シェルのアイコンオーバーレイとして提供されない**ことが確定している
  （オーバーレイハンドラーの `IsMemberOf` は S_OK を返すが `SHGetFileInfoW` / `IShellIconOverlay` は
  いずれも overlay 0）。Explorer 自身も「状態」列に描いている。#479 のオーバーレイ基盤は
  VCS 状態など**アプリ側が値を持つ**バッジ向けで、シェル由来の同期状態はそこに載らない。

## アイテム状態オーバーレイの提供元（#479）

VCS の作業ツリー状態やファイルロックのように、**FS の列挙では得られない 1 ディレクトリ分の状態**を
集める拡張点。Dolphin の `KVersionControlPlugin` に対応する。

```rust
pub trait OverlayProvider: Send + Sync {
    fn id(&self) -> &'static str;
    fn corner(&self) -> OverlayCorner;              // 既定は右下
    fn begin(&self, dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError>;
}
pub trait OverlaySession {
    fn state(&self, item: &FileItem) -> Option<OverlayState>;
}
```

Dolphin の 3 メソッド契約との対応は `beginRetrieval`→`begin` / `itemVersion`→`OverlaySession::state`
/ `endRetrieval`→`OverlaySession` の `Drop`。3 番目を型の寿命へ写しているのは、`&self` のまま
`begin` で内部状態を書き換える形にすると内部可変性が要り、1 つのプロバイダーを複数ディレクトリへ
同時に使ったときに壊れるため。セッション型に分けると「begin が返したものだけが state に答えられる」
ことが型で保証され、後始末の呼び忘れも起こらない。

### 実行と反映の経路

```text
ナビ/再列挙の完了（apply_items_to_pane）
  → OverlayController::refresh_for_pane      … 進行中の同一フォルダーは押さえる
  → 背景スレッドで OverlayProviderRegistry::scan(dir, items)
       各 provider: begin(dir) → 各 item に state() → Drop（= endRetrieval）
  → AppMessage::OverlayStatesScanned
  → OverlayController::handle_scanned         … 表示中でないフォルダーの結果は捨てる
  → OverlayBadgeState（ディレクトリ → 結果）
  → OverlayDecorator が ItemRoles.overlays を埋める → renderer が隅へ描く
```

### プロバイダーを 1 つ足す手順

1. `src/infrastructure/overlay/` に `OverlayProvider` の実装を置く（OS・外部コマンド・
   ネットワークへ触るため infrastructure）。対象外のディレクトリは `Ok(None)` を返す——
   **`Err` にしない**。非対象フォルダーを開くたびに警告ログが出て、本物の失敗が埋もれる。
2. `initialization.rs` の `build_overlay_providers()` へ登録する。**登録順が優先順**で、
   同じ隅を要求した 2 つ目は無視される。既存と別の隅を選ぶこと。
3. 新しい意味の状態が要るなら `domain/overlay_state.rs` に `OverlayState` のバリアントを、
   `label_key` に 1 行、`overlay_badges.rs` の `DEFAULT_COLORS` に 1 行（ライト/ダーク）、
   i18n カタログの en/ja 両方に 1 メッセージを足す。**産出者のいないバリアントは置かない**
   （表示口の検証ができない）。

### 決めごと

- **UI スレッドから呼ばない。** `begin` は外部プロセスの起動やネットワーク I/O を行ってよい
  （`Path::exists()` ひとつで SMB が 47 秒ブロックした #1198 と同じ理由）。
- **1 ディレクトリ 1 回。** アイテムごとの I/O は禁止。`state` は `begin` が組んだ表を引くだけ。
- **走査は中断しない。** 重い部分が `begin` の 1 回に閉じていて、それは外部プロセスの中なので
  どのみち割り込めない。移動した後に返った結果は受け取る側が捨てる。
- **同じフォルダーへ 2 本目は起こさないが、要求は覚える。** 走査中に同じフォルダーが再列挙
  されたら（F5・ファイル操作の完了は全ペインを再列挙する）、走り終えた結果は再列挙より前の
  状態なので**取り込まずに集め直す**。覚えずに捨てると、走り終えた側は「今もこのフォルダーを
  表示している」としか見ないため、古いバッジが次の更新まで残る（新規作成したファイルに未追跡
  バッジが付かない、など）。ホームの読み込み（#681）の `pending` と同じ形。
- **投入の単位はペインではなくフォルダー。** 結果は `dir_key` キーでペインに依らないので、
  同じフォルダーを何ペインが表示していても投入は 1 本。そのぶん**対象の項目はそのフォルダーを
  表示している全ペインぶんを合併する**——どれか 1 ペインの一覧だけを見ると、別のペインだけが
  再列挙されて新しい項目を持っている場合（片方だけ F5 した直後など）にその項目が走査対象から
  外れ、そのペインの行にだけバッジが出ない。畳まない側の失敗も対称で、2 本目が毎回 `pending`
  を立てて結果を捨てて走らせ直す往復が終わらなくなる。
- 結果の置き場所は**ディレクトリ単位の 2 段**（`dir → パス → バッジ`）。1 段の平坦なパス表に
  すると、タブを渡り歩くたびに古いフォルダーの結果が残って際限なく育つ。
- シェル由来のアイコンオーバーレイ（#898）とは**表示口が別**。あちらは `IconRef.overlay` として
  ベースアイコンへ合成され、こちらは隅のバッジ。両方出ても衝突しない。

## FileItem メタデータの拡張方針（設計判断）

`FileItem`（`src/domain/file_system.rs`）は name / path / file_type / size / last_modified /
created / attributes / reparse_tag / relative_dir / subkind の固定フィールドを持つ。追加のメタデータをどこへ置くか、2 方式を比較する。

### 方式 A: `FileItem` へフィールドを追加する

- 長所: アクセスが単純。FS 列挙が値を直接埋められる。
- 短所: 全 FS 実装・全 `FileItem` 構築点に波及する。列挙で取得できない（＝ FS 外の）データには
  空値を持たせるだけになり、`FileItem` が肥大化する。

### 方式 B: サイドテーブル（安定 ID キーの別マップ）

- 安定 ID（`FileItemModel` の source index、または path 等の安定キー）→ メタデータの `HashMap` を
  モデル外に持ち、`RowDecorator` がそれを参照して `ItemRoles` を装飾する。
- 長所: `FileItem` と全 FS 実装に触れない。データソースが FS 外（タグ DB、比較結果、状態監視）で
  あるものを疎結合に載せられる。差分更新（#548）の安定 ID 機構をそのまま流用できる。
- 短所: ルックアップが 1 段増える。

### 判断

- **列挙で自然に得られる属性**（サイズ・更新日時・作成日時 #1500・属性ビット等）は方式 A
  （`FileItem` フィールド）。**構築点への波及は `FileItem::new` のシグネチャを据え置き、供給できる
  FS だけが呼ぶ後付けビルダー（`with_created()` / `with_relative_dir()`）にすれば避けられる**
  ——`FileItem::new` は非常に多くの箇所から呼ばれており（件数は変わるので `grep` で数え直すこと）、
  その大半はその属性を持たない FS・合成項目・テスト補助で、引数に足すと全箇所へ `None` を書いて
  回ることになる。**呼ばない = 既定値**が正しい。
  供給できない FS が残る点は方式 A の欠点ではなく前提で、列は `----` として出る。
  **列に出さない値でも同じ**——Box のブックマーク（`FileItem::subkind` / #1873）は列を持たず、
  読むのはパスコピーの URL 合成 1 か所だけだが、出所が列挙の応答なので方式 A に載る。
  当時の実測: `FileItem { .. }` の構造体リテラルは全体で **4 か所**（Box / Google Drive / Dropbox の
  `to_file_item` と `FileItem::new` 本体）で、残りはすべて `FileItem::new` 経由だった（件数は
  変わるので `grep` で数え直すこと）。
  「全構築点に波及する」という見立ては後付けビルダーを前提にすると当たらない。
  **既にあるフィールドを後から広げるのも同じ形**——所在（`relative_dir` / #1303）は「場所」列の
  ための名前の列だったが、フラット ID のクラウドで祖先を復元する材料が足りず、所在フォルダーの
  正規ロケーションを併せて運ぶようになった（#1947）。触るのは値を組める producer だけで、
  組めない producer は `None` のまま——**供給できない FS が残るのは前提**という上と同じ判断。
- **データソースが FS 外にある属性**（タグ #641、フォルダー比較結果 #861、状態オーバーレイ #479、
  クラウド同期状態 #1105）は **方式 B（サイドテーブル）を既定とする**。`FileItem` を汚さず、
  全 FS 実装に触れずに載せられる。

方式 B の**サイドテーブルの置き場所は、その値が何に効くかで 2 通り**ある（#1105 で確定）:

| 何に効くか | 置き場所 | 反映経路 |
| --- | --- | --- |
| 行の色・オーバーレイ | 装飾器が持つ任意のマップ | `RowDecorator::decorate` が `ItemRoles` を装飾 |
| **列のセル値** | ビュー側 `ViewState.cell_overrides`（安定 ID × 列） | `apply_resolved_cell_text` → renderer が直接引く |

セル値に `RowDecorator` を使わないのは、`decorate` が同期呼び出しで I/O を伴う値をそこで
解決できないため（装飾器を複数差せるようになった #865 以降も、この理由は変わらない）。値の取得
自体は `roles_updater` の非同期解決に載せ、結果だけをビュー側サイドテーブルへ格納する
（前節「値が非同期解決になる列を足す手順」）。

行の色・オーバーレイ側も同じで、**取得は装飾器の外**で行う。1 アイテム単位なら `roles_updater`、
1 ディレクトリ単位なら `OverlayProvider`（#479）へ載せ、装飾器は組み終わった表を引くだけにする。

タグ（#641 / #1317）は**この方針どおりに実装済み**。タグストア（正規 URL → タグ集合）は
`TagManager`（application）がメモリ上に持ち、`TagDecorator`
（`src/presentation/itemviews/tag_badges.rs`）が `roles.overlays` と `roles.tags_text` の両方を
埋める。値はメモリから同期で引けるので、非同期解決経路（`roles_updater`）は通らない。

**バッジと列を同じ装飾器が同じ表から埋めている**のが要点で、「バッジは出ているのに列は空」
という食い違いが起こらない。

ただし**可否の軸は 2 つに分けてある**（#479 の `is_active` を 1 つに寄せたのとは違う）。
ハイコントラストで止めるべきなのは独自色の丸だけで、タグ名・列・チップ・付与メニューまで
止めると、色を区別しづらい利用者だけが非色覚的な手掛かりを失って機能ごと使えなくなるため
——`TagState::is_active`（設定由来。ハイコントラストで落ちない）と、色表が空でないか
（ハイコントラストで落ちる）を別に持つ。詳細は [tags.md](../specs/ui/tags.md)。

行のキーは `item_canonical_url`（`src/application/navigator/item_location.rs`）が導出する。
**付与側（コンテキストメニュー）と表示側（装飾器）が同じ関数を通る**——別々に導出すると、
フラット ID のクラウド（Google Drive / Box）で「付けたのに出ない」になる（#774 と同じ罠）。

## 関連

- 可視カラム切替と永続化（#836）: `ViewProperties.visible_columns` は `ColumnId::as_str()` の
  文字列列で保存する。詳細は [ListView の列定義](../specs/ui/listview.md#5-列定義) と
  [設定・構成](../specs/operations/configuration.md) の `ViewProperties` の項。
- 列幅ドラッグ／永続化（#834）・オートフィット（#1499）: `ColumnState.widths` は `ColumnId` キー。
  オートフィットの対象列も並び順 index ではなく `ColumnId` で運ぶ（#1440）。
- ソートパイプライン（#540 / #1480）: 列ヘッダークリック → `columns::sort_role(id)` → `SortRole`、
  または並べ替えコマンド → `SortRole`。どちらも `SortSpec`（主キー＋副キー、#1462）に組んで
  `ViewSettingsController::request_sort` へ合流する。ロールを足すと、ヘッダーの `Ctrl`+クリックでは
  そのまま副キーに使える（`sort-then-by-*` コマンドは上の手順 5 で足す）。
- 可視範囲ベースのロール解決（#534 / #1104 / #1116 / #1121）: 非同期解決列の投入単位・
  ストリーミング中の再 seed 規則は `src/application/roles_updater.rs` と
  [../specs/ui/listview.md](../specs/ui/listview.md)「解決を投入するタイミング」節。
- クラウド同期状態の「状態」列（#1105）: 非同期解決列（`resolved_role`）と既定非表示
  （`default_visible`）の最初の実例。値は `System.StorageProviderState`
  （`src/infrastructure/sync_status.rs`）。プロパティが空の Cloud Files 項目
  （iCloud for Windows の利用者ファイル / フォルダー）はプレースホルダーの属性ビットと
  reparse tag から 3 区分（オンライン時のみ / このデバイス / 常にこのデバイス）へ
  フォールバックする（#2092。`SyncStatus::from_cloud_file_attributes`）。
