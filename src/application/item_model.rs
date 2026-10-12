//! 汎用 ItemModel 抽象層（Dolphin の `KItemModelBase` / `KFileItemModel` 相当）。
//!
//! ListView / TreeView のような「多数のアイテムを表示するビュー」に供給するデータソースを
//! ビュー実装から切り離す。ビューは件数 (`count`)・アイテムの表示ロール (`data`)・
//! ソート / グループ / 展開状態だけを ItemModel 越しに参照し、Win32 コントロールの種別や
//! `FileItem` の具体構造を知らずに描画できる。
//!
//! 本モジュールはデータ層のみを提供する（Phase A）。実際にこのモデル越しに描画する
//! オーナードロー統一ビュー (`ItemListView` / `Layouter` / `SelectionManager`) は後続フェーズ
//! で追加する。アイコン等の 1 アイテム単位の非同期解決は別層
//! ([roles_updater](crate::application::roles_updater)) が担い、本モジュールは列挙直後に
//! 表示する仮アイコン (placeholder) までを `data()` で返す。

mod grouping;

pub use grouping::{GroupKey, GroupSpan};

use crate::application::item_condition::ItemCondition;
use crate::application::name_sort;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::item_metadata::{ItemMetadata, MetadataField, MetadataSortValues, cmp_field};
use std::collections::HashSet;
use std::ffi::OsString;
use std::sync::Arc;
use std::time::SystemTime;

/// ソート / グループの基準となるロール。
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum SortRole {
    /// 表示名。
    #[default]
    Name,
    /// サイズ。
    Size,
    /// 更新日時。
    ModifiedTime,
    /// 作成日時（#1500）。供給しない FS では全項目が同値（`None`）になり、名前タイブレークだけが
    /// 効いた並びになる。
    CreatedTime,
    /// 種別（拡張子）。
    Type,
    /// メタデータ列（#1385）。値の無い項目は昇順・降順どちらでも末尾へ置く。グループ化の基準にも
    /// なり（#2570）、値なしのグループは同じく両方向で末尾に置く。
    Metadata(MetadataField),
}

impl SortRole {
    /// config 永続化（#478 `ViewProperties.sort_role`）用の安定な文字列表現。
    /// enum のバリアント名変更に永続化フォーマットが引きずられないよう、明示的に対応づける。
    pub fn as_config_str(self) -> &'static str {
        match self {
            SortRole::Name => "name",
            SortRole::Size => "size",
            SortRole::ModifiedTime => "modified",
            SortRole::CreatedTime => "created",
            SortRole::Type => "type",
            SortRole::Metadata(MetadataField::DateTaken) => "date_taken",
            SortRole::Metadata(MetadataField::Dimensions) => "dimensions",
            SortRole::Metadata(MetadataField::Title) => "title",
            SortRole::Metadata(MetadataField::Artist) => "artist",
            SortRole::Metadata(MetadataField::Album) => "album",
            SortRole::Metadata(MetadataField::PageCount) => "pages",
        }
    }

    /// config の文字列（[`as_config_str`](Self::as_config_str) の逆）から復元する。
    /// 未知の文字列（将来削除されたロール等）は `None`。
    pub fn from_config_str(s: &str) -> Option<SortRole> {
        match s {
            "name" => Some(SortRole::Name),
            "size" => Some(SortRole::Size),
            "modified" => Some(SortRole::ModifiedTime),
            "created" => Some(SortRole::CreatedTime),
            "type" => Some(SortRole::Type),
            "date_taken" => Some(SortRole::Metadata(MetadataField::DateTaken)),
            "dimensions" => Some(SortRole::Metadata(MetadataField::Dimensions)),
            "title" => Some(SortRole::Metadata(MetadataField::Title)),
            "artist" => Some(SortRole::Metadata(MetadataField::Artist)),
            "album" => Some(SortRole::Metadata(MetadataField::Album)),
            "pages" => Some(SortRole::Metadata(MetadataField::PageCount)),
            _ => None,
        }
    }

    /// メタデータロールならそのフィールド。
    pub fn metadata_field(self) -> Option<MetadataField> {
        match self {
            SortRole::Metadata(field) => Some(field),
            _ => None,
        }
    }
}

/// 後から載せた値（走査したメタデータ, #1385 / #2570）で表示がどう変わったか。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ViewChange {
    /// 何も変わらない。
    Unchanged,
    /// 行の並びは同じで、グループの見出し（ラベル・件数・境界）だけが変わった。可視 index と
    /// 行の対応は保たれる。
    Layout,
    /// 可視の行の並びが変わった。
    Rows,
}

/// ソートキー（主 + 副）の最大数（#1462）。
pub const MAX_SORT_KEYS: usize = 3;

/// 多段ソートの指定（#1462）。先頭が主キー、以降が副キーで、各キーは `(基準, 降順か)` の組。
/// 主キーは常に 1 つある。
///
/// 固定長配列で持つので `Copy`（ジョブ・メッセージ・ビューの間を値で渡せる）。既定は
/// 名前昇順の単一キー（従来の既定ソートと同じ）。
#[derive(Copy, Clone, Debug)]
pub struct SortSpec {
    keys: [(SortRole, bool); MAX_SORT_KEYS],
    len: u8,
}

/// 有効な `keys()` だけで比較する（使われていない末尾の枠の値は等価性に影響させない）。
impl PartialEq for SortSpec {
    fn eq(&self, other: &Self) -> bool {
        self.keys() == other.keys()
    }
}

impl Eq for SortSpec {}

impl Default for SortSpec {
    fn default() -> Self {
        Self::single(SortRole::Name, false)
    }
}

impl SortSpec {
    /// 副キーを持たない単一キーの指定。
    pub fn single(role: SortRole, descending: bool) -> Self {
        Self {
            keys: [
                (role, descending),
                (SortRole::Name, false),
                (SortRole::Name, false),
            ],
            len: 1,
        }
    }

    /// 主キー（基準, 降順か）。
    pub fn primary(&self) -> (SortRole, bool) {
        self.keys[0]
    }

    /// 主キー + 副キーの全体（長さ 1..=[`MAX_SORT_KEYS`]）。
    pub fn keys(&self) -> &[(SortRole, bool)] {
        &self.keys[..self.len as usize]
    }

    /// 副キーだけ（無ければ空）。
    pub fn secondary(&self) -> &[(SortRole, bool)] {
        &self.keys[1..self.len as usize]
    }

    /// 主キーまたは副キーに `role` を含むか。
    pub fn contains(&self, role: SortRole) -> bool {
        self.keys().iter().any(|&(r, _)| r == role)
    }

    /// 主キーまたは副キーがメタデータロールか（#1385）。
    pub fn has_metadata_role(&self) -> bool {
        self.keys()
            .iter()
            .any(|&(r, _)| r.metadata_field().is_some())
    }

    /// 主キーの基準だけを `role` へ替える。副キーは消す（基準を替える操作の規則）。
    /// 主キーの向きは保つ。既に主キーが `role` なら何も変えない（副キーも残る）。
    pub fn with_primary_role(&self, role: SortRole) -> Self {
        let (cur, descending) = self.primary();
        if cur == role {
            return *self;
        }
        Self::single(role, descending)
    }

    /// 主キーの向きだけを替える。基準と副キーは保つ。
    pub fn with_primary_descending(&self, descending: bool) -> Self {
        let mut out = *self;
        out.keys[0].1 = descending;
        out
    }

    /// Ctrl+クリック相当の副キー操作。主キーの列なら主の向きを反転（副キー保持）、副キーの列なら
    /// 昇順→降順→解除の巡回、未使用の列なら昇順の副キーとして追加する。満杯（[`MAX_SORT_KEYS`]）
    /// なら最後の副キーを置き換える。
    pub fn toggled_secondary(&self, role: SortRole) -> Self {
        let (primary, descending) = self.primary();
        if primary == role {
            return self.with_primary_descending(!descending);
        }
        let len = self.len as usize;
        let mut out = *self;
        if let Some(pos) = (1..len).find(|&i| self.keys[i].0 == role) {
            if !self.keys[pos].1 {
                out.keys[pos].1 = true;
            } else {
                for i in pos..len - 1 {
                    out.keys[i] = out.keys[i + 1];
                }
                out.len -= 1;
            }
            return out;
        }
        if len < MAX_SORT_KEYS {
            out.keys[len] = (role, false);
            out.len += 1;
        } else {
            out.keys[MAX_SORT_KEYS - 1] = (role, false);
        }
        out
    }

    /// 副キーを全て消した指定（主キーはそのまま）。
    pub fn cleared_secondary(&self) -> Self {
        let (role, descending) = self.primary();
        Self::single(role, descending)
    }

    /// 副キーを config 文字列（`"<role>:asc"` / `"<role>:desc"`、
    /// `ViewProperties::sort_then`）にする。副キーが無ければ空。
    pub fn secondary_config_strs(&self) -> Vec<String> {
        self.secondary()
            .iter()
            .map(|&(role, descending)| {
                let dir = if descending { "desc" } else { "asc" };
                format!("{}:{dir}", role.as_config_str())
            })
            .collect()
    }

    /// 主キー（`role`, `descending`）と副キーの config 文字列から指定を組む。読めない要素と、
    /// 主キー・既出の基準との重複、[`MAX_SORT_KEYS`] を超える分は捨てる。
    pub fn from_config(role: SortRole, descending: bool, then: &[String]) -> Self {
        let mut spec = Self::single(role, descending);
        for entry in then {
            if spec.len as usize >= MAX_SORT_KEYS {
                break;
            }
            let Some((role_str, dir)) = entry.split_once(':') else {
                continue;
            };
            let Some(role) = SortRole::from_config_str(role_str) else {
                continue;
            };
            let descending = match dir {
                "asc" => false,
                "desc" => true,
                _ => continue,
            };
            if spec.contains(role) {
                continue;
            }
            spec.keys[spec.len as usize] = (role, descending);
            spec.len += 1;
        }
        spec
    }
}

/// イメージリストのアイコン参照（#898）。本体アイコン索引と、シェルが返すオーバーレイ索引
/// （ショートカットの矢印・OneDrive 等の同期状態バッジ）の対。
///
/// シェルの `SHGFI_OVERLAYINDEX` は 1 つの `iIcon` の上位 8bit へオーバーレイ索引を詰めて
/// 返すが、ビュー側がカスタム（SVG）イメージリストの目印に使う `CUSTOM_ICON_BASE`
/// （`1 << 24`）がちょうどその領域と重なる。生の `iIcon` を持ち回るとカスタムアイコンと
/// オーバーレイ索引 1 が区別できなくなるため、取得の時点で分解して保持する。
///
/// [`overlay`](Self::overlay) が 0（既定）ならオーバーレイ無し＝従来どおりの描画。
/// シェル由来のオーバーレイはベースアイコンへ合成して描くもので、アプリ独自の状態バッジ
/// （#479）が使う隅バッジ [`RowOverlay`] とは表示口が別（両立する）。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct IconRef {
    /// システム/カスタムイメージリストのアイコン索引（`iIcon`）。
    pub index: i32,
    /// シェルのオーバーレイ索引（1..=15）。0 はオーバーレイ無し。
    pub overlay: u8,
}

impl IconRef {
    /// オーバーレイを持たないアイコン参照。カスタム（SVG）アイコンや仮アイコンのように、
    /// そもそもシェルのオーバーレイが付き得ない経路で使う。
    pub const fn plain(index: i32) -> Self {
        Self { index, overlay: 0 }
    }
}

/// 行に重ねるオーバーレイ/バッジ 1 個の描画記述子（#887 拡張基盤）。
///
/// application 層に置き、Win32/GDI へ依存しない純粋な記述子とする。ビュー（renderer）が
/// [`kind`](Self::kind) と [`corner`](Self::corner) を解釈してアイコン枠の隅へ描く。
/// 状態オーバーレイ（#479）・フォルダー比較マーク（#861）は、[`RowDecorator`] 実装が
/// このリストを [`ItemRoles::overlays`] へ積むだけで表示できる。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RowOverlay {
    /// 何を描くか。
    pub kind: OverlayKind,
    /// アイコン枠のどの隅へ置くか。
    pub corner: OverlayCorner,
    /// このバッジが何を表すかの i18n メッセージ ID（`fl!` ではなく
    /// [`tr`](crate::infrastructure::i18n::tr) で動的解決する前提）。`None` はラベルを持たない。
    ///
    /// **色だけで意味を伝えないため**に持つ。丸の色は見分けられても何色が何を指すかは
    /// 説明が要るし、色を区別しづらい利用者には手掛かりが何も残らない。インフォチップ
    /// （#896）がここを読んで 1 行足す。
    pub label_key: Option<&'static str>,
}

/// [`RowOverlay`] の描画種別（#887）。まずは単色ドットのみ。新しい見た目（グリフ等）を足すときは
/// バリアントを追加し、renderer 側の描画 match に 1 アームを加えるだけでよい。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OverlayKind {
    /// 単色の丸バッジ。色は `0x00BB_GGRR`（Win32 `COLORREF` の生値）。フォルダー比較マーク
    /// （#861: 同一/差分/片側のみ）や汎用の状態マーク（#479）に使える。
    Dot { color: u32 },
}

/// [`RowOverlay`] を置くアイコン枠の隅（#887）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OverlayCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// 1 アイテムの表示ロール一式。ビューはこれを受け取って 1 行（または 1 ノード）を描画する。
///
/// 文字列フィールドはロケール依存の整形済みテキスト（`crate::fl!` 経由）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemRoles {
    /// 表示名（`FileItem.name`）。
    pub name: String,
    /// サイズ列のテキスト。ディレクトリは ` <dir>`、ファイルはカンマ区切りバイト数。
    pub size_text: String,
    /// 種別列のテキスト。`ParentDir` は空。
    pub type_text: String,
    /// 更新日時列のテキスト。`ParentDir` は空、未取得は `----`（`file-date-unknown`）。
    pub modified_text: String,
    /// 作成日時列のテキスト（#1500）。書式は `modified_text` と同じ。`ParentDir` は空。
    /// **作成日時を供給しない FS（S3・SFTP/FTP・書庫・Dropbox 等）では常に `----`** になる。
    pub created_text: String,
    /// 場所列のテキスト（#653）。検索結果（`search://`）表示時のみ、各項目の所在フォルダーを
    /// 検索起点 `base` 基準の相対パスで表す。通常のディレクトリ一覧・ツリーでは常に空。
    /// base 直下の項目は空（＝検索起点そのもの）。
    pub location_text: String,
    /// タグ列のテキスト（#1317）。付いているタグの名前を定義順に `, ` で連ねたもの。
    /// タグが無い項目・タグ機能が無効なときは空。
    ///
    /// `FileItem` から導けない（データソースが FS の外にある）ので、基本ロールを組む
    /// `file_item_roles` ではなく [`RowDecorator`] が埋める。バッジと同じ表から引くため、
    /// 「バッジは出ているのに列は空」という食い違いは起きない。
    pub tags_text: String,
    /// 列挙直後に表示する仮アイコン（システムイメージリストの iIcon）。オーバーレイは持たない。
    /// 実アイコンは [roles_updater](crate::application::roles_updater) が非同期に差し替え、
    /// そこで初めてシェルのオーバーレイ索引（#898）が入る。
    pub icon: IconRef,
    /// ディレクトリ（`Directory` / `ParentDir`）か。
    pub is_dir: bool,
    /// ツリー表示時のインデント階層。フラットリストでは常に 0。
    pub level: u16,
    /// 子を展開し得るノードか（ツリー表示時のみ意味を持つ）。
    pub expandable: bool,
    /// 現在展開されているか（ツリー表示時のみ意味を持つ）。
    pub expanded: bool,
    /// 名前（ラベル）の文字色の上書き（#887 拡張基盤）。`None` は既定パレット（`palette.text`）。
    /// 色は `0x00BB_GGRR`（Win32 `COLORREF` の生値）。拡張子別色分け（#865）等の
    /// [`RowDecorator`] がここへ色を入れると、List/Grid 双方の renderer がその色でラベルを描く。
    ///
    /// **効くのは名前だけ**で、詳細表示のサイズ・種類・更新日時といった他の列や、チェックボックス /
    /// 展開トグルには及ばない（行全体を染めると一覧が読みにくく、操作部品の状態も誤って伝わる）。
    /// 行そのものの状態を表したいときは [`dimmed`](Self::dimmed) を使う。
    pub text_color: Option<u32>,
    /// **更新日時列**の文字色の上書き（#1416）。`None` は他の列と同じ既定色。
    /// 色は `0x00BB_GGRR`（Win32 `COLORREF` の生値）。
    ///
    /// [`text_color`](Self::text_color) と別のフィールドにしてあるのは、経過時間の色分けが
    /// 拡張子別色分け（#865）や偽装名の警告（#1372）と**同じ行で同時に出る**ため。1 つの
    /// `text_color` を共有すると、どちらか一方が静かに消えるか、名前と更新日時が同じ色に
    /// 染まって「どちらの軸の色か」が読めなくなる。
    ///
    /// **効くのは更新日時列だけ**で、作成日時列（#1500）や他の列には及ばない。列を持たない
    /// グリッド表示では出ない（適用先の列そのものが無い）。
    pub modified_color: Option<u32>,
    /// **作成日時列**（#1500）の文字色の上書き（#1438）。`None` は他の列と同じ既定色。
    /// 色は `0x00BB_GGRR`（Win32 `COLORREF` の生値）。
    ///
    /// 帯の色表そのものは [`modified_color`](Self::modified_color) と共用するが、**フィールドは
    /// 分ける**。同じ行で更新日時と作成日時の帯が違うのは普通（作ってから何度も直したファイル）で、
    /// 1 つのフィールドを共有すると後から入れたほうが前を消す。設定でも別々に切れる。
    pub created_color: Option<u32>,
    /// 行に重ねるオーバーレイ/バッジのリスト（#887 拡張基盤）。既定は空。状態オーバーレイ（#479）・
    /// フォルダー比較マーク（#861）等の [`RowDecorator`] が記述子を積むと renderer が隅へ描く。
    pub overlays: Vec<RowOverlay>,
    /// 薄表示（Explorer の `LVIS_CUT` 相当）にするか（#872）。クリップボードへ切り取り中の項目を
    /// [`RowDecorator`] が `true` にすると、renderer はアイコンを半透明・ラベルをグレーで描く。
    /// クリップボード内容が変わると解除される。既定 `false`（無装飾）。
    pub dimmed: bool,
}

/// 行の描画属性（テキスト色・オーバーレイ）を後付けで解決する拡張点（#887）。
///
/// 列挙結果から作った基本 [`ItemRoles`] に対し、拡張子・状態・比較結果などデータソースが
/// 列挙とは別軸にある装飾を上書きするための seam。拡張子別色分け（#865）・状態オーバーレイ
/// （#479）・フォルダー比較マーク（#861）は、この trait を 1 つ実装して
/// [`FileItemModel::set_decorators`] で差し込むだけで List/Grid の描画へ反映される。
/// 既定（デコレータ未設定）では [`ItemRoles`] は無装飾のまま＝現行描画と完全一致する。
///
/// **性能上の注意**: [`decorate`](Self::decorate) は `roles_for` 経由で `data()` が呼ばれるたびに
/// 走る。`data()` は可視行ごと・再描画ごとに呼ばれるため、装飾は軽量に保つこと。拡張子→色のような
/// 純関数はそのままでよいが、外部ルックアップ（タグ DB・比較結果・状態監視）を伴う実装は、
/// 安定 ID（source index 等）をキーに事前計算した結果を参照するだけに留め、`decorate` 内で
/// 同期 I/O や重い計算を行わないこと。
pub trait RowDecorator: Send + Sync {
    /// `item` に対応する `roles` の `text_color` / `modified_color` / `created_color` /
    /// `overlays` / `dimmed` を必要に応じて埋める。
    /// 何もしなければ既定の描画（単色・オーバーレイ無し・非薄表示）になる。可視行ごと・再描画ごとに
    /// 呼ばれるため軽量に保つこと（詳細はトレイトのドキュメント参照）。
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles);

    /// [`decorate`](Self::decorate) に、一覧モデルが全件走査で載せた**メタデータの走査済みの値**
    /// （#2578。未走査・値なしは `None`）を添えて呼ぶ。メタデータ条件のタグ自動付与ルールの
    /// ように値で装飾を変える実装だけが上書きする。既定は値を捨てて `decorate` へ委譲する。
    /// モデルの描画経路（`roles_for`）はこちらを呼ぶ。同期 I/O をしないこと（`decorate` と同じ）。
    fn decorate_with_metadata(
        &self,
        item: &FileItem,
        _metadata: Option<&MetadataSortValues>,
        roles: &mut ItemRoles,
    ) {
        self.decorate(item, roles);
    }
}

/// ビューに供給するデータソースの抽象。
///
/// インデックスは表示順（ソート適用後）の 0 始まり連番。ビューはこのインデックスだけで
/// アイテムを参照し、元データ（`FileItem` 等）の格納形式を知らない。
pub trait ItemModel {
    /// 表示アイテム数。
    fn count(&self) -> usize;

    /// 表示順 `index` のアイテムの表示ロールを返す。範囲外なら `None`。
    fn data(&self, index: usize) -> Option<ItemRoles>;

    /// 表示順 `index` に対応する元の `FileItem` を借用で返す。範囲外なら `None`。
    /// ディレクトリ一覧の単一ソース化 (#625) で、消費側が表示 index から
    /// ドメインオブジェクトを引くための入口。フラットモデルが実装し、ツリー等の既定は `None`。
    fn item_at(&self, _index: usize) -> Option<&FileItem> {
        None
    }

    /// 表示 `index` の行の、メタデータの走査状態つきの値（#2578）。パターン一括マークが
    /// メタデータ条件を評価するために引く。持たないモデル（ツリー等）は `None`。
    fn metadata_at(&self, _index: usize) -> Option<&MetadataKey> {
        None
    }

    /// 即時フィルター（#642）を無視して全アイテムを走査する（#861 フォルダー比較）。
    ///
    /// 「今表示されている行」ではなく「そのフォルダーに実在する項目」を必要とする消費側の
    /// ための入口。比較の相手側をフィルター後の一覧で見ると、隠れているだけの項目が「相手側に
    /// 無い」と判定され、そのまま差分コピーへ進んでしまう。
    ///
    /// 既定はフィルター非対応（ツリー・テストスタブ）につき可視分の走査と同じ。フラットモデル
    /// だけがフィルター前の表示順（`order`）を直接辿る。
    fn for_each_unfiltered(&self, f: &mut dyn FnMut(&FileItem)) {
        for index in 0..self.count() {
            if let Some(item) = self.item_at(index) {
                f(item);
            }
        }
    }

    /// [`for_each_unfiltered`](Self::for_each_unfiltered) に安定 ID（source index）を添えた版（#1385）。
    /// 全件走査はフィルターで隠れた行にも値を載せる必要がある（並びはフィルターと無関係な
    /// モデル全体の順序）。既定はフィルター非対応につき可視分を安定 ID つきで辿る。
    fn for_each_unfiltered_with_id(&self, f: &mut dyn FnMut(usize, &FileItem)) {
        for index in 0..self.count() {
            if let (Some(id), Some(item)) = (self.stable_id(index), self.item_at(index)) {
                f(id, item);
            }
        }
    }

    /// 現在のソートロール（多段ソートでは主キーの基準）。
    fn sort_role(&self) -> SortRole;

    /// ソートロールを設定し、表示順を再構築する。
    fn set_sort_role(&mut self, role: SortRole);

    /// 現在のソートが降順か（多段ソートでは主キーの向き）。昇順の既定（ツリー・テストスタブ）は
    /// 常に `false`。
    fn descending(&self) -> bool {
        false
    }

    /// 現在のソート指定（主キー + 副キー, #1462）。多段ソートをサポートしない実装
    /// （ツリー・テストスタブ）は主キーだけの単一指定を返す。
    fn sort_spec(&self) -> SortSpec {
        SortSpec::single(self.sort_role(), self.descending())
    }

    /// ソート指定を設定し、表示順を再構築する。降順・副キーをサポートしない実装
    /// （ツリー・テストスタブ）は主キーの基準のみ適用する。
    fn set_sort(&mut self, spec: SortSpec) {
        self.set_sort_role(spec.primary().0);
    }

    /// 名前を自然順（連番を数値として比較, #1357）で並べるかを切り替え、表示順を再構築する。
    /// 表示順が変わり得るときだけ `true`（＝呼び出し側は選択の追従と再描画が要る）。
    ///
    /// 既定は no-op の `false`。設定ダイアログでの切り替えを反映する経路が使うもので、
    /// 名前で並べ替えないテストスタブには関係がない。
    fn set_natural_sort(&mut self, _natural: bool) -> bool {
        false
    }

    /// 背景ソート（#540 Phase 2b 経路B）用のスナップショットを返す。フラットモデルのみ `Some`。
    /// 既定は `None`（背景ソート非対応＝ツリー・テストスタブは同期ソートのまま）。
    fn sort_snapshot(&self) -> Option<SortSnapshot> {
        None
    }

    /// 背景ソートが算出した新しい表示順を適用する（#540 Phase 2b 経路B）。
    /// 既定は同期 [`set_sort`](Self::set_sort) へフォールバック（`order` を無視して再ソート）。
    fn apply_sorted_order(&mut self, spec: SortSpec, order: Vec<usize>) {
        let _ = order;
        self.set_sort(spec);
    }

