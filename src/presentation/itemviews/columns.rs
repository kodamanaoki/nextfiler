//! 列レジストリ（#887）。列を固定 enum ではなく **データ**（[`ColumnDef`] の静的テーブル）として
//! 定義し、ラベル・セル値供給・ソートロール・既定幅・config 文字列・トグル可否をここへ集約する。
//!
//! 従来は列を 1 種足すたびに `Column` enum・`ItemRoles`・`SortRole`・設定文字列マップ・renderer・
//! layouter の既定列と、6 箇所以上の `match` を手編集する必要があった。本レジストリ導入後は
//! [`BUILTIN_COLUMNS`] へ [`ColumnDef`] を 1 行足すだけで、ラベル／値供給／ソート／既定幅／
//! config キーがすべて揃う（`value` に [`ItemRoles`](crate::application::item_model::ItemRoles) から
//! 値を引く 1 クロージャを書くだけ）。
//!
//! 列の識別子 [`ColumnId`] は `&'static str` を包む軽量値で、そのまま config 永続化の文字列表現
//! （`ViewProperties.visible_columns` / `ViewProperties.column_widths` のキー）と `HashMap` キーを
//! 兼ねる。

use crate::application::item_model::{ItemRoles, SortRole};
use crate::application::roles_updater::RoleKind;
use crate::domain::item_metadata::MetadataField;

/// 列の安定 ID（#887）。内部は `&'static str` で、`Copy`/`Hash`/`Eq` を満たすため列幅マップの
/// キーにも使える。[`as_str`](Self::as_str) が config 永続化用の安定文字列（= 内部の str）を返す。
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct ColumnId(pub &'static str);

impl ColumnId {
    /// config 永続化・列幅マップキー用の安定文字列（= 内部の `&'static str`）。
    pub fn as_str(self) -> &'static str {
        self.0
    }
}

/// 1 列の定義（#887）。ラベル・セル値供給・ソート可否・既定幅を 1 レコードへ集約する。
pub struct ColumnDef {
    /// 安定 ID（config 文字列・列幅マップキーを兼ねる）。
    pub id: ColumnId,
    /// i18n メッセージ ID。`fl!` マクロはリテラル専用のため、動的キーは
    /// [`tr`](crate::infrastructure::i18n::tr) で解決する。
    pub label_key: &'static str,
    /// 既定列幅（96dpi 論理 px）。DPI スケールは呼び出し側で行う。
    pub default_width: i32,
    /// テキストを右寄せするか（サイズ列など）。
    pub right_aligned: bool,
    /// クリックで適用するソートロール（#540）。ソート非対応の列（場所 #653）は `None`。
    pub sort_role: Option<SortRole>,
    /// 行データ [`ItemRoles`] から当該列のセルテキストを取り出す。
    ///
    /// [`resolved_role`](Self::resolved_role) が `Some` の列（値が `FileItem` から同期的に導けない
    /// 列）では使われない。それらは常に空文字を返す実装にしておく。
    pub value: fn(&ItemRoles) -> &str,
    /// ユーザーがヘッダーメニューでトグルできる基本列か（#836）。場所列（#653）は検索結果で
    /// 自動増減する別軸のため `false`。[`BUILTIN_COLUMNS`] 内での並び順が、トグル可能な基本列の
    /// **正準順**（Name 先頭）を兼ねる。
    pub toggleable: bool,
    /// 新しく開いたフォルダーで既定表示にするか（#1105）。[`toggleable`](Self::toggleable) が真でも
    /// これが偽なら、ユーザーがヘッダーメニューで足すまで出ない。1 アイテムごとの I/O を伴う列
    /// （「状態」列）を、必要なフォルダーでだけ有効にするための軸。
    pub default_visible: bool,
    /// 値を非同期のロール解決（[`crate::application::roles_updater`]）で埋める列か（#1105）。
    ///
    /// `None` なら [`value`](Self::value) が行データから同期的にセルテキストを供給する（従来の列）。
    /// `Some(kind)` なら値は `FileItem` から導けず 1 アイテム単位の I/O が要るため、ビュー側の
    /// サイドテーブル（安定 ID キー）へ解決結果を格納し、描画時にそこから引く。解決済みアイコンが
    /// `icon_overrides` に載るのと同じ仕組みで、列が可視のときだけ投入される。
    pub resolved_role: Option<RoleKind>,
    /// ペインが狭く列幅の合計がクライアント幅を超えるとき、この列を隠す順序（#1422）。
    /// **値が小さい列ほど先に隠す**。`None` は決して隠さない列（名前列）。値は列間で重複しない。
    /// 手動の可視集合（`visible_columns`）とは独立で、一時的に描画から外すだけの軸。
    pub hide_priority: Option<u8>,
}

