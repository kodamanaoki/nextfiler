# 列・ロールシステム — 拡張ガイド（#887）

アイテム一覧（`ItemListView`）の**列**・**表示ロール**・**行の描画属性**（色・オーバーレイ）を、
固定スキーマではなくデータ駆動の拡張点として持つための基盤。列を 1 種足す／拡張子別に色を付ける／
状態バッジを重ねる、といった追加が「レジストリへ 1 行」「デコレータを 1 つ差し込む」で完結する。

対象となる下流機能: タグ（#641）／拡張子別色分け（#865）／状態オーバーレイ（#479）／
フォルダ比較マーク（#861）／可視カラムの将来拡張（#836）。

## 全体像

```text
Application（ビュー非依存のデータ層）
  ItemRoles (struct)               src/application/item_model.rs
    └── 1 アイテムの表示ロール一式（名前/サイズ/種別/更新日時/場所テキスト・アイコン・
        text_color・overlays）。
  RowOverlay / OverlayKind / OverlayCorner
    └── 行に重ねるバッジの純粋な描画記述子（Win32 非依存）。
  RowDecorator (trait)             src/application/item_model.rs
    └── decorate(&FileItem, &mut ItemRoles)。色・オーバーレイを後付けで解決する拡張点。
  FileItemModel                    src/application/item_model.rs
    └── set_decorator(Option<Arc<dyn RowDecorator>>) で装飾器を差し込む。
        data() が基本ロールを組んだ後に 1 回 decorate を通す。

Presentation（ピクセル幾何・Win32 描画）
  columns (module)                 src/presentation/itemviews/columns.rs
    └── ColumnId / ColumnDef / BUILTIN_COLUMNS レジストリ（★列追加はここに 1 行）。
  ColumnSpec                       src/presentation/itemviews/layouter.rs
    └── 幾何用の 1 列定義（column: ColumnId + 幅 + 右寄せ）。
  renderer                         src/presentation/itemviews/item_list_view/renderer.rs
    └── draw_rows / draw_grid_cell が text_color を尊重し、draw_overlays でバッジを描く。
```

## 列レジストリ（列種の拡張軸）

列は `columns::ColumnDef` の静的テーブル [`BUILTIN_COLUMNS`] で定義する。各列は次を 1 レコードに持つ:

| フィールド | 意味 |
| --- | --- |
| `id: ColumnId` | 安定 ID。`&'static str` を包む。config 永続化文字列・列幅マップキーを兼ねる。 |
| `label_key` | i18n メッセージ ID。動的キーのため `fl!` ではなく `tr()` で解決する。 |
| `default_width` | 既定幅（96dpi 論理 px）。DPI スケールは呼び出し側。 |
| `right_aligned` | テキスト右寄せ（サイズ列など）。 |
| `sort_role` | クリックソートのロール。ソート不可（場所列）は `None`。 |
| `value: fn(&ItemRoles) -> &str` | 行データから当該列のセルテキストを引く。 |
| `toggleable` | ヘッダーメニューでトグルできる基本列か（#836）。場所列は自動軸のため `false`。 |

`ColumnId` は `&'static str` ラッパーのため `Copy`/`Hash`/`Eq` を満たし、そのまま `HashMap` キー・
config 文字列（`as_str()`）として使える。旧 `Column` enum は撤廃した。列の識別・ラベル・値供給・
ソート・幅は**すべてこのレジストリが単一の真実源**で、散在する `match` は無い。

### 列を 1 種追加する手順

1. `columns.rs` の [`BUILTIN_COLUMNS`] へ `ColumnDef` を 1 行足す（並び順がトグル可能列の正準順）。
   必要なら公開定数（`pub const FOO: ColumnId = ColumnId("foo");`）も足す。
2. `value` クロージャが参照する値が `ItemRoles` に無ければ、`ItemRoles` にフィールドを 1 つ足し、
   `file_item_roles`（`item_model.rs`）でそれを埋める。データソースが FS 外にある場合は後述の
   「FileItem メタデータの拡張方針」を参照（サイドテーブル方式が有力）。
3. i18n: `assets/i18n/{en,ja}/nextfiler.ftl` に `label_key` のメッセージを足す。
4. トグル可能にするなら、ヘッダーメニュー（`main_window_actions.rs`）とコマンド分岐
   （`command_handler/view.rs`）へ項目を足す（メニュー ID は `menu.rs`）。

renderer・layouter・config 永続化・ソートインジケータは**変更不要**（レジストリ経由で自動追従）。

> 未対応（将来）: 列選択メニュー（ヘッダー右クリック）はまだレジストリ非駆動で、ラベル・メニュー ID・
> コマンド分岐を列ごとに手で並べている（上記手順 4）。可視カラム拡張（#836）の際に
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

### 下流機能をこの基盤で実装するには

- **拡張子別色分け（#865）**: `decorate` で `item.path.extension()` を見て `roles.text_color` を
  設定する `RowDecorator` を 1 つ実装し、モデル構築時に差し込むだけ。
- **状態オーバーレイ（#479）／フォルダ比較マーク（#861）**: `decorate` で `roles.overlays` に
  `RowOverlay { kind: OverlayKind::Dot { color }, corner }` を積む。renderer が List/Grid とも
  アイコン枠の隅へ描く。新しい見た目が要るときは `OverlayKind` にバリアントを足し、`draw_overlays`
  の `match` に 1 アーム加える。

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
- **データソースが FS 外にある属性**（タグ #641、フォルダ比較結果 #861、状態オーバーレイ #479）は
  **方式 B（サイドテーブル）を既定とする**。`FileItem` を汚さず、`RowDecorator` 経由で `ItemRoles`
  へ反映する経路（本 #887 の基盤）に自然に乗る。

タグ（#641）を実装する際は、タグストア（安定キー → タグ集合）を持ち、`RowDecorator` で該当行へ
色／オーバーレイを付け、必要なら「タグ」列（`ColumnDef` 1 行 + `ItemRoles` のタグテキスト）を足す、
という構成になる。

## 関連

- 可視カラム切替と永続化（#836）: `ViewProperties.visible_columns` は `ColumnId::as_str()` の
  文字列列で保存する。詳細は [config_migration.md](config_migration.md)。
- 列幅ドラッグ／永続化（#834）: `ColumnState.widths` は `ColumnId` キー。
- ソートパイプライン（#540）: 列ヘッダークリック → `columns::sort_role(id)` → `SortRole`。
