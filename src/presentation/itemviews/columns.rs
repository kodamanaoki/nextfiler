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
//! （`ViewProperties.visible_columns` / `columns.widths` のキー）と `HashMap` キーを兼ねる。

use crate::application::item_model::{ItemRoles, SortRole};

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
    pub value: fn(&ItemRoles) -> &str,
    /// ユーザーがヘッダーメニューでトグルできる基本列か（#836）。場所列（#653）は検索結果で
    /// 自動増減する別軸のため `false`。[`BUILTIN_COLUMNS`] 内での並び順が、トグル可能な基本列の
    /// **正準順**（Name 先頭）を兼ねる。
    pub toggleable: bool,
}

/// 表示名列（`ItemRoles.name`）。名前列は必須・先頭・トグル対象外の特別扱いがあるため定数で参照する。
pub const NAME: ColumnId = ColumnId("name");
/// サイズ列（`ItemRoles.size_text`）。
pub const SIZE: ColumnId = ColumnId("size");
/// 種別列（`ItemRoles.type_text`）。
pub const TYPE: ColumnId = ColumnId("type");
/// 更新日時列（`ItemRoles.modified_text`）。
pub const MODIFIED: ColumnId = ColumnId("modified");
/// 場所列（`ItemRoles.location_text`）。検索結果（`search://`）表示時のみ現れる自動軸（#653）。
pub const LOCATION: ColumnId = ColumnId("location");

/// 組み込み列の定義テーブル（#887）。並び順は「基本列の正準順（Name→Size→Type→Modified）」で、
/// 末尾に自動軸の場所列を置く。列を足すときはここへ [`ColumnDef`] を 1 行追加する。
static BUILTIN_COLUMNS: &[ColumnDef] = &[
    ColumnDef {
        id: NAME,
        label_key: "label-col-name",
        default_width: 240,
        right_aligned: false,
        sort_role: Some(SortRole::Name),
        value: |r| &r.name,
        toggleable: true,
    },
    ColumnDef {
        id: SIZE,
        label_key: "label-col-size",
        default_width: 100,
        right_aligned: true,
        sort_role: Some(SortRole::Size),
        value: |r| &r.size_text,
        toggleable: true,
    },
    ColumnDef {
        id: TYPE,
        label_key: "label-col-type",
        default_width: 120,
        right_aligned: false,
        sort_role: Some(SortRole::Type),
        value: |r| &r.type_text,
        toggleable: true,
    },
    ColumnDef {
        id: MODIFIED,
        label_key: "label-col-modified",
        default_width: 152,
        right_aligned: false,
        sort_role: Some(SortRole::ModifiedTime),
        value: |r| &r.modified_text,
        toggleable: true,
    },
    ColumnDef {
        id: LOCATION,
        label_key: "label-col-location",
        default_width: 260,
        right_aligned: false,
        sort_role: None,
        value: |r| &r.location_text,
        toggleable: false,
    },
];

/// ID から列定義を引く。未知 ID は `None`。
pub fn column_def(id: ColumnId) -> Option<&'static ColumnDef> {
    BUILTIN_COLUMNS.iter().find(|d| d.id == id)
}

/// config 文字列から列 ID を復元する（[`ColumnId::as_str`] の逆）。未知文字列は `None`。
pub fn column_by_config_str(s: &str) -> Option<ColumnId> {
    BUILTIN_COLUMNS.iter().find(|d| d.id.0 == s).map(|d| d.id)
}

/// トグル可能な基本列の ID を正準順で返す（#836）。Name が先頭。既定の可視カラム集合でもある。
pub fn toggleable_columns() -> impl Iterator<Item = ColumnId> {
    BUILTIN_COLUMNS
        .iter()
        .filter(|d| d.toggleable)
        .map(|d| d.id)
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

/// 列のクリックソートロール（#540）。ソート非対応（場所列）や未知 ID は `None`。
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
    fn config_str_roundtrips_all_builtins() {
        // 全組み込み列が as_str → column_by_config_str で往復すること（config 永続化の安定性）。
        for id in [NAME, SIZE, TYPE, MODIFIED, LOCATION] {
            assert_eq!(column_by_config_str(id.as_str()), Some(id));
        }
        // 安定文字列値を固定（変えると既存 config が読めなくなる）。
        assert_eq!(NAME.as_str(), "name");
        assert_eq!(MODIFIED.as_str(), "modified");
        assert_eq!(LOCATION.as_str(), "location");
        // 未知・空・大文字は None。
        assert_eq!(column_by_config_str("bogus"), None);
        assert_eq!(column_by_config_str(""), None);
        assert_eq!(column_by_config_str("Name"), None);
    }

    #[test]
    fn toggleable_columns_are_canonical_base_set() {
        // トグル可能列は Name→Size→Type→Modified の正準順、場所列は含まない（#836/#653）。
        let cols: Vec<ColumnId> = toggleable_columns().collect();
        assert_eq!(cols, vec![NAME, SIZE, TYPE, MODIFIED]);
        assert!(!cols.contains(&LOCATION));
    }

    #[test]
    fn sort_role_maps_columns_and_location_is_unsortable() {
        // 場所列（#653）はソートロールを持たない。他 4 列は対応ロールを返す。
        assert_eq!(sort_role(LOCATION), None);
        assert_eq!(sort_role(NAME), Some(SortRole::Name));
        assert_eq!(sort_role(SIZE), Some(SortRole::Size));
        assert_eq!(sort_role(TYPE), Some(SortRole::Type));
        assert_eq!(sort_role(MODIFIED), Some(SortRole::ModifiedTime));
    }

    #[test]
    fn column_for_sort_role_is_inverse_of_sort_role() {
        for role in [
            SortRole::Name,
            SortRole::Size,
            SortRole::Type,
            SortRole::ModifiedTime,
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
            location_text: "reports\\2024".into(),
            ..Default::default()
        };
        assert_eq!(cell_text(NAME, &roles), "a.txt");
        assert_eq!(cell_text(SIZE, &roles), "1,234");
        assert_eq!(cell_text(TYPE, &roles), "TXT");
        assert_eq!(cell_text(MODIFIED, &roles), "2026/05/30 12:00");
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