    /// グループ化に使うロール。未グループ化なら `None`。
    fn group_role(&self) -> Option<SortRole> {
        None
    }

    /// グループ化の基準を設定し、可視 index 列を作り直す（#880）。`None` でグループ化を解除する。
    /// グループ化に対応しない実装（ツリー・テストスタブ）は既定の no-op。
    fn set_group_role(&mut self, _role: Option<SortRole>) {}

    /// 現在のグループ境界（#880）。表示順に並んだグループの一覧で、先頭の `..` はどのグループにも
    /// 含まれない（[`leading_ungrouped`](Self::leading_ungrouped) 参照）。グループ化していないとき、
    /// および非対応の実装では空。
    ///
    /// ビュー（`Layouter` / renderer）が可視行の幾何とヘッダー描画のたびに引くため、
    /// 参照を返して割り当てを起こさない。
    fn group_spans(&self) -> &[GroupSpan] {
        &[]
    }

    /// 可視 index 列の先頭にある「どのグループにも属さない行」の数（#880）。`..`（`ParentDir`）が
    /// あれば 1、無ければ 0。グループ化していないときは 0。
    fn leading_ungrouped(&self) -> usize {
        0
    }

    /// [`group_spans`](Self::group_spans) の `group_index` 番目のグループの折りたたみを反転する
    /// （#880）。可視 index 列が変わったら `true`（＝ビューは件数と幾何を作り直す）。範囲外や
    /// 非対応の実装では `false`。
    fn toggle_group_collapsed(&mut self, _group_index: usize) -> bool {
        false
    }

    /// 表示順 `index` のアイテムが展開されているか。
    fn is_expanded(&self, index: usize) -> bool;

    /// 表示順 `index` のアイテムの展開状態を設定する。
    fn set_expanded(&mut self, index: usize, expanded: bool);

    // ---- 安定キー（source index）変換（#548 差分更新）----
    //
    // ビューの解決済みアイコン (`icon_overrides`) や roles_updater の resolved/in_flight を、
    // 差分で表示 index がずれても誤適用しないよう「安定 ID」で扱うための変換。フラットモデルは
    // source index（アリーナ ID）を、ツリーは既定（表示 index 恒等）を返す（ツリーは別途 node
    // ハンドルと `data()` 畳み込みで解決アイコンを保持するため icon_overrides を使わない）。

    /// 表示順 `index` の安定 ID を返す。フラットモデルは source index、既定は `index` 恒等。
    fn stable_id(&self, index: usize) -> Option<usize> {
        Some(index)
    }

    /// 安定 ID `id` の現在の表示順 index を返す。フラットモデルのみ実装、既定は `None`。
    fn visible_index_of(&self, _id: usize) -> Option<usize> {
        None
    }

    /// 即時フィルター（#642）が有効か。フィルター可能な実装（フラットモデル）のみ `true` を返し得る。
    fn is_filtered(&self) -> bool {
        false
    }

    /// 即時フィルターがメタデータ条件を持ち、まだ走査していない項目があるか（#2572）。真の間は
    /// フィルターの結果が確定していない（未走査は隠れている）。
    fn filter_awaits_metadata(&self) -> bool {
        false
    }

    /// 即時フィルターがメタデータを読むか（#2572）。真なら全件走査の結果を待って評価する。
    fn filter_reads_metadata(&self) -> bool {
        false
    }

    /// このモデルが「場所」列（#653）を持つか。検索起点 `base` を持つ検索結果モデルのみ `true`。
    /// ビュー（`ItemListView::set_model`）はこれを見て Location 列の有無を自動で切り替える。
    /// 既定は `false`（通常のディレクトリ一覧・ツリー）。
    fn has_location(&self) -> bool {
        false
    }

    /// フィルターを無視した全アイテム数（`..`（ParentDir）を除く）。状態バーの「N / M 件」表示の
    /// 分母 M に使う（#642）。既定はフィルター非対応につき可視件数（[`count`](Self::count)）と同じ。
    fn total_count(&self) -> usize {
        self.count()
    }

    // ---- ツリー遅延 populate のフック（フラットモデルは既定で no-op）----
    //
    // ビューはモデルを `Box<dyn ItemModel>` として 1 つだけ所有するため、ツリーの遅延ロードに
    // 必要な最小限の操作を本 trait に置く。`node` は展開しても不変な不透明ハンドル
    // （[`TreeItemModel`](crate::application::tree_item_model) ではアリーナ index）で、可視順
    // `index` がソートやスクロールで変わっても非同期完了を正しいノードへ反映できる。

    /// ツリー表示時、表示順 `index` が「展開済みだが子未ロード」なら子取得に使う安定ハンドルを返す。
    /// フラットモデルは常に `None`。
    fn pending_load(&self, _index: usize) -> Option<usize> {
        None
    }

    /// ノードハンドル `node`（[`pending_load`](Self::pending_load) が返した値）の子取得に使うパス。
    fn node_load_path(&self, _node: usize) -> Option<std::path::PathBuf> {
        None
    }

    /// ノードハンドル `node` へ遅延取得した子 `children` を取り付ける（フラットモデルは no-op）。
    fn set_children(&mut self, _node: usize, _children: Vec<FileItem>) {}

    // ---- ツリー専用の node ハンドル API へのダウンキャスト（フラットモデルは `None`）----
    //
    // ビューは `Box<dyn ItemModel>` を 1 つ所有するため、ツリーモードで
    // [`TreeItemModel`](crate::application::tree_item_model::TreeItemModel) の node ハンドル
    // 操作（root_nodes / set_node_children / set_node_icon 等）を呼ぶには具象へ降りる必要がある。
    // トレイトを多数のツリー専用メソッドで汚さないよう、ここでは 2 つの down-cast だけ提供する。

    /// ツリーモデルなら `&TreeItemModel` を返す（フラットモデルは `None`）。
    fn as_tree(&self) -> Option<&crate::application::tree_item_model::TreeItemModel> {
        None
    }

    /// ツリーモデルなら `&mut TreeItemModel` を返す（フラットモデルは `None`）。
    fn as_tree_mut(&mut self) -> Option<&mut crate::application::tree_item_model::TreeItemModel> {
        None
    }

    /// フラットモデルなら `&mut FileItemModel` を返す（ツリーモデルは `None`）。
    /// ビューの `apply_diff` が変更系メソッド（insert/remove/update/rename）を呼ぶための down-cast (#548)。
    fn as_flat_mut(&mut self) -> Option<&mut FileItemModel> {
        None
    }

    /// フラットモデルなら `&FileItemModel` を返す（ツリーモデルは `None`）。
    /// [`paths_under`](FileItemModel::paths_under) など読み取り専用の down-cast 用（#2250）。
    fn as_flat(&self) -> Option<&FileItemModel> {
        None
    }
}

/// 1 アイテムの事前計算済みソートキー。比較ごとに `name.to_lowercase()` や
/// `extension().to_ascii_lowercase()` を再アロケートするのを避けるため、モデル構築・差分挿入時に
/// アイテムにつき 1 回だけ生成してキャッシュする（#540）。`order` の再ソート・差分挿入の二分探索は
/// 全てこのキー同士の比較 ([`key_cmp`]) で行う。
#[derive(Clone, Debug)]
pub(crate) struct SortKey {
    /// `..`（`ParentDir`）か。常に先頭へ置くための最優先キー。
    is_parent: bool,
    /// ディレクトリ（`Directory` / `ParentDir`）か。ファイルより前に置く。
    is_dir: bool,
    /// 小文字化した表示名。`Name` ロールと全ロール共通の同値タイブレーク、および即時フィルター
    /// （#642）の照合に使う。
    name_lower: String,
    /// 自然順（#1357）が有効なときだけ持つ名前の照合キー。`Some` なら `Name` ロールと
    /// タイブレークはこのバイト列で比較する。
    ///
    /// `None`（自然順 OFF）では `name_lower` をそのまま比較するので、並びもキーの
    /// メモリ量も #1357 以前と完全に一致する——「大量件数では切って速度を取る」という
    /// 逃げ道を、実際にコストの掛からない形で残すため。
    ///
    /// 1 つのモデル内では全キーが同じ側になる（[`FileItemModel::natural`] で作るため）。
    name_natural: Option<Box<[u8]>>,
    /// 小文字化した拡張子（無ければ `None`）。`Type` ロールに使う。
    ext_lower: Option<OsString>,
    /// サイズ。`Size` ロールに使う。
    size: u64,
    /// オンデマンドで計算した配下の合計サイズ（#39 / #1426）。`Some` なら `Size` ロールは
    /// `size` の代わりにこちらで比較する。フォルダーの `size` は列挙では常に 0 なので、
    /// これが無いと計算済みのフォルダーもサイズ列で並べ替えると 0 バイト扱いのまま並ぶ。
    ///
    /// [`from_item`](SortKey::from_item) は必ず `None` で作る。差分適用（`update_item` /
    /// `rename_item`）はキーを作り直すため計算値がここで落ちるが、それが正しい——中身が
    /// 変わった時点で合計は陳腐化しており、ビュー側の `cell_overrides`（サイズ列の表示）も
    /// 同じ差分で破棄される。
    measured_size: Option<u64>,
    /// 更新日時。`ModifiedTime` ロールに使う。
    mtime: Option<SystemTime>,
    /// 作成日時。`CreatedTime` ロールに使う（#1500）。
    ///
    /// キーはアイテムにつき 1 回だけ作られロール切替では作り直さないので、`mtime` と両方持つ
    /// 必要がある（10 万件で +1.6MB 程度）。供給しない FS では全件 `None`。
    ctime: Option<SystemTime>,
    /// メタデータ列（#1385）の値。`Metadata` ロールが使う。
    metadata: MetadataKey,
}

/// メタデータの走査状態つきの値（#1385）。「まだ読んでいない」と「読んだが値が無い」を区別する
/// （走査対象の選別に要る）。比較上はどちらも「値なし」。
#[derive(Clone, Debug)]
pub enum MetadataKey {
    /// 未走査。
    Unscanned,
    /// 走査済み。値が無ければ `None`。
    Scanned(Option<MetadataSortValues>),
}

impl MetadataKey {
    /// 未走査か。
    pub(crate) fn is_unscanned(&self) -> bool {
        matches!(self, MetadataKey::Unscanned)
    }

    /// 値（未走査・値なしは `None`）。
    pub(crate) fn value(&self) -> Option<&MetadataSortValues> {
        match self {
            MetadataKey::Scanned(Some(m)) => Some(m),
            _ => None,
        }
    }
}

/// 表示中の（`..` 以外の）行に、メタデータが未走査の項目があるか（#2578）。パターン一括マークが
/// メタデータ条件を評価する前に走査を待つべきかの判定。`metadata_at` を持たないモデルは偽。
pub fn has_unscanned_visible_row(model: &dyn ItemModel) -> bool {
    (0..model.count()).any(|index| {
        model
            .metadata_at(index)
            .is_some_and(MetadataKey::is_unscanned)
            && model
                .item_at(index)
                .is_some_and(|item| item.file_type != FileType::ParentDir)
    })
}

impl SortKey {
    /// `FileItem` からソートキーを 1 回だけ生成する。`natural` はそのモデルの自然順設定
    /// （#1357）。同一モデル内では必ず同じ値を渡すこと。
    fn from_item(item: &FileItem, natural: bool) -> Self {
        let name_lower = item.name.to_lowercase();
        let name_natural = natural.then(|| name_sort::natural_key(&name_lower));
        Self {
            is_parent: item.file_type == FileType::ParentDir,
            is_dir: item.is_dir(),
            name_lower,
            name_natural,
            ext_lower: item.path.extension().map(|e| e.to_ascii_lowercase()),
            size: item.size,
            measured_size: None,
            mtime: item.last_modified,
            ctime: item.created,
            // ファイル以外は走査しても値が無いので、最初から走査済み（走査対象から外す）。
            // 差分で作り直した行は `Unscanned` に戻り、古い値で並ばない。
            metadata: if item.file_type == FileType::File {
                MetadataKey::Unscanned
            } else {
                MetadataKey::Scanned(None)
            },
        }
    }

    /// `Size` ロールの比較に使う値。計算済みフォルダーサイズ（#1426）があればそれを、
    /// 無ければ列挙が返したサイズを使う（未計算のフォルダーは従来どおり 0）。
    fn effective_size(&self) -> u64 {
        self.measured_size.unwrap_or(self.size)
    }

    /// 名前で比較する。自然順（#1357）が有効なら照合キー、無効なら小文字名そのもの。
    ///
    /// 片方だけが照合キーを持つ組み合わせは 1 つのモデル内では起きない（キーはモデルの
    /// `natural` で一括生成する）。万一混ざったときは小文字名で比べて全順序を保つ。
    fn name_cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (&self.name_natural, &other.name_natural) {
            (Some(a), Some(b)) => a.cmp(b),
            _ => self.name_lower.cmp(&other.name_lower),
        }
    }
}

/// パス索引（#2250）の候補キー。**パス同一性で等しい 2 つのパスは必ず同じキーになる**
/// （逆は成り立たない——同じキーの候補は `same_path` で確かめる）。
///
/// 大文字へ畳んだ列はキーにしない（`path_identity` の方針：大文字化 API の一致はファイル名の
/// 同一性の保証でない）。代わりに、**大文字小文字を持ちうるコードユニットをすべて同じ埋め草に
/// 潰し**、大文字小文字を持たない ASCII（数字・区切り・記号）だけを残す。序数の大文字小文字
/// 非区別の比較はコードユニットごとの対応なので長さは保たれ、大文字小文字を持たない ASCII は
/// 他のどの文字とも同一視されない。英字と非 ASCII（`ı` → `I` のように ASCII の英字と同一視
/// されうるものを含む）は区別しないので、キーが割れることはない。
fn path_candidate_key(path: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .map(|u| {
            if u < 0x80 && !(u as u8).is_ascii_alphabetic() {
                u
            } else {
                0
            }
        })
        .collect()
}

/// 索引（あれば）へ `arena_id` の行を足す。`append_items` がフィールド単位の借用で呼べるよう、
/// `&mut self` を取らない形で置く。
fn index_insert_into(
    index: &mut Option<std::collections::HashMap<Vec<u16>, Vec<usize>>>,
    items: &[FileItem],
    arena_id: usize,
) {
    if let Some(index) = index {
        index
            .entry(path_candidate_key(&items[arena_id].path))
            .or_default()
            .push(arena_id);
    }
}

/// 2 つの事前計算済みキーを `spec` で比較する。`order` のソートと、差分挿入時の
/// 二分探索による挿入点決定で共用する。`..`（`ParentDir`）を常に先頭、ディレクトリを
/// ファイルより前に置き、続けて `spec` の各キーを順に、そのキーの向きで比較する（#1462）。
/// 全キーが同値なら名前（小文字）で安定化し、その向きは主キーに従う。降順はロール比較＋
/// 名前タイブレークの並びだけを反転する（`..` 先頭・ディレクトリ優先のグルーピングは
/// Explorer 同様に維持する）。単一キーの結果は旧 `item_cmp` と完全一致。
fn key_cmp(a: &SortKey, b: &SortKey, spec: &SortSpec) -> std::cmp::Ordering {
    // `ParentDir` は常に先頭（昇順/降順に依らない）。
    if a.is_parent != b.is_parent {
        return b.is_parent.cmp(&a.is_parent);
    }
    // ディレクトリをファイルより前に（昇順/降順に依らない）。
    if a.is_dir != b.is_dir {
        return b.is_dir.cmp(&a.is_dir);
    }
    for &(role, descending) in spec.keys() {
        let ord = match role {
            SortRole::Name => a.name_cmp(b),
            SortRole::Size => a.effective_size().cmp(&b.effective_size()),
            SortRole::ModifiedTime => a.mtime.cmp(&b.mtime),
            SortRole::CreatedTime => a.ctime.cmp(&b.ctime),
            SortRole::Type => a.ext_lower.cmp(&b.ext_lower),
            SortRole::Metadata(field) => {
                // 値なしは向きに依らず末尾。向きの反転は両方に値がある場合の結果だけに掛け、
                // 「有無」の順は反転しない。両方空なら次のキーへ。有無は**このフィールド**で
                // 見る（項目が他のメタデータを持つかではない。タイトルだけの MP3 は撮影日時では空）。
                let present_a = a.metadata.value().filter(|v| v.has(field));
                let present_b = b.metadata.value().filter(|v| v.has(field));
                match (present_a, present_b) {
                    (Some(x), Some(y)) => {
                        let ord = cmp_field(field, x, y).unwrap_or(std::cmp::Ordering::Equal);
                        if ord.is_ne() {
                            return if descending { ord.reverse() } else { ord };
                        }
                        continue;
                    }
                    (Some(_), None) => return std::cmp::Ordering::Less,
                    (None, Some(_)) => return std::cmp::Ordering::Greater,
                    (None, None) => continue,
                }
            }
        };
        if ord.is_ne() {
            return if descending { ord.reverse() } else { ord };
        }
    }
    // 全キーが同値なら名前で安定化（向きは主キーに従う）。
    let ord = a.name_cmp(b);
    if spec.primary().1 { ord.reverse() } else { ord }
}

/// `order`（source index 列）を事前計算済み `keys` で `spec` に整列する。
/// [`FileItemModel::refresh_order`] と背景ソートジョブ ([`SortSnapshot::into_sorted_order`]) で共用する。
fn sort_order(keys: &[SortKey], order: &mut [usize], spec: &SortSpec) {
    order.sort_by(|&a, &b| key_cmp(&keys[a], &keys[b], spec));
}

/// 背景ソート（#540 Phase 2b 経路B）のために [`FileItemModel`] から切り出した不変スナップショット。
///
/// ビュー（UI スレッド）がモデルから O(1) で取得し（`keys` は `Arc` 共有、`order` のみ複製）、
/// `SortJob`（ワーカースレッド）へ渡す。ワーカーは [`into_sorted_order`](Self::into_sorted_order) で
/// 新しい表示順 `order` を計算して返し、UI スレッドが [`FileItemModel::apply_sorted_order`] で適用する。
/// 内部の [`SortKey`] は不透明（フィールド非公開）で、層をまたいでも比較ロジックは本モジュールに閉じる。
pub struct SortSnapshot {
    keys: Arc<Vec<SortKey>>,
    order: Vec<usize>,
}

impl SortSnapshot {
    /// スナップショットを `spec` で整列した新しい表示順 `order` を返す。
    /// ワーカースレッドで実行する想定（重い `sort` を UI スレッドから外す）。
    pub(crate) fn sorted_order(&self, spec: SortSpec) -> Vec<usize> {
        let mut order = self.order.clone();
        sort_order(&self.keys, &mut order, &spec);
        order
    }
}

/// 一覧を表示順（既定ロール `Name`: `..` 先頭・ディレクトリ優先・名前 case-insensitive）へ
/// 整列する。差分挿入 [`FileItemModel::insert_item`] の二分探索前提（`order` が [`key_cmp`] 順に
/// ソート済み）を満たすため、列挙直後（[`FileItemModel`] を構築する直前）に呼ぶ。ローカル FS の
/// `list_directory` は `FindFirstFileW` の列挙順（ディレクトリ・ファイル混在）をそのまま返すため、
/// ここで正規化する。アーカイブ / クラウドは自前で整列済みだが、ここで再整列しても結果は同値。
///
/// 既定ロール（`Name`）の整列は `(!is_parent, !is_dir, 名前の照合キー)` の辞書順と一致するため、
/// 比較ごとに `to_lowercase()` を再アロケートせず、アイテムにつき 1 回だけキーを生成する
/// `sort_by_cached_key` で整列する（#540）。
///
/// 自然順（#1357）の有無は [`name_sort::natural_sort_enabled`] から読む。ここと
/// [`FileItemModel`] が別々にフラグを受け取ると、両者が食い違ったときに差分挿入の二分探索の
/// 前提（`order` が現在の比較関数で整列済み）が静かに壊れるため、単一のソースから読む。
///
/// **使ったモードを返す。** ワーカーで整列してから UI がモデルを作るまでの間に設定が
/// 切り替わり得るため、呼び出し側は戻り値を運んで受け取り時点の設定と突き合わせられる
/// （`PreparedListing::sorted_natural`）。ここで読んだ値をそのまま返すので、突き合わせ用に
/// フラグを読み直して食い違う余地は無い。
pub fn sort_in_display_order(items: &mut [FileItem]) -> bool {
    let natural = name_sort::natural_sort_enabled();
    items.sort_by_cached_key(|item| {
        // 先頭ほど小さいキー: `..` → ディレクトリ → 名前順。`!` で「先頭=false=0」に揃える。
        (
            item.file_type != FileType::ParentDir,
            !item.is_dir(),
            name_sort::name_sort_key(item.name.to_lowercase(), natural),
        )
    });
    natural
}

/// `FileItem` 列を `ItemModel` として具象化する。
///
/// `items` は **追加専用のアリーナ**で、各エントリの位置（source index）はモデルの生存期間中
/// 変わらない安定 ID として機能する。表示順は `order`（生存中の source index 列）で表し、
/// 既定は恒等（入力順を保存）。入力は列挙チョークポイントが [`sort_in_display_order`] で既定
/// ロール（`Name`: `..` 先頭・ディレクトリ優先・名前順）に整列済みとし、その並びをそのまま
/// 維持する。`set_sort_role` を呼んだときだけ並べ替える。
///
/// 差分更新（#538）では [`insert_item`](Self::insert_item) /
/// [`remove_item`](Self::remove_item) / [`update_item`](Self::update_item) /
/// [`rename_item`](Self::rename_item) で `order` をソート規則に従って維持する。削除は
/// `order` からの除去のみで、`items` のエントリは tombstone として残す（source index を
/// 安定に保つため再利用しない）。これにより View / `roles_updater` 側は source index を
/// 安定キーとして解決済みアイコン等を index ずれなく追従できる。
///
/// **不変条件**: `order` は常に `self.sort` のロールで [`item_cmp`] 順にソート済み。
/// [`new`](Self::new) に渡す入力は既定ロール（`Name`）で整列済みであることを前提とする
/// （FS / ジョブ層がそう整列する）。差分挿入の二分探索はこの不変条件に依存する。
pub struct FileItemModel {
    /// 追加専用アリーナ。削除されたエントリは tombstone として残る（`order` から外すだけ）。
    items: Vec<FileItem>,
    /// `items` と並列の事前計算済みソートキー（source index で添字）。比較ごとの
    /// `to_lowercase()` 再アロケートを避けるため、アイテム追加・置換時に同期更新する（#540）。
    /// 背景ソート（#540 Phase 2b 経路B）へ O(1) でスナップショット共有するため `Arc`。
    /// 差分での変更は `Arc::make_mut`（共有中＝背景ソート実行中のみ全件クローン、稀な競合）。
    keys: Arc<Vec<SortKey>>,
    /// 表示順 → `items` の source index（生存中のもののみ）。
    order: Vec<usize>,
    /// 現在のソート指定（主キー + 副キー、#1462）。向きは各キーが持つ
    /// （#540 Phase 2: 列ヘッダー再クリックでトグル）。
    sort: SortSpec,
    /// 名前を自然順（連番を数値として比較）で並べるか（#1357）。
    ///
    /// 構築時に [`name_sort::natural_sort_enabled`] から読み、以後は**このモデルの**キー生成を
    /// 一貫させるために保持する（差分挿入で追加されるキーも同じ側で作る）。設定変更を
    /// 反映するには [`set_natural_sort`](Self::set_natural_sort) を呼ぶ。
    natural: bool,
    /// 展開済みアイテムの source index 集合（ツリー表示時に使用）。
    expanded: HashSet<usize>,
    /// 即時フィルター（#642 / #859 / #1356）。`None` はフィルター無効。trim 済みの入力と、
    /// それを解釈した条件（名前部は `NameMatcher` で大文字小文字無視・部分一致 or ワイルドカード
    /// マスクの全体一致、`type:` / `after:` / `before:` / `size:` / `attr:` はメタデータ条件）、
    /// フォルダーを照合から免除するか（`keep_dirs`）を持つ。`keep_dirs` は保持フィルター
    /// （#1347）用——保持はフォルダー移動をまたいで効くので、フォルダーが見えないと配下へ辿れない
    /// （#2229）。入力中の一時的な即時フィルターは `false` のままで従来どおりフォルダーも絞る。
    filter: Option<(String, ItemCondition, bool)>,
    /// 可視アイテムの表示順 source index 列。`None` は射影なし＝`order` をそのまま使う。
    ///
    /// 即時フィルター（#642）とグループ化（#880）の**合成結果**で、
    /// `order` → フィルターで絞る → グループのバケットごとに安定分配して畳んだ分を除く、の順に作る。
    /// フィルターだけのときは `order` のソート順がそのまま残り、`..`（ParentDir）は常に先頭に含まれる。
    view: Option<Vec<usize>>,
    /// グループ化の基準ロール（#880）。`None` はグループ化なし。
    group: Option<SortRole>,
    /// 折りたたみ中のグループキー集合（#880）。ロケール非依存のキーで持つため、言語を切り替えても
    /// 畳んだままになる。一覧を作り直す（＝別のモデルになる）と失われる。
    collapsed_groups: HashSet<GroupKey>,
    /// 現在のグループ境界（#880）。`group` が `None` のときは空。
    groups: Vec<GroupSpan>,
    /// `view` 先頭の非グループ行（`..`）の数（#880）。0 か 1。
    leading_ungrouped: usize,
    /// 検索結果（`search://`）として「場所」列を出すか（#653）。真のとき各項目の `data()` が
    /// [`FileItem::relative_dir`] を場所テキストとして返す。通常のディレクトリ一覧では偽
    /// （場所列なし）。
    ///
    /// 所在そのものは項目が持つ（#1303）。ここが持つのは**列を出すか**だけで、値の有無では
    /// 代用できない——起点直下しかヒットしない検索は全項目が `None` になるが、そのときも
    /// 列は（空欄で）出す。
    show_location: bool,
    /// 行の描画属性（色・オーバーレイ）を後付けで解決するデコレータ列（#887 拡張基盤）。空
    /// （既定）では無装飾＝現行描画と完全一致。切り取り薄表示（#872）・拡張子別色分け（#865）・
    /// 状態オーバーレイ（#479）・フォルダー比較マーク（#861）はここへ実装を並べるだけで
    /// List/Grid の描画に載る。
    ///
    /// 単一スロットでなく列なのは、装飾の軸（色・薄表示・オーバーレイ）が互いに独立で、
    /// 同時に 2 つ以上効かせたいため。1 つしか差せないと後から来た装飾が先客を追い出す。
    decorators: Vec<Arc<dyn RowDecorator>>,
    /// パスをキーにした差分（#2250）の索引。[`path_candidate_key`] → その鍵を持つ行の
    /// source index 列（`order` に生存しているものだけ）。**初めて引かれたときに作り**、以後は
    /// 所属を変える操作（追記・挿入・除去・置換）が保つ。`None` のままのモデル（通常のフォルダー
    /// 一覧）は何も払わない。
    ///
    /// **同一かどうかは Windows のパス同一性（[`path_identity::same_path`]、序数・大文字小文字
    /// 非区別）で決め、索引は候補を絞るだけ。** 行と監視イベントが同じ綴りとは限らない——
    /// Everything 経路の行はディスク上の綴り（`C:\Foo\a.txt`）、監視イベントは利用者が打った
    /// 起点の綴り（`in:C:\foo` → `C:\foo\a.txt`）から組まれる（PR#2274 レビュー P2）。完全一致の
    /// 索引ではこの 2 つを引き当てられず、削除が古い行を残し、更新が別の行を足す。逆に全行を
    /// `same_path` で走査すると大きな一覧で UI スレッドを止める（セルフレビュー medium）。
    ///
    /// [`path_identity::same_path`]: crate::infrastructure::path_identity::same_path
    path_index: Option<std::collections::HashMap<Vec<u16>, Vec<usize>>>,
}

