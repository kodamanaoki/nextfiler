# 列・ロールシステム — 拡張ガイド（#887）

アイテム一覧（`ItemListView`）の**列**・**表示ロール**・**行の描画属性**（色・オーバーレイ）を、
固定スキーマではなくデータ駆動の拡張点として持つための基盤。列を 1 種足す／拡張子別に色を付ける／
状態バッジを重ねる、といった追加が「レジストリへ 1 行」「デコレータを 1 つ差し込む」で完結する。

対象となる下流機能: タグ（#641）／拡張子別色分け（#865）／状態オーバーレイ（#479）／
フォルダ比較マーク（#861）／可視カラム（#836）／クラウド同期状態の「状態」列（#1105）。

## 全体像

```text
Application（ビュー非依存のデータ層）
  ItemRoles (struct)               src/application/item_model.rs
    └── 1 アイテムの表示ロール一式（名前/サイズ/種別/更新日時/場所テキスト・アイコン・
        text_color・overlays）。**FileItem から同期的に導ける値だけ**を持つ。
  RowOverlay / OverlayKind / OverlayCorner
    └── 行に重ねるバッジの純粋な描画記述子（Win32 非依存）。
  RowDecorator (trait)             src/application/item_model.rs
    └── decorate(&FileItem, &mut ItemRoles)。色・オーバーレイを後付けで解決する拡張点。
  FileItemModel                    src/application/item_model.rs
    └── set_decorator(Option<Arc<dyn RowDecorator>>) で装飾器を差し込む。
        data() が基本ロールを組んだ後に 1 回 decorate を通す。
  roles_updater                    src/application/roles_updater.rs
    └── RoleKind / RoleValue / RoleResolver と可視範囲ベースの投入管理。
        1 アイテム単位の I/O が要る値（アイコン #898・サムネイル #534・
        クラウド同期状態 #1105）はここを通って非同期に解決される。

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
| `sort_role` | クリックソートのロール。ソート不可（場所列・状態列）は `None`。 |
| `value: fn(&ItemRoles) -> &str` | 行データから当該列のセルテキストを引く。`resolved_role` が `Some` の列では使われないため `\|_\| ""` にしておく。 |
| `toggleable` | ヘッダーメニューでトグルできる基本列か（#836）。場所列は自動軸のため `false`。 |
| `default_visible` | 保存済み設定が無いフォルダーで最初から表示するか（#1105）。`toggleable` が真でもこれが偽なら、ユーザーがメニューで足すまで出ない。 |
| `resolved_role: Option<RoleKind>` | 値を非同期のロール解決で埋める列か（#1105）。`None` は `value` が同期的に供給する従来の列。`Some(kind)` はビュー側 `cell_overrides` から引く。 |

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
   必要なら公開定数（`pub const FOO: ColumnId = ColumnId("foo");`）も足す。
2. `value` クロージャが参照する値が `ItemRoles` に無ければ、`ItemRoles` にフィールドを 1 つ足し、
   `file_item_roles`（`item_model.rs`）でそれを埋める。**列挙で得られない（＝ FS 外の）値なら
   この手順ではなく次節の非同期解決経路を使う**。後述の「FileItem メタデータの拡張方針」も参照。
3. i18n: `assets/i18n/{en,ja}/nextfiler.ftl` に `label_key` のメッセージを足す。
4. トグル可能にするなら、ヘッダーメニュー（`main_window_actions.rs`）とコマンド分岐
   （`command_handler/view.rs`）へ項目を足す（メニュー ID は `menu.rs`）。

renderer・layouter・config 永続化・ソートインジケータは**変更不要**（レジストリ経由で自動追従）。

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
4. **投入ゲート**: `ViewState` にフラグと `set_xxx_enabled` を足し、`active_kinds()` に反映する。
   列が可視でないときに投入しないためのもの。ゲートの追随が要る経路は 4 つある:
   ナビ完了（`seed_roles_updater_for_pane`）／**ストリーミング列挙の初回バッチ**
   （`handle_list_dir_partial`）／列トグル（`toggle_column`）／表示モード切替
   （`toggle_content_view_mode`）。**初回バッチを忘れると、旧フォルダーのゲートが列挙完了まで
   残る**（列が無いのに I/O が走り続ける／列があるのに空セルのまま）。
5. `RolesController::handle_role_resolved` で `lv.apply_resolved_cell_text(index, COLUMN, text)` を
   呼ぶ。キーは**安定 ID**（表示 index ではない。ソート・差分で行が動いても正しい行へ載せるため）。
   空文字は「値なし」＝エントリを作らない扱いで、空セルになる。
6. i18n（列ラベル＋値のラベル）。値のラベルも動的キー解決のため、ftl の定義漏れはビルドを
   通ってしまう。ftl 本文にキーがあることを直接見るテストを添える。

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

なお**並べ替えは上書きを見ません**（`SortRole::Size` は `FileItem::size` を見る）。計算後にサイズ列で
並べ替えても、フォルダーは 0 バイト扱いのままです。

> 未対応（将来）: 列選択メニュー（ヘッダー右クリック）はまだレジストリ非駆動で、ラベル・メニュー ID・
> コマンド分岐を列ごとに手で並べている（上記手順 4）。#836・#1105 でも手編集のままなので、
> `columns::toggleable_columns()` を走査してメニューを組み立てる形へ寄せると、トグル可能な列の追加も
> テーブル 1 行で完結する。

## 行の描画属性（色・オーバーレイの拡張軸）

`ItemRoles` は表示テキスト・アイコンに加えて次の描画属性を持つ:

- `text_color: Option<u32>` — 行テキスト色の上書き（`0x00BB_GGRR` の `COLORREF` 生値）。`None` は
  既定パレット。List/Grid 双方の renderer が尊重する。
- `overlays: Vec<RowOverlay>` — アイコン枠の隅へ重ねるバッジのリスト。既定は空。

既定（無装飾）では現行描画と**完全に一致**する（回帰なし）。装飾は `RowDecorator` が後付けで解決する:

```rust
pub trait RowDecorator: Send + Sync {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles);
}
```

`FileItemModel::set_decorator(Some(Arc::new(MyDecorator)))` で差し込むと、`data()` が返す各
`ItemRoles` は基本ロールを組んだ後に `decorate` を 1 回通る。装飾器の実装は presentation 層に置いて
テーマ色を参照してよい（trait は application、実装はどの層でもよい）。

> **装飾器は 1 つしか差せない**（`Option<Arc<dyn RowDecorator>>`）。現在は切り取り薄表示
> （#872 の `CutDecorator`）が使っている。複数の装飾軸を同時に載せるには、まず合成できる形へ
> 広げる必要がある。また `decorate` は同期呼び出しなので、値の取得に I/O が要るものは
> ここでは解決できない（→ 非同期解決経路）。

### 下流機能をこの基盤で実装するには

- **拡張子別色分け（#865）**: `decorate` で `item.path.extension()` を見て `roles.text_color` を
  設定する `RowDecorator` を 1 つ実装し、モデル構築時に差し込むだけ。
- **状態オーバーレイ（#479）／フォルダ比較マーク（#861）**: `decorate` で `roles.overlays` に
  `RowOverlay { kind: OverlayKind::Dot { color }, corner }` を積む。renderer が List/Grid とも
  アイコン枠の隅へ描く。新しい見た目が要るときは `OverlayKind` にバリアントを足し、`draw_overlays`
  の `match` に 1 アーム加える。
- **クラウド同期状態（#1105）はここではなく列で実装した**。#898 の実測で、Windows 11 の
  OneDrive 同期状態は**シェルのアイコンオーバーレイとして提供されない**ことが確定している
  （オーバーレイハンドラの `IsMemberOf` は S_OK を返すが `SHGetFileInfoW` / `IShellIconOverlay` は
  いずれも overlay 0）。Explorer 自身も「状態」列に描いている。#479 のオーバーレイ基盤は
  VCS 状態など**アプリ側が値を持つ**バッジ向けで、シェル由来の同期状態はそこに載らない。

## FileItem メタデータの拡張方針（設計判断）

`FileItem`（`src/domain/file_system.rs`）は name / path / file_type / size / last_modified /
attributes の固定フィールドを持つ。追加のメタデータをどこへ置くか、2 方式を比較する。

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

- **列挙で自然に得られる属性**（サイズ・更新日時・属性ビット等）は方式 A（`FileItem` フィールド）。
- **データソースが FS 外にある属性**（タグ #641、フォルダ比較結果 #861、状態オーバーレイ #479、
  クラウド同期状態 #1105）は **方式 B（サイドテーブル）を既定とする**。`FileItem` を汚さず、
  全 FS 実装に触れずに載せられる。

方式 B の**サイドテーブルの置き場所は、その値が何に効くかで 2 通り**ある（#1105 で確定）:

| 何に効くか | 置き場所 | 反映経路 |
| --- | --- | --- |
| 行の色・オーバーレイ | 装飾器が持つ任意のマップ | `RowDecorator::decorate` が `ItemRoles` を装飾 |
| **列のセル値** | ビュー側 `ViewState.cell_overrides`（安定 ID × 列） | `apply_resolved_cell_text` → renderer が直接引く |

セル値に `RowDecorator` を使わないのは 2 つの理由による。`FileItemModel` は装飾器を 1 つしか
持てず（`Option<Arc<dyn RowDecorator>>`）、既に切り取り薄表示（#872）が使っている。加えて
`decorate` は同期呼び出しなので、I/O を伴う値をそこで解決できない。値の取得自体は
`roles_updater` の非同期解決に載せ、結果だけをビュー側サイドテーブルへ格納する
（前節「値が非同期解決になる列を足す手順」）。

タグ（#641）を実装する際は、タグストア（安定キー → タグ集合）を持ち、`RowDecorator` で該当行へ
色／オーバーレイを付け、必要なら「タグ」列を足す。タグがローカルの同期ストアなら
`ItemRoles` + `value` で足りるが、取得に I/O を挟むなら非同期解決経路へ載せる。

## 関連

- 可視カラム切替と永続化（#836）: `ViewProperties.visible_columns` は `ColumnId::as_str()` の
  文字列列で保存する。詳細は [config_migration.md](config_migration.md)。
- 列幅ドラッグ／永続化（#834）: `ColumnState.widths` は `ColumnId` キー。
- ソートパイプライン（#540）: 列ヘッダークリック → `columns::sort_role(id)` → `SortRole`。
- 可視範囲ベースのロール解決（#534 / #1104 / #1116 / #1121）: 非同期解決列の投入単位・
  ストリーミング中の再 seed 規則は `src/application/roles_updater.rs` と
  [../specs/ui/listview.md](../specs/ui/listview.md)「解決を投入するタイミング」節。
- クラウド同期状態の「状態」列（#1105）: 非同期解決列（`resolved_role`）と既定非表示
  （`default_visible`）の最初の実例。値は `System.StorageProviderState`
  （`src/infrastructure/sync_status.rs`）。