/// 表示名列（`ItemRoles.name`）。名前列は必須・先頭・トグル対象外の特別扱いがあるため定数で参照する。
pub const NAME: ColumnId = ColumnId("name");
/// サイズ列（`ItemRoles.size_text`）。
pub const SIZE: ColumnId = ColumnId("size");
/// 種別列（`ItemRoles.type_text`）。
pub const TYPE: ColumnId = ColumnId("type");
/// 更新日時列（`ItemRoles.modified_text`）。
pub const MODIFIED: ColumnId = ColumnId("modified");
/// 作成日時列（`ItemRoles.created_text`, #1500）。値は列挙から同期的に引けるが、**概念を持たず
/// 供給できない FS がある**ため既定非表示（S3・SFTP/FTP・書庫・Dropbox。#1748）。
pub const CREATED: ColumnId = ColumnId("created");
/// クラウド同期状態列（#1105）。値は非同期のロール解決（`RoleKind::SyncStatus`）で埋まるため
/// `ItemRoles` には対応フィールドが無い。既定非表示。
pub const STATUS: ColumnId = ColumnId("status");
/// `Zone.Identifier` のゾーン列（#1373）。値は非同期のロール解決（`RoleKind::ZoneId`）。
/// 既定非表示。
pub const ZONE: ColumnId = ColumnId("zone");
/// タグ列（`ItemRoles.tags_text`, #1317）。値は同期的に引けるが、供給元は FS の外
/// （タグストア）なので `RowDecorator` が `ItemRoles` へ埋める。既定非表示。
pub const TAGS: ColumnId = ColumnId("tags");
/// 撮影日時列（`System.Photo.DateTaken`, #1385）。値は非同期のロール解決（`RoleKind::Metadata`）。
/// 以下の画像サイズ・タイトル・アーティスト・アルバム・ページ数の各列も同じで、既定非表示。
pub const DATE_TAKEN: ColumnId = ColumnId("date_taken");
/// 画像サイズ列（`System.Image.HorizontalSize` / `VerticalSize`, #1385）。
pub const DIMENSIONS: ColumnId = ColumnId("dimensions");
/// タイトル列（`System.Title`, #1385）。
pub const TITLE: ColumnId = ColumnId("title");
/// アーティスト列（`System.Music.Artist`, #1385）。
pub const ARTIST: ColumnId = ColumnId("artist");
/// アルバム列（`System.Music.AlbumTitle`, #1385）。
pub const ALBUM: ColumnId = ColumnId("album");
/// ページ数列（`System.Document.PageCount`, #1385）。
pub const PAGES: ColumnId = ColumnId("pages");
/// 場所列（`ItemRoles.location_text`）。検索結果（`search://`）表示時のみ現れる自動軸（#653）。
pub const LOCATION: ColumnId = ColumnId("location");