impl FileItemModel {
    /// 入力順を保ったモデルを作る。差分 API（[`insert_item`](Self::insert_item) 等）を使う場合、
    /// 入力は既定ロール（`Name`）で [`sort_in_display_order`] により整列済みである必要がある
    /// （列挙チョークポイントが保証する）。`set_sort_role` のみ使う場合は任意順でよい。
    pub fn new(items: Vec<FileItem>) -> Self {
        Self::with_location(items, false)
    }

    /// 「場所」列を出すモデルを作る（#653）。`show_location` が真のとき、各項目の `data()` は
    /// [`FileItem::relative_dir`] を場所テキストとして返し、[`has_location`](ItemModel::has_location)
    /// が `true` を返す。検索結果（`search://`）表示で使う。偽は [`new`](Self::new) と同じ通常一覧。
    pub fn with_location(items: Vec<FileItem>, show_location: bool) -> Self {
        let len = items.len();
        // 自然順（#1357）は `sort_in_display_order` と同じソースから読む。両者が食い違うと
        // 「入力は自然順で整列済みなのにモデルは辞書順で二分探索する」形になり、差分挿入が
        // 静かにずれる（`insertion_point` の `debug_assert` が拾う）。
        let natural = name_sort::natural_sort_enabled();
        let keys = Arc::new(
            items
                .iter()
                .map(|item| SortKey::from_item(item, natural))
                .collect(),
        );
        Self {
            items,
            keys,
            order: (0..len).collect(),
            sort: SortSpec::default(),
            natural,
            expanded: HashSet::new(),
            filter: None,
            view: None,
            group: None,
            collapsed_groups: HashSet::new(),
            groups: Vec::new(),
            leading_ungrouped: 0,
            show_location,
            decorators: Vec::new(),
            path_index: None,
        }
    }

    /// 行の描画属性デコレータ（#887）を差し込む。以後 `data()` が返す [`ItemRoles`] は、基本ロールを
    /// 組んだ後に [`RowDecorator::decorate`] を**渡した順に**通す。切り取り薄表示（#872）・拡張子別
    /// 色分け（#865）・状態オーバーレイ（#479）・フォルダー比較マーク（#861）はこのメソッドで装飾器を
    /// 渡すだけで反映される。空の `Vec` を渡すと無装飾（現行描画）へ戻す。
    ///
    /// 同じ [`ItemRoles`] のフィールドを 2 つの装飾器が書くと**後勝ち**になる。互いに別の軸
    /// （色 / 薄表示 / オーバーレイ）を触る装飾器を並べる前提で、衝突する組み合わせを足すときは
    /// 順序が意味を持つことに注意する。
    pub fn set_decorators(&mut self, decorators: Vec<Arc<dyn RowDecorator>>) {
        self.decorators = decorators;
    }

    /// `order` が現在の `self.sort` で [`key_cmp`] 昇順に整列しているか（不変条件の検証用）。
    fn order_is_sorted(&self) -> bool {
        self.order
            .windows(2)
            .all(|w| key_cmp(&self.keys[w[0]], &self.keys[w[1]], &self.sort).is_le())
    }

    /// 元データのスライス。
    fn items(&self) -> &[FileItem] {
        &self.items
    }

    /// 表示順 `index` に対応する source index（安定 ID）を返す。範囲外なら `None`。
    /// フィルター有効時は可視ビュー（`view`）越しに、無効時は `order` から直接引く（#642）。
    fn source_index(&self, index: usize) -> Option<usize> {
        match &self.view {
            Some(view) => view.get(index).copied(),
            None => self.order.get(index).copied(),
        }
    }

    /// 即時フィルターの照合語を設定する（#642 / #1356）。`query` が空白のみ / `None` のときは
    /// 解除する。ソート順（`order`）は保ったまま該当分だけを `view` に集める。`..`（ParentDir）
    /// は照合語に依らず常に表示する（上位フォルダーへの移動導線を残すため）。
    ///
    /// 検索と同じトークン文法（`*.jpg size:>1MB type:file after:… before:… attr:hidden`）を
    /// [`ItemCondition::parse_for_listing`] で解釈する。名前部は `*` / `?` を含めばワイルドカードマスクの
    /// **全体一致**（#859, `*.txt` / `*.jpg;*.png`）、含まなければ従来どおりの部分一致——照合
    /// 規則はパターン一括マーク（#860）と共通の `NameMatcher` が持つ。`content:` / `empty:` /
    /// `tag:` は評価に I/O や走査が要るため、`in:` / `exclude:`（#1400）は検索の走査の範囲を
    /// 決めるトークンで一覧の 1 段には意味が無いため、黙って落とす（除外は効かない）。落とした結果
    /// 条件が 1 つも残らなければ未フィルター扱いにする（`content:x` だけの入力で全件が消える
    /// のを避けるため）。メタデータ条件（`width:` / `title:` …、#2572）は落とさず、全件走査
    /// （`MetadataScanJob`）で載った値で評価する。**未走査と値なしは不一致（隠す）**——満たすと
    /// 確認できないものは除外し、走査が済むと [`set_item_metadata`](Self::set_item_metadata) が
    /// 可視を組み直す。
    pub fn set_filter(&mut self, query: Option<&str>) {
        self.set_filter_impl(query, false);
    }

    /// [`set_filter`](Self::set_filter) と同じ文法だが、フォルダーを照合から免除して常に表示する
    /// （#1347 保持フィルター用、#2229）。`query` が空白のみ、または解釈後に条件が 1 つも残らなければ
    /// [`set_filter`](Self::set_filter)`(None)` と同じく未フィルター扱いにする。
    pub fn set_filter_keeping_dirs(&mut self, query: &str) {
        self.set_filter_impl(Some(query), true);
    }

    /// `set_filter` / `set_filter_keeping_dirs` の共通本体（#2229）。
    fn set_filter_impl(&mut self, query: Option<&str>, keep_dirs: bool) {
        self.filter = query.and_then(|q| {
            let trimmed = q.trim();
            if trimmed.is_empty() {
                return None;
            }
            let condition = ItemCondition::parse_for_listing(trimmed).condition;
            (!condition.is_empty()).then_some((trimmed.to_string(), condition, keep_dirs))
        });
        self.rebuild_view();
    }

    /// 現在の照合語（trim 済みの入力そのもの）。フィルター無効なら `None`（#642）。
    pub fn filter_query(&self) -> Option<&str> {
        self.filter.as_ref().map(|(text, _, _)| text.as_str())
    }

    /// フィルターが有効か（#642）。
    ///
    /// グループ化（#880）も同じ `view` を使うため、`view.is_some()` では代用できない。
    /// ここが真になるのは即時フィルターが掛かっているときだけで、ビューはこれを見て
    /// 「該当 0 件」のプレースホルダーを出す。
    pub fn is_filtered(&self) -> bool {
        self.filter.is_some()
    }

    /// 即時フィルターが有効で、その条件がメタデータを読むか（#2572）。
    pub fn filter_reads_metadata(&self) -> bool {
        self.filter
            .as_ref()
            .is_some_and(|(_, cond, _)| cond.reads_metadata())
    }

    /// メタデータを読むフィルターが、未走査の項目を待っているか（#2572）。真の間は未走査の行が
    /// 隠れているので、ビューは「該当 0 件」と断定せず走査中と分かる表示にできる。
    pub fn filter_awaits_metadata(&self) -> bool {
        self.filter_reads_metadata() && self.keys.iter().any(|k| k.metadata.is_unscanned())
    }

    /// グループ化の基準を設定する（#880）。`None` で解除。基準が変わると折りたたみ状態は
    /// 引き継げない（キーの意味が変わる）ので破棄する。
    pub fn set_group_role(&mut self, role: Option<SortRole>) {
        if self.group == role {
            return;
        }
        self.group = role;
        self.collapsed_groups.clear();
        self.rebuild_view();
    }

    /// 現在のグループ化基準（#880）。
    pub fn group_role(&self) -> Option<SortRole> {
        self.group
    }

    /// 現在のグループ境界（#880）。グループ化していなければ空。
    pub fn group_spans(&self) -> &[GroupSpan] {
        &self.groups
    }

    /// `view` 先頭の非グループ行（`..`）の数（#880）。
    pub fn leading_ungrouped(&self) -> usize {
        self.leading_ungrouped
    }

    /// `group_index` 番目のグループの折りたたみを反転する（#880）。可視 index 列が変わったら `true`。
    pub fn toggle_group_collapsed(&mut self, group_index: usize) -> bool {
        let Some(span) = self.groups.get(group_index) else {
            return false;
        };
        let key = span.key.clone();
        if !self.collapsed_groups.remove(&key) {
            self.collapsed_groups.insert(key);
        }
        self.rebuild_view();
        true
    }

    /// 即時フィルター（#642）だけを掛けた表示順。フィルター無効なら `None`（＝`order` 直参照）。
    /// `order` の並びをそのまま保って該当分だけを残すため、ソート順は維持される。
    fn filtered_order(&self) -> Option<Vec<usize>> {
        let keys = &self.keys;
        self.filter.as_ref().map(|(_, cond, keep_dirs)| {
            let m = cond.matcher();
            self.order
                .iter()
                .copied()
                .filter(|&aid| {
                    keys[aid].is_parent
                        || (*keep_dirs && keys[aid].is_dir)
                        || m.matches_with_metadata(
                            &self.items[aid],
                            &keys[aid].name_lower,
                            keys[aid].metadata.value(),
                        )
                })
                .collect()
        })
    }

    /// 現在の `filter` と `group` に基づき可視ビュー `view` を `order` から再計算する
    /// （#642 / #880）。
    ///
    /// 1. 即時フィルターで絞る（`order` の並びをそのまま保つ＝ソート順は維持）。
    /// 2. グループ化が有効なら、バケットごとの連続区間へ**安定に**再分配し、折りたたみ中の
    ///    グループの項目を落とす。
    ///
    /// どちらも無効なら `view` を `None`（＝`order` 直参照）に戻す。日時バケットの基準時刻は
    /// ここで 1 回だけ捕まえて全件へ渡す（1 件ずつ現在時刻を取ると、真夜中をまたいだ瞬間に
    /// 同じ再構築の中で「今日」と「昨日」へ分かれる）。
    fn rebuild_view(&mut self) {
        let filtered = self.filtered_order();

        let Some(role) = self.group else {
            self.groups.clear();
            self.leading_ungrouped = 0;
            self.view = filtered;
            return;
        };

        let base: &[usize] = filtered.as_deref().unwrap_or(&self.order);
        let keys = &self.keys;
        let grouped = grouping::group_items(
            &self.items,
            |i| keys[i].metadata.value(),
            base,
            role,
            self.sort.primary().1,
            &self.collapsed_groups,
            chrono::Local::now(),
        );
        self.groups = grouped.groups;
        self.leading_ungrouped = grouped.leading;
        self.view = Some(grouped.view);
    }

    /// 現在の `sort` に従って `order` を並べ替える。比較は事前計算済みキー同士で行い、
    /// 比較ごとの文字列アロケートを生じない（#540）。
    fn rebuild_order(&mut self) {
        // `order`（可変借用）と `keys`（不変借用）はフィールドが異なるため同時借用できる。
        sort_order(&self.keys, &mut self.order, &self.sort);
        // ソート順が変わったので可視ビューも同じ並びへ作り直す（#642）。
        self.rebuild_view();
    }

    /// 自然順（#1357）の有効/無効を切り替える。変化があったら `true`。
    ///
    /// 名前由来のキーだけを作り直し、走査・計算で後から載せた値（メタデータ・計算済みフォルダー
    /// サイズ）は引き継ぐ。そのうえで現在のソートで `order` を並べ替える。キー生成は全件
    /// （`to_lowercase` + 照合キー）なので、設定ダイアログでの変更のように**実際に切り替わった
    /// ときだけ**呼ぶこと。同値なら何もしない。
    ///
    /// 呼び出し側（ビュー）は戻り値が `true` のとき、表示順が変わったものとして
    /// `roles_updater` の再 seed と再描画を行う必要がある。
    pub fn set_natural_sort(&mut self, natural: bool) -> bool {
        if self.natural == natural {
            return false;
        }
        self.natural = natural;
        let items = &self.items;
        let keys = Arc::make_mut(&mut self.keys);
        for (arena_id, key) in keys.iter_mut().enumerate() {
            let mut fresh = SortKey::from_item(&items[arena_id], natural);
            // 走査・計算で後から載せた値は名前に依らないので引き継ぐ。
            fresh.metadata = std::mem::replace(&mut key.metadata, MetadataKey::Unscanned);
            fresh.measured_size = key.measured_size;
            *key = fresh;
        }
        self.rebuild_order();
        true
    }

    /// オンデマンドで計算した配下の合計サイズ（#39）を比較キーへ載せる（#1426）。`sizes` は
    /// `(安定 ID ＝ source index, バイト数)` で、範囲外の ID は無視する。**表示順が実際に
    /// 変わったら `true`** を返す（呼び出し側は選択の追従・再描画・`roles_updater` の再 seed を
    /// 行う）。サイズでソート中でも並びが動かないことは普通にある（昇順で末尾のフォルダーを測る、
    /// 対象が 1 件だけ、など）ので、**並べ替えた事実ではなく結果の差**を答える——動いていないのに
    /// `true` を返すと、ビューが編集中のインラインリネーム（#899）を畳んでしまう。
    ///
    /// 現在のソート指定が**主キーか副キー（#1462）に** `Size` を含むときは**このメソッド自身が
    /// 並べ替える**。キーだけ書き換えて呼び出し側の再ソートに委ねると、忘れた経路で「`order` は
    /// 現在の指定で整列済み」という不変条件が黙って破れ、次に届いた監視差分の二分探索
    /// （[`insertion_point`](Self::insertion_point)）が誤った位置へ挿入する。主キーだけを見て
    /// 副キーのサイズを見落としても同じことが起きる。どのキーにも `Size` が無ければ並びは
    /// 変わらない（他のロールはサイズを見ない）ので、キーを書くだけで不変条件は保たれる。
    ///
    /// 背景ソート（#540 経路B）が飛行中だと `keys` は `Arc` 共有なので `make_mut` が写しを取る
    /// ＝ジョブは**計算前のキー**で並べ続ける。呼び出し側はタブの `sort_generation` を進めて、
    /// その結果を世代不一致として捨てさせること（自然順切替 `apply_natural_sort` と同じ扱い）。
    pub fn set_measured_sizes(&mut self, sizes: impl IntoIterator<Item = (usize, u64)>) -> bool {
        let keys = Arc::make_mut(&mut self.keys);
        let mut wrote = false;
        for (arena_id, bytes) in sizes {
            let Some(key) = keys.get_mut(arena_id) else {
                continue;
            };
            key.measured_size = Some(bytes);
            wrote = true;
        }
        if !wrote || !self.sort.contains(SortRole::Size) {
            return false;
        }
        let before = self.order.clone();
        self.rebuild_order();
        self.order != before
    }

    /// 走査したメタデータ（#1385）を比較キーへ載せる。`entries` は `(安定 ID ＝ source index,
    /// 値)` で、値が `None` なら「走査したが値なし」。範囲外の ID は無視する。戻り値は**結果の差**
    /// （[`set_measured_sizes`](Self::set_measured_sizes) と同じ作法: 並べ替えた事実ではなく結果を
    /// 答える）。
    ///
    /// 現在のソート指定が**主キーか副キーに** `Metadata` を含むときは**このメソッド自身が
    /// 並べ替える**（理由は `set_measured_sizes` と同じ。`order` の整列済み不変条件を保つ）。
    /// 含まなくても、グループ化の基準がメタデータ（#2570）か、即時フィルターがメタデータを読む
    /// （#2572。載った値で可視の集合が変わる）なら可視ビューを組み直す。どれでも
    /// なければ並びは変わらないのでキーを書くだけ。
    ///
    /// 「行が動いた」（[`ViewChange::Rows`]）と「見出しだけ変わった」（[`ViewChange::Layout`]）を
    /// 分けて返す。後者は可視 index と行の対応が保たれるので、ビューは編集中のインラインリネーム
    /// （#899）を畳まずにレイアウトだけ同期する（PR#2576 レビュー）。見出しの差を返さないと、
    /// レイアウト同期が走らず見出しが古いまま残る。
    ///
    /// 背景ソートが飛行中だと `keys` は `Arc` 共有なので `make_mut` が写しを取る＝ジョブは**計算前の
    /// キー**で並べ続ける。呼び出し側はタブの `sort_generation` を進めて、その結果を世代不一致として
    /// 捨てさせること。
    pub fn set_item_metadata(
        &mut self,
        entries: impl IntoIterator<Item = (usize, Option<Arc<ItemMetadata>>)>,
    ) -> ViewChange {
        // 待ち状態（#2572）は値を書く前に控える。全件が不一致のまま走査が終わると可視集合は
        // 空のままで行も見出しも動かないが、プレースホルダーは「読み込み中」から「該当なし」へ
        // 変わるので、その差もレイアウトの変化として返す（PR#2608 レビュー）。
        let awaited_before = self.filter_awaits_metadata();
        let keys = Arc::make_mut(&mut self.keys);
        let mut wrote = false;
        for (arena_id, value) in entries {
            let Some(key) = keys.get_mut(arena_id) else {
                continue;
            };
            key.metadata = MetadataKey::Scanned(value.map(MetadataSortValues::from));
            wrote = true;
        }
        if !wrote {
            return ViewChange::Unchanged;
        }
        let sorts_by_metadata = self.sort.has_metadata_role();
        let groups_by_metadata = matches!(self.group, Some(SortRole::Metadata(_)));
        if !sorts_by_metadata && !groups_by_metadata && !self.filter_reads_metadata() {
            return ViewChange::Unchanged;
        }
        let before_order = self.order.clone();
        let before_view = self.view.clone();
        let before_groups = self.groups.clone();
        if sorts_by_metadata {
            self.rebuild_order();
        } else {
            self.rebuild_view();
        }
        // 可視の並び（`view` があればそれ、無ければ `order`）が変われば行が動いた。
        let rows_moved =
            self.view != before_view || (self.view.is_none() && self.order != before_order);
        if rows_moved {
            ViewChange::Rows
        } else if self.groups != before_groups || awaited_before != self.filter_awaits_metadata() {
            // 並びが同じでも、見出しのラベル・件数・境界が変わればレイアウトの組み直しが要る。
            // フィルターの待ちが解けた（プレースホルダーの文言が変わる）ときも再描画が要る。
            ViewChange::Layout
        } else {
            ViewChange::Unchanged
        }
    }

    /// まだ走査していない（`Unscanned`）項目の安定 ID（source index）一覧（#1385）。
    /// ディレクトリと `..` は作成時点で走査済み扱いなので含まない。
    pub fn unscanned_metadata_ids(&self) -> Vec<usize> {
        self.keys
            .iter()
            .enumerate()
            .filter(|(_, k)| k.metadata.is_unscanned())
            .map(|(i, _)| i)
            .collect()
    }

    /// 背景 stat（#2327）で陳腐化が分かった行の計算値を外す。[`set_measured_sizes`](Self::set_measured_sizes)
    /// と同じ不変条件（主キーか副キーに `SortRole::Size` を含むときだけ自分で並びを回復する）を持つ——
    /// 呼び出し側はロール横断の後始末（`sort_generation` を進める等）を担う。
    ///
    /// 存在しない id・既に `None` の id は無視する。1 件も変えなかったら `false`。
    pub fn clear_measured_sizes(&mut self, ids: impl IntoIterator<Item = usize>) -> bool {
        let keys = Arc::make_mut(&mut self.keys);
        let mut wrote = false;
        for arena_id in ids {
            let Some(key) = keys.get_mut(arena_id) else {
                continue;
            };
            if key.measured_size.take().is_some() {
                wrote = true;
            }
        }
        if !wrote || !self.sort.contains(SortRole::Size) {
            return false;
        }
        let before = self.order.clone();
        self.rebuild_order();
        self.order != before
    }

    /// 背景ソート（#540 Phase 2b 経路B）用に現在のキーと表示順を O(1) で切り出す。
    /// `keys` は `Arc` 共有のためクローンは参照カウント増のみ、`order` のみ複製する。
    pub fn sort_snapshot(&self) -> SortSnapshot {
        SortSnapshot {
            keys: self.keys.clone(),
            order: self.order.clone(),
        }
    }

    /// 背景ソートが算出した新しい表示順 `order` を適用する（#540 Phase 2b 経路B）。
    /// `order` はスナップショット時点の `self.order` の置換である前提（呼び出し側が世代ガードで担保）。
    pub fn apply_sorted_order(&mut self, spec: SortSpec, order: Vec<usize>) {
        debug_assert_eq!(
            order.len(),
            self.order.len(),
            "sorted order length mismatch"
        );
        self.sort = spec;
        self.order = order;
        // 表示順が差し替わったので可視ビューも作り直す（#642）。
        self.rebuild_view();
    }

    /// `order` 内で source index `arena_id` の項目を `self.sort` 順に挿入すべき位置を返す。
    /// `order` がソート済みである不変条件に依存した二分探索（`partition_point`）。
    fn insertion_point(&self, arena_id: usize) -> usize {
        // 二分探索はここで初めて「order が self.sort 順にソート済み」前提に依存する。
        // 列挙チョークポイントが sort_in_display_order で整列済みの入力を渡すことを担保する。
        debug_assert!(
            self.order_is_sorted(),
            "insert/diff requires order sorted by current sort role; \
             call sort_in_display_order on the listing before using diff APIs"
        );
        let keys = &self.keys;
        let sort = &self.sort;
        self.order
            .partition_point(|&aid| key_cmp(&keys[aid], &keys[arena_id], sort).is_lt())
    }

    /// 表示順 `name` のアイテムを `order` 内で線形探索し、その表示インデックスを返す。
    /// ローカルフォルダー内では名前が一意なので名前で一意に特定できる。
    fn position_by_name(&self, name: &str) -> Option<usize> {
        self.order
            .iter()
            .position(|&aid| self.items[aid].name == name)
    }

    /// 名前 `name` のアイテムの安定 ID（source index）を返す（#548 差分適用で削除/リネーム前に
    /// 解決済みアイコンの override をクリーンするために使う）。
    pub fn source_id_of(&self, name: &str) -> Option<usize> {
        self.position_by_name(name)
            .and_then(|pos| self.order.get(pos).copied())
    }

    /// `path` のアイテムの表示インデックス（`order` 内の位置）を返す（#2250）。
    ///
    /// 検索結果一覧（`search://`）は同名の行が複数並び得る（別フォルダーの同名ファイル）ため、
    /// [`position_by_name`](Self::position_by_name) の名前キーでは指す行が一意に決まらない。
    /// 行は索引（[`Self::path_index`] フィールド）で候補を絞って `same_path` で確かめ、位置だけを
    /// `order` の整数比較で求める。
    fn position_by_path(&mut self, path: &std::path::Path) -> Option<usize> {
        let target = crate::infrastructure::path_identity::wide(path);
        let key = path_candidate_key(path);
        self.ensure_path_index();
        let items = &self.items;
        let arena_id = self
            .path_index
            .as_ref()?
            .get(&key)?
            .iter()
            .copied()
            .find(|&aid| {
                crate::infrastructure::path_identity::same_wide(
                    &target,
                    &crate::infrastructure::path_identity::wide(&items[aid].path),
                )
            })?;
        self.order.iter().position(|&aid| aid == arena_id)
    }

    /// パス索引（[`Self::path_index`] フィールド）が無ければ `order` から作る。
    fn ensure_path_index(&mut self) {
        if self.path_index.is_some() {
            return;
        }
        let mut index: std::collections::HashMap<Vec<u16>, Vec<usize>> =
            std::collections::HashMap::new();
        for &aid in &self.order {
            index
                .entry(path_candidate_key(&self.items[aid].path))
                .or_default()
                .push(aid);
        }
        self.path_index = Some(index);
    }

    /// 索引を持っていれば、`arena_id` の行が生存集合へ入ったことを反映する。
    fn index_insert(&mut self, arena_id: usize) {
        index_insert_into(&mut self.path_index, &self.items, arena_id);
    }

    /// 索引を持っていれば、`arena_id` の行が生存集合から外れたことを反映する。
    fn index_remove(&mut self, arena_id: usize) {
        if let Some(index) = &mut self.path_index {
            let key = path_candidate_key(&self.items[arena_id].path);
            if let Some(bucket) = index.get_mut(&key) {
                bucket.retain(|&aid| aid != arena_id);
                if bucket.is_empty() {
                    index.remove(&key);
                }
            }
        }
    }

    /// `path` のアイテムの安定 ID（source index）を返す（#2250）。
    pub fn source_id_of_path(&mut self, path: &std::path::Path) -> Option<usize> {
        self.position_by_path(path)
            .and_then(|pos| self.order.get(pos).copied())
    }

    /// `order` 内で `prefixes` のどれか自身、またはその下の完全な段を持つ子孫にあたる行の path を
    /// 集める（#2250）。区切り境界つきの比較なので `a\b` は `a\bc` に当たらない。
    ///
    /// 検索結果一覧の `Remove { subtree: true }`（フォルダーごと消えた／別名になった）を、
    /// パスをキーに一覧から除くための窓口。**複数の prefix を 1 回の走査で引く**——各行の祖先を
    /// 辿って集合を引くので、費用は「行数 × 深さ」で prefix の数に依らない。prefix ごとに全行を
    /// 走査すると、フォルダーの一括削除（配下 1 件ごとに `Removed` が来る）で UI スレッドが
    /// 「件数 × 行数」回まわる（セルフレビュー medium）。照合は索引と同じく、[`path_candidate_key`]
    /// で候補を絞ってからパス同一性（序数・大文字小文字非区別）で確かめる——理由は
    /// [`Self::path_index`] フィールドの注記と同じ。
    pub fn paths_under_any(
        &self,
        prefixes: &std::collections::HashSet<std::path::PathBuf>,
    ) -> Vec<std::path::PathBuf> {
        use crate::infrastructure::path_identity::{same_wide, wide};
        if prefixes.is_empty() {
            return Vec::new();
        }
        let mut by_key: std::collections::HashMap<Vec<u16>, Vec<Vec<u16>>> =
            std::collections::HashMap::new();
        for prefix in prefixes {
            by_key
                .entry(path_candidate_key(prefix))
                .or_default()
                .push(wide(prefix));
        }
        self.order
            .iter()
            .map(|&aid| &self.items[aid].path)
            .filter(|path| {
                path.ancestors().any(|a| {
                    by_key.get(&path_candidate_key(a)).is_some_and(|cands| {
                        let a = wide(a);
                        cands.iter().any(|c| same_wide(c, &a))
                    })
                })
            })
            .cloned()
            .collect()
    }

    /// `order` 内の位置 `order_pos`（[`insert_item`](Self::insert_item) 等の戻り値）に対応する
    /// 安定 ID（source index）を返す。`view`（フィルター）を無視して `order` から直接引く（#642）。
    /// フィルター有効時に表示順 index と `order` index が食い違うため、差分適用が `insert_item` の
    /// 戻り値から安定 ID を得るには表示順依存の [`stable_id`](ItemModel::stable_id) ではなくこれを使う。
    pub fn source_id_at_order(&self, order_pos: usize) -> Option<usize> {
        self.order.get(order_pos).copied()
    }

    /// 複数件を**到着順のまま末尾へ追記**する（#533 ストリーミング表示用）。ソートは行わない。
    ///
    /// 巨大ディレクトリの逐次列挙中に到着したバッチを、再ソートのコストなく即座に末尾へ
    /// 並べるための高速経路。追記後は `order` がソート済みである不変条件を満たさなくなるため、
    /// このメソッドを使った後に差分 API（[`insert_item`](Self::insert_item) 等）を呼んではならない。
    /// 列挙完了時にモデルを丸ごと作り直す（最終ソート）前提で使う。
    pub fn append_items(&mut self, items: impl IntoIterator<Item = FileItem>) {
        // 列挙中はグループの再分配を**行わない**（#880）。本メソッドはソートも維持しない高速経路
        // （列挙完了時にモデルを丸ごと作り直す前提）で、そこへ毎バッチの再分配を足すと、
        // バッチ（256 件）ごとに全件の O(n log n) 分配が走り、大規模フォルダーで UI スレッドが
        // 止まる。到着分は他の項目と同じくソートもグループも無い到着順で並び、見出しは列挙完了時の
        // `set_model`（`build_list_model` が改めてソートとグループを適用する）で付く。
        //
        // 落とした射影は、次に `rebuild_view` を通る操作（基準の変更・フィルター）で戻る。列挙後の
        // ウォッチャー差分は、完了時に作り直された別のモデル（このメソッドを通っていない＝
        // ソート済み）に対して走るので、そちらではグループが維持される。
        if !self.groups.is_empty() {
            self.groups.clear();
            self.leading_ungrouped = 0;
            self.view = self.filtered_order();
        }
        // フィルター有効時に使い回す照合器（#642 / #1356）。ループの外で 1 回だけ組む。
        let filter_matcher = self
            .filter
            .as_ref()
            .map(|(_, cond, keep_dirs)| (cond.matcher(), *keep_dirs));
        for item in items {
            let arena_id = self.items.len();
            let key = SortKey::from_item(&item, self.natural);
            // フィルター有効時は到着分のうち該当のみ可視ビュー末尾へ追記する（#642）。
            // `order` と同じ到着順を保つため `view` へも末尾追記でよい。保持フィルター
            // （keep_dirs）はフォルダーを常に免除する（#2229）。
            if let Some(view) = &mut self.view
                && let Some((m, keep_dirs)) = &filter_matcher
                && (key.is_parent
                    || (*keep_dirs && key.is_dir)
                    || m.matches_with_metadata(&item, &key.name_lower, key.metadata.value()))
            {
                view.push(arena_id);
            }
            Arc::make_mut(&mut self.keys).push(key);
            self.items.push(item);
            self.order.push(arena_id);
            // `filter_matcher` が `self.filter` を借りているので、`index_insert`（`&mut self`）は
            // 呼べない。フィールド単位で同じことをする。
            index_insert_into(&mut self.path_index, &self.items, arena_id);
        }
    }

    /// 1 件をソート順を保って挿入する。挿入後の表示インデックスを返す（#538）。
    pub fn insert_item(&mut self, item: FileItem) -> usize {
        let arena_id = self.items.len();
        Arc::make_mut(&mut self.keys).push(SortKey::from_item(&item, self.natural));
        self.items.push(item);
        let pos = self.insertion_point(arena_id);
        self.order.insert(pos, arena_id);
        self.index_insert(arena_id);
        // フィルター有効時は可視ビューへも反映する（該当しなければ含まれない, #642）。
        self.rebuild_view();
        pos
    }

    /// 名前 `name` のアイテムを 1 件除去する。除去前の表示インデックスを返す（無ければ `None`）。
    /// `items` のエントリは tombstone として残し、source index を安定に保つ（#538）。
    pub fn remove_item(&mut self, name: &str) -> Option<usize> {
        let pos = self.position_by_name(name)?;
        self.remove_at(pos);
        Some(pos)
    }

    /// `path` のアイテムを 1 件除去する。除去前の表示インデックスを返す（無ければ `None`）。
    /// 名前キーでは同名複数行（検索結果）を撃ち分けられないための path 版（#2250）。
    pub fn remove_item_by_path(&mut self, path: &std::path::Path) -> Option<usize> {
        let pos = self.position_by_path(path)?;
        self.remove_at(pos);
        Some(pos)
    }

    /// `order` 位置 `pos` の 1 件を除去する（[`remove_item`](Self::remove_item) /
    /// [`remove_item_by_path`](Self::remove_item_by_path) の共有本体）。
    fn remove_at(&mut self, pos: usize) {
        let arena_id = self.order.remove(pos);
        self.index_remove(arena_id);
        // フィルター有効時は可視ビューからも取り除く（#642）。
        self.rebuild_view();
    }

    /// 名前 `lookup_name` のアイテムを `new_item` で置換し、`self.sort` 順に再配置する。
    /// `(置換前の表示インデックス, 置換後の表示インデックス)` を返す。
    fn replace_and_reposition(
        &mut self,
        lookup_name: &str,
        new_item: FileItem,
    ) -> Option<(usize, usize)> {
        let old_pos = self.position_by_name(lookup_name)?;
        Some(self.replace_at(old_pos, new_item))
    }

    /// `path` のアイテムを `new_item` で置換し、`self.sort` 順に再配置する（#2250）。
    /// `(置換前の表示インデックス, 置換後の表示インデックス)` を返す。
    fn replace_and_reposition_by_path(
        &mut self,
        lookup_path: &std::path::Path,
        new_item: FileItem,
    ) -> Option<(usize, usize)> {
        let old_pos = self.position_by_path(lookup_path)?;
        Some(self.replace_at(old_pos, new_item))
    }

    /// `order` 位置 `old_pos` の 1 件を `new_item` で置換し再配置する（[`replace_and_reposition`]
    /// / [`replace_and_reposition_by_path`] の共有本体）。
    fn replace_at(&mut self, old_pos: usize, new_item: FileItem) -> (usize, usize) {
        let arena_id = self.order[old_pos];
        self.index_remove(arena_id);
        Arc::make_mut(&mut self.keys)[arena_id] = SortKey::from_item(&new_item, self.natural);
        self.items[arena_id] = new_item;
        self.index_insert(arena_id);
        self.order.remove(old_pos);
        let new_pos = self.insertion_point(arena_id);
        self.order.insert(new_pos, arena_id);
        // 名前/ソートキーの変化で該当判定が変わり得るため可視ビューを作り直す（#642）。
        self.rebuild_view();
        (old_pos, new_pos)
    }

    /// 名前 `name`（不変）のアイテムの内容を `new_item` へ更新し、必要なら再配置する（#538）。
    /// サイズ / 更新日時の変更（`FILE_ACTION_MODIFIED`）で、ソートロールが該当する場合の並び替えに使う。
    pub fn update_item(&mut self, name: &str, new_item: FileItem) -> Option<(usize, usize)> {
        self.replace_and_reposition(name, new_item)
    }

    /// `path`（不変）のアイテムの内容を `new_item` へ更新し、必要なら再配置する（#2250）。
    /// 検索結果一覧は同名複数行を持ち得るため、名前キーでは指す行が一意に決まらない。
    pub fn update_item_by_path(
        &mut self,
        path: &std::path::Path,
        new_item: FileItem,
    ) -> Option<(usize, usize)> {
        self.replace_and_reposition_by_path(path, new_item)
    }

    /// `old_name` のアイテムを `new_item`（新しい名前 / パス）へリネームし、名前順に再配置する（#538）。
    /// `FILE_ACTION_RENAMED_OLD_NAME` + `RENAMED_NEW_NAME` のペアを 1 件のリネームとして反映する用途。
    pub fn rename_item(&mut self, old_name: &str, new_item: FileItem) -> Option<(usize, usize)> {
        self.replace_and_reposition(old_name, new_item)
    }

    /// 1 アイテムの表示ロールを整形する。デコレータ（#887）が設定されていれば、基本ロールを
    /// 組んだ後に 1 回通して色・オーバーレイを解決する。未設定なら無装飾のまま返す。
    fn roles_for(&self, item: &FileItem, src_idx: usize) -> ItemRoles {
        let mut roles = file_item_roles(
            item,
            0,
            item.file_type.is_dir(),
            self.expanded.contains(&src_idx),
            self.show_location,
        );
        let metadata = self.keys.get(src_idx).and_then(|k| k.metadata.value());
        for decorator in &self.decorators {
            decorator.decorate_with_metadata(item, metadata, &mut roles);
        }
        roles
    }
}

/// 数値を3桁ごとにカンマ区切りでフォーマットする。
///
/// サイズ列のセル文字列はこの 1 か所で作る。フォルダーサイズ計算（#39）が求めた値も同じ列へ
/// 出すため、そちら（presentation 側）からも呼べるよう公開している。別々に整形すると、
/// 同じ列にカンマ区切りとそうでない値が並ぶ。
pub fn format_with_commas(n: u64) -> String {
    let mut s = n.to_string();
    let mut i = s.len() as isize - 3;
    while i > 0 {
        s.insert(i as usize, ',');
        i -= 3;
    }
    s
}

/// `FileItem` を表示ロール `ItemRoles` に整形する。フラットリスト・ツリー双方の
/// モデルから共用する。`level`/`expandable`/`expanded` はツリー表示時のみ意味を持ち、
/// フラットリストでは `0` / `is_dir` / `false` を渡す。`show_location` は検索結果（#653）で
/// 「場所」列を出すか。真のとき項目の [`FileItem::relative_dir`] を場所テキストにし、
/// 偽（通常一覧・ツリー）では空になる。
pub fn file_item_roles(
    item: &FileItem,
    level: u16,
    expandable: bool,
    expanded: bool,
    show_location: bool,
) -> ItemRoles {
    use chrono::{DateTime, Local};

    let size_text = if item.file_type.is_dir() {
        format!(" {}", crate::fl!("file-size-dir"))
    } else {
        format_with_commas(item.size)
    };

    let type_text = if item.file_type == FileType::ParentDir {
        String::new()
    } else if item.file_type.is_dir() {
        crate::fl!("file-type-dir")
    } else if let Some(ext) = item.path.extension() {
        crate::fl!(
            "file-type-file",
            ext = ext.to_string_lossy().to_string().to_uppercase()
        )
    } else {
        crate::fl!("file-type-file-generic")
    };

    // 日時列（更新日時 / 作成日時 #1500）は同じ規則で整形する。`..`（ParentDir）は空、
    // 値を持たない項目は `----`。作成日時を供給しない FS では後者になる。
    let format_date = |at: Option<std::time::SystemTime>| {
        if item.file_type == FileType::ParentDir {
            String::new()
        } else if let Some(at) = at {
            let dt: DateTime<Local> = at.into();
            dt.format("%Y/%m/%d %H:%M").to_string()
        } else {
            crate::fl!("file-date-unknown")
        }
    };
    let modified_text = format_date(item.last_modified);
    let created_text = format_date(item.created);

    // 検索結果（#653）のみ場所を出す。所在を決めるのは列挙側（#1303）で、ここは載っている値を
    // 表示するだけ。`..`（ParentDir）は所在を持たないため空。起点直下のヒットも空
    // （`relative_dir` が `None`）で、これは「場所＝検索起点そのもの」を意味する。
    let location_text = match &item.relative_dir {
        Some(rel) if show_location && item.file_type != FileType::ParentDir => {
            rel.display().to_string()
        }
        _ => String::new(),
    };

    ItemRoles {
        name: item.name.clone(),
        size_text,
        type_text,
        modified_text,
        created_text,
        location_text,
        // タグは FS の列挙では得られない（データソースが外にある）ので、ここでは空。
        // 付いていれば `TagDecorator` が埋める（#1317）。
        tags_text: String::new(),
        icon: IconRef::plain(crate::infrastructure::system_icon::placeholder_icon_index(
            &item.file_type,
        )),
        is_dir: item.file_type.is_dir(),
        level,
        expandable,
        expanded,
        // 基本ロールは無装飾。色・オーバーレイ・薄表示は（設定されていれば）`RowDecorator` が
        // 上書きする（#887 / #872）。
        text_color: None,
        modified_color: None,
        created_color: None,
        overlays: Vec::new(),
        dimmed: false,
    }
}

impl ItemModel for FileItemModel {
    fn count(&self) -> usize {
        // フィルター有効時は可視ビューの件数を返す（#642）。
        match &self.view {
            Some(view) => view.len(),
            None => self.order.len(),
        }
    }

    fn data(&self, index: usize) -> Option<ItemRoles> {
        let src_idx = self.source_index(index)?;
        let item = &self.items()[src_idx];
        Some(self.roles_for(item, src_idx))
    }

    fn item_at(&self, index: usize) -> Option<&FileItem> {
        let src_idx = self.source_index(index)?;
        self.items.get(src_idx)
    }

    fn metadata_at(&self, index: usize) -> Option<&MetadataKey> {
        let src_idx = self.source_index(index)?;
        self.keys.get(src_idx).map(|k| &k.metadata)
    }

    fn for_each_unfiltered(&self, f: &mut dyn FnMut(&FileItem)) {
        // `view`（フィルター後）ではなく `order`（生存中の全項目）を辿る（#861）。
        for &src_idx in &self.order {
            f(&self.items[src_idx]);
        }
    }

    fn for_each_unfiltered_with_id(&self, f: &mut dyn FnMut(usize, &FileItem)) {
        for &src_idx in &self.order {
            f(src_idx, &self.items[src_idx]);
        }
    }

    fn stable_id(&self, index: usize) -> Option<usize> {
        // フラットモデルの安定 ID は source index（アリーナ ID）。差分で表示 index がずれても不変。
        self.source_index(index)
    }

    fn visible_index_of(&self, id: usize) -> Option<usize> {
        // フィルター有効時は可視ビュー内の位置を返す（非該当アイテムは `None`）（#642）。
        match &self.view {
            Some(view) => view.iter().position(|&aid| aid == id),
            None => self.order.iter().position(|&aid| aid == id),
        }
    }

    fn is_filtered(&self) -> bool {
        FileItemModel::is_filtered(self)
    }

    fn filter_awaits_metadata(&self) -> bool {
        FileItemModel::filter_awaits_metadata(self)
    }

    fn filter_reads_metadata(&self) -> bool {
        FileItemModel::filter_reads_metadata(self)
    }

    fn group_role(&self) -> Option<SortRole> {
        FileItemModel::group_role(self)
    }

    fn set_group_role(&mut self, role: Option<SortRole>) {
        FileItemModel::set_group_role(self, role);
    }

    fn group_spans(&self) -> &[GroupSpan] {
        FileItemModel::group_spans(self)
    }

    fn leading_ungrouped(&self) -> usize {
        FileItemModel::leading_ungrouped(self)
    }

    fn toggle_group_collapsed(&mut self, group_index: usize) -> bool {
        FileItemModel::toggle_group_collapsed(self, group_index)
    }

    fn has_location(&self) -> bool {
        self.show_location
    }

    fn total_count(&self) -> usize {
        // フィルターを無視した `..` 以外の全件数（状態バー「N / M」の M, #642）。
        self.order
            .iter()
            .filter(|&&aid| !self.keys[aid].is_parent)
            .count()
    }

    fn as_flat_mut(&mut self) -> Option<&mut FileItemModel> {
        Some(self)
    }

    fn as_flat(&self) -> Option<&FileItemModel> {
        Some(self)
    }

    fn sort_role(&self) -> SortRole {
        self.sort.primary().0
    }

    fn set_sort_role(&mut self, role: SortRole) {
        self.sort = SortSpec::single(role, false);
        self.rebuild_order();
    }

    fn descending(&self) -> bool {
        self.sort.primary().1
    }

    fn sort_spec(&self) -> SortSpec {
        self.sort
    }

    fn set_sort(&mut self, spec: SortSpec) {
        self.sort = spec;
        self.rebuild_order();
    }

    fn set_natural_sort(&mut self, natural: bool) -> bool {
        FileItemModel::set_natural_sort(self, natural)
    }

    fn sort_snapshot(&self) -> Option<SortSnapshot> {
        Some(FileItemModel::sort_snapshot(self))
    }

    fn apply_sorted_order(&mut self, spec: SortSpec, order: Vec<usize>) {
        FileItemModel::apply_sorted_order(self, spec, order);
    }

    fn is_expanded(&self, index: usize) -> bool {
        self.source_index(index)
            .is_some_and(|src| self.expanded.contains(&src))
    }