/// 組み込み列の定義テーブル（#887）。並び順は「基本列の正準順
/// （Name→Size→Type→Modified→Created→Status→Zone→Tags→メタデータ 6 列）」で、末尾に自動軸の
/// 場所列を置く。
/// 列を足すときはここへ [`ColumnDef`] を 1 行追加する。
static BUILTIN_COLUMNS: &[ColumnDef] = &[
    ColumnDef {
        id: NAME,
        label_key: "label-col-name",
        default_width: 240,
        right_aligned: false,
        sort_role: Some(SortRole::Name),
        value: |r| &r.name,
        toggleable: true,
        default_visible: true,
        resolved_role: None,
        // 名前列は決して隠さない（#1422）。
        hide_priority: None,
    },
    ColumnDef {
        id: SIZE,
        label_key: "label-col-size",
        default_width: 100,
        right_aligned: true,
        sort_role: Some(SortRole::Size),
        value: |r| &r.size_text,
        toggleable: true,
        default_visible: true,
        resolved_role: None,
        hide_priority: Some(12),
    },
    ColumnDef {
        id: TYPE,
        label_key: "label-col-type",
        default_width: 120,
        right_aligned: false,
        sort_role: Some(SortRole::Type),
        value: |r| &r.type_text,
        toggleable: true,
        default_visible: true,
        resolved_role: None,
        hide_priority: Some(11),
    },
    ColumnDef {
        id: MODIFIED,
        label_key: "label-col-modified",
        default_width: 152,
        right_aligned: false,
        sort_role: Some(SortRole::ModifiedTime),
        value: |r| &r.modified_text,
        toggleable: true,
        default_visible: true,
        resolved_role: None,
        hide_priority: Some(13),
    },
    ColumnDef {
        id: CREATED,
        label_key: "label-col-created",
        // 更新日時と同じ書式（`%Y/%m/%d %H:%M`）なので同じ幅で足りる。
        default_width: 152,
        right_aligned: false,
        sort_role: Some(SortRole::CreatedTime),
        value: |r| &r.created_text,
        toggleable: true,
        // 既定では出さない。Explorer / Files も「作成日時」は既定非表示で、供給できない FS が
        // ある（S3・SFTP/FTP・書庫・Dropbox では `----` にしかならない）ぶん既定に置く価値が薄い。
        default_visible: false,
        // 値は列挙結果（`FileItem.created`）から同期的に引ける。非同期解決の経路は通らない。
        resolved_role: None,
        hide_priority: Some(10),
    },
    ColumnDef {
        id: STATUS,
        label_key: "label-col-status",
        // 最長ラベルが既定幅で切れないようにする。ja「このデバイスで常に使用可能」は全角 13 文字
        // （実測 96dpi 換算で約 165px）、en "Always available on this device" は 31 文字で約 195px。
        // セルは左右 `CELL_PADDING`（各 4px）を引くため、これらに余裕を持たせた幅を既定にする。
        default_width: 224,
        right_aligned: false,
        // ソート対象外。値が非同期解決で後から届くため、クリック時点では未解決の行が混ざる。
        sort_role: None,
        // 値は `ItemRoles` から導けない。描画は解決済みサイドテーブルから引く（`resolved_role`）。
        value: |_| "",
        toggleable: true,
        // 1 アイテムごとにシェルのプロパティストアを開くため、既定では出さない（#1105）。
        default_visible: false,
        resolved_role: Some(RoleKind::SyncStatus),
        hide_priority: Some(8),
    },
    ColumnDef {
        id: ZONE,
        label_key: "label-col-zone",
        // 最長ラベルが既定幅で切れないようにする。ja「ローカル イントラネット」は 12 文字
        // （実測 96dpi 換算で約 150px）、en "Restricted sites" は 16 文字で約 100px。セルは
        // 左右 `CELL_PADDING`（各 4px）を引くため、これらに余裕を持たせた幅を既定にする。
        default_width: 160,
        right_aligned: false,
        // ソート対象外。値が非同期解決で後から届くため、クリック時点では未解決の行が混ざる。
        sort_role: None,
        // 値は `ItemRoles` から導けない。描画は解決済みサイドテーブルから引く（`resolved_role`）。
        value: |_| "",
        toggleable: true,
        // 1 アイテムごとに Zone.Identifier ストリームを開くため、既定では出さない（#1373）。
        default_visible: false,
        resolved_role: Some(RoleKind::ZoneId),
        hide_priority: Some(7),
    },
    ColumnDef {
        id: TAGS,
        label_key: "label-col-tags",
        default_width: 160,
        right_aligned: false,
        // ソート対象外。値は「付いているタグ名を定義順に連ねた文字列」で、辞書順に並べても
        // 意味のある順序にならない（先頭タグが同じ行の中では 2 番目のタグ名で並ぶ）。タグで
        // まとめて見たいときは横断集約ビュー（#1318）が受け持つ。
        sort_role: None,
        value: |r| &r.tags_text,
        toggleable: true,
        // タグを 1 つも使っていない利用者には空列にしかならないので、既定では出さない。
        default_visible: false,
        // 値は同期的に引ける（タグストアはメモリ上）。非同期解決の経路は通らない。
        resolved_role: None,
        hide_priority: Some(9),
    },
    ColumnDef {
        id: DATE_TAKEN,
        label_key: "label-col-date-taken",
        default_width: 152,
        right_aligned: false,
        // メタデータの値で並べられる（#1385）。値の無い項目は昇順・降順どちらでも末尾で、
        // 並べるときは表示中フォルダーの未走査ファイルを全件読む（`MetadataSortController`）。
        sort_role: Some(SortRole::Metadata(MetadataField::DateTaken)),
        // 値は `ItemRoles` から導けない。描画は解決済みサイドテーブルから引く（`resolved_role`）。
        value: |_| "",
        toggleable: true,
        // 1 アイテムごとにプロパティハンドラーがファイル本文を読むため、既定では出さない（#1385）。
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(6),
    },
    ColumnDef {
        id: DIMENSIONS,
        label_key: "label-col-dimensions",
        default_width: 110,
        right_aligned: false,
        // メタデータの値で並べられる（#1385）。値の無い項目は昇順・降順どちらでも末尾で、
        // 並べるときは表示中フォルダーの未走査ファイルを全件読む（`MetadataSortController`）。
        sort_role: Some(SortRole::Metadata(MetadataField::Dimensions)),
        // 値は `ItemRoles` から導けない。描画は解決済みサイドテーブルから引く（`resolved_role`）。
        value: |_| "",
        toggleable: true,
        // 1 アイテムごとにプロパティハンドラーがファイル本文を読むため、既定では出さない（#1385）。
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(5),
    },
    ColumnDef {
        id: TITLE,
        label_key: "label-col-title",
        default_width: 200,
        right_aligned: false,
        // メタデータの値で並べられる（#1385）。値の無い項目は昇順・降順どちらでも末尾で、
        // 並べるときは表示中フォルダーの未走査ファイルを全件読む（`MetadataSortController`）。
        sort_role: Some(SortRole::Metadata(MetadataField::Title)),
        // 値は `ItemRoles` から導けない。描画は解決済みサイドテーブルから引く（`resolved_role`）。
        value: |_| "",
        toggleable: true,
        // 1 アイテムごとにプロパティハンドラーがファイル本文を読むため、既定では出さない（#1385）。
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(4),
    },
    ColumnDef {
        id: ARTIST,
        label_key: "label-col-artist",
        default_width: 160,
        right_aligned: false,
        // メタデータの値で並べられる（#1385）。値の無い項目は昇順・降順どちらでも末尾で、
        // 並べるときは表示中フォルダーの未走査ファイルを全件読む（`MetadataSortController`）。
        sort_role: Some(SortRole::Metadata(MetadataField::Artist)),
        // 値は `ItemRoles` から導けない。描画は解決済みサイドテーブルから引く（`resolved_role`）。
        value: |_| "",
        toggleable: true,
        // 1 アイテムごとにプロパティハンドラーがファイル本文を読むため、既定では出さない（#1385）。
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(3),
    },
    ColumnDef {
        id: ALBUM,
        label_key: "label-col-album",
        default_width: 160,
        right_aligned: false,
        // メタデータの値で並べられる（#1385）。値の無い項目は昇順・降順どちらでも末尾で、
        // 並べるときは表示中フォルダーの未走査ファイルを全件読む（`MetadataSortController`）。
        sort_role: Some(SortRole::Metadata(MetadataField::Album)),
        // 値は `ItemRoles` から導けない。描画は解決済みサイドテーブルから引く（`resolved_role`）。
        value: |_| "",
        toggleable: true,
        // 1 アイテムごとにプロパティハンドラーがファイル本文を読むため、既定では出さない（#1385）。
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(2),
    },
    ColumnDef {
        id: PAGES,
        label_key: "label-col-pages",
        default_width: 80,
        right_aligned: true,
        // メタデータの値で並べられる（#1385）。値の無い項目は昇順・降順どちらでも末尾で、
        // 並べるときは表示中フォルダーの未走査ファイルを全件読む（`MetadataSortController`）。
        sort_role: Some(SortRole::Metadata(MetadataField::PageCount)),
        // 値は `ItemRoles` から導けない。描画は解決済みサイドテーブルから引く（`resolved_role`）。
        value: |_| "",
        toggleable: true,
        // 1 アイテムごとにプロパティハンドラーがファイル本文を読むため、既定では出さない（#1385）。
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(1),
    },
    ColumnDef {
        id: LOCATION,
        label_key: "label-col-location",
        default_width: 260,
        right_aligned: false,
        sort_role: None,
        value: |r| &r.location_text,
        toggleable: false,
        // 検索結果でのみ自動で現れる別軸。可視カラム集合（#836）の対象外。
        default_visible: false,
        resolved_role: None,
        hide_priority: Some(14),
    },
];

/// 幅が足りないときに列を隠す順序（#1422）。値が小さいほど先に隠す。`None` は隠さない列
/// （名前列）と未知 ID。残す優先度は 名前 ＞ 場所 ＞ 更新日時 ＞ サイズ ＞ 種類 ＞ 作成日時 ＞
/// タグ ＞ 状態 ＞ ゾーン ＞ 撮影日時 ＞ 画像サイズ ＞ タイトル ＞ アーティスト ＞ アルバム ＞
/// ページ数（#1385。メタデータ列は既定非表示で、出した利用者が狭いペインで先に手放してよい列）。
pub fn hide_priority(id: ColumnId) -> Option<u8> {
    column_def(id).and_then(|d| d.hide_priority)
}

/// ID から列定義を引く。未知 ID は `None`。
pub fn column_def(id: ColumnId) -> Option<&'static ColumnDef> {
    BUILTIN_COLUMNS.iter().find(|d| d.id == id)
}

/// トグル可能列 ↔ ヘッダーの列選択メニューのコマンド id（#836 / #1105 / #1317）。
///
/// ヘッダーメニューはまだレジストリ非駆動で、項目を列ごとに手で並べている（#887 の「未対応」）。
/// **`toggleable: true` にしただけでは列は出せない**——メニュー項目とコマンド分岐が無ければ、
/// 利用者はその列を一生表示できない。対応をここへ 1 か所に集め、
/// `every_toggleable_column_has_a_menu_command` が抜けを赤にする。
///
/// メニュー構築側（`main_window_actions`）はこの表を引いて項目を作る。コマンド分岐
/// （`command_handler::view`）は `dispatch_commands!` がリテラル id を要求するため個別のままだが、
/// そちらの抜けは `every_command_id_reaches_a_handler` が捕まえる。
pub fn toggle_command_id(id: ColumnId) -> Option<usize> {
    use crate::presentation::components::menu;
    match id {
        NAME => Some(menu::IDM_VIEW_COL_NAME),
        SIZE => Some(menu::IDM_VIEW_COL_SIZE),
        TYPE => Some(menu::IDM_VIEW_COL_TYPE),
        MODIFIED => Some(menu::IDM_VIEW_COL_MODIFIED),
        CREATED => Some(menu::IDM_VIEW_COL_CREATED),
        STATUS => Some(menu::IDM_VIEW_COL_STATUS),
        ZONE => Some(menu::IDM_VIEW_COL_ZONE),
        TAGS => Some(menu::IDM_VIEW_COL_TAGS),
        DATE_TAKEN => Some(menu::IDM_VIEW_COL_DATE_TAKEN),
        DIMENSIONS => Some(menu::IDM_VIEW_COL_DIMENSIONS),
        TITLE => Some(menu::IDM_VIEW_COL_TITLE),
        ARTIST => Some(menu::IDM_VIEW_COL_ARTIST),
        ALBUM => Some(menu::IDM_VIEW_COL_ALBUM),
        PAGES => Some(menu::IDM_VIEW_COL_PAGES),
        _ => None,
    }
}