    fn set_expanded(&mut self, index: usize, expanded: bool) {
        if let Some(src) = self.source_index(index) {
            if expanded {
                self.expanded.insert(src);
            } else {
                self.expanded.remove(&src);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    /// 作成日時（#1500）は**更新日時と逆向き**に振る。両者を取り違えた実装（`CreatedTime` で
    /// `last_modified` を読む等）はこの並びの違いで落ちる——同じ向きに揃えると、どちらを読んでも
    /// 同じ順序になってしまい門番として働かない。
    const CTIME_BASE: u64 = 1_000_000;

    fn item(name: &str, ft: FileType, size: u64, mtime_secs: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            ft,
            size,
            Some(UNIX_EPOCH + Duration::from_secs(mtime_secs)),
            0,
        )
        .with_created(Some(
            UNIX_EPOCH + Duration::from_secs(CTIME_BASE - mtime_secs),
        ))
    }

    /// #1987 の門番: [`ItemRoles::name`] は**実名のまま**でなければならない。
    ///
    /// 双方向制御文字の無害化は表示の直前
    /// （`presentation::itemviews::item_list_view::display_name`）でだけ効かせる。ここへ
    /// 引き上げると 3 つ同時に壊れる——F2 が `roles.name` を `EDIT` の初期値と
    /// `state.inline.original` にするので**確定した瞬間にファイルが別名になり**、
    /// 即時フィルターは画面に無い綴りで照合し、D&D の判定材料も実体と食い違う。
    ///
    /// 「表示が直ったのだから元から直そう」は自然な一手なので、ここで赤くする。
    #[test]
    fn roles_keep_the_real_name_even_when_it_carries_bidi_controls() {
        let raw = "photo\u{202E}gnp.exe";
        let roles = file_item_roles(&item(raw, FileType::File, 1, 0), 0, false, false, false);
        assert_eq!(roles.name, raw);
    }

    /// 全ソートロール。ロールを増やしたらここへ足す——[`all_sort_roles_is_exhaustive`] の
    /// 網羅 `match` と件数比較が対で、更新し忘れをコンパイルエラーとテスト失敗の順に赤くする。
    const ALL_SORT_ROLES: &[SortRole] = &[
        SortRole::Name,
        SortRole::Size,
        SortRole::ModifiedTime,
        SortRole::CreatedTime,
        SortRole::Type,
        SortRole::Metadata(MetadataField::DateTaken),
        SortRole::Metadata(MetadataField::Dimensions),
        SortRole::Metadata(MetadataField::Title),
        SortRole::Metadata(MetadataField::Artist),
        SortRole::Metadata(MetadataField::Album),
        SortRole::Metadata(MetadataField::PageCount),
    ];

    /// [`ALL_SORT_ROLES`] が全バリアントを網羅していること（#1500）。
    ///
    /// `match` の網羅性はバリアント追加をコンパイルエラーにするが、それだけでは**表への追記**は
    /// 強制できない。件数の突き合わせを添えて、両方を直すまで緑にならないようにする。
    #[test]
    fn all_sort_roles_is_exhaustive() {
        let mut counted = 0;
        for role in ALL_SORT_ROLES {
            match role {
                SortRole::Name
                | SortRole::Size
                | SortRole::ModifiedTime
                | SortRole::CreatedTime
                | SortRole::Type
                | SortRole::Metadata(_) => counted += 1,
            }
        }
        assert_eq!(counted, 11, "ロールを足したら ALL_SORT_ROLES にも足すこと");
    }

    #[test]
    fn sort_role_config_str_roundtrips_all_variants() {
        // #478: 全バリアントが as_config_str → from_config_str で往復すること。
        for &role in ALL_SORT_ROLES {
            let s = role.as_config_str();
            assert_eq!(
                SortRole::from_config_str(s),
                Some(role),
                "roundtrip failed for {role:?} (str={s})"
            );
        }
    }

    #[test]
    fn sort_role_config_str_stable_values() {
        // 永続化フォーマットの安定性を明示的に固定する（値を変えると既存 config が読めなくなる）。
        assert_eq!(SortRole::Name.as_config_str(), "name");
        assert_eq!(SortRole::Size.as_config_str(), "size");
        assert_eq!(SortRole::ModifiedTime.as_config_str(), "modified");
        assert_eq!(SortRole::CreatedTime.as_config_str(), "created");
        assert_eq!(SortRole::Type.as_config_str(), "type");
    }

    #[test]
    fn sort_role_from_config_str_unknown_is_none() {
        assert_eq!(SortRole::from_config_str("bogus"), None);
        assert_eq!(SortRole::from_config_str(""), None);
        // 大文字小文字は区別する（保存側は必ず小文字を書く）。
        assert_eq!(SortRole::from_config_str("Name"), None);
    }

    #[test]
    fn count_and_order_preserve_presorted_input() {
        // 入力は sort_in_display_order で整列済みである前提。new() はその並びを保つ。
        let mut items = vec![
            item("b.txt", FileType::File, 10, 100),
            item("a.txt", FileType::File, 20, 200),
        ];
        sort_in_display_order(&mut items);
        let model = FileItemModel::new(items);
        assert_eq!(model.count(), 2);
        assert_eq!(model.data(0).unwrap().name, "a.txt");
        assert_eq!(model.data(1).unwrap().name, "b.txt");
        assert!(model.data(2).is_none());
    }

    #[test]
    fn append_items_keeps_arrival_order_and_grows_count() {
        // #533 ストリーミング表示: append_items はソートせず到着順のまま末尾へ足す。
        let mut model = FileItemModel::new(vec![item("a.txt", FileType::File, 0, 0)]);
        model.append_items(vec![
            item("z.txt", FileType::File, 0, 0),
            item("m.txt", FileType::File, 0, 0),
        ]);
        model.append_items(vec![item("b.txt", FileType::File, 0, 0)]);

        let names: Vec<_> = (0..model.count())
            .map(|i| model.data(i).unwrap().name)
            .collect();
        // 並べ替えは行わず、new() の初期項目＋append の到着順をそのまま保つ。
        assert_eq!(names, vec!["a.txt", "z.txt", "m.txt", "b.txt"]);
    }

    #[test]
    fn sort_in_display_order_normalizes_dirs_first_and_parentdir_first() {
        // FindFirstFileW 風の混在・未整列入力を正規化する。
        let mut items = vec![
            item("file.txt", FileType::File, 0, 0),
            item("zdir", FileType::Directory, 0, 0),
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 0),
            item("Apple.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let names: Vec<_> = items.iter().map(|i| i.name.clone()).collect();
        // `..` → ディレクトリ(名前順) → ファイル(名前順, case-insensitive)。
        assert_eq!(names, vec!["..", "adir", "zdir", "Apple.txt", "file.txt"]);
    }

    #[test]
    fn sort_by_name_puts_dirs_and_parentdir_first() {
        let items = vec![
            item("file.txt", FileType::File, 0, 0),
            item("zdir", FileType::Directory, 0, 0),
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::Name);
        let names: Vec<_> = (0..model.count())
            .map(|i| model.data(i).unwrap().name)
            .collect();
        // `..` → ディレクトリ(名前順) → ファイル。
        assert_eq!(names, vec!["..", "adir", "zdir", "file.txt"]);
    }

    #[test]
    fn sort_by_size_orders_files_ascending() {
        let items = vec![
            item("big", FileType::File, 300, 0),
            item("small", FileType::File, 100, 0),
            item("mid", FileType::File, 200, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::Size);
        let names: Vec<_> = (0..model.count())
            .map(|i| model.data(i).unwrap().name)
            .collect();
        assert_eq!(names, vec!["small", "mid", "big"]);
    }

    #[test]
    fn dir_roles_have_empty_size_bytes_and_expandable() {
        let items = vec![item("d", FileType::Directory, 0, 0)];
        let model = FileItemModel::new(items);
        let roles = model.data(0).unwrap();
        assert!(roles.is_dir);
        assert!(roles.expandable);
        assert_eq!(roles.level, 0);
        assert!(!roles.expanded);
    }

    #[test]
    fn for_each_unfiltered_yields_rows_hidden_by_the_filter() {
        // #861: フォルダー比較の相手側は「表示中の行」ではなく実在する項目でなければならない。
        // フィルター後の一覧で見ると、隠れているだけの項目が「相手側に無い」と誤判定される。
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.jpg", FileType::File, 0, 0),
        ]);
        model.set_filter(Some("*.jpg"));
        // 可視分は絞り込まれている。
        assert_eq!(model.count(), 1);
        let mut seen = Vec::new();
        model.for_each_unfiltered(&mut |it| seen.push(it.name.clone()));
        assert_eq!(seen, vec!["a.txt", "b.jpg"]);
    }

    #[test]
    fn roles_are_undecorated_by_default() {
        // #887: デコレータ未設定なら text_color/overlays は既定（None/空）＝現行描画と一致。
        let model = FileItemModel::new(vec![item("a.txt", FileType::File, 0, 0)]);
        let roles = model.data(0).unwrap();
        assert_eq!(roles.text_color, None);
        assert!(roles.overlays.is_empty());
    }

    #[test]
    fn decorator_injects_color_and_overlays() {
        // #887: RowDecorator を 1 つ差すだけで data() の返す ItemRoles に色・オーバーレイが載る。
        // #865(拡張子別色)/#479(状態オーバーレイ)/#861(比較マーク)の受け皿となる seam の検証。
        struct ExtColor;
        impl RowDecorator for ExtColor {
            fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
                if item.path.extension().is_some_and(|e| e == "txt") {
                    roles.text_color = Some(0x0000_00FF); // 赤
                    roles.overlays.push(RowOverlay {
                        kind: OverlayKind::Dot { color: 0x0000_FF00 },
                        corner: OverlayCorner::BottomRight,
                        label_key: None,
                    });
                }
            }
        }
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.bin", FileType::File, 0, 0),
        ]);
        model.set_decorators(vec![Arc::new(ExtColor)]);
        // a.txt は装飾される。
        let a = model.data(0).unwrap();
        assert_eq!(a.text_color, Some(0x0000_00FF));
        assert_eq!(a.overlays.len(), 1);
        assert_eq!(
            a.overlays[0],
            RowOverlay {
                kind: OverlayKind::Dot { color: 0x0000_FF00 },
                corner: OverlayCorner::BottomRight,
                label_key: None,
            }
        );
        // b.bin は対象外＝無装飾のまま。
        let b = model.data(1).unwrap();
        assert_eq!(b.text_color, None);
        assert!(b.overlays.is_empty());
        // デコレータを外すと無装飾へ戻る。
        model.set_decorators(Vec::new());
        assert_eq!(model.data(0).unwrap().text_color, None);
    }

    #[test]
    fn decorators_compose_across_independent_axes() {
        // #865: 拡張子色（text_color）と切り取り薄表示（dimmed）は別軸なので、2 つ並べたら
        // 両方が載る。単一スロットのままだと後から差した側が先客を追い出し、色を足した
        // 瞬間に切り取り表示が消える——この退行をここで止める。
        struct Color;
        impl RowDecorator for Color {
            fn decorate(&self, _item: &FileItem, roles: &mut ItemRoles) {
                roles.text_color = Some(0x0000_00FF);
            }
        }
        struct Dim;
        impl RowDecorator for Dim {
            fn decorate(&self, _item: &FileItem, roles: &mut ItemRoles) {
                roles.dimmed = true;
            }
        }
        let mut model = FileItemModel::new(vec![item("a.txt", FileType::File, 0, 0)]);
        model.set_decorators(vec![Arc::new(Color), Arc::new(Dim)]);
        let roles = model.data(0).unwrap();
        assert_eq!(roles.text_color, Some(0x0000_00FF));
        assert!(roles.dimmed);
    }

    #[test]
    fn expand_state_tracks_source_item_across_sort() {
        let items = vec![
            item("z", FileType::Directory, 0, 0),
            item("a", FileType::Directory, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // 入力順で index 0 = "z" を展開。
        model.set_expanded(0, true);
        assert!(model.is_expanded(0));
        // 名前順ソート後は "a" が先頭。"z" は index 1 に移るが展開状態は追従する。
        model.set_sort_role(SortRole::Name);
        assert_eq!(model.data(0).unwrap().name, "a");
        assert_eq!(model.data(1).unwrap().name, "z");
        assert!(!model.is_expanded(0));
        assert!(model.is_expanded(1));
        assert!(model.data(1).unwrap().expanded);
    }

    /// モデルの表示名を表示順に並べたヘルパ。
    fn names(model: &FileItemModel) -> Vec<String> {
        (0..model.count())
            .map(|i| model.data(i).unwrap().name)
            .collect()
    }

    // ============================================================
    // 自然順ソート（#1357）
    // ============================================================

    /// 連番を含む名前の一覧。`..` とディレクトリを混ぜて、自然順が
    /// 「`..` 先頭・ディレクトリ優先」を崩さないことも見られるようにする。
    fn numbered_items() -> Vec<FileItem> {
        vec![
            item("img10.png", FileType::File, 0, 0),
            item("dir2", FileType::Directory, 0, 0),
            item("img2.png", FileType::File, 0, 0),
            item("..", FileType::ParentDir, 0, 0),
            item("img1.png", FileType::File, 0, 0),
            item("dir10", FileType::Directory, 0, 0),
        ]
    }

    /// 自然順 ON では連番が数値順に並ぶ。`..` 先頭とディレクトリ優先は変わらない。
    #[test]
    fn natural_sort_orders_numbered_names_numerically() {
        let _guard = name_sort::NaturalSortGuard::set(true);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let model = FileItemModel::new(items);
        assert_eq!(
            names(&model),
            vec!["..", "dir2", "dir10", "img1.png", "img2.png", "img10.png"]
        );
    }

    /// 自然順 OFF は #1357 以前の素の辞書順（`10` が `2` より前）。
    #[test]
    fn plain_sort_orders_numbered_names_lexicographically() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let model = FileItemModel::new(items);
        assert_eq!(
            names(&model),
            vec!["..", "dir10", "dir2", "img1.png", "img10.png", "img2.png"]
        );
    }

    /// 列挙時の整列（`sort_in_display_order`）とモデルの比較（`key_cmp`）が同じ規則で動く。
    ///
    /// 両者が食い違うと `insert_item` の二分探索の前提（`order` がソート済み）が崩れる。
    /// 差分挿入まで通して、`debug_assert` と実際の挿入位置の両方で確かめる。
    #[test]
    fn natural_sort_keeps_the_binary_search_insert_position() {
        let _guard = name_sort::NaturalSortGuard::set(true);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        // "img3.png" は img2 と img10 の間。素の辞書順なら img10 より前には来ない。
        let pos = model.insert_item(item("img3.png", FileType::File, 0, 0));
        assert_eq!(
            names(&model),
            vec![
                "..",
                "dir2",
                "dir10",
                "img1.png",
                "img2.png",
                "img3.png",
                "img10.png"
            ]
        );
        assert_eq!(pos, 5);
    }

    /// 降順は名前の並びだけを反転し、`..` 先頭とディレクトリ優先は保つ（#540 と同じ規則）。
    #[test]
    fn natural_sort_descending_reverses_only_the_name_order() {
        let _guard = name_sort::NaturalSortGuard::set(true);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_sort(SortSpec::single(SortRole::Name, true));
        assert_eq!(
            names(&model),
            vec!["..", "dir10", "dir2", "img10.png", "img2.png", "img1.png"]
        );
    }

    /// `set_natural_sort` が照合キーを作り直して表示順を組み替える。同値なら何もしない。
    #[test]
    fn set_natural_sort_rebuilds_the_order_only_when_it_changes() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        assert_eq!(names(&model)[3..], ["img1.png", "img10.png", "img2.png"]);

        assert!(model.set_natural_sort(true), "切り替えは true を返す");
        assert_eq!(names(&model)[3..], ["img1.png", "img2.png", "img10.png"]);

        assert!(
            !model.set_natural_sort(true),
            "同値なら false（再整列しない）"
        );
        assert_eq!(names(&model)[3..], ["img1.png", "img2.png", "img10.png"]);

        assert!(model.set_natural_sort(false), "戻す側も切り替わる");
        assert_eq!(names(&model)[3..], ["img1.png", "img10.png", "img2.png"]);
    }

    /// 自然順の切り替えは走査済みメタデータを捨てない。落ちる条件: キーの作り直しで `metadata` が
    /// `Unscanned` へ戻る（並びが名前順へ崩れ、`unscanned_metadata_ids` が空でなくなる）。
    #[test]
    fn natural_sort_toggle_keeps_scanned_metadata_order() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        model.set_sort(SortSpec::single(TITLE, false));
        model.set_item_metadata([(a, meta_title("Z")), (b, meta_title("A"))]);
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);

        assert!(model.set_natural_sort(true));
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
        assert!(model.unscanned_metadata_ids().is_empty());
        model.set_natural_sort(false);
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
        assert!(model.unscanned_metadata_ids().is_empty());
    }

    /// 自然順の切り替えは計算済みフォルダーサイズ（#1426）を捨てない。
    #[test]
    fn natural_sort_toggle_keeps_measured_sizes() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 2, 0),
        ]);
        let a = sid(&model, "a.txt");
        model.set_sort(SortSpec::single(SortRole::Size, false));
        model.set_measured_sizes([(a, 900)]);
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);

        model.set_natural_sort(true);
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
    }

    /// 自然順を切り替えても即時フィルター（#642）の可視ビューが新しい表示順で作り直される。
    #[test]
    fn set_natural_sort_rebuilds_the_filtered_view() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("img"));
        // `..` はフィルターに依らず常に残る。
        assert_eq!(
            names(&model),
            vec!["..", "img1.png", "img10.png", "img2.png"]
        );

        model.set_natural_sort(true);
        assert_eq!(
            names(&model),
            vec!["..", "img1.png", "img2.png", "img10.png"]
        );
    }

    /// 名前グループ（#880）の見出し順と中身の並びが自然順でも食い違わない。
    ///
    /// バケットは頭文字で決まり（記号 < 数字 < 英字）、自然順の照合キーでも数字ランは
    /// `'0'..='9'` の序数帯に収まる。ここが崩れると「見出しは数字→英字なのに、中身は
    /// 英字が数字より前」という非単調な並びになる。
    #[test]
    fn natural_sort_keeps_name_groups_monotonic() {
        let _guard = name_sort::NaturalSortGuard::set(true);
        let mut items = vec![
            item("apple.txt", FileType::File, 0, 0),
            item("10.txt", FileType::File, 0, 0),
            item("_tmp.txt", FileType::File, 0, 0),
            item("2.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_group_role(Some(SortRole::Name));
        // 記号 → 数字（数値順）→ 英字。
        assert_eq!(
            names(&model),
            vec!["_tmp.txt", "2.txt", "10.txt", "apple.txt"]
        );
    }

    /// 差分で追加・更新されたアイテムのキーも**モデルの**モードで作られる。
    ///
    /// グローバルを直接読んでいると、設定変更後にまだ切り替えていないモデルへ差分が入った
    /// 瞬間に、そのモデルだけキーが混ざって挿入位置がずれる。
    #[test]
    fn diff_inserts_use_the_models_own_mode_not_the_global_flag() {
        let mut items = numbered_items();
        let mut model = {
            let _guard = name_sort::NaturalSortGuard::set(false);
            sort_in_display_order(&mut items);
            FileItemModel::new(items)
        };
        // モデル構築後にグローバルだけを ON へ倒す（設定変更直後・再整列前の状態）。
        let _guard = name_sort::NaturalSortGuard::set(true);
        model.insert_item(item("img3.png", FileType::File, 0, 0));
        // モデルは辞書順のまま一貫している（img3 は img2 の前、img10 は img1 の後）。
        assert_eq!(
            names(&model)[3..],
            ["img1.png", "img10.png", "img2.png", "img3.png"]
        );
    }

    #[test]
    fn insert_item_keeps_name_sorted_order_and_returns_index() {
        // 既定（Name）整列済みの入力。
        let items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("c.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // "b.txt" は a と c の間に入る。
        let pos = model.insert_item(item("b.txt", FileType::File, 0, 0));
        assert_eq!(pos, 1);
        assert_eq!(names(&model), vec!["a.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn insert_item_places_dir_before_files() {
        let items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // ディレクトリは名前に関わらずファイルより前へ。
        let pos = model.insert_item(item("zdir", FileType::Directory, 0, 0));
        assert_eq!(pos, 0);
        assert_eq!(names(&model), vec!["zdir", "a.txt", "b.txt"]);
    }

    #[test]
    fn insert_item_never_precedes_parent_dir() {
        let items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("m.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // "0.txt" は名前的には先頭だが `..` の後ろに入る。
        let pos = model.insert_item(item("0.txt", FileType::File, 0, 0));
        assert_eq!(pos, 1);
        assert_eq!(names(&model), vec!["..", "0.txt", "m.txt"]);
    }

    #[test]
    fn remove_item_drops_row_and_returns_index() {
        let items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
            item("c.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        let pos = model.remove_item("b.txt");
        assert_eq!(pos, Some(1));
        assert_eq!(names(&model), vec!["a.txt", "c.txt"]);
        // 存在しない名前は None。
        assert_eq!(model.remove_item("zzz"), None);
    }

    /// path キーの差分は**同じ path の行だけ**を触る（#2250）。検索結果一覧は別フォルダーの
    /// 同名ファイルが並び得るため、名前キー（`remove_item` / `update_item`）では 2 行のどちらを
    /// 指しているか区別できない——path キーならそれぞれの行を独立に更新・除去できることを固定する。
    #[test]
    fn path_keyed_diff_touches_only_the_same_path_among_same_names() {
        let path1 = PathBuf::from(r"C:\dir1\a.txt");
        let path2 = PathBuf::from(r"C:\dir2\a.txt");
        let item1 = FileItem::new(
            "a.txt".to_string(),
            path1.clone(),
            FileType::File,
            10,
            None,
            0,
        );
        let item2 = FileItem::new(
            "a.txt".to_string(),
            path2.clone(),
            FileType::File,
            20,
            None,
            0,
        );
        let mut model = FileItemModel::new(vec![item1, item2]);

        // path2 だけ内容更新。path1 は触られない。
        let updated2 = FileItem::new(
            "a.txt".to_string(),
            path2.clone(),
            FileType::File,
            999,
            None,
            0,
        );
        let moved = model.update_item_by_path(&path2, updated2);
        assert!(moved.is_some(), "path2 は一覧にあるので更新できるはず");

        let sid1 = model.source_id_of_path(&path1).unwrap();
        let idx1 = model.visible_index_of(sid1).unwrap();
        let sid2 = model.source_id_of_path(&path2).unwrap();
        let idx2 = model.visible_index_of(sid2).unwrap();
        assert_eq!(
            model.data(idx1).unwrap().size_text,
            format_with_commas(10),
            "path1 の内容は更新されないべき"
        );
        assert_eq!(
            model.data(idx2).unwrap().size_text,
            format_with_commas(999),
            "path2 だけ内容が更新されるべき"
        );

        // path1 だけ除去。path2 は残る。
        let removed = model.remove_item_by_path(&path1);
        assert!(removed.is_some());
        assert_eq!(model.count(), 1, "path1 の 1 行だけが除かれるべき");
        assert!(
            model.source_id_of_path(&path2).is_some(),
            "path2 の行は残るべき"
        );
        assert!(model.source_id_of_path(&path1).is_none());
    }

    /// [`FileItemModel::paths_under`] は prefix 自身と区切り境界つきの配下だけを当て、
    /// 区切り境界のない兄弟（`a\b` に対する `a\bc`）は当てない（#2250）。
    #[test]
    fn paths_under_matches_self_and_descendants_but_not_siblings() {
        let prefix = PathBuf::from(r"C:\Root\A");
        let under1 = prefix.join("x.txt");
        let under2 = prefix.join("sub").join("y.txt");
        let sibling = PathBuf::from(r"C:\Root\Ax\z.txt"); // "A" の兄弟 "Ax"（区切り境界なし）
        let self_path = PathBuf::from(r"C:\Root\A"); // 自身

        let items = vec![
            FileItem::new(
                "x.txt".to_string(),
                under1.clone(),
                FileType::File,
                0,
                None,
                0,
            ),
            FileItem::new(
                "y.txt".to_string(),
                under2.clone(),
                FileType::File,
                0,
                None,
                0,
            ),
            FileItem::new("z.txt".to_string(), sibling, FileType::File, 0, None, 0),
            FileItem::new(
                "a".to_string(),
                self_path.clone(),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ];
        let model = FileItemModel::new(items);

        let mut got = model.paths_under_any(&std::iter::once(prefix.clone()).collect());
        got.sort();
        let mut expected = vec![under1, under2, self_path];
        expected.sort();
        assert_eq!(
            got, expected,
            "prefix 自身と配下のみ当たり、区切り境界のない兄弟 `Ax` は当たらないべき"
        );
    }

    /// パスの照合は Windows のパス同一性（大文字小文字非区別）で行う（PR#2274 レビュー P2）。
    /// Everything 経路の行はディスク上の綴り、監視イベントは利用者が打った起点の綴りで届くので、
    /// 綴りの大小が違っても同じ行を指さなければならない。配下の除去も同じ。
    #[test]
    fn path_keyed_lookups_ignore_case_like_windows_paths() {
        let row = PathBuf::from(r"C:\Foo\Sub\a.txt");
        let sibling = PathBuf::from(r"C:\Foo\Subx\b.txt");
        let file = |p: &PathBuf, name: &str| {
            FileItem::new(name.to_string(), p.clone(), FileType::File, 0, None, 0)
        };
        let mut model = FileItemModel::new(vec![file(&row, "a.txt"), file(&sibling, "b.txt")]);

        assert!(
            model
                .source_id_of_path(std::path::Path::new(r"c:\foo\sub\A.TXT"))
                .is_some(),
            "大小違いの綴りでも同じ行を引けるべき"
        );
        let prefixes = std::iter::once(PathBuf::from(r"C:\foo\sub")).collect();
        assert_eq!(
            model.paths_under_any(&prefixes),
            vec![row.clone()],
            "大小違いの prefix でも配下を引き、区切り境界の無い兄弟は引かないべき"
        );
        model
            .remove_item_by_path(std::path::Path::new(r"C:\FOO\SUB\A.txt"))
            .expect("大小違いの綴りで除けるべき");
        assert!(model.source_id_of_path(&row).is_none());
    }

    /// パス索引（#2250）は、索引を作った**後**の名前キーの挿入・除去にも追従する。索引を
    /// 作った時点の写しのまま残すと、差分で増えた行をパスで引けず、消えた行を引いてしまう。
    #[test]
    fn path_index_follows_mutations_made_after_it_was_built() {
        let a = PathBuf::from(r"C:\r\a\x.txt");
        let b = PathBuf::from(r"C:\r\b\x.txt");
        let file =
            |p: &PathBuf| FileItem::new("x.txt".to_string(), p.clone(), FileType::File, 0, None, 0);
        let mut model = FileItemModel::new(vec![file(&a)]);
        // 索引を作る。
        assert!(model.source_id_of_path(&a).is_some());
        assert!(model.source_id_of_path(&b).is_none());

        model.insert_item(file(&b));
        assert!(
            model.source_id_of_path(&b).is_some(),
            "索引作成後に挿入した行もパスで引ける"
        );

        // 名前キーの除去（同名の先頭 1 行）で消えた行は索引からも消える。
        let removed_sid = model.source_id_of("x.txt").unwrap();
        model.remove_item("x.txt").unwrap();
        let remaining: Vec<_> = [&a, &b]
            .into_iter()
            .filter(|p| model.source_id_of_path(p).is_some())
            .collect();
        assert_eq!(remaining.len(), 1, "除去した 1 行だけが索引から外れる");
        assert_ne!(model.source_id_of_path(remaining[0]), Some(removed_sid));

        // パスを変える置換（改名）は旧パスを外して新パスを載せる。
        let c = PathBuf::from(r"C:\r\c\y.txt");
        let remaining = remaining[0].clone();
        model
            .update_item_by_path(
                &remaining,
                FileItem::new("y.txt".to_string(), c.clone(), FileType::File, 0, None, 0),
            )
            .unwrap();
        assert!(model.source_id_of_path(&remaining).is_none());
        assert!(model.source_id_of_path(&c).is_some());
    }

    #[test]
    fn update_item_repositions_when_sort_key_changes() {
        let items = vec![
            item("a", FileType::File, 100, 0),
            item("b", FileType::File, 200, 0),
            item("c", FileType::File, 300, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::Size);
        assert_eq!(names(&model), vec!["a", "b", "c"]);
        // "a" のサイズを最大へ更新 → 末尾へ移動。
        let moved = model.update_item("a", item("a", FileType::File, 999, 0));
        assert_eq!(moved, Some((0, 2)));
        assert_eq!(names(&model), vec!["b", "c", "a"]);
    }

    #[test]
    fn update_item_keeps_position_when_sort_key_unchanged() {
        let items = vec![
            item("a", FileType::File, 100, 0),
            item("b", FileType::File, 200, 0),
        ];
        let mut model = FileItemModel::new(items);
        // 既定（Name）では size 更新は並びに影響しない。位置は不変で内容だけ更新される。
        let moved = model.update_item("b", item("b", FileType::File, 999, 0));
        assert_eq!(moved, Some((1, 1)));
        assert_eq!(names(&model), vec!["a", "b"]);
        // 新しいサイズが表示ロールへ反映されている。
        assert_eq!(model.data(1).unwrap().size_text, format_with_commas(999));
    }

    #[test]
    fn rename_item_moves_to_new_sorted_position() {
        let items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
            item("c.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // "a.txt" → "z.txt" にリネーム → 末尾へ。
        let moved = model.rename_item("a.txt", item("z.txt", FileType::File, 0, 0));
        assert_eq!(moved, Some((0, 2)));
        assert_eq!(names(&model), vec!["b.txt", "c.txt", "z.txt"]);
    }

    #[test]
    fn source_index_is_stable_across_remove() {
        // 先頭を削除しても残った項目の source index（安定 ID）は不変。
        let items = vec![
            item("a", FileType::File, 0, 0),
            item("b", FileType::File, 0, 0),
            item("c", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        let sid_c_before = model.source_index(2); // arena id of "c" == 2
        model.remove_item("a");
        // "c" は表示 index 1 へ前詰めされるが source index は 2 のまま。
        assert_eq!(model.data(1).unwrap().name, "c");
        assert_eq!(model.source_index(1), sid_c_before);
    }

    #[test]
    fn stable_id_and_visible_index_track_item_across_diff() {
        // 安定 ID（source index）が差分で表示 index がずれても同一アイテムを指す。
        let items = vec![
            item("a", FileType::File, 0, 0),
            item("b", FileType::File, 0, 0),
            item("c", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        let sid_c = model.stable_id(2).unwrap(); // "c" の安定 ID
        // 先頭に "0" を挿入 → "c" は表示 index 2→3 へずれるが安定 ID は不変。
        model.insert_item(item("0", FileType::File, 0, 0));
        assert_eq!(model.data(3).unwrap().name, "c");
        assert_eq!(model.stable_id(3), Some(sid_c));
        assert_eq!(model.visible_index_of(sid_c), Some(3));
        // "a" を削除 → "c" は表示 index 3→2 へ戻るが安定 ID は不変。
        model.remove_item("a");
        assert_eq!(model.data(2).unwrap().name, "c");
        assert_eq!(model.visible_index_of(sid_c), Some(2));
    }

    #[test]
    fn insert_after_remove_assigns_fresh_arena_id() {
        // 削除済み source index は再利用されない（tombstone）。
        let items = vec![item("a", FileType::File, 0, 0)];
        let mut model = FileItemModel::new(items);
        model.remove_item("a"); // arena id 0 を tombstone
        let pos = model.insert_item(item("b", FileType::File, 0, 0));
        assert_eq!(pos, 0);
        // 新規は arena id 1（len() ベース）で、表示は正しい。
        assert_eq!(model.source_index(0), Some(1));
        assert_eq!(names(&model), vec!["b"]);
    }

    #[test]
    fn sort_by_type_orders_by_extension_then_name() {
        let items = vec![
            item("b.txt", FileType::File, 0, 0),
            item("a.zip", FileType::File, 0, 0),
            item("c.txt", FileType::File, 0, 0),
            item("noext", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::Type);
        // 拡張子なし(None)が先頭、その後 .txt → .zip。同拡張子内は名前順。
        assert_eq!(names(&model), vec!["noext", "b.txt", "c.txt", "a.zip"]);
    }

    #[test]
    fn sort_by_modified_time_orders_ascending() {
        let items = vec![
            item("new", FileType::File, 0, 300),
            item("old", FileType::File, 0, 100),
            item("mid", FileType::File, 0, 200),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::ModifiedTime);
        assert_eq!(names(&model), vec!["old", "mid", "new"]);
    }

    /// 作成日時列のテキスト（#1500）は `created` から作られ、更新日時列と混ざらないこと。
    /// `..`（ParentDir）はどちらも空、供給されない項目は更新日時と同じ「不明」表記になる。
    #[test]
    fn created_text_comes_from_created_and_is_distinct_from_modified() {
        let items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("a.txt", FileType::File, 0, 200),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::Name);

        let parent = model.data(0).expect("`..` の行");
        assert_eq!(parent.created_text, "");
        assert_eq!(parent.modified_text, "");

        let file = model.data(1).expect("a.txt の行");
        assert!(!file.created_text.is_empty());
        // フィクスチャの作成日時は更新日時と逆向きなので、同じ値になったら取り違えている。
        assert_ne!(file.created_text, file.modified_text);

        // 作成日時を供給しない項目は、更新日時が無いときと同じ「不明」表記へ落ちる。
        let bare = FileItem::new(
            "b.txt".to_string(),
            PathBuf::from("b.txt"),
            FileType::File,
            0,
            None,
            0,
        );
        let unsupplied = FileItemModel::new(vec![bare]).data(0).expect("b.txt の行");
        assert_eq!(unsupplied.created_text, unsupplied.modified_text);
        assert!(!unsupplied.created_text.is_empty());
    }

    /// 作成日時ソート（#1500）は `created` で並び、**更新日時とは独立**であること。
    ///
    /// フィクスチャの作成日時は更新日時と逆向き（[`CTIME_BASE`]）なので、`CreatedTime` で
    /// 誤って `last_modified` を読む実装はここで逆順になって落ちる。
    #[test]
    fn sort_by_created_time_orders_ascending_and_is_independent_of_modified() {
        let items = vec![
            item("mtime-new", FileType::File, 0, 300),
            item("mtime-old", FileType::File, 0, 100),
            item("mtime-mid", FileType::File, 0, 200),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::ModifiedTime);
        assert_eq!(names(&model), vec!["mtime-old", "mtime-mid", "mtime-new"]);
        // 作成日時は逆向きに振ってあるので、並びも反対になる。
        model.set_sort_role(SortRole::CreatedTime);
        assert_eq!(names(&model), vec!["mtime-new", "mtime-mid", "mtime-old"]);
        model.set_sort(SortSpec::single(SortRole::CreatedTime, true));
        assert_eq!(names(&model), vec!["mtime-old", "mtime-mid", "mtime-new"]);
    }

    /// 作成日時を供給しない FS（全件 `None`）でも全順序が壊れず、名前タイブレークだけが
    /// 効いた並びになること（#1500）。書庫・S3・SFTP でヘッダーを押したときの挙動。
    #[test]
    fn sort_by_created_time_falls_back_to_name_when_unsupplied() {
        let bare = |name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(name),
                FileType::File,
                0,
                None,
                0,
            )
        };
        let items = vec![bare("c.txt"), bare("a.txt"), bare("b.txt")];
        assert!(items.iter().all(|i| i.created.is_none()));
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::CreatedTime);
        assert_eq!(names(&model), vec!["a.txt", "b.txt", "c.txt"]);
    }

    /// 事前計算キーによる比較 ([`key_cmp`]) が、`FileItem` を直接比較する素朴な参照実装と
    /// **全ロールで同一順序**を返すことを検証する（#540: アロケーション排除のリグレッション防止）。
    ///
    /// キーは自然順 OFF で作る。参照実装は #1357 以前の素の `to_lowercase()` 比較で、
    /// **OFF の並びが従来と完全に一致する**ことがこのテストの担保でもある。
    #[test]
    fn key_cmp_matches_reference_item_cmp_for_all_roles() {
        use std::cmp::Ordering;
        // 参照実装: 旧 item_cmp と同等のロジック（毎回 to_lowercase）。
        fn ref_cmp(a: &FileItem, b: &FileItem, sort: SortRole) -> Ordering {
            let pa = a.file_type == FileType::ParentDir;
            let pb = b.file_type == FileType::ParentDir;
            if pa != pb {
                return pb.cmp(&pa);
            }
            if a.is_dir() != b.is_dir() {
                return b.is_dir().cmp(&a.is_dir());
            }
            match sort {
                SortRole::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortRole::Size => a.size.cmp(&b.size),
                SortRole::ModifiedTime => a.last_modified.cmp(&b.last_modified),
                SortRole::CreatedTime => a.created.cmp(&b.created),
                SortRole::Type => a
                    .path
                    .extension()
                    .map(|e| e.to_ascii_lowercase())
                    .cmp(&b.path.extension().map(|e| e.to_ascii_lowercase())),
                // 新規に作ったキーは全件 `Unscanned`＝値なしで同値。名前タイブレークだけが効く。
                SortRole::Metadata(_) => Ordering::Equal,
            }
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        }

        let items = [
            item("..", FileType::ParentDir, 0, 0),
            item("Zebra.TXT", FileType::File, 30, 100),
            item("apple.txt", FileType::File, 10, 300),
            item("Banana.zip", FileType::File, 10, 300),
            item("dir_b", FileType::Directory, 0, 50),
            item("Dir_A", FileType::Directory, 0, 50),
            item("noext", FileType::File, 10, 200),
            item("apple.txt", FileType::File, 10, 300), // 完全同名（安定タイブレーク確認）
            item("img2.png", FileType::File, 10, 300),  // 連番（自然順 OFF では img10 が先）
            item("img10.png", FileType::File, 10, 300),
        ];
        let keys: Vec<SortKey> = items
            .iter()
            .map(|it| SortKey::from_item(it, false))
            .collect();
        for &role in ALL_SORT_ROLES {
            for (i, ai) in items.iter().enumerate() {
                for (j, bj) in items.iter().enumerate() {
                    assert_eq!(
                        key_cmp(&keys[i], &keys[j], &SortSpec::single(role, false)),
                        ref_cmp(ai, bj, role),
                        "mismatch role={role:?} i={i} j={j}"
                    );
                }
            }
        }
    }

    #[test]
    fn descending_reverses_within_group_but_keeps_dirs_and_parentdir_first() {
        let items = vec![
            item("file.txt", FileType::File, 0, 0),
            item("zdir", FileType::Directory, 0, 0),
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 0),
            item("Apple.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // 降順 Name: `..` 先頭・ディレクトリ優先は不変、各グループ内だけ名前降順。
        model.set_sort(SortSpec::single(SortRole::Name, true));
        assert!(model.descending());
        assert_eq!(
            names(&model),
            vec!["..", "zdir", "adir", "file.txt", "Apple.txt"]
        );
        // set_sort_role は昇順へ戻す。
        model.set_sort_role(SortRole::Name);
        assert!(!model.descending());
        assert_eq!(
            names(&model),
            vec!["..", "adir", "zdir", "Apple.txt", "file.txt"]
        );
    }

    #[test]
    fn background_sort_pipeline_matches_sync_set_sort() {
        // #540 経路B: スナップショット → sorted_order（ワーカー相当）→ apply_sorted_order が、
        // 同期 set_sort と全ロール・両方向で同一の表示順になることを保証する。
        let base = vec![
            item("file.txt", FileType::File, 30, 100),
            item("zdir", FileType::Directory, 0, 50),
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 70),
            item("Apple.zip", FileType::File, 10, 300),
            item("banana.txt", FileType::File, 20, 200),
        ];
        for &role in ALL_SORT_ROLES {
            for descending in [false, true] {
                // 同期版。
                let mut sync_model = FileItemModel::new(base.clone());
                sync_model.set_sort(SortSpec::single(role, descending));
                let by_sync = names(&sync_model);

                // 背景版: snapshot → sorted_order → apply_sorted_order。
                let mut bg_model = FileItemModel::new(base.clone());
                let snapshot = bg_model.sort_snapshot();
                let new_order = snapshot.sorted_order(SortSpec::single(role, descending));
                bg_model.apply_sorted_order(SortSpec::single(role, descending), new_order);
                let by_bg = names(&bg_model);

                assert_eq!(by_sync, by_bg, "role={role:?} descending={descending}");
                assert_eq!(bg_model.descending(), descending);
            }
        }
    }

    // ============================================================
    // 多段ソート（#1462）
    // ============================================================

    /// config 文字列への変換は往復でき、読めない要素・重複・主キーと同じ基準・4 つ目以降は捨てる。
    #[test]
    fn sort_spec_config_str_roundtrip_and_unknown_dropped() {
        let spec = SortSpec::single(SortRole::Type, true)
            .toggled_secondary(SortRole::Size)
            .toggled_secondary(SortRole::Size)
            .toggled_secondary(SortRole::ModifiedTime);
        let strs = spec.secondary_config_strs();
        assert_eq!(strs, vec!["size:desc", "modified:asc"]);
        assert_eq!(SortSpec::from_config(SortRole::Type, true, &strs), spec);
        assert!(
            SortSpec::single(SortRole::Name, false)
                .secondary_config_strs()
                .is_empty()
        );

        let dirty: Vec<String> = [
            "bogus:asc",
            "size",
            "size:sideways",
            "type:asc",
            "size:asc",
            "size:desc",
            "created:desc",
            "modified:asc",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let parsed = SortSpec::from_config(SortRole::Type, false, &dirty);
        assert_eq!(
            parsed.keys(),
            &[
                (SortRole::Type, false),
                (SortRole::Size, false),
                (SortRole::CreatedTime, true)
            ],
            "未知・形式不正・主キー重複・既出重複は捨て、3 キーで打ち切る"
        );
    }

    /// 副キー付きの指定を組む（先頭が主キー）。
    fn spec_of(keys: &[(SortRole, bool)]) -> SortSpec {
        let mut spec = SortSpec::single(keys[0].0, keys[0].1);
        for &(role, descending) in &keys[1..] {
            spec = spec.toggled_secondary(role);
            if descending {
                spec = spec.toggled_secondary(role);
            }
        }
        assert_eq!(spec.keys(), keys, "組み立てた指定が意図どおり");
        spec
    }

    /// 拡張子・更新日時の組み合わせが揃った、副キーの効きを見るための一覧。
    fn multi_key_items() -> Vec<FileItem> {
        vec![
            item("a.txt", FileType::File, 10, 100),
            item("b.txt", FileType::File, 30, 300),
            item("c.zip", FileType::File, 20, 200),
            item("d.txt", FileType::File, 20, 200),
        ]
    }

    /// Ctrl+クリックの副キー巡回: 追加（昇順）→ 降順 → 解除。解除後は元の指定へ戻る。
    #[test]
    fn sort_spec_ctrl_toggle_cycles_asc_desc_then_removes() {
        let base = SortSpec::single(SortRole::Name, false);
        let added = base.toggled_secondary(SortRole::Size);
        assert_eq!(
            added.keys(),
            &[(SortRole::Name, false), (SortRole::Size, false)]
        );
        let desc = added.toggled_secondary(SortRole::Size);
        assert_eq!(
            desc.keys(),
            &[(SortRole::Name, false), (SortRole::Size, true)]
        );
        let removed = desc.toggled_secondary(SortRole::Size);
        assert_eq!(removed, base);
    }

    /// 主キー列の Ctrl+クリックは主の向きだけを反転し、副キーは保つ。
    #[test]
    fn sort_spec_toggle_on_primary_flips_direction_keeping_secondaries() {
        let spec = spec_of(&[(SortRole::Type, false), (SortRole::ModifiedTime, true)]);
        let flipped = spec.toggled_secondary(SortRole::Type);
        assert_eq!(
            flipped.keys(),
            &[(SortRole::Type, true), (SortRole::ModifiedTime, true)]
        );
    }

    /// 満杯（3 キー）で未使用の基準を足すと、最後の副キーが置き換わる。
    #[test]
    fn sort_spec_toggle_beyond_max_replaces_last_secondary() {
        let full = spec_of(&[
            (SortRole::Name, false),
            (SortRole::Size, true),
            (SortRole::Type, false),
        ]);
        assert_eq!(full.keys().len(), MAX_SORT_KEYS);
        let replaced = full.toggled_secondary(SortRole::ModifiedTime);
        assert_eq!(
            replaced.keys(),
            &[
                (SortRole::Name, false),
                (SortRole::Size, true),
                (SortRole::ModifiedTime, false)
            ]
        );
    }

    /// 主キーの基準を替えると副キーは消え、主の向きは保つ。同じ基準なら何も変えない。
    #[test]
    fn sort_spec_with_primary_role_clears_secondaries() {
        let spec = spec_of(&[(SortRole::Type, true), (SortRole::Size, false)]);
        assert_eq!(
            spec.with_primary_role(SortRole::Name),
            SortSpec::single(SortRole::Name, true)
        );
        assert_eq!(spec.with_primary_role(SortRole::Type), spec);
        // 向きだけを替える操作は副キーを保つ。
        assert_eq!(
            spec.with_primary_descending(false).secondary(),
            spec.secondary()
        );
        assert_eq!(
            spec.cleared_secondary(),
            SortSpec::single(SortRole::Type, true)
        );
    }

    /// 主キーが同値の行は副キーで並ぶ（Type → 更新日時 降順で、同じ拡張子の中が新しい順）。
    #[test]
    fn multi_key_sort_orders_ties_by_secondary() {
        let mut model = FileItemModel::new(multi_key_items());
        model.set_sort(SortSpec::single(SortRole::Type, false));
        assert_eq!(
            names(&model),
            vec!["a.txt", "b.txt", "d.txt", "c.zip"],
            "副キー無しは名前タイブレーク（前提）"
        );
        model.set_sort(spec_of(&[
            (SortRole::Type, false),
            (SortRole::ModifiedTime, true),
        ]));
        assert_eq!(names(&model), vec!["b.txt", "d.txt", "a.txt", "c.zip"]);
    }

    /// 各キーの向きは独立している（主キー降順でも副キーは昇順のまま）。
    #[test]
    fn multi_key_directions_are_independent_per_key() {
        let mut model = FileItemModel::new(multi_key_items());
        model.set_sort(spec_of(&[
            (SortRole::Type, true),
            (SortRole::ModifiedTime, false),
        ]));
        assert_eq!(names(&model), vec!["c.zip", "a.txt", "d.txt", "b.txt"]);
    }

    /// 単一キーの指定は、全ロール × 昇降で従来の規則（`..` 先頭・ディレクトリ優先、続けて
    /// ロール比較＋名前タイブレークを降順なら丸ごと反転）と一致する。
    #[test]
    fn single_key_spec_matches_legacy_order_for_all_roles() {
        use std::cmp::Ordering;
        fn legacy_cmp(a: &FileItem, b: &FileItem, role: SortRole, descending: bool) -> Ordering {
            let pa = a.file_type == FileType::ParentDir;
            let pb = b.file_type == FileType::ParentDir;
            if pa != pb {
                return pb.cmp(&pa);
            }
            if a.is_dir() != b.is_dir() {
                return b.is_dir().cmp(&a.is_dir());
            }
            let ord = match role {
                SortRole::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortRole::Size => a.size.cmp(&b.size),
                SortRole::ModifiedTime => a.last_modified.cmp(&b.last_modified),
                SortRole::CreatedTime => a.created.cmp(&b.created),
                SortRole::Type => a
                    .path
                    .extension()
                    .map(|e| e.to_ascii_lowercase())
                    .cmp(&b.path.extension().map(|e| e.to_ascii_lowercase())),
                // 全件 `Unscanned`＝値なしで同値（上の参照実装と同じ）。
                SortRole::Metadata(_) => Ordering::Equal,
            }
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            if descending { ord.reverse() } else { ord }
        }
        let items = [
            item("..", FileType::ParentDir, 0, 0),
            item("Zebra.TXT", FileType::File, 30, 100),
            item("apple.txt", FileType::File, 10, 300),
            item("Banana.zip", FileType::File, 10, 300),
            item("dir_b", FileType::Directory, 0, 50),
            item("Dir_A", FileType::Directory, 0, 50),
            item("noext", FileType::File, 10, 200),
            item("cherry.txt", FileType::File, 10, 300),
        ];
        let keys: Vec<SortKey> = items
            .iter()
            .map(|it| SortKey::from_item(it, false))
            .collect();
        for &role in ALL_SORT_ROLES {
            for descending in [false, true] {
                let spec = SortSpec::single(role, descending);
                for (i, ai) in items.iter().enumerate() {
                    for (j, bj) in items.iter().enumerate() {
                        assert_eq!(
                            key_cmp(&keys[i], &keys[j], &spec),
                            legacy_cmp(ai, bj, role, descending),
                            "role={role:?} descending={descending} i={i} j={j}"
                        );
                    }
                }
            }
        }
    }

    /// 背景ソート（スナップショット → ワーカー相当 → 適用）が、副キー付きの指定でも同期ソートと
    /// 同じ表示順になる。
    #[test]
    fn background_sort_pipeline_matches_sync_for_multi_key_specs() {
        let specs = [
            spec_of(&[(SortRole::Type, false), (SortRole::ModifiedTime, true)]),
            spec_of(&[(SortRole::Type, true), (SortRole::Size, false)]),
            spec_of(&[
                (SortRole::Size, true),
                (SortRole::Type, false),
                (SortRole::CreatedTime, true),
            ]),
        ];
        let mut base = multi_key_items();
        base.push(item("zdir", FileType::Directory, 0, 50));
        base.push(item("..", FileType::ParentDir, 0, 0));
        for spec in specs {
            let mut sync_model = FileItemModel::new(base.clone());
            sync_model.set_sort(spec);

            let mut bg_model = FileItemModel::new(base.clone());
            let order = bg_model.sort_snapshot().sorted_order(spec);
            bg_model.apply_sorted_order(spec, order);

            assert_eq!(names(&sync_model), names(&bg_model), "spec={spec:?}");
            assert_eq!(bg_model.sort_spec(), spec);
        }
    }

    /// 副キー付きのソート中でも、差分挿入は二分探索で全件再ソートと同じ位置へ入る。
    #[test]
    fn insert_item_keeps_multi_key_order() {
        let spec = spec_of(&[(SortRole::Type, false), (SortRole::ModifiedTime, true)]);
        let mut model = FileItemModel::new(multi_key_items());
        model.set_sort(spec);
        let extra = [
            item("e.txt", FileType::File, 5, 250),
            item("f.zip", FileType::File, 5, 50),
            item("g.txt", FileType::File, 5, 10),
        ];
        let mut all = multi_key_items();
        for it in extra {
            all.push(it.clone());
            model.insert_item(it);
        }
        let mut expected = FileItemModel::new(all);
        expected.set_sort(spec);
        assert_eq!(names(&model), names(&expected));
    }

    /// サイズが副キーのときも、測った合計サイズで並べ直す（主キーがサイズのときだけ並べ直すと、
    /// 次の差分挿入の二分探索が前提を失う）。
    #[test]
    fn measured_sizes_reorder_when_size_is_a_secondary_key() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort(spec_of(&[(SortRole::Type, false), (SortRole::Size, false)]));
        assert_eq!(
            names(&model),
            vec!["..", "adir", "bdir", "cdir", "file.txt"],
            "計算前は全フォルダーが 0 バイト扱い（前提）"
        );
        let (a, c) = (sid(&model, "adir"), sid(&model, "cdir"));
        assert!(
            model.set_measured_sizes([(a, 900), (c, 300)]),
            "サイズが副キーでも並びが変わったと答えるべき"
        );
        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "file.txt"]
        );
    }

    #[test]
    fn sort_snapshot_shares_keys_without_blocking_diff() {
        // snapshot 中（Arc 共有中）でも差分挿入が機能する（make_mut で COW）。
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 0, 0),
            item("c.txt", FileType::File, 0, 0),
        ]);
        let snapshot = model.sort_snapshot();
        // 共有中に挿入（make_mut が走る）。
        let pos = model.insert_item(item("b.txt", FileType::File, 0, 0));
        assert_eq!(pos, 1);
        assert_eq!(names(&model), vec!["a.txt", "b.txt", "c.txt"]);
        // 古い snapshot は挿入前の 2 件のままで整列できる（陳腐化＝呼び出し側が世代で破棄）。
        let order = snapshot.sorted_order(SortSpec::single(SortRole::Name, false));
        assert_eq!(order.len(), 2);
    }

    // ============================================================
    // 計算済みフォルダーサイズのソート反映（#1426）
    // ============================================================

    /// `..`・フォルダー 3 件・ファイル 1 件。フォルダーの `size` は列挙では常に 0 なので、
    /// 計算しない限りサイズ列で並べ替えても 3 件の間に順序が付かない。
    fn folders_for_measurement() -> Vec<FileItem> {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 0),
            item("bdir", FileType::Directory, 0, 0),
            item("cdir", FileType::Directory, 0, 0),
            item("file.txt", FileType::File, 500, 0),
        ];
        sort_in_display_order(&mut items);
        items
    }

    /// 名前から安定 ID（source index）を引く。計算結果の宛先は表示 index ではなく安定 ID。
    fn sid(model: &FileItemModel, name: &str) -> usize {
        model.source_id_of(name).expect("測る対象が一覧にいるべき")
    }

    /// 計算済みのフォルダーが実サイズ順に並び、**未計算のフォルダーは 0 バイト扱いのまま**
    /// 残る（計算していない行まで巻き込んで並べ替えない）。
    #[test]
    fn measured_folder_sizes_order_the_size_column() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        // 計算前: フォルダーは全て 0 バイト扱いで、同値タイブレークの名前順に並ぶ。
        assert_eq!(
            names(&model),
            vec!["..", "adir", "bdir", "cdir", "file.txt"]
        );

        let (a, c) = (sid(&model, "adir"), sid(&model, "cdir"));
        assert!(
            model.set_measured_sizes([(a, 900), (c, 300)]),
            "サイズ列で並べ替え中なら表示順が変わったと答えるべき"
        );

        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "file.txt"],
            "測った 2 件が実サイズ順へ、未計算の bdir は 0 のまま先頭へ"
        );
    }

    /// 降順のトグルにも従う。`..` 先頭・ディレクトリ優先のグルーピングは反転しない。
    ///
    /// 併せて、**現在のロールがサイズ列でなくても値はキーへ載る**ことを見る（載せ損ねていると、
    /// 計算後にサイズ列へ切り替えたときだけ 0 バイト扱いに戻る）。
    #[test]
    fn measured_sizes_follow_the_descending_toggle() {
        let mut model = FileItemModel::new(folders_for_measurement());
        let (a, c) = (sid(&model, "adir"), sid(&model, "cdir"));
        // 既定ロール（Name）で測ってから、サイズ列の降順へ切り替える。
        assert!(!model.set_measured_sizes([(a, 900), (c, 300)]));
        model.set_sort(SortSpec::single(SortRole::Size, true));

        assert_eq!(
            names(&model),
            vec!["..", "adir", "cdir", "bdir", "file.txt"]
        );
    }

    /// サイズ列以外で並べ替えているときは並びを変えない（他のロールはサイズを見ない）。
    ///
    /// **`false` を返すこと自体が契約**である。ビューはこの戻り値で「インライン編集を畳んで
    /// 選択を作り直す」後始末へ進むかを決めるので、ここが `true` を返すようになると、行が
    /// 1 つも動いていないのに編集中の改名が黙って捨てられる。
    #[test]
    fn measuring_under_another_role_does_not_reorder() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Name);
        let before = names(&model);
        let a = sid(&model, "adir");

        assert!(!model.set_measured_sizes([(a, 900)]));

        assert_eq!(names(&model), before);
    }

    /// サイズ列で並べ替えていても、**測った行が同じ位置に留まるなら `false`**。並べ替えた事実を
    /// そのまま返すと、1 フォルダーだけ測った・末尾のフォルダーを測ったといった日常的な場合に、
    /// 行が 1 つも動いていないのにビューが編集中のインラインリネームを畳んでしまう。
    #[test]
    fn measuring_a_folder_that_stays_put_reports_no_reorder() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        // 昇順で末尾のフォルダー。実サイズが入っても後ろには誰もいないので位置は変わらない。
        let c = sid(&model, "cdir");

        assert!(!model.set_measured_sizes([(c, 900)]));

        assert_eq!(
            names(&model),
            vec!["..", "adir", "bdir", "cdir", "file.txt"]
        );
        // 値そのものは載っている（次に測った行との比較で効く）。
        let a = sid(&model, "adir");
        assert!(model.set_measured_sizes([(a, 1_500)]));
        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "file.txt"],
            "先に測った cdir(900) の値が比較に効いているべき"
        );
    }

    /// `clear_measured_sizes` は計算値を外し、サイズ列で並べていれば元の並びへ戻る。存在しない
    /// id・空入力・既に `None` の id は `false`。
    #[test]
    fn clearing_measured_sizes_restores_the_listing_order() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        let (a, c) = (sid(&model, "adir"), sid(&model, "cdir"));
        assert!(model.set_measured_sizes([(a, 900), (c, 300)]));
        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "file.txt"]
        );

        assert!(model.clear_measured_sizes([a, c]), "並びが元へ戻るはず");
        assert_eq!(
            names(&model),
            vec!["..", "adir", "bdir", "cdir", "file.txt"],
            "計算値を外したら 0 バイト扱いの名前順へ戻るはず"
        );

        // 存在しない id・空入力・既に None の id は何も変えない。
        assert!(!model.clear_measured_sizes([999]));
        assert!(!model.clear_measured_sizes(Vec::<usize>::new()));
        assert!(!model.clear_measured_sizes([a]), "既に None のはず");
    }

    /// 一覧にいない安定 ID と空の入力は素通しする（走査中に消えた対象の結果が届きうる）。
    #[test]
    fn an_unknown_stable_id_or_empty_input_changes_nothing() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        let before = names(&model);

        assert!(!model.set_measured_sizes([(999, 900)]));
        assert!(!model.set_measured_sizes(Vec::<(usize, u64)>::new()));

        assert_eq!(names(&model), before);
    }

    /// 差分更新で計算値は落ちる。中身が変わった時点で合計は陳腐化しており、サイズ列の表示
    /// （ビュー側 `cell_overrides`）も同じ差分で捨てられる。片方だけ残すと、列は空なのに
    /// 並びだけが古い合計を主張する。
    #[test]
    fn updating_an_item_drops_its_measured_size() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        let a = sid(&model, "adir");
        model.set_measured_sizes([(a, 900)]);
        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "file.txt"]
        );

        model.update_item("adir", item("adir", FileType::Directory, 0, 999));

        assert_eq!(
            names(&model),
            vec!["..", "adir", "bdir", "cdir", "file.txt"],
            "計算値ごと 0 バイト扱いへ戻るべき"
        );
    }

    /// 背景ソート（#540 経路B）も計算値で並べる。比較キーではなく別のサイドテーブルへ置くと、
    /// スナップショットに乗らず**ワーカーだけが計算前の順序を返す**。
    #[test]
    fn the_background_sort_pipeline_carries_measured_sizes() {
        for descending in [false, true] {
            let expected = if descending {
                vec!["..", "adir", "cdir", "bdir", "file.txt"]
            } else {
                vec!["..", "bdir", "cdir", "adir", "file.txt"]
            };

            // 同期版。
            let mut sync_model = FileItemModel::new(folders_for_measurement());
            let (a, c) = (sid(&sync_model, "adir"), sid(&sync_model, "cdir"));
            sync_model.set_measured_sizes([(a, 900), (c, 300)]);
            sync_model.set_sort(SortSpec::single(SortRole::Size, descending));

            // 背景版: 計算値を載せてから snapshot → sorted_order（ワーカー相当）→ 適用。
            let mut bg_model = FileItemModel::new(folders_for_measurement());
            bg_model.set_measured_sizes([(a, 900), (c, 300)]);
            let order = bg_model
                .sort_snapshot()
                .sorted_order(SortSpec::single(SortRole::Size, descending));
            bg_model.apply_sorted_order(SortSpec::single(SortRole::Size, descending), order);

            assert_eq!(names(&sync_model), expected, "descending={descending}");
            assert_eq!(names(&bg_model), expected, "descending={descending}");
        }
    }

    /// 計算値を載せた直後でも「`order` は現在のロールで整列済み」の不変条件が保たれている。
    /// 破れていると、次に届いた監視差分の二分探索（`insertion_point`）が誤った位置へ挿入する
    /// ——キーだけ書き換えて並べ替えを呼び出し側へ委ねると、忘れた経路でここが静かに壊れる。
    #[test]
    fn a_diff_after_measuring_still_inserts_at_the_sorted_position() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        let a = sid(&model, "adir");
        model.set_measured_sizes([(a, 900)]);

        model.insert_item(item("new.txt", FileType::File, 100, 0));

        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "new.txt", "file.txt"]
        );
    }

    // ─── メタデータの並べ替え（#1385 M2） ───────────────────────────────────

    fn meta_title(t: &str) -> Option<Arc<ItemMetadata>> {
        Some(Arc::new(ItemMetadata {
            title: Some(t.to_string()),
            ..Default::default()
        }))
    }

    fn meta_artist(t: &str) -> Option<Arc<ItemMetadata>> {
        Some(Arc::new(ItemMetadata {
            artists: vec![t.to_string()],
            ..Default::default()
        }))
    }

    const TITLE: SortRole = SortRole::Metadata(MetadataField::Title);

    /// 値あり 2（p: "Beta", q: "Alpha"）・走査済み値なし 1（r）・未走査 1（s）・フォルダー 1。
    fn metadata_model() -> FileItemModel {
        let mut model = FileItemModel::new(vec![
            item("dir", FileType::Directory, 0, 0),
            item("p.txt", FileType::File, 1, 0),
            item("q.txt", FileType::File, 1, 0),
            item("r.txt", FileType::File, 1, 0),
            item("s.txt", FileType::File, 1, 0),
        ]);
        let (p, q, r) = (
            sid(&model, "p.txt"),
            sid(&model, "q.txt"),
            sid(&model, "r.txt"),
        );
        model.set_item_metadata([(p, meta_title("Beta")), (q, meta_title("Alpha")), (r, None)]);
        model
    }

    /// 値の無い項目は昇順でも降順でも末尾。向きの反転は値どうしの比較にだけ掛かり、フォルダーは
    /// 先頭のまま。落ちる条件: 向きを「有無」にまで掛ける（降順で空が先頭へ来る）／空を先頭へ置く。
    #[test]
    fn metadata_sort_puts_missing_values_last_in_both_directions() {
        let mut model = metadata_model();
        model.set_sort(SortSpec::single(TITLE, false));
        assert_eq!(
            names(&model),
            vec!["dir", "q.txt", "p.txt", "r.txt", "s.txt"]
        );
        model.set_sort(SortSpec::single(TITLE, true));
        assert_eq!(
            names(&model),
            vec!["dir", "p.txt", "q.txt", "s.txt", "r.txt"],
            "降順: 値あり同士は反転、空どうしは名前タイブレーク（降順）で末尾"
        );
    }

    /// 値の有無は**並べているフィールド**で決まる。タイトルだけを持つ音楽ファイルは、撮影日時で
    /// 並べると値なしとして末尾へ行く（実機で観測した欠陥: 項目が何かしらのメタデータを持てば
    /// 「値あり」と見なし、写真の間に名前順で混ざっていた）。昇順・降順とも同じ。
    #[test]
    fn metadata_presence_is_judged_per_field() {
        use std::time::{Duration, SystemTime};
        let taken = |secs: u64| {
            Some(Arc::new(ItemMetadata {
                date_taken: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
                ..Default::default()
            }))
        };
        let mut model = FileItemModel::new(vec![
            item("a.mp3", FileType::File, 1, 0),
            item("b.jpg", FileType::File, 1, 0),
            item("c.jpg", FileType::File, 1, 0),
            item("d.txt", FileType::File, 1, 0),
        ]);
        let (a, b, c, d) = (
            sid(&model, "a.mp3"),
            sid(&model, "b.jpg"),
            sid(&model, "c.jpg"),
            sid(&model, "d.txt"),
        );
        model.set_item_metadata([
            (a, meta_title("Song")),
            (b, taken(200)),
            (c, taken(100)),
            (d, None),
        ]);
        let date = SortRole::Metadata(MetadataField::DateTaken);
        model.set_sort(SortSpec::single(date, false));
        assert_eq!(names(&model), vec!["c.jpg", "b.jpg", "a.mp3", "d.txt"]);
        model.set_sort(SortSpec::single(date, true));
        assert_eq!(names(&model), vec!["b.jpg", "c.jpg", "d.txt", "a.mp3"]);
    }

    fn meta_width(w: u32) -> Option<Arc<ItemMetadata>> {
        Some(Arc::new(ItemMetadata {
            width: Some(w),
            ..Default::default()
        }))
    }

    /// メタデータ条件のフィルターは未走査を隠し、走査結果が載ると該当だけが現れる（#2572）。
    /// 落ちる条件: 未走査を通す／`set_item_metadata` がフィルターのために view を組み直さない。
    #[test]
    fn metadata_filter_hides_unscanned_then_reveals_on_scan() {
        let mut model = FileItemModel::new(vec![
            item("..", FileType::ParentDir, 0, 0),
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        assert!(!model.filter_reads_metadata());
        model.set_filter(Some("width:>100"));
        assert_eq!(names(&model), vec![".."]);
        assert!(model.filter_awaits_metadata());
        assert!(model.filter_reads_metadata());
        assert_eq!(
            model.set_item_metadata([(a, meta_width(200)), (b, meta_width(50))]),
            ViewChange::Rows
        );
        assert_eq!(names(&model), vec!["..", "a.txt"]);
        assert!(!model.filter_awaits_metadata());
    }

    /// 全件が不一致のまま走査が終わっても、待ちが解けたことを `Layout` で返す（PR#2608 レビュー）。
    /// 落ちる条件: 可視集合が空のまま変わらないので `Unchanged` を返し、ビューが再描画されず
    /// 「メタデータを読み込み中…」が残る。
    #[test]
    fn metadata_filter_reports_wait_end_when_nothing_matches() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        model.set_filter(Some("width:>1920"));
        assert!(model.filter_awaits_metadata());
        assert_eq!(
            model.set_item_metadata([(a, meta_width(10)), (b, None)]),
            ViewChange::Layout
        );
        assert!(names(&model).is_empty());
        assert!(!model.filter_awaits_metadata());
        // 待ちが解けた後に同じ結果を載せ直しても、何も変わらない。
        assert_eq!(
            model.set_item_metadata([(a, meta_width(10))]),
            ViewChange::Unchanged
        );
    }

    /// 値の有無はフィールド単位: タイトルだけの項目は `width:` に不一致、`title:` に一致（#2572）。
    #[test]
    fn metadata_filter_presence_is_per_field() {
        let mut model = FileItemModel::new(vec![item("a.mp3", FileType::File, 1, 0)]);
        let a = sid(&model, "a.mp3");
        model.set_item_metadata([(a, meta_title("Song"))]);
        model.set_filter(Some("width:>0"));
        assert!(names(&model).is_empty());
        model.set_filter(Some("title:song"));
        assert_eq!(names(&model), vec!["a.mp3"]);
    }

    /// 保持フィルターはフォルダーを免除し、未走査ファイルは隠す（#2229 / #2572）。
    #[test]
    fn held_metadata_filter_keeps_dirs() {
        let mut model = FileItemModel::new(vec![
            item("dir", FileType::Directory, 0, 0),
            item("a.txt", FileType::File, 1, 0),
        ]);
        model.set_filter_keeping_dirs("width:>100");
        assert_eq!(names(&model), vec!["dir"]);
    }

    /// 走査の要否はフィルターに追従する（#2572）。
    #[test]
    fn filter_reads_metadata_follows_filter() {
        let mut model = FileItemModel::new(vec![item("a.jpg", FileType::File, 1, 0)]);
        assert!(!model.filter_reads_metadata());
        model.set_filter(Some("width:>1"));
        assert!(model.filter_reads_metadata());
        model.set_filter(None);
        assert!(!model.filter_reads_metadata());
        model.set_filter(Some("*.jpg"));
        assert!(!model.filter_reads_metadata());
    }

    /// 並べ替えるのは現在の指定にメタデータを含むときだけ。戻りは旧 `order` との差。
    #[test]
    fn set_item_metadata_reorders_only_when_sorted_by_metadata() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        // 名前ソート中は並びが変わらない。
        assert_eq!(
            model.set_item_metadata([(a, meta_title("Z")), (b, meta_title("A"))]),
            ViewChange::Unchanged
        );
        assert_eq!(names(&model), vec!["a.txt", "b.txt"]);
        // Metadata ソートへ切り替えると値の順に並ぶ。
        model.set_sort(SortSpec::single(TITLE, false));
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
        // 値を入れ替えると並びが変わる。
        assert_eq!(
            model.set_item_metadata([(a, meta_title("A")), (b, meta_title("Z"))]),
            ViewChange::Rows
        );
        assert_eq!(names(&model), vec!["a.txt", "b.txt"]);
        // 同じ値の再設定は並びが変わらない。
        assert_eq!(
            model.set_item_metadata([(a, meta_title("A")), (b, meta_title("Z"))]),
            ViewChange::Unchanged
        );
        // 存在しない ID と空入力は無視する。
        assert_eq!(
            model.set_item_metadata([(999, meta_title("x"))]),
            ViewChange::Unchanged
        );
        assert_eq!(model.set_item_metadata(Vec::new()), ViewChange::Unchanged);
    }

    /// 副キーがメタデータでも自分で並べ直す（主キーだけを見ると不変条件が破れる）。
    #[test]
    fn set_item_metadata_as_secondary_key() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 5, 0),
            item("b.txt", FileType::File, 5, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        model.set_sort(SortSpec::single(SortRole::Size, false).toggled_secondary(TITLE));
        assert_eq!(
            model.set_item_metadata([(a, meta_title("Z")), (b, meta_title("A"))]),
            ViewChange::Rows
        );
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
    }

    #[test]
    fn unscanned_ids_exclude_directories_and_parent() {
        let mut model = FileItemModel::new(vec![
            item("..", FileType::ParentDir, 0, 0),
            item("dir", FileType::Directory, 0, 0),
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        let mut ids = model.unscanned_metadata_ids();
        ids.sort();
        assert_eq!(ids, vec![a.min(b), a.max(b)]);
        // 走査済み（値なしを含む）は一覧から外れる。
        model.set_item_metadata([(a, None)]);
        assert_eq!(model.unscanned_metadata_ids(), vec![b]);
    }

    /// 差分で作り直した行は `Unscanned` へ戻り、古い値で並ばない。
    #[test]
    fn updating_an_item_resets_its_metadata_to_unscanned() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        model.set_sort(SortSpec::single(TITLE, false));
        model.set_item_metadata([(a, meta_title("Z")), (b, meta_title("A"))]);
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);

        model.update_item("b.txt", item("b.txt", FileType::File, 2, 0));

        assert_eq!(model.unscanned_metadata_ids(), vec![sid(&model, "b.txt")]);
        assert_eq!(
            names(&model),
            vec!["a.txt", "b.txt"],
            "b は値なし扱いで末尾へ"
        );
    }

    /// 背景ソートはメタデータを載せた `keys` を運ぶ（別テーブルに置くとワーカーだけ古い順を返す）。
    #[test]
    fn the_background_sort_pipeline_carries_item_metadata() {
        for descending in [false, true] {
            let spec = SortSpec::single(TITLE, descending);
            let mut sync_model = metadata_model();
            sync_model.set_sort(spec);

            let mut bg_model = metadata_model();
            let order = bg_model.sort_snapshot().sorted_order(spec);
            bg_model.apply_sorted_order(spec, order);

            assert_eq!(
                names(&bg_model),
                names(&sync_model),
                "descending={descending}"
            );
            assert_eq!(
                names(&bg_model)[1],
                if descending { "p.txt" } else { "q.txt" }
            );
        }
    }

    #[test]
    fn metadata_roles_roundtrip_config_strings() {
        for (field, s) in [
            (MetadataField::DateTaken, "date_taken"),
            (MetadataField::Dimensions, "dimensions"),
            (MetadataField::Title, "title"),
            (MetadataField::Artist, "artist"),
            (MetadataField::Album, "album"),
            (MetadataField::PageCount, "pages"),
        ] {
            let role = SortRole::Metadata(field);
            assert_eq!(role.as_config_str(), s);
            assert_eq!(SortRole::from_config_str(s), Some(role));
            assert_eq!(role.metadata_field(), Some(field));
        }
        assert_eq!(SortRole::Name.metadata_field(), None);
    }

    #[test]
    fn metadata_roles_are_groupable() {
        for field in MetadataField::ALL {
            let mut model = metadata_model();
            model.set_group_role(Some(SortRole::Metadata(field)));
            assert_eq!(model.group_role(), Some(SortRole::Metadata(field)));
        }
    }

    /// ソートが名前でも、グループ基準がメタデータなら走査結果でグループを組み直す。
    #[test]
    fn scanned_metadata_regroups_when_only_grouping_uses_metadata() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
            item("c.txt", FileType::File, 1, 0),
        ]);
        let (a, b, c) = (
            sid(&model, "a.txt"),
            sid(&model, "b.txt"),
            sid(&model, "c.txt"),
        );
        model.set_group_role(Some(SortRole::Metadata(MetadataField::Artist)));
        assert_eq!(model.group_spans().len(), 1, "未走査は値なしの 1 グループ");
        assert_eq!(model.group_spans()[0].total, 3);

        // 並び（a, b, c）は同じで、見出しが「値なし(3)」→「Bob(2) / 値なし(1)」に変わる。
        assert_eq!(
            model.set_item_metadata([(a, meta_artist("Bob")), (b, meta_artist("bob")), (c, None),]),
            ViewChange::Layout
        );
        let spans = model.group_spans();
        assert_eq!(
            spans.iter().map(|s| s.total).collect::<Vec<_>>(),
            vec![2, 1],
            "Bob と bob は同じグループ、値なしは末尾"
        );
        assert_eq!(names(&model), vec!["a.txt", "b.txt", "c.txt"]);
    }

    /// 並び（`view`）が同じで見出しだけが変わったら `Layout`、行が動いたら `Rows` と分けて答える。
    ///
    /// 落ちる条件: 見出しだけの変化を `Unchanged` にする（レイアウト同期が走らず見出しが古いまま）／
    /// `Rows` にする（ビューが編集中のインラインリネームを畳む。PR#2576 レビュー P2）。
    #[test]
    fn set_item_metadata_reports_change_when_only_group_spans_change() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        model.set_group_role(Some(SortRole::Metadata(MetadataField::Artist)));
        let view_before = names(&model);
        let spans_before = model.group_spans().to_vec();

        // 全件が値なし → 同一アーティストの 1 グループ。並びは同じ。
        assert_eq!(
            model.set_item_metadata([(a, meta_artist("Bob")), (b, meta_artist("Bob"))]),
            ViewChange::Layout
        );
        assert_eq!(names(&model), view_before);
        assert_ne!(model.group_spans(), spans_before.as_slice());
        // 同じ値の再設定は何も変えない。
        assert_eq!(
            model.set_item_metadata([(a, meta_artist("Bob")), (b, meta_artist("Bob"))]),
            ViewChange::Unchanged
        );
        // b だけ別のアーティスト（A が先）にすると、b が前のグループへ移って行が動く。
        assert_eq!(
            model.set_item_metadata([(b, meta_artist("Alice"))]),
            ViewChange::Rows
        );
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
    }

    #[test]
    fn item_at_returns_items_in_display_order() {
        // 単一ソース化 (#625): item_at(i) は data(i) と同じ表示順のアイテムを返す。
        let base = vec![
            item("banana.txt", FileType::File, 20, 200),
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 70),
            item("Apple.zip", FileType::File, 10, 300),
        ];
        let model = FileItemModel::new({
            let mut v = base.clone();
            sort_in_display_order(&mut v);
            v
        });
        for i in 0..model.count() {
            assert_eq!(model.item_at(i).unwrap().name, model.data(i).unwrap().name);
        }
        assert!(model.item_at(model.count()).is_none(), "範囲外は None");
    }

    #[test]
    fn item_at_tracks_display_order_across_sort_and_diff() {
        // ソート・差分後も item_at の順序が data() の表示順に追従する（#625）。
        let mut items = vec![
            item("a.txt", FileType::File, 30, 0),
            item("b.txt", FileType::File, 10, 0),
            item("c.txt", FileType::File, 20, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_sort(SortSpec::single(SortRole::Size, false));
        let by_item_at: Vec<String> = (0..model.count())
            .map(|i| model.item_at(i).unwrap().name.clone())
            .collect();
        assert_eq!(by_item_at, names(&model));

        // 差分挿入後も一致し続ける。
        model.insert_item(item("d.txt", FileType::File, 15, 0));
        let by_item_at: Vec<String> = (0..model.count())
            .map(|i| model.item_at(i).unwrap().name.clone())
            .collect();
        assert_eq!(by_item_at, names(&model));
    }

    #[test]
    fn descending_size_orders_files_largest_first() {
        let items = vec![
            item("big", FileType::File, 300, 0),
            item("small", FileType::File, 100, 0),
            item("mid", FileType::File, 200, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort(SortSpec::single(SortRole::Size, true));
        assert_eq!(names(&model), vec!["big", "mid", "small"]);
    }

    // ---- 即時フィルター（#642）----

    #[test]
    fn filter_hides_non_matching_and_count_shrinks() {
        let mut items = vec![
            item("apple.txt", FileType::File, 0, 0),
            item("banana.txt", FileType::File, 0, 0),
            item("apricot.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        assert!(!model.is_filtered());

        model.set_filter(Some("ap"));
        assert!(model.is_filtered());
        // "apple" と "apricot" のみ残り、ソート順（名前昇順）を維持する。
        assert_eq!(names(&model), vec!["apple.txt", "apricot.txt"]);
        assert_eq!(model.count(), 2);
    }

    /// #2229: 保持フィルター（`set_filter_keeping_dirs`）はフォルダーを照合から免除して常に表示する
    /// ——保持中に `*.jpg` を掛けてもフォルダーへ辿り・選ぶ導線を残すため。
    #[test]
    fn held_filter_keeps_directories_visible() {
        let mut items = vec![
            item("photos", FileType::Directory, 0, 0),
            item("a.jpg", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_filter_keeping_dirs("*.jpg");

        assert!(model.is_filtered());
        assert_eq!(names(&model), vec!["photos", "a.jpg"]);
    }

    /// 対照: 入力中の一時的な即時フィルター（`set_filter`）はフォルダーも従来どおり絞る（#2229）。
    #[test]
    fn transient_filter_still_hides_directories() {
        let mut items = vec![
            item("photos", FileType::Directory, 0, 0),
            item("a.jpg", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_filter(Some("*.jpg"));

        assert_eq!(names(&model), vec!["a.jpg"]);
    }

    #[test]
    fn filter_is_case_insensitive_substring() {
        let mut items = vec![
            item("README.md", FileType::File, 0, 0),
            item("notes.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        // 大文字小文字無視・部分一致。
        model.set_filter(Some("ME"));
        assert_eq!(names(&model), vec!["README.md"]);
    }

    /// #1987: 即時フィルターが照合するのは**実名**で、表示用に開いた綴りではない。
    ///
    /// 無害化を `ItemRoles` やモデルへ引き上げると、画面に見えている `<U+202E>` は当たるのに
    /// 実名の一部で絞れなくなる——「見えているとおりに打つと出る」の意味が入れ替わる。
    #[test]
    fn filter_matches_the_real_name_not_the_displayed_spelling() {
        let mut items = vec![
            item("photo\u{202E}gnp.exe", FileType::File, 0, 0),
            item("notes.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        // 実名の一部で当たる。
        model.set_filter(Some("gnp"));
        assert_eq!(model.count(), 1);
        // 表示用の綴りでは当たらない（実名には存在しない文字列）。
        model.set_filter(Some("U+202E"));
        assert_eq!(model.count(), 0);
    }

    #[test]
    fn clearing_filter_restores_full_list() {
        let mut items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("a"));
        assert_eq!(names(&model), vec!["a.txt"]);
        // 空白のみ → 解除。
        model.set_filter(Some("   "));
        assert!(!model.is_filtered());
        assert_eq!(names(&model), vec!["a.txt", "b.txt"]);
        // None でも解除。
        model.set_filter(Some("a"));
        model.set_filter(None);
        assert!(!model.is_filtered());
        assert_eq!(names(&model), vec!["a.txt", "b.txt"]);
    }

    #[test]
    fn filter_always_keeps_parent_dir() {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("apple.txt", FileType::File, 0, 0),
            item("zebra.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        // "zzz" はどのファイルにも一致しないが `..` は常に残る。
        model.set_filter(Some("zzz"));
        assert_eq!(names(&model), vec![".."]);
        // 一致語でも `..` は先頭に残る。
        model.set_filter(Some("apple"));
        assert_eq!(names(&model), vec!["..", "apple.txt"]);
    }

    #[test]
    fn filter_preserves_sort_order_when_re_sorting() {
        let items = vec![
            item("a_big", FileType::File, 300, 0),
            item("a_small", FileType::File, 100, 0),
            item("b_mid", FileType::File, 200, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("a_"));
        // フィルター中にサイズ昇順へソート → 該当分がサイズ順で並ぶ。
        model.set_sort(SortSpec::single(SortRole::Size, false));
        assert_eq!(names(&model), vec!["a_small", "a_big"]);
    }

    #[test]
    fn append_during_filter_applies_to_arrivals() {
        let mut model = FileItemModel::new(vec![item("apple.txt", FileType::File, 0, 0)]);
        model.set_filter(Some("ap"));
        // 到着分のうち該当のみ可視ビュー末尾へ。
        model.append_items(vec![
            item("zebra.txt", FileType::File, 0, 0),   // 非該当
            item("apricot.txt", FileType::File, 0, 0), // 該当
        ]);
        assert_eq!(names(&model), vec!["apple.txt", "apricot.txt"]);
        // 解除すれば到着順の全件が見える。
        model.set_filter(None);
        assert_eq!(names(&model), vec!["apple.txt", "zebra.txt", "apricot.txt"]);
    }

    /// #2229: 保持フィルター中のストリーミング追記でも、到着したフォルダーは免除されて末尾へ載る。
    /// 落ちる条件: `append_items` の照合が `filter` の `keep_dirs` を見ない。
    #[test]
    fn held_filter_keeps_directories_arriving_while_streaming() {
        // "apple.txt" は既存分——`*.jpg` に非該当かつフォルダーでないため、フィルター適用時点で
        // 可視から落ちる（保持フィルターがフォルダー**だけ**を免除する対照）。
        let mut model = FileItemModel::new(vec![item("apple.txt", FileType::File, 0, 0)]);
        model.set_filter_keeping_dirs("*.jpg");
        assert!(names(&model).is_empty());
        model.append_items(vec![
            item("zebra.txt", FileType::File, 0, 0),   // 非該当
            item("photos", FileType::Directory, 0, 0), // フォルダー: 免除で常に表示
            item("a.jpg", FileType::File, 0, 0),       // 該当
        ]);
        assert_eq!(names(&model), vec!["photos", "a.jpg"]);
    }

    /// #1356: 即時フィルターは検索と同じトークン文法を解釈し、名前以外の条件でも絞れる。
    #[test]
    fn filter_accepts_tokens_beyond_the_name() {
        let mut items = vec![
            item("work", FileType::Directory, 0, 0),
            item("a.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_filter(Some("type:folder"));
        assert!(model.is_filtered());
        assert_eq!(names(&model), vec!["work"]);
    }

    /// `size:` トークンは `..`（ParentDir）を残したまま小さい項目だけ隠す。
    #[test]
    fn filter_size_token_hides_small_files_and_keeps_parent() {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("small.txt", FileType::File, 100, 0),
            item("big.txt", FileType::File, 5000, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_filter(Some("size:>1KB"));
        assert_eq!(names(&model), vec!["..", "big.txt"]);
    }

    /// `append_items`（列挙中の高速経路）で到着した項目にも同じメタデータ条件が効く。
    /// 落ちる条件: `append_items` の照合だけが `NameMatcher` のままで `size:` を無視する。
    #[test]
    fn append_during_filter_applies_tokens_to_arrivals() {
        let mut model = FileItemModel::new(vec![item("existing.txt", FileType::File, 5000, 0)]);
        model.set_filter(Some("size:>1KB"));
        model.append_items(vec![
            item("small.txt", FileType::File, 100, 0), // 非該当
            item("big.txt", FileType::File, 5000, 0),  // 該当
        ]);
        assert_eq!(names(&model), vec!["existing.txt", "big.txt"]);
    }

    /// 落とすトークンだけの入力（`content:x`）は「条件なし」＝未フィルター扱い。
    #[test]
    fn filter_with_only_dropped_tokens_is_not_a_filter() {
        let mut items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_filter(Some("content:x"));
        assert!(!model.is_filtered());
        assert_eq!(names(&model), vec!["a.txt", "b.txt"]);
    }

    #[test]
    fn stable_id_and_visible_index_are_view_aware_under_filter() {
        let mut items = vec![
            item("apple.txt", FileType::File, 0, 0),
            item("banana.txt", FileType::File, 0, 0),
            item("apricot.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        let sid_apricot = model.stable_id(1).unwrap(); // 並びは apple, apricot, banana
        model.set_filter(Some("ap")); // apple(0), apricot(1)
        // 表示 index 1 は apricot で、その安定 ID は不変。
        assert_eq!(model.stable_id(1), Some(sid_apricot));
        assert_eq!(model.visible_index_of(sid_apricot), Some(1));
        // 非該当 banana は visible_index_of で None。
        let sid_banana = {
            model.set_filter(None);
            let id = model.stable_id(2).unwrap(); // banana
            model.set_filter(Some("ap"));
            id
        };
        assert_eq!(model.visible_index_of(sid_banana), None);
    }

    #[test]
    fn total_count_ignores_filter_and_parent() {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("apple.txt", FileType::File, 0, 0),
            item("banana.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        assert_eq!(model.total_count(), 2); // `..` を除く全件
        model.set_filter(Some("apple"));
        assert_eq!(model.count(), 2); // `..` + apple（可視件数, parent 含む）
        assert_eq!(model.total_count(), 2); // フィルターに依らず 2 のまま
    }

    #[test]
    fn diff_insert_and_remove_maintain_view_under_filter() {
        let items = vec![
            item("apple.txt", FileType::File, 0, 0),
            item("banana.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("ap"));
        assert_eq!(names(&model), vec!["apple.txt"]);
        // 該当する新規挿入は可視ビューに現れる。
        model.insert_item(item("apex.txt", FileType::File, 0, 0));
        assert_eq!(names(&model), vec!["apex.txt", "apple.txt"]);
        // 非該当の挿入は隠れたまま。
        model.insert_item(item("cherry.txt", FileType::File, 0, 0));
        assert_eq!(names(&model), vec!["apex.txt", "apple.txt"]);
        // 可視アイテムの削除はビューから消える。
        model.remove_item("apple.txt");
        assert_eq!(names(&model), vec!["apex.txt"]);
        // 解除で全件（非該当含む）。
        model.set_filter(None);
        assert_eq!(names(&model), vec!["apex.txt", "banana.txt", "cherry.txt"]);
    }

    // ---- ワイルドカードマスク（#859）----

    /// マスク検証用の定番セット（拡張子違い・階層なし）。
    fn mask_model() -> FileItemModel {
        let mut items = vec![
            item("notes.txt", FileType::File, 0, 0),
            item("readme.txt", FileType::File, 0, 0),
            item("photo.jpg", FileType::File, 0, 0),
            item("photo.png", FileType::File, 0, 0),
            item("a.txt.bak", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        FileItemModel::new(items)
    }

    #[test]
    fn mask_filters_by_extension() {
        let mut model = mask_model();
        model.set_filter(Some("*.txt"));
        // 全体一致なので "a.txt.bak" は残らない。
        assert_eq!(names(&model), vec!["notes.txt", "readme.txt"]);
        assert_eq!(model.count(), 2);
    }

    #[test]
    fn mask_question_mark_matches_single_char() {
        let mut items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("ab.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("?.txt"));
        assert_eq!(names(&model), vec!["a.txt"]);
    }

    /// `*` / `?` を含まない入力は従来どおりの部分一致（受け入れ基準）。
    #[test]
    fn input_without_wildcard_stays_substring() {
        let mut model = mask_model();
        model.set_filter(Some(".txt"));
        // 部分一致なので "a.txt.bak" も残る。
        assert_eq!(names(&model), vec!["a.txt.bak", "notes.txt", "readme.txt"]);
    }

    #[test]
    fn mask_is_case_insensitive() {
        let mut model = mask_model();
        model.set_filter(Some("*.TXT"));
        assert_eq!(names(&model), vec!["notes.txt", "readme.txt"]);
    }

    #[test]
    fn semicolon_separated_masks_are_ored() {
        let mut model = mask_model();
        model.set_filter(Some("*.jpg;*.png"));
        assert_eq!(names(&model), vec!["photo.jpg", "photo.png"]);
    }

    /// 区切りの前後空白と空要素（末尾 `;` 等）は読み飛ばす。
    #[test]
    fn semicolon_masks_tolerate_blanks_and_empty_segments() {
        let mut model = mask_model();
        model.set_filter(Some(" *.jpg ; ; *.png ;"));
        assert_eq!(names(&model), vec!["photo.jpg", "photo.png"]);
    }

    /// セミコロンで区切っても各要素は全体一致マスク。ワイルドカードを含まない要素は完全一致。
    #[test]
    fn semicolon_segment_without_wildcard_is_exact_match() {
        let mut model = mask_model();
        model.set_filter(Some("*.png;notes.txt"));
        assert_eq!(names(&model), vec!["notes.txt", "photo.png"]);
    }

    /// 角括弧は一括リネームのワイルドカード（#936）と同じく文字集合として解釈する。
    #[test]
    fn mask_supports_char_class() {
        let mut items = vec![
            item("img1.jpg", FileType::File, 0, 0),
            item("img2.jpg", FileType::File, 0, 0),
            item("imgx.jpg", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("img[0-9]*"));
        assert_eq!(names(&model), vec!["img1.jpg", "img2.jpg"]);
    }

    /// マスクでも `..` は常に残る（#642 の挙動を踏襲）。
    #[test]
    fn mask_always_keeps_parent_dir() {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("notes.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("*.zzz"));
        assert_eq!(names(&model), vec![".."]);
    }

    /// ストリーミング列挙で到着した分にもマスクが効く（部分一致と同じ経路）。
    #[test]
    fn mask_applies_to_streamed_arrivals() {
        let mut model = FileItemModel::new(vec![item("notes.txt", FileType::File, 0, 0)]);
        model.set_filter(Some("*.txt"));
        model.append_items(vec![
            item("photo.jpg", FileType::File, 0, 0), // 非該当
            item("readme.txt", FileType::File, 0, 0),
        ]);
        assert_eq!(names(&model), vec!["notes.txt", "readme.txt"]);
    }

    /// マスクは解除・切り替えできる（`filter_query` は入力そのものを返す）。
    #[test]
    fn mask_query_is_reported_and_clearable() {
        let mut model = mask_model();
        model.set_filter(Some("  *.TXT  "));
        assert_eq!(model.filter_query(), Some("*.TXT"));
        model.set_filter(None);
        assert_eq!(model.filter_query(), None);
        assert_eq!(model.count(), 5);
    }

    // ---- 検索結果の「場所」列（#653 / #1303）----

    /// 所在（`relative_dir`）を載せた `FileItem`。所在を決めるのは列挙側（#1303）で、
    /// モデルは載っている値を表示するだけなので、テストもその形で与える。
    fn item_located(name: &str, ft: FileType, rel: Option<&str>) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            ft,
            0,
            Some(UNIX_EPOCH),
            0,
        )
        .with_relative_dir(
            rel.and_then(|r| crate::domain::file_system::RelativeLocation::from_joined(r, '\\')),
        )
    }

    #[test]
    fn location_disabled_yields_empty_location_and_has_location_false() {
        // 通常一覧は場所テキスト空・has_location false。項目が所在を持っていても出さない
        // （列を出すかはモデルの設定で決まる）。
        let model = FileItemModel::new(vec![item_located("a.txt", FileType::File, Some("sub"))]);
        assert!(!model.has_location());
        assert_eq!(model.data(0).unwrap().location_text, "");
    }

    #[test]
    fn location_text_comes_from_the_item() {
        let items = vec![
            item_located("report.txt", FileType::File, None),
            item_located("a.txt", FileType::File, Some(r"reports\2024")),
            item_located("sub", FileType::Directory, Some("reports")),
        ];
        let model = FileItemModel::with_location(items, true);
        assert!(model.has_location());
        let by_name = |n: &str| {
            (0..model.count())
                .map(|i| model.data(i).unwrap())
                .find(|r| r.name == n)
                .unwrap()
        };
        // 起点直下の項目は空（＝検索起点そのもの）。
        assert_eq!(by_name("report.txt").location_text, "");
        // 深い階層は起点を除いた相対の名前チェーン。
        assert_eq!(by_name("a.txt").location_text, r"reports\2024");
        // フォルダー項目も所在フォルダー（親）を表す。
        assert_eq!(by_name("sub").location_text, "reports");
    }

    /// 全ヒットが起点直下（所在 `None`）でも列は出す。値の有無で列の有無を代用すると、
    /// 深い階層にヒットが出た瞬間だけ列が現れる挙動になる。
    #[test]
    fn location_column_shows_even_when_every_hit_is_directly_under_the_base() {
        let model = FileItemModel::with_location(
            vec![item_located("report.txt", FileType::File, None)],
            true,
        );
        assert!(model.has_location());
        assert_eq!(model.data(0).unwrap().location_text, "");
    }

    #[test]
    fn parent_dir_has_empty_location() {
        // `..`（ParentDir）は所在を持たないため場所テキストは空。
        let model = FileItemModel::with_location(
            vec![item_located("..", FileType::ParentDir, Some("reports"))],
            true,
        );
        assert_eq!(model.data(0).unwrap().location_text, "");
    }

    /// 大規模件数のソート性能を測る簡易ベンチ（既定では `--ignored` 指定時のみ実行）。
    /// `cargo test --release -- --ignored sort_large_directory_benchmark --nocapture` で計測。
    ///
    /// 自然順（#1357）の ON / OFF を両方測る。ON では名前の照合キーを 1 件につき 1 つ余分に
    /// 作るため、列挙直後の整列とモデル構築のコストが増える。切り替えを設定に残す判断
    /// （As/R も速度とのトレードオフを明示して OFF を用意している）の根拠がこの数字。
    #[test]
    #[ignore = "性能計測用。通常CIでは実行しない"]
    fn sort_large_directory_benchmark() {
        use std::time::Instant;
        const N: usize = 1_000_000;
        for natural in [false, true] {
            let _guard = name_sort::NaturalSortGuard::set(natural);
            // 決定的な疑似乱数名（Math.random 不使用）。連番を含むので自然順の対象になる。
            let mut items: Vec<FileItem> = (0..N)
                .map(|i| {
                    let mixed = (i.wrapping_mul(2_654_435_761)) & 0xFFFFFF;
                    item(
                        &format!("file_{mixed:06x}_{i}.dat"),
                        FileType::File,
                        (i % 1000) as u64,
                        (i % 500) as u64,
                    )
                })
                .collect();

            let t0 = Instant::now();
            sort_in_display_order(&mut items);
            let listing = t0.elapsed();

            let t1 = Instant::now();
            let mut model = FileItemModel::new(items);
            let build = t1.elapsed();

            let t2 = Instant::now();
            model.set_sort_role(SortRole::Size);
            let resort = t2.elapsed();

            println!(
                "N={N} natural={natural}: sort_in_display_order={listing:?}, \
                 FileItemModel::new={build:?}, set_sort_role(Size)={resort:?}"
            );
        }
    }

    // ============================================================
    // グループ表示（#880）
    // ============================================================

    /// `..` 付きの一覧を名前でグループ化したモデル。
    fn grouped_model() -> FileItemModel {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("apple.txt", FileType::File, 1, 0),
            item("avocado.txt", FileType::File, 2, 0),
            item("banana.txt", FileType::File, 3, 0),
            item("cherry.txt", FileType::File, 4, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_group_role(Some(SortRole::Name));
        model
    }

    #[test]
    fn grouping_keeps_parent_dir_at_visible_index_zero() {
        // `..` をチェック対象から外す規約（`controller::is_protected`）は「表示 index 0 かつ
        // 名前が `..`」で判定している。グループ化で `..` がどこかのグループへ入ると、
        // この判定が外れて `..` をチェックできてしまう。
        let model = grouped_model();
        assert_eq!(model.data(0).unwrap().name, "..");
        assert_eq!(model.leading_ungrouped(), 1);
        assert_eq!(
            model.group_spans().iter().map(|s| s.total).sum::<usize>(),
            4,
            "グループの総件数に `..` は含まれない"
        );
    }

    #[test]
    fn collapsing_a_group_removes_its_items_from_the_visible_index_space() {
        // 折りたたみを「モデルの可視 index から消す」形にしているのが本 Issue の設計の要。
        // 隠れた index が可視 index 空間に残ると、選択・キー移動・矩形選択・インクリメンタル
        // サーチが「見えていない行」を掴んでしまう。
        let mut model = grouped_model();
        assert_eq!(model.count(), 5); // .. + a×2 + b + c
        let a_group = model
            .group_spans()
            .iter()
            .position(|s| s.total == 2)
            .expect("a 始まりの 2 件グループ");

        assert!(model.toggle_group_collapsed(a_group));
        assert_eq!(model.count(), 3, "畳んだ 2 件が可視 index から消える");
        assert_eq!(model.data(0).unwrap().name, "..");
        assert_eq!(model.data(1).unwrap().name, "banana.txt");
        assert!(model.group_spans()[a_group].collapsed);
        assert_eq!(
            model.group_spans()[a_group].total,
            2,
            "ヘッダーに出す件数は畳んでも実件数のまま"
        );

        // 展開すると元に戻る。
        assert!(model.toggle_group_collapsed(a_group));
        assert_eq!(model.count(), 5);
        assert_eq!(model.data(1).unwrap().name, "apple.txt");
    }

    #[test]
    fn collapsed_items_have_no_visible_index() {
        // 安定 ID → 表示 index の逆引きが `None` を返すこと。ここが古い index を返すと、
        // 非同期に解決したアイコン／サムネイルが別の行へ貼られる。
        let mut model = grouped_model();
        let apple_id = model.source_id_of("apple.txt").expect("apple の安定 ID");
        assert!(model.visible_index_of(apple_id).is_some());

        let a_group = model
            .group_spans()
            .iter()
            .position(|s| s.total == 2)
            .unwrap();
        model.toggle_group_collapsed(a_group);
        assert_eq!(model.visible_index_of(apple_id), None);
    }

    #[test]
    fn grouping_alone_does_not_report_the_model_as_filtered() {
        // ビューは `is_filtered()` を見て「フィルター該当 0 件」のプレースホルダーを出す。
        // グループ化も同じ `view` を使うため、`view.is_some()` を流用すると、全グループを
        // 畳んだだけで「絞り込み結果なし」が出てしまう。
        let mut model = grouped_model();
        assert!(!model.is_filtered());
        for i in (0..model.group_spans().len()).rev() {
            model.toggle_group_collapsed(i);
        }
        assert_eq!(model.count(), 1, "残るのは `..` だけ");
        assert!(!model.is_filtered(), "全部畳んでもフィルター扱いにしない");
    }

    #[test]
    fn grouping_composes_with_the_instant_filter() {
        // フィルター（#642）で絞ってからグループ化する。フィルターで消えた項目はグループの
        // 件数にも現れない。
        let mut model = grouped_model();
        model.set_filter(Some("a"));
        assert!(model.is_filtered());
        // apple / avocado / banana が該当（部分一致）。`..` は常に残る。
        assert_eq!(model.count(), 4);
        assert_eq!(
            model.group_spans().iter().map(|s| s.total).sum::<usize>(),
            3,
            "cherry はフィルターで落ちるのでグループにも入らない"
        );
        model.set_filter(None);
        assert_eq!(model.count(), 5);
    }

    #[test]
    fn descending_sort_reverses_the_group_order() {
        // グループの見出しが A→Z なのに中身が Z→A、という非単調な並びを作らない。
        let mut model = grouped_model();
        model.set_sort(SortSpec::single(SortRole::Name, true));
        let labels: Vec<String> = model
            .group_spans()
            .iter()
            .map(|s| s.label.clone())
            .collect();
        assert_eq!(labels, vec!["C", "B", "A"]);
        assert_eq!(model.data(0).unwrap().name, "..", "降順でも `..` は先頭");
        assert_eq!(model.data(1).unwrap().name, "cherry.txt");
    }

    #[test]
    fn changing_the_group_role_drops_the_collapsed_state() {
        // グループキーは基準ごとに意味が変わるので、基準を変えたら折りたたみは持ち越さない。
        // 持ち越すと、別基準の同じ `order` 値を持つ無関係なグループが畳まれたまま開く。
        let mut model = grouped_model();
        model.toggle_group_collapsed(0);
        assert!(model.group_spans()[0].collapsed);
        model.set_group_role(Some(SortRole::Size));
        assert!(
            model.group_spans().iter().all(|s| !s.collapsed),
            "基準を変えたら全グループが展開状態"
        );
        assert_eq!(model.count(), 5);
    }

    #[test]
    fn clearing_the_group_role_restores_the_plain_sort_order() {
        let mut model = grouped_model();
        model.toggle_group_collapsed(0);
        model.set_group_role(None);
        assert!(model.group_spans().is_empty());
        assert_eq!(model.leading_ungrouped(), 0);
        assert_eq!(model.count(), 5, "折りたたみで隠れていた項目も戻る");
    }

    #[test]
    fn diff_insert_keeps_groups_contiguous() {
        // 差分挿入（#538）は `order` を二分探索で維持する。グループ化はその後段の射影なので、
        // 挿入後もグループが連続していること（＝射影が作り直されていること）を固定する。
        let mut model = grouped_model();
        model.insert_item(item("almond.txt", FileType::File, 9, 0));
        let a_group = model
            .group_spans()
            .iter()
            .position(|s| s.total == 3)
            .expect("a 始まりが 3 件になる");
        assert_eq!(a_group, 0);
        // `..` の次から 3 件連続で a 始まりが並ぶ。
        let names: Vec<String> = (1..4).map(|i| model.data(i).unwrap().name).collect();
        assert_eq!(names, vec!["almond.txt", "apple.txt", "avocado.txt"]);
    }

    #[test]
    fn streaming_append_drops_grouping_until_the_listing_is_rebuilt() {
        // ストリーミング列挙（#533）はソートを維持しない高速経路なので、グループも維持しない。
        // ここで毎バッチ再分配すると、256 件のバッチごとに全件 O(n log n) が走り、大規模
        // フォルダーで UI スレッドが止まる。見出しは列挙完了時の `set_model` で付く。
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("apple.txt", FileType::File, 1, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_group_role(Some(SortRole::Name));
        assert_eq!(model.group_spans().len(), 1, "初回バッチにはグループが付く");

        model.append_items(vec![
            item("banana.txt", FileType::File, 2, 0),
            item("almond.txt", FileType::File, 3, 0),
        ]);
        assert!(
            model.group_spans().is_empty(),
            "列挙中はグループを畳んで到着順のまま並べる"
        );
        assert_eq!(model.leading_ungrouped(), 0);
        assert_eq!(model.count(), 4, "到着分がすべて可視");
        assert_eq!(model.data(3).unwrap().name, "almond.txt", "到着順のまま");
    }

    #[test]
    fn changing_the_group_role_during_streaming_restores_the_headers() {
        // 列挙中に落としたグループは、次に射影を作り直す操作（基準の変更・フィルター）で戻る。
        // 通常はそれ以前に列挙完了の `set_model` が新しいモデルへ差し替えるが、列挙中に
        // ユーザーが基準を選んだときに見出しが出ないままにはしない。
        let mut items = vec![item("..", FileType::ParentDir, 0, 0)];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_group_role(Some(SortRole::Name));
        model.append_items(vec![
            item("banana.txt", FileType::File, 1, 0),
            item("apple.txt", FileType::File, 2, 0),
        ]);
        assert!(model.group_spans().is_empty());

        model.set_group_role(Some(SortRole::Type));
        assert_eq!(
            model.group_spans().len(),
            1,
            "拡張子は同じなので 1 グループ"
        );
        assert_eq!(model.leading_ungrouped(), 1, "`..` は先頭のまま");
    }
}