/// config 文字列から列 ID を復元する（[`ColumnId::as_str`] の逆）。未知文字列は `None`。
pub fn column_by_config_str(s: &str) -> Option<ColumnId> {
    BUILTIN_COLUMNS.iter().find(|d| d.id.0 == s).map(|d| d.id)
}

/// レジストリ内での位置。未知 ID は `None`。
///
/// 「今どの列がどの順で並んでいるか」を小さな値へ畳むために使う（支援技術へ公開する列要素の
/// 同一性判定, #1223）。文字列 ID をそのまま比較すると割り当てが要るので、固定テーブルの
/// 添字へ落とす。
pub fn column_index(id: ColumnId) -> Option<usize> {
    BUILTIN_COLUMNS.iter().position(|d| d.id == id)
}

/// レジストリの列数。[`column_index`] が返し得る値の上限を知るために使う。
pub fn column_count() -> usize {
    BUILTIN_COLUMNS.len()
}

/// レジストリに載っている**すべての**列の ID を定義順で返す。
///
/// [`toggleable_columns`] と違い、自動増減する場所列（#653）も含む。「この列だけが〜する」
/// を検査するときの対照集合で、列を 1 つ足したら自動でその列も検査対象になる（列名を
/// 手で並べた表だと、新しい列が静かに検査を迂回する）。
pub fn all_columns() -> impl Iterator<Item = ColumnId> {
    BUILTIN_COLUMNS.iter().map(|d| d.id)
}

/// トグル可能な基本列の ID を正準順で返す（#836）。Name が先頭。ヘッダーの列選択メニューに
/// 並ぶ集合であり、**既定の可視カラム集合ではない**（既定は [`default_columns`]）。
pub fn toggleable_columns() -> impl Iterator<Item = ColumnId> {
    BUILTIN_COLUMNS
        .iter()
        .filter(|d| d.toggleable)
        .map(|d| d.id)
}

/// 保存済み設定が無いフォルダーで最初に表示する列を正準順で返す（#1105）。
///
/// [`toggleable_columns`] から `default_visible` が偽の列（「状態」列）を除いた集合。トグル可否と
/// 既定表示を分けているのは、1 アイテムごとの I/O を伴う列を「出せるが既定では出さない」に
/// できるようにするため。
pub fn default_columns() -> impl Iterator<Item = ColumnId> {
    BUILTIN_COLUMNS
        .iter()
        .filter(|d| d.toggleable && d.default_visible)
        .map(|d| d.id)
}

/// 当該列の値を非同期ロール解決で埋めるか（#1105）。`Some(kind)` なら描画時にビュー側の
/// 解決済みサイドテーブルから引き、可視のあいだだけ `kind` を投入する。
pub fn resolved_role(id: ColumnId) -> Option<RoleKind> {
    column_def(id).and_then(|d| d.resolved_role)
}

/// メタデータ列（#1385）と、それが表す [`MetadataField`] の対応。`RoleKind::Metadata` の解決結果を
/// 6 列へ配る側（`handle_role_resolved`）と [`metadata_field`] の単一ソース。
pub const METADATA_COLUMNS: [(ColumnId, MetadataField); 6] = [
    (DATE_TAKEN, MetadataField::DateTaken),
    (DIMENSIONS, MetadataField::Dimensions),
    (TITLE, MetadataField::Title),
    (ARTIST, MetadataField::Artist),
    (ALBUM, MetadataField::Album),
    (PAGES, MetadataField::PageCount),
];

/// メタデータ列なら、それが表すフィールド。それ以外は `None`。
pub fn metadata_field(id: ColumnId) -> Option<MetadataField> {
    METADATA_COLUMNS
        .iter()
        .find(|(c, _)| *c == id)
        .map(|(_, f)| *f)
}

/// ソートロールに対応する列 ID（ソートインジケータ位置の決定に使う, #540）。無ければ `None`。
pub fn column_for_sort_role(role: SortRole) -> Option<ColumnId> {
    BUILTIN_COLUMNS
        .iter()
        .find(|d| d.sort_role == Some(role))
        .map(|d| d.id)
}

/// 列のローカライズ済みヘッダーラベル。未知 ID は ID 文字列をそのまま返す。
///
/// ラベルを**データ**（`label_key`）として持つため、`fl!` マクロ（リテラル専用・キー存在をコンパイル
/// 時検査）ではなく動的解決の [`tr`](crate::infrastructure::i18n::tr) を使う。トレードオフとして、
/// `label_key` に typo/欠落があってもビルドは通り、実行時に ID 文字列がそのまま表示される。列を追加
/// する際は `assets/i18n/{en,ja}/nextfiler.ftl` に対応キーを必ず足すこと。
pub fn column_label(id: ColumnId) -> String {
    match column_def(id) {
        Some(d) => crate::infrastructure::i18n::tr(d.label_key),
        None => id.0.to_string(),
    }
}

/// 行データ [`ItemRoles`] から当該列のセルテキストを取り出す。未知 ID は空文字。
pub fn cell_text(id: ColumnId, roles: &ItemRoles) -> &str {
    match column_def(id) {
        Some(d) => (d.value)(roles),
        None => "",
    }
}

/// 列のクリックソートロール（#540）。ソート非対応（場所列 #653・状態列 #1105）や未知 ID は `None`。
pub fn sort_role(id: ColumnId) -> Option<SortRole> {
    column_def(id).and_then(|d| d.sort_role)
}

/// 列の既定幅（96dpi 論理 px）。未知 ID は名前列相当の広めの既定へフォールバックする。
pub fn default_width(id: ColumnId) -> i32 {
    column_def(id).map(|d| d.default_width).unwrap_or(240)
}

/// 列のテキスト右寄せ属性。未知 ID は左寄せ。
pub fn right_aligned(id: ColumnId) -> bool {
    column_def(id).map(|d| d.right_aligned).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_hideable_column_has_a_priority_except_name() {
        let mut seen = std::collections::HashSet::new();
        for id in all_columns() {
            let p = hide_priority(id);
            if id == NAME {
                assert_eq!(p, None, "名前列は隠さない");
            } else {
                let p = p.unwrap_or_else(|| panic!("{} に hide_priority が無い", id.as_str()));
                assert!(seen.insert(p), "{} の優先度 {p} が重複", id.as_str());
            }
        }
    }

    #[test]
    fn hide_priority_orders_metadata_first_zone_next_and_location_last() {
        let p = |id| hide_priority(id).unwrap();
        // メタデータ列（#1385）が最初に隠れる。中ではページ数 ＜ アルバム ＜ アーティスト ＜
        // タイトル ＜ 画像サイズ ＜ 撮影日時。
        assert!(p(PAGES) < p(ALBUM) && p(ALBUM) < p(ARTIST) && p(ARTIST) < p(TITLE));
        assert!(p(TITLE) < p(DIMENSIONS) && p(DIMENSIONS) < p(DATE_TAKEN));
        assert!(p(DATE_TAKEN) < p(ZONE));
        assert!(p(ZONE) < p(STATUS) && p(STATUS) < p(TAGS) && p(TAGS) < p(CREATED));
        assert!(p(CREATED) < p(TYPE) && p(TYPE) < p(SIZE) && p(SIZE) < p(MODIFIED));
        assert!(p(MODIFIED) < p(LOCATION));
    }

    #[test]
    fn config_str_roundtrips_all_builtins() {
        // 全組み込み列が as_str → column_by_config_str で往復すること（config 永続化の安定性）。
        for id in [
            NAME, SIZE, TYPE, MODIFIED, CREATED, STATUS, ZONE, TAGS, DATE_TAKEN, DIMENSIONS, TITLE,
            ARTIST, ALBUM, PAGES, LOCATION,
        ] {
            assert_eq!(column_by_config_str(id.as_str()), Some(id));
        }
        // 安定文字列値を固定（変えると既存 config が読めなくなる）。
        assert_eq!(NAME.as_str(), "name");
        assert_eq!(MODIFIED.as_str(), "modified");
        assert_eq!(CREATED.as_str(), "created");
        assert_eq!(STATUS.as_str(), "status");
        assert_eq!(ZONE.as_str(), "zone");
        // メタデータ列（#1385）の config 文字列も固定。
        assert_eq!(DATE_TAKEN.as_str(), "date_taken");
        assert_eq!(DIMENSIONS.as_str(), "dimensions");
        assert_eq!(TITLE.as_str(), "title");
        assert_eq!(ARTIST.as_str(), "artist");
        assert_eq!(ALBUM.as_str(), "album");
        assert_eq!(PAGES.as_str(), "pages");
        assert_eq!(LOCATION.as_str(), "location");
        // 未知・空・大文字は None。
        assert_eq!(column_by_config_str("bogus"), None);
        assert_eq!(column_by_config_str(""), None);
        assert_eq!(column_by_config_str("Name"), None);
    }

    #[test]
    fn column_index_is_unique_and_bounded_by_the_registry() {
        let ids = [
            NAME, SIZE, TYPE, MODIFIED, CREATED, STATUS, ZONE, TAGS, DATE_TAKEN, DIMENSIONS, TITLE,
            ARTIST, ALBUM, PAGES, LOCATION,
        ];
        let mut seen = Vec::new();
        for id in ids {
            let index = column_index(id).expect("組み込み列は必ず引ける");
            assert!(index < column_count(), "{id:?} の添字が範囲外");
            assert!(!seen.contains(&index), "{id:?} の添字が他と衝突している");
            seen.push(index);
        }
        // 全列を数え上げている（レジストリへ列を足したらこのテストも足す）。
        assert_eq!(seen.len(), column_count());
        assert_eq!(column_index(ColumnId("bogus")), None);
    }

    /// トグル可能列には必ずメニューのコマンド id がある（#1317）。
    ///
    /// `toggleable: true` にしただけでは列は出せない——ヘッダーメニューの項目とコマンド分岐が
    /// 無ければ、利用者はその列を一生表示できない。レジストリへ 1 行足しただけで満足すると
    /// 「定義はあるのに出せない列」が静かに増えるので、ここで赤にする。
    #[test]
    fn every_toggleable_column_has_a_menu_command() {
        let mut seen = Vec::new();
        for id in toggleable_columns() {
            let cmd = toggle_command_id(id)
                .unwrap_or_else(|| panic!("{id:?} にメニューのコマンド id が無い"));
            assert!(
                !seen.contains(&cmd),
                "{id:?} のコマンド id が他の列と衝突している"
            );
            seen.push(cmd);
        }
        // トグルできない列（場所列）はコマンドを持たない。
        assert_eq!(toggle_command_id(LOCATION), None);
        assert_eq!(toggle_command_id(ColumnId("bogus")), None);
    }

    #[test]
    fn toggleable_columns_are_canonical_base_set() {
        // トグル可能列は Name→Size→Type→Modified→Created→Status→Zone→Tags→メタデータ 6 列の
        // 正準順、場所列は含まない（#836 / #653 / #1317 / #1500 / #1373 / #1385）。
        let cols: Vec<ColumnId> = toggleable_columns().collect();
        assert_eq!(
            cols,
            vec![
                NAME, SIZE, TYPE, MODIFIED, CREATED, STATUS, ZONE, TAGS, DATE_TAKEN, DIMENSIONS,
                TITLE, ARTIST, ALBUM, PAGES
            ]
        );
        assert!(!cols.contains(&LOCATION));
    }

    /// 既定表示はトグル可能列より狭い。「状態」列（#1105）は 1 アイテムごとの I/O を伴うため、
    /// 「ゾーン」列（#1373）も同じく 1 アイテムごとの I/O を伴うため、「タグ」列（#1317）は
    /// タグを使っていなければ空列にしかならないため、「作成日時」列（#1500）は供給する FS が
    /// 限られるため、メニューには並ぶが最初は出ない。
    #[test]
    fn default_columns_exclude_the_optional_columns() {
        let defaults: Vec<ColumnId> = default_columns().collect();
        assert_eq!(defaults, vec![NAME, SIZE, TYPE, MODIFIED]);
        let toggleable: Vec<ColumnId> = toggleable_columns().collect();
        for hidden in [
            CREATED, STATUS, ZONE, TAGS, DATE_TAKEN, DIMENSIONS, TITLE, ARTIST, ALBUM, PAGES,
        ] {
            assert!(toggleable.contains(&hidden), "{hidden:?}");
            assert!(!defaults.contains(&hidden), "{hidden:?}");
        }
        // 既定集合はトグル可能列の部分集合で、正準順も保つ。
        assert!(defaults.iter().all(|c| toggleable.contains(c)));
    }

    /// 非同期解決の対象列は「状態」「ゾーン」とメタデータ 6 列だけ。他の列は `ItemRoles` から
    /// 同期で値が引ける。
    #[test]
    fn only_the_status_zone_and_metadata_columns_are_resolved_asynchronously() {
        assert_eq!(resolved_role(STATUS), Some(RoleKind::SyncStatus));
        assert_eq!(resolved_role(ZONE), Some(RoleKind::ZoneId));
        for (id, _) in METADATA_COLUMNS {
            assert_eq!(resolved_role(id), Some(RoleKind::Metadata), "{id:?}");
        }
        // タグ（#1317）は供給元が FS の外だが、値はメモリ上のストアから同期で引ける
        // （`RowDecorator` が `ItemRoles` へ埋める）ので非同期解決の経路は通らない。
        for id in [NAME, SIZE, TYPE, MODIFIED, CREATED, TAGS, LOCATION] {
            assert_eq!(resolved_role(id), None, "{id:?}");
        }
    }

    /// 「ゾーン」列は既定非表示で、トグル可能列に入り、非同期解決ロールを持つ（#1373）。
    #[test]
    fn zone_column_is_toggleable_hidden_by_default_and_resolved_asynchronously() {
        assert_eq!(resolved_role(ZONE), Some(RoleKind::ZoneId));
        assert!(!default_columns().collect::<Vec<_>>().contains(&ZONE));
        assert!(toggleable_columns().collect::<Vec<_>>().contains(&ZONE));
    }

    /// 非同期解決の列は `value` を使わない。誤って行データを引かないよう空文字であること。
    #[test]
    fn resolved_columns_supply_no_synchronous_text() {
        let roles = ItemRoles {
            name: "a.txt".into(),
            size_text: "1,234".into(),
            ..Default::default()
        };
        assert_eq!(cell_text(STATUS, &roles), "");
        assert_eq!(cell_text(ZONE, &roles), "");
        for (id, _) in METADATA_COLUMNS {
            assert_eq!(cell_text(id, &roles), "", "{id:?}");
        }
    }

    /// メタデータ列の表（#1385）: 6 列がそれぞれ別のフィールドに対応し、フィールド全種を覆う。
    /// ページ数だけが右寄せ。
    #[test]
    fn metadata_columns_map_one_to_one_onto_fields() {
        let mut fields: Vec<MetadataField> = METADATA_COLUMNS.iter().map(|(_, f)| *f).collect();
        fields.sort_by_key(|f| MetadataField::ALL.iter().position(|a| a == f));
        assert_eq!(fields, MetadataField::ALL.to_vec());
        for (id, field) in METADATA_COLUMNS {
            assert_eq!(metadata_field(id), Some(field));
            let def = column_def(id).expect("registered");
            assert_eq!(def.right_aligned, id == PAGES, "{id:?}");
            assert_eq!(def.sort_role, Some(SortRole::Metadata(field)), "{id:?}");
        }
        assert_eq!(metadata_field(NAME), None);
        assert_eq!(metadata_field(ZONE), None);
    }

    /// 6 列のラベルキーが en/ja 双方の ftl に定義されていること（#1385）。ラベルは動的キー解決
    /// （`tr`）で、テストの i18n ローダーは未初期化＝ID をそのまま返すため、解決結果では欠落を
    /// 検出できない。ftl 本文を直接見る。
    #[test]
    fn metadata_column_labels_exist_in_both_catalogs() {
        const EN: &str = include_str!("../../../assets/i18n/en/nextfiler.ftl");
        const JA: &str = include_str!("../../../assets/i18n/ja/nextfiler.ftl");
        for (id, _) in METADATA_COLUMNS {
            let key = column_def(id).unwrap().label_key;
            for (name, catalog) in [("en", EN), ("ja", JA)] {
                assert!(
                    catalog.lines().any(|l| l.starts_with(&format!("{key} ="))),
                    "{name} に {key} が無い"
                );
            }
        }
    }

    #[test]
    fn sort_role_maps_columns_and_location_is_unsortable() {
        // 場所列（#653）・状態列（#1105）・ゾーン列（#1373）・タグ列（#1317）はソートロールを
        // 持たない。他 5 列は対応ロールを返す。メタデータ 6 列は `metadata_columns_are_sortable`。
        assert_eq!(sort_role(LOCATION), None);
        assert_eq!(sort_role(STATUS), None);
        assert_eq!(sort_role(ZONE), None);
        assert_eq!(sort_role(TAGS), None);
        assert_eq!(sort_role(NAME), Some(SortRole::Name));
        assert_eq!(sort_role(SIZE), Some(SortRole::Size));
        assert_eq!(sort_role(TYPE), Some(SortRole::Type));
        assert_eq!(sort_role(MODIFIED), Some(SortRole::ModifiedTime));
        assert_eq!(sort_role(CREATED), Some(SortRole::CreatedTime));
    }

    /// メタデータ 6 列（#1385）は列ごとに別の `SortRole::Metadata(field)` を持ち、ロールから
    /// 列へ引き戻せる（ソートインジケータの位置・ヘッダークリックの往復）。
    #[test]
    fn metadata_columns_are_sortable() {
        let mut roles = Vec::new();
        for (id, field) in METADATA_COLUMNS {
            let role = SortRole::Metadata(field);
            assert_eq!(sort_role(id), Some(role), "{id:?}");
            assert_eq!(column_for_sort_role(role), Some(id), "{id:?}");
            assert!(
                !role.is_groupable(),
                "メタデータはグループ化の基準にしない: {id:?}"
            );
            roles.push(role);
        }
        for (i, a) in roles.iter().enumerate() {
            for b in &roles[i + 1..] {
                assert_ne!(a, b, "列ごとに別のロール");
            }
        }
    }

    #[test]
    fn column_for_sort_role_is_inverse_of_sort_role() {
        for role in [
            SortRole::Name,
            SortRole::Size,
            SortRole::Type,
            SortRole::ModifiedTime,
            SortRole::CreatedTime,
        ] {
            let id = column_for_sort_role(role).expect("every sort role maps to a column");
            assert_eq!(sort_role(id), Some(role));
        }
    }

    #[test]
    fn cell_text_pulls_each_columns_value() {
        let roles = ItemRoles {
            name: "a.txt".into(),
            size_text: "1,234".into(),
            type_text: "TXT".into(),
            modified_text: "2026/05/30 12:00".into(),
            created_text: "2026/01/02 09:30".into(),
            location_text: "reports\\2024".into(),
            ..Default::default()
        };
        assert_eq!(cell_text(NAME, &roles), "a.txt");
        assert_eq!(cell_text(SIZE, &roles), "1,234");
        assert_eq!(cell_text(TYPE, &roles), "TXT");
        assert_eq!(cell_text(MODIFIED, &roles), "2026/05/30 12:00");
        // 更新日時と取り違えていないこと（同じ書式なので値を変えて区別する）。
        assert_eq!(cell_text(CREATED, &roles), "2026/01/02 09:30");
        assert_eq!(cell_text(LOCATION, &roles), "reports\\2024");
    }

    #[test]
    fn default_width_and_alignment_from_registry() {
        assert_eq!(default_width(NAME), 240);
        assert_eq!(default_width(SIZE), 100);
        assert!(right_aligned(SIZE));
        assert!(!right_aligned(NAME));
    }
}
