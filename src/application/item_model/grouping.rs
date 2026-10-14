//! グループ表示（#880）のバケット算出とグループ境界の構築。
//!
//! 表示順（[`FileItemModel`](super::FileItemModel) の `order` → 即時フィルター射影）を入力に、
//! 各アイテムを [`SortRole`] 別のバケットへ振り分け、**バケットごとに連続する区間**へ並べ替えた
//! 可視 index 列と、その区間の一覧（[`GroupSpan`]）を返す。
//!
//! 設計上の要点:
//!
//! - **ソート本体（`key_cmp` / `order`）には触らない。** `order` は「現在のソートロールで整列済み」
//!   という不変条件を持ち、差分挿入の二分探索（[`FileItemModel::insert_item`](super::FileItemModel::insert_item)）
//!   と背景ソート（#540）がそれに依存している。グループ化はその後段の**安定な再分配**として
//!   行うため、グループ内の並びは元のソート順がそのまま残る。
//! - **`..`（`ParentDir`）はどのグループにも属さない。** 常に可視 index 0 の単独行として先頭に
//!   残す。`..` をチェック対象から外す規約（`controller::is_protected`）が「index 0 かつ名前が
//!   `..`」で判定しているため、ここを崩すと `..` をチェックできてしまう。
//! - **バケット順は昇順で定義し、降順ソート時はグループの並びごと反転する。** そうしないと
//!   「グループの見出しは A→Z なのに中身は Z→A」という非単調な並びになる。
//! - **メタデータ（#2570）の値なしグループは昇順・降順どちらでも末尾**に置く。ソートが値なしを
//!   両方向で末尾へ置く（#1385）のと揃えるため、降順でグループの並びを反転したあとで
//!   [`METADATA_ORDER_NONE`] のグループだけ末尾へ戻す。値の有無は**フィールド単位**で決める。
//! - **[`GroupKey`] はロケール非依存**（並び順の番号と小文字テキスト）で、表示ラベルだけが
//!   ロケール依存。折りたたみ状態はキーで同定するため、言語を切り替えても畳んだままになる。

use super::SortRole;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::item_metadata::{MetadataField, MetadataSortValues};
use chrono::{DateTime, Datelike, Duration, Local};
use std::collections::HashSet;
use std::time::SystemTime;

/// グループの安定キー。折りたたみ状態の同定と、グループ同士の並び順を担う。
///
/// `order` はバケットの昇順位置（小さいほど先頭）、`text` は同一 `order` 内で細分する
/// ロケール非依存の小文字テキスト（名前の頭文字・拡張子）。表示ラベル（[`GroupSpan::label`]）は
/// ロケール依存なのでキーには含めない。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupKey {
    /// バケットの昇順位置。
    pub order: u32,
    /// 同一 `order` 内の細分キー（小文字・ロケール非依存）。不要なバケットは空文字。
    pub text: String,
}

impl GroupKey {
    fn new(order: u32, text: impl Into<String>) -> Self {
        Self {
            order,
            text: text.into(),
        }
    }

    /// 細分キーを持たないバケット（日時帯・サイズ帯）。
    fn plain(order: u32) -> Self {
        Self::new(order, "")
    }
}

/// グループ 1 個の可視情報。ビュー（`Layouter` / `renderer`）が幾何とヘッダー描画に使う。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupSpan {
    /// 安定キー。折りたたみのトグル対象を同定する。
    pub key: GroupKey,
    /// 表示ラベル（ロケール依存の整形済みテキスト）。
    pub label: String,
    /// このグループに属するアイテム総数。折りたたみ中でもヘッダーに出す件数はこちら。
    pub total: usize,
    /// 折りたたみ中か。`true` のとき、このグループのアイテムは可視 index 列に現れない。
    pub collapsed: bool,
}

impl GroupSpan {
    /// 可視 index 列に現れるアイテム数（折りたたみ中は 0）。
    pub fn visible_len(&self) -> usize {
        if self.collapsed { 0 } else { self.total }
    }
}

/// 名前グループのバケット順（昇順）。`name_lower` の文字順（記号 < 数字 < 英字 < かな/漢字）と
/// 一致させ、グループの並びとグループ内の並びが食い違わないようにする。
const NAME_ORDER_SYMBOL: u32 = 0;
const NAME_ORDER_DIGIT: u32 = 1;
const NAME_ORDER_ASCII_ALPHA: u32 = 2;
const NAME_ORDER_OTHER: u32 = 3;

/// 種別グループのバケット順（昇順）。ディレクトリを先、次に拡張子（無しが先）。
/// `key_cmp` が `ext_lower` の `None` < `Some` で並べるのと同じ順序。
const TYPE_ORDER_DIR: u32 = 0;
const TYPE_ORDER_FILE: u32 = 1;

/// 日時グループのバケット順（**昇順＝古い順**）。降順ソート時は呼び出し側が並びごと反転する。
const DATE_ORDER_UNKNOWN: u32 = 0;
const DATE_ORDER_OLDER: u32 = 1;
const DATE_ORDER_THIS_YEAR: u32 = 2;
const DATE_ORDER_THIS_MONTH: u32 = 3;
const DATE_ORDER_LAST_WEEK: u32 = 4;
const DATE_ORDER_THIS_WEEK: u32 = 5;
const DATE_ORDER_YESTERDAY: u32 = 6;
const DATE_ORDER_TODAY: u32 = 7;

/// サイズグループのバケット順（昇順＝小さい順）。ディレクトリはサイズを持たない別枠。
const SIZE_ORDER_FOLDER: u32 = 0;
const SIZE_ORDER_EMPTY: u32 = 1;
const SIZE_ORDER_SMALL: u32 = 2;
const SIZE_ORDER_MEDIUM: u32 = 3;
const SIZE_ORDER_LARGE: u32 = 4;
const SIZE_ORDER_HUGE: u32 = 5;

/// サイズ帯の境界（バイト）。上限は排他。
const SIZE_SMALL_MAX: u64 = 1024 * 1024; // 1 MiB
const SIZE_MEDIUM_MAX: u64 = 128 * 1024 * 1024; // 128 MiB
const SIZE_LARGE_MAX: u64 = 1024 * 1024 * 1024; // 1 GiB

/// メタデータグループのバケット順。値を持つグループは 0 始まり（アーティスト・アルバムは
/// 全て [`METADATA_ORDER_VALUE`] で `text` が細分）、値なしは常に末尾の [`METADATA_ORDER_NONE`]。
/// フォルダーは [`METADATA_ORDER_FOLDER`] で、昇順・降順どちらでも先頭（[`group_items`] が固定する）。
const METADATA_ORDER_VALUE: u32 = 0;
const METADATA_ORDER_FOLDER: u32 = u32::MAX - 1;
const METADATA_ORDER_NONE: u32 = u32::MAX;

/// 画像サイズ帯のバケット順（昇順＝小さい順）。
const DIMENSIONS_ORDER_SMALL: u32 = 0;
const DIMENSIONS_ORDER_MEDIUM: u32 = 1;
const DIMENSIONS_ORDER_LARGE: u32 = 2;
const DIMENSIONS_ORDER_HUGE: u32 = 3;

/// 画像サイズ帯の境界（画素数 = 幅 × 高さ）。上限は**含む**（1920×1080 ちょうどは「中」）。
const DIMENSIONS_SMALL_MAX: u64 = 640 * 480; // VGA
const DIMENSIONS_MEDIUM_MAX: u64 = 1920 * 1080; // フル HD
const DIMENSIONS_LARGE_MAX: u64 = 3840 * 2160; // 4K

/// ページ数帯のバケット順（昇順＝少ない順）。
const PAGES_ORDER_ONE: u32 = 0;
const PAGES_ORDER_FEW: u32 = 1;
const PAGES_ORDER_MANY: u32 = 2;
const PAGES_ORDER_LOTS: u32 = 3;

/// ページ数帯の境界。上限は含む（10 ページちょうどは「2〜10」）。
const PAGES_FEW_MAX: u32 = 10;
const PAGES_MANY_MAX: u32 = 100;

/// `item` が属するグループの安定キーを返す。`..`（`ParentDir`）はどのグループにも属さないため
/// `None`。`now` は日時バケットの基準時刻で、呼び出し側が 1 回だけ捕まえて全件へ渡す
/// （1 件ずつ現在時刻を取ると、境界（真夜中）をまたいだ瞬間に同じ再構築の中で
/// 「今日」と「昨日」へ分かれる）。
///
/// `metadata` はメタデータロール（#2570）のときだけ見る。フォルダーは専用グループ
/// （[`METADATA_ORDER_FOLDER`]）。ファイルで `None`（未走査・走査済みで値なし）か、そのフィールドに
/// 値が無い場合は、専用の値なしグループ（[`METADATA_ORDER_NONE`]）。
pub(crate) fn group_key_of(
    item: &FileItem,
    metadata: Option<&MetadataSortValues>,
    role: SortRole,
    now: DateTime<Local>,
) -> Option<GroupKey> {
    if item.file_type == FileType::ParentDir {
        return None;
    }
    Some(match role {
        SortRole::Name => name_key(&item.name),
        SortRole::Type => type_key(item),
        SortRole::ModifiedTime => GroupKey::plain(date_order(item.last_modified, now)),
        SortRole::CreatedTime => GroupKey::plain(date_order(item.created, now)),
        SortRole::Size => GroupKey::plain(size_order(item)),
        // フォルダーは値を持たないが「値なし」へ混ぜず、専用グループで先頭に置く（ソートの
        // ディレクトリ優先・サイズのフォルダー枠と揃える）。
        SortRole::Metadata(_) if item.file_type.is_dir() => GroupKey::plain(METADATA_ORDER_FOLDER),
        SortRole::Metadata(field) => metadata_key(field, metadata, now),
    })
}

/// メタデータ（#2570）によるバケット。値の有無は**フィールド単位**で見る。
fn metadata_key(
    field: MetadataField,
    metadata: Option<&MetadataSortValues>,
    now: DateTime<Local>,
) -> GroupKey {
    // 0 ページ（壊れた・空の文書）は値なし扱い。「1 ページ」の帯へ入れると見出しが偽りになる。
    let Some(values) = metadata
        .filter(|m| m.has(field))
        .filter(|m| field != MetadataField::PageCount || m.meta.page_count != Some(0))
    else {
        return GroupKey::plain(METADATA_ORDER_NONE);
    };
    match field {
        MetadataField::DateTaken => GroupKey::plain(date_order(values.meta.date_taken, now)),
        MetadataField::Title => name_key(values.lowered_text(field).unwrap_or_default()),
        MetadataField::Artist | MetadataField::Album => GroupKey::new(
            METADATA_ORDER_VALUE,
            values.lowered_text(field).unwrap_or_default(),
        ),
        MetadataField::Dimensions => {
            let px = u64::from(values.meta.width.unwrap_or(0))
                * u64::from(values.meta.height.unwrap_or(0));
            GroupKey::plain(match px {
                n if n <= DIMENSIONS_SMALL_MAX => DIMENSIONS_ORDER_SMALL,
                n if n <= DIMENSIONS_MEDIUM_MAX => DIMENSIONS_ORDER_MEDIUM,
                n if n <= DIMENSIONS_LARGE_MAX => DIMENSIONS_ORDER_LARGE,
                _ => DIMENSIONS_ORDER_HUGE,
            })
        }
        MetadataField::PageCount => GroupKey::plain(match values.meta.page_count.unwrap_or(0) {
            1 => PAGES_ORDER_ONE,
            n if n <= PAGES_FEW_MAX => PAGES_ORDER_FEW,
            n if n <= PAGES_MANY_MAX => PAGES_ORDER_MANY,
            _ => PAGES_ORDER_LOTS,
        }),
    }
}

/// 表示名の頭文字によるバケット。比較は小文字化した文字で行い、`name_lower` の並びと揃える。
fn name_key(name: &str) -> GroupKey {
    // 頭文字は小文字化して 1 文字だけ見る。`to_lowercase` が複数文字へ展開する文字
    // （例: 'İ'）でも先頭 1 文字で代表させれば十分。
    let Some(first) = name.chars().next() else {
        return GroupKey::new(NAME_ORDER_OTHER, "");
    };
    let lower = first.to_lowercase().next().unwrap_or(first);
    if lower.is_ascii_digit() {
        GroupKey::plain(NAME_ORDER_DIGIT)
    } else if lower.is_ascii_alphabetic() {
        GroupKey::new(NAME_ORDER_ASCII_ALPHA, lower.to_string())
    } else if lower.is_alphanumeric() {
        // かな・漢字・非 ASCII 英字など。頭文字そのものを 1 グループにする。
        GroupKey::new(NAME_ORDER_OTHER, lower.to_string())
    } else {
        GroupKey::plain(NAME_ORDER_SYMBOL)
    }
}

/// 種別（拡張子）によるバケット。ディレクトリは拡張子を持たない独立グループ。
fn type_key(item: &FileItem) -> GroupKey {
    if item.file_type.is_dir() {
        return GroupKey::plain(TYPE_ORDER_DIR);
    }
    let ext = item
        .path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    GroupKey::new(TYPE_ORDER_FILE, ext)
}

/// 日時によるバケット順（昇順＝古い順）。更新日時（#880）と作成日時（#1500）で共用するため、
/// `FileItem` ではなく日時そのものを受け取る。値を持たない項目は `DATE_ORDER_UNKNOWN`。
fn date_order(at: Option<SystemTime>, now: DateTime<Local>) -> u32 {
    let Some(at) = at else {
        return DATE_ORDER_UNKNOWN;
    };
    let dt: DateTime<Local> = at.into();
    let date = dt.date_naive();
    let today = now.date_naive();
    // 未来日時（時計ずれ・アーカイブの壊れた時刻）は「今日」へ寄せる。
    if date >= today {
        return DATE_ORDER_TODAY;
    }
    if today.pred_opt() == Some(date) {
        return DATE_ORDER_YESTERDAY;
    }
    // ISO 週は年を含むため、年をまたいでも「今週」「先週」が混ざらない。
    if date.iso_week() == today.iso_week() {
        return DATE_ORDER_THIS_WEEK;
    }
    if date.iso_week() == (today - Duration::days(7)).iso_week() {
        return DATE_ORDER_LAST_WEEK;
    }
    if date.year() == today.year() {
        if date.month() == today.month() {
            return DATE_ORDER_THIS_MONTH;
        }
        return DATE_ORDER_THIS_YEAR;
    }
    DATE_ORDER_OLDER
}

/// サイズによるバケット順（昇順＝小さい順）。ディレクトリはサイズを持たないため独立グループ。
fn size_order(item: &FileItem) -> u32 {
    if item.file_type.is_dir() {
        return SIZE_ORDER_FOLDER;
    }
    match item.size {
        0 => SIZE_ORDER_EMPTY,
        n if n < SIZE_SMALL_MAX => SIZE_ORDER_SMALL,
        n if n < SIZE_MEDIUM_MAX => SIZE_ORDER_MEDIUM,
        n if n < SIZE_LARGE_MAX => SIZE_ORDER_LARGE,
        _ => SIZE_ORDER_HUGE,
    }
}

/// グループの表示ラベル（ロケール依存）。`key` はロケール非依存なので、ここでだけ翻訳する。
///
/// `first` はグループ先頭メンバーのメタデータ（#2570）。アーティスト・アルバムの見出しは
/// 小文字化したキーでなく元表記で出すために使う。
fn group_label(key: &GroupKey, role: SortRole, first: Option<&MetadataSortValues>) -> String {
    match role {
        SortRole::Name => name_label(key),
        SortRole::Metadata(field) => metadata_label(key, field, first),
        SortRole::Type => {
            if key.order == TYPE_ORDER_DIR {
                crate::fl!("file-type-dir")
            } else if key.text.is_empty() {
                crate::fl!("file-type-file-generic")
            } else {
                crate::fl!("file-type-file", ext = key.text.to_uppercase())
            }
        }
        // 日時ロール（更新日時 #880 / 作成日時 #1500）はバケットの意味が同じなので、
        // 見出しラベルも同じものを共有する。
        SortRole::ModifiedTime | SortRole::CreatedTime => date_label(key),
        SortRole::Size => match key.order {
            SIZE_ORDER_FOLDER => crate::fl!("file-type-dir"),
            SIZE_ORDER_EMPTY => crate::fl!("group-size-empty"),
            SIZE_ORDER_SMALL => crate::fl!("group-size-small"),
            SIZE_ORDER_MEDIUM => crate::fl!("group-size-medium"),
            SIZE_ORDER_LARGE => crate::fl!("group-size-large"),
            _ => crate::fl!("group-size-huge"),
        },
    }
}

/// 名前ロールのラベル。タイトルグループ（#2570）も同じ規則。
fn name_label(key: &GroupKey) -> String {
    match key.order {
        NAME_ORDER_DIGIT => crate::fl!("group-name-digits"),
        NAME_ORDER_SYMBOL => crate::fl!("group-name-symbols"),
        // 英字・かな漢字は頭文字そのもの（ASCII は大文字で見せる）。空なら「その他」。
        _ if key.text.is_empty() => crate::fl!("group-name-other"),
        _ => key.text.to_uppercase(),
    }
}

/// 日時ロールのラベル。撮影日時（#2570）も同じバケットなので共有する。
fn date_label(key: &GroupKey) -> String {
    match key.order {
        DATE_ORDER_TODAY => crate::fl!("group-date-today"),
        DATE_ORDER_YESTERDAY => crate::fl!("group-date-yesterday"),
        DATE_ORDER_THIS_WEEK => crate::fl!("group-date-this-week"),
        DATE_ORDER_LAST_WEEK => crate::fl!("group-date-last-week"),
        DATE_ORDER_THIS_MONTH => crate::fl!("group-date-this-month"),
        DATE_ORDER_THIS_YEAR => crate::fl!("group-date-this-year"),
        DATE_ORDER_OLDER => crate::fl!("group-date-older"),
        _ => crate::fl!("group-date-unknown"),
    }
}

/// メタデータロール（#2570）のラベル。
fn metadata_label(
    key: &GroupKey,
    field: MetadataField,
    first: Option<&MetadataSortValues>,
) -> String {
    if key.order == METADATA_ORDER_NONE {
        return crate::fl!("group-metadata-none");
    }
    if key.order == METADATA_ORDER_FOLDER {
        return crate::fl!("file-type-dir");
    }
    match field {
        MetadataField::DateTaken => date_label(key),
        MetadataField::Title => name_label(key),
        // 同じキー（小文字化）に属する先頭メンバーの元表記で見せる。取れなければキーのテキスト。
        MetadataField::Artist | MetadataField::Album => first
            .and_then(|m| m.display_text(field))
            .unwrap_or_else(|| key.text.clone()),
        MetadataField::Dimensions => match key.order {
            DIMENSIONS_ORDER_SMALL => crate::fl!("group-dimensions-small"),
            DIMENSIONS_ORDER_MEDIUM => crate::fl!("group-dimensions-medium"),
            DIMENSIONS_ORDER_LARGE => crate::fl!("group-dimensions-large"),
            _ => crate::fl!("group-dimensions-huge"),
        },
        MetadataField::PageCount => match key.order {
            PAGES_ORDER_ONE => crate::fl!("group-pages-one"),
            PAGES_ORDER_FEW => crate::fl!("group-pages-few"),
            PAGES_ORDER_MANY => crate::fl!("group-pages-many"),
            _ => crate::fl!("group-pages-lots"),
        },
    }
}

/// グループ化の結果。可視 index 列（`view`）とグループ境界（`groups`）の対。
///
/// `view` は「`..`（あれば）→ グループ順に並べたアイテム」で、**折りたたみ中のグループの
/// アイテムは含まない**。畳んだ項目をモデルの可視 index 空間から消すことで、選択・チェック・
/// キー移動・矩形選択・インクリメンタルサーチといった index を扱う全ての消費側が
/// 「隠れた index が混ざる」状態を見ずに済む。
pub(crate) struct Grouped {
    /// 可視 index 列（source index）。
    pub view: Vec<usize>,
    /// グループ境界。`view` の先頭の `..` はどのグループにも含まれない。
    pub groups: Vec<GroupSpan>,
    /// `view` 先頭にある非グループ行（`..`）の数。0 か 1。
    pub leading: usize,
}

/// `base`（表示順の source index 列）をバケットごとの連続区間へ安定に再分配する。
///
/// `descending` が真のときはグループの並びを反転する（グループ内の並びは `base` のまま＝
/// 既にソート済みの降順が保たれる）。`collapsed` に含まれるキーのグループは `view` から
/// 除外されるが、[`GroupSpan`] としては残るのでヘッダーは描かれ続ける。
///
/// `metadata_of` は source index からその項目の走査済みメタデータを返す（#2570。メタデータ
/// ロール以外では見ない）。
pub(crate) fn group_items<'a>(
    items: &[FileItem],
    metadata_of: impl Fn(usize) -> Option<&'a MetadataSortValues>,
    base: &[usize],
    role: SortRole,
    descending: bool,
    collapsed: &HashSet<GroupKey>,
    now: DateTime<Local>,
) -> Grouped {
    // `..` はどのグループにも属さない先頭行。ここで分離しておかないと、降順でグループの
    // 並びを反転したときに末尾へ回ってしまう。
    let mut leading = Vec::new();
    let mut keyed: Vec<(GroupKey, usize)> = Vec::with_capacity(base.len());
    for &src in base {
        match group_key_of(&items[src], metadata_of(src), role, now) {
            Some(key) => keyed.push((key, src)),
            None => leading.push(src),
        }
    }

    // 安定ソートなので、同じバケット内の並びは `base`（＝現在のソート順）のまま残る。
    keyed.sort_by(|a, b| a.0.cmp(&b.0));

    // 連続する同一キーの走りを 1 グループにまとめる。
    let mut groups: Vec<GroupSpan> = Vec::new();
    let mut members: Vec<Vec<usize>> = Vec::new();
    for (key, src) in keyed {
        match groups.last() {
            Some(last) if last.key == key => {
                let idx = groups.len() - 1;
                groups[idx].total += 1;
                members[idx].push(src);
                // 値そのものの見出し（アーティスト・アルバム）は、大文字小文字だけ違う表記が
                // 混ざると先頭メンバー次第で昇降を切り替えるたびに揺れる。並び順に依らない
                // 「元表記の最小値」に決める。
                if let SortRole::Metadata(field @ (MetadataField::Artist | MetadataField::Album)) =
                    role
                    && let Some(text) = metadata_of(src).and_then(|m| m.display_text(field))
                    && text < groups[idx].label
                {
                    groups[idx].label = text;
                }
            }
            _ => {
                let label = group_label(&key, role, metadata_of(src));
                let collapsed = collapsed.contains(&key);
                groups.push(GroupSpan {
                    key,
                    label,
                    total: 1,
                    collapsed,
                });
                members.push(vec![src]);
            }
        }
    }

    if descending {
        groups.reverse();
        members.reverse();
    }
    // メタデータのグループは、フォルダーを昇降どちらでも先頭、値なしを末尾に固定する
    // （ソートのディレクトリ優先と「値なしは両方向で末尾」に揃える）。昇順ではキー順のままで
    // 値グループの後ろに FOLDER → NONE と並んでいるので、向きによらず置き直す。
    if matches!(role, SortRole::Metadata(_)) {
        if let Some(i) = groups
            .iter()
            .position(|g| g.key.order == METADATA_ORDER_FOLDER)
        {
            let g = groups.remove(i);
            let m = members.remove(i);
            groups.insert(0, g);
            members.insert(0, m);
        }
        if let Some(i) = groups
            .iter()
            .position(|g| g.key.order == METADATA_ORDER_NONE)
        {
            let g = groups.remove(i);
            let m = members.remove(i);
            groups.push(g);
            members.push(m);
        }
    }

    let leading_len = leading.len();
    let mut view = leading;
    for (group, member) in groups.iter().zip(members) {
        if !group.collapsed {
            view.extend(member);
        }
    }

    Grouped {
        view,
        groups,
        leading: leading_len,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::path::PathBuf;
    use std::time::{Duration as StdDuration, SystemTime, UNIX_EPOCH};

    /// 基準時刻（ローカル）。日時バケットのテストは実時刻を使わず、必ずこれを渡す。
    /// 実時刻を使うと「テストを走らせた曜日」で今週/先週の判定が変わり、日をまたいだ
    /// CI で落ちる。2026-08-05 は水曜。
    fn now() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 8, 5, 12, 0, 0).unwrap()
    }

    /// ローカル日付 `y-m-d` の正午を `SystemTime` で返す。
    fn at(y: i32, m: u32, d: u32) -> Option<SystemTime> {
        let dt = Local.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap();
        let secs = dt.timestamp();
        Some(UNIX_EPOCH + StdDuration::from_secs(secs as u64))
    }

    fn file(name: &str, size: u64, modified: Option<SystemTime>) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::File,
            size,
            modified,
            0,
        )
    }

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn parent() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from(".."),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// `items` 全件を `base = 0..n` の順で分配する。
    fn group_all(items: &[FileItem], role: SortRole, descending: bool) -> Grouped {
        let base: Vec<usize> = (0..items.len()).collect();
        group_items(
            items,
            |_| None,
            &base,
            role,
            descending,
            &HashSet::new(),
            now(),
        )
    }

    fn labels(g: &Grouped) -> Vec<&str> {
        g.groups.iter().map(|s| s.label.as_str()).collect()
    }

    #[test]
    fn parent_dir_never_joins_a_group() {
        // `..` をグループへ入れると、可視 index 0 から外れて `is_protected`（index 0 かつ
        // 名前が `..`）が効かなくなり、`..` をチェックできてしまう。
        assert_eq!(group_key_of(&parent(), None, SortRole::Name, now()), None);
        let items = vec![parent(), file("b.txt", 1, None), file("a.txt", 1, None)];
        let g = group_all(&items, SortRole::Name, false);
        assert_eq!(g.leading, 1, "`..` は非グループの先頭行");
        assert_eq!(g.view[0], 0, "`..` は可視 index 0 のまま");
        assert_eq!(
            g.groups.iter().map(|s| s.total).sum::<usize>(),
            2,
            "グループ総数に `..` は含まれない"
        );
    }

    #[test]
    fn parent_dir_stays_first_even_when_groups_are_reversed() {
        // 降順ではグループの並びを反転するが、`..` は反転対象の外にある。
        let items = vec![parent(), file("a.txt", 1, None), file("b.txt", 1, None)];
        let g = group_all(&items, SortRole::Name, true);
        assert_eq!(g.view[0], 0, "降順でも `..` が先頭");
        assert_eq!(labels(&g), vec!["B", "A"], "グループの並びは反転する");
    }

    #[test]
    fn name_buckets_follow_the_ascending_name_order() {
        // 記号 < 数字 < 英字 < かな漢字。`name_lower` の文字順と一致していないと、
        // グループの見出し順と中身の並びが食い違う。
        let items = vec![
            file("あいうえお.txt", 1, None),
            file("apple.txt", 1, None),
            file("2024.txt", 1, None),
            file("_tmp.txt", 1, None),
            file("Avocado.txt", 1, None),
        ];
        let g = group_all(&items, SortRole::Name, false);
        // ラベルは翻訳カタログ依存（単体テストでは初期化されない）なので、順序はキーで見る。
        assert_eq!(
            g.groups.iter().map(|s| s.key.clone()).collect::<Vec<_>>(),
            vec![
                GroupKey::plain(NAME_ORDER_SYMBOL),
                GroupKey::plain(NAME_ORDER_DIGIT),
                GroupKey::new(NAME_ORDER_ASCII_ALPHA, "a"),
                GroupKey::new(NAME_ORDER_OTHER, "あ"),
            ]
        );
        // 大文字小文字は同じグループへまとまる。
        assert_eq!(g.groups[2].total, 2);
        // 英字・かな漢字のラベルは翻訳を経ずに頭文字そのもの（ASCII は大文字）で出す。
        assert_eq!(labels(&g)[2], "A");
        assert_eq!(labels(&g)[3], "あ");
    }

    #[test]
    fn name_grouping_preserves_the_order_within_a_group() {
        // 安定分配なので、グループ内はソート済みの `base` の並びがそのまま残る。
        let items = vec![
            file("ant.txt", 1, None),
            file("apple.txt", 1, None),
            file("avocado.txt", 1, None),
        ];
        let g = group_all(&items, SortRole::Name, false);
        assert_eq!(g.groups.len(), 1);
        assert_eq!(g.view, vec![0, 1, 2]);
    }

    #[test]
    fn type_buckets_put_directories_in_their_own_group() {
        let items = vec![
            dir("docs"),
            file("a.txt", 1, None),
            file("readme", 1, None),
            file("b.TXT", 1, None),
        ];
        let g = group_all(&items, SortRole::Type, false);
        // ディレクトリ → 拡張子無し → 拡張子あり（昇順）。
        assert_eq!(g.groups[0].total, 1, "フォルダーは独立グループ");
        assert_eq!(g.groups[1].total, 1, "拡張子なしは拡張子ありより前");
        assert_eq!(
            g.groups[2].total, 2,
            "大文字小文字違いの拡張子は同じグループ"
        );
    }

    #[test]
    fn size_buckets_separate_folders_and_empty_files() {
        let items = vec![
            dir("docs"),
            file("empty.bin", 0, None),
            file("small.bin", 1024, None),
            file("medium.bin", 8 * 1024 * 1024, None),
            file("large.bin", 512 * 1024 * 1024, None),
            file("huge.bin", 4 * 1024 * 1024 * 1024, None),
        ];
        let g = group_all(&items, SortRole::Size, false);
        assert_eq!(g.groups.len(), 6);
        assert_eq!(
            g.groups.iter().map(|s| s.total).collect::<Vec<_>>(),
            vec![1, 1, 1, 1, 1, 1]
        );
        // 境界値は上限排他。1 MiB ちょうどは「小」ではなく「中」。
        let boundary = vec![
            file("a", SIZE_SMALL_MAX - 1, None),
            file("b", SIZE_SMALL_MAX, None),
        ];
        let g = group_all(&boundary, SortRole::Size, false);
        assert_eq!(g.groups.len(), 2, "1 MiB ちょうどは別バケット");
    }

    #[test]
    fn date_buckets_use_the_injected_now() {
        // 2026-08-05（水）を基準に、各バケットへ 1 件ずつ。実時刻を使うと曜日によって
        // 今週/先週の判定が動き、CI が日替わりで落ちる。
        let items = [
            file("today", 1, at(2026, 8, 5)),
            file("yesterday", 1, at(2026, 8, 4)),
            file("this-week", 1, at(2026, 8, 3)), // 同じ ISO 週の月曜
            file("last-week", 1, at(2026, 7, 30)),
            file("this-month", 1, at(2026, 7, 2)), // 8月ではないので「今月」ではない
            file("this-year", 1, at(2026, 2, 1)),
            file("older", 1, at(2020, 1, 1)),
            file("unknown", 1, None),
        ];
        let orders: Vec<u32> = items
            .iter()
            .map(|i| date_order(i.last_modified, now()))
            .collect();
        assert_eq!(orders[0], DATE_ORDER_TODAY);
        assert_eq!(orders[1], DATE_ORDER_YESTERDAY);
        assert_eq!(orders[2], DATE_ORDER_THIS_WEEK);
        assert_eq!(orders[3], DATE_ORDER_LAST_WEEK);
        assert_eq!(orders[5], DATE_ORDER_THIS_YEAR);
        assert_eq!(orders[6], DATE_ORDER_OLDER);
        assert_eq!(orders[7], DATE_ORDER_UNKNOWN);
    }

    #[test]
    fn a_future_timestamp_falls_into_today() {
        // 時計ずれや壊れたアーカイブ時刻で未来日時が来ても、専用バケットを作らず「今日」へ寄せる。
        let f = file("future", 1, at(2030, 1, 1));
        assert_eq!(date_order(f.last_modified, now()), DATE_ORDER_TODAY);
    }

    /// 作成日時でのグループ化（#1500）は `created` を見ること。更新日時と別の値を持たせて、
    /// 取り違えたらバケットが変わるようにしてある。
    #[test]
    fn created_grouping_uses_created_not_modified() {
        crate::tests::i18n::init_i18n();
        // 更新日時は「今日」、作成日時は「昨日」。
        let item = file("a.txt", 1, at(2026, 8, 5)).with_created(at(2026, 8, 4));
        assert_eq!(
            group_key_of(&item, None, SortRole::CreatedTime, now()),
            Some(GroupKey::plain(DATE_ORDER_YESTERDAY))
        );
        assert_eq!(
            group_key_of(&item, None, SortRole::ModifiedTime, now()),
            Some(GroupKey::plain(DATE_ORDER_TODAY))
        );

        // 見出しラベルは更新日時と同じ表を共有する。
        let by_created = group_all(&[item], SortRole::CreatedTime, false);
        assert_eq!(
            labels(&by_created),
            vec![crate::fl!("group-date-yesterday")]
        );
    }

    /// 作成日時を供給しない FS では、全件が「不明」の 1 グループになること（#1500）。
    #[test]
    fn created_grouping_falls_into_unknown_when_unsupplied() {
        crate::tests::i18n::init_i18n();
        let items = [file("a.txt", 1, at(2026, 8, 5)), file("b.txt", 1, None)];
        assert!(items.iter().all(|i| i.created.is_none()));
        let g = group_all(&items, SortRole::CreatedTime, false);
        assert_eq!(g.groups.len(), 1);
        assert_eq!(labels(&g), vec![crate::fl!("group-date-unknown")]);
    }

    #[test]
    fn date_groups_run_oldest_first_ascending_and_newest_first_descending() {
        let items = vec![
            file("old", 1, at(2020, 1, 1)),
            file("today", 1, at(2026, 8, 5)),
        ];
        let asc = group_all(&items, SortRole::ModifiedTime, false);
        assert_eq!(asc.view, vec![0, 1], "昇順は古い順");
        let desc = group_all(&items, SortRole::ModifiedTime, true);
        assert_eq!(desc.view, vec![1, 0], "降順はグループの並びごと反転");
    }

    #[test]
    fn collapsed_groups_are_removed_from_the_visible_indices_but_keep_their_header() {
        let items = vec![
            file("apple.txt", 1, None),
            file("banana.txt", 1, None),
            file("cherry.txt", 1, None),
        ];
        let base: Vec<usize> = (0..items.len()).collect();
        let mut collapsed = HashSet::new();
        collapsed.insert(name_key("banana.txt"));
        let g = group_items(
            &items,
            |_| None,
            &base,
            SortRole::Name,
            false,
            &collapsed,
            now(),
        );
        assert_eq!(
            g.view,
            vec![0, 2],
            "畳んだグループの項目は可視 index から消える"
        );
        assert_eq!(g.groups.len(), 3, "ヘッダーは残る");
        assert!(g.groups[1].collapsed);
        assert_eq!(g.groups[1].total, 1, "件数は畳んでも実件数");
        assert_eq!(g.groups[1].visible_len(), 0);
    }

    #[test]
    fn group_keys_are_locale_independent() {
        // ラベルはロケール依存だがキーは不変。言語を切り替えても畳んだグループが
        // 畳まれたままになる（キー一致で同定するため）。
        let a = group_key_of(&file("apple.txt", 1, None), None, SortRole::Name, now()).unwrap();
        let b = group_key_of(&file("Apricot.txt", 1, None), None, SortRole::Name, now()).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.text, "a", "キーは小文字テキスト");
    }

    // ============================================================
    // メタデータ列でのグループ化（#2570）
    // ============================================================

    use crate::domain::item_metadata::ItemMetadata;
    use std::sync::Arc;

    fn sv(meta: ItemMetadata) -> MetadataSortValues {
        MetadataSortValues::from(Arc::new(meta))
    }

    fn titled(t: &str) -> ItemMetadata {
        ItemMetadata {
            title: Some(t.to_string()),
            ..Default::default()
        }
    }

    fn artist(a: &str) -> ItemMetadata {
        ItemMetadata {
            artists: vec![a.to_string()],
            ..Default::default()
        }
    }

    fn sized(w: u32, h: u32) -> ItemMetadata {
        ItemMetadata {
            width: Some(w),
            height: Some(h),
            ..Default::default()
        }
    }

    fn paged(n: u32) -> ItemMetadata {
        ItemMetadata {
            page_count: Some(n),
            ..Default::default()
        }
    }

    /// `metas[i]` を `items[i]` のメタデータとして、`base = 0..n` の順で分配する。
    fn group_meta(
        items: &[FileItem],
        metas: &[Option<MetadataSortValues>],
        field: MetadataField,
        descending: bool,
    ) -> Grouped {
        let base: Vec<usize> = (0..items.len()).collect();
        group_items(
            items,
            |i| metas[i].as_ref(),
            &base,
            SortRole::Metadata(field),
            descending,
            &HashSet::new(),
            now(),
        )
    }

    fn files(n: usize) -> Vec<FileItem> {
        (0..n).map(|i| file(&format!("f{i}"), 1, None)).collect()
    }

    fn orders(g: &Grouped) -> Vec<u32> {
        g.groups.iter().map(|s| s.key.order).collect()
    }

    /// 降順でグループの並びを反転しても、値なしグループは末尾に残る。
    #[test]
    fn metadata_none_group_stays_last_in_both_directions() {
        crate::tests::i18n::init_i18n();
        let items = files(3);
        let metas = [Some(sv(paged(1))), None, Some(sv(paged(500)))];
        let asc = group_meta(&items, &metas, MetadataField::PageCount, false);
        assert_eq!(
            orders(&asc),
            vec![PAGES_ORDER_ONE, PAGES_ORDER_LOTS, METADATA_ORDER_NONE]
        );
        let desc = group_meta(&items, &metas, MetadataField::PageCount, true);
        assert_eq!(
            orders(&desc),
            vec![PAGES_ORDER_LOTS, PAGES_ORDER_ONE, METADATA_ORDER_NONE],
            "降順でも値なしは末尾"
        );
        assert_eq!(desc.view, vec![2, 0, 1], "view も同じ並び");
        assert_eq!(labels(&desc)[2], crate::fl!("group-metadata-none"));
    }

    /// 値の有無はフィールド単位。タイトルだけの項目は撮影日時では値なし。
    #[test]
    fn date_taken_grouping_is_per_field() {
        crate::tests::i18n::init_i18n();
        let items = files(2);
        let metas = [
            Some(sv(ItemMetadata {
                date_taken: at(2026, 8, 5),
                ..Default::default()
            })),
            Some(sv(titled("only a title"))),
        ];
        let g = group_meta(&items, &metas, MetadataField::DateTaken, false);
        assert_eq!(orders(&g), vec![DATE_ORDER_TODAY, METADATA_ORDER_NONE]);
        assert_eq!(labels(&g)[0], crate::fl!("group-date-today"));
        assert_eq!(labels(&g)[1], crate::fl!("group-metadata-none"));
    }

    /// 大文字小文字違いは同じグループ。見出しは元表記（先頭メンバー）。
    #[test]
    fn artist_groups_merge_case_and_keep_original_label() {
        let items = files(3);
        let metas = [
            Some(sv(artist("Bob"))),
            Some(sv(artist("bob"))),
            Some(sv(artist("Alice"))),
        ];
        let g = group_meta(&items, &metas, MetadataField::Artist, false);
        assert_eq!(g.groups.len(), 2);
        assert_eq!(
            g.groups[0].key,
            GroupKey::new(METADATA_ORDER_VALUE, "alice")
        );
        assert_eq!(g.groups[1].total, 2, "Bob と bob は同じグループ");
        assert_eq!(labels(&g), vec!["Alice", "Bob"]);
    }

    #[test]
    fn title_groups_by_initial() {
        let items = files(4);
        let metas = [
            Some(sv(titled("Apple"))),
            Some(sv(titled("avocado"))),
            Some(sv(titled("2024 report"))),
            Some(sv(titled("あさ"))),
        ];
        let g = group_meta(&items, &metas, MetadataField::Title, false);
        assert_eq!(
            g.groups.iter().map(|s| s.key.clone()).collect::<Vec<_>>(),
            vec![
                GroupKey::plain(NAME_ORDER_DIGIT),
                GroupKey::new(NAME_ORDER_ASCII_ALPHA, "a"),
                GroupKey::new(NAME_ORDER_OTHER, "あ"),
            ]
        );
        assert_eq!(g.groups[1].total, 2);
        assert_eq!(labels(&g)[1], "A");
    }

    /// 帯の上限は含む。
    #[test]
    fn dimensions_bands_include_upper_bound() {
        crate::tests::i18n::init_i18n();
        let cases = [
            (640, 480, DIMENSIONS_ORDER_SMALL),
            (641, 480, DIMENSIONS_ORDER_MEDIUM),
            (1920, 1080, DIMENSIONS_ORDER_MEDIUM),
            (1921, 1080, DIMENSIONS_ORDER_LARGE),
            (3840, 2160, DIMENSIONS_ORDER_LARGE),
            (3841, 2160, DIMENSIONS_ORDER_HUGE),
        ];
        for (w, h, expected) in cases {
            let m = sv(sized(w, h));
            assert_eq!(
                metadata_key(MetadataField::Dimensions, Some(&m), now()),
                GroupKey::plain(expected),
                "{w}x{h}"
            );
        }
        // 幅だけ・高さだけは値なし。
        let half = sv(ItemMetadata {
            width: Some(10),
            ..Default::default()
        });
        assert_eq!(
            metadata_key(MetadataField::Dimensions, Some(&half), now()),
            GroupKey::plain(METADATA_ORDER_NONE)
        );
        let items = files(1);
        let g = group_meta(
            &items,
            &[Some(sv(sized(1920, 1080)))],
            MetadataField::Dimensions,
            false,
        );
        assert_eq!(labels(&g), vec![crate::fl!("group-dimensions-medium")]);
    }

    #[test]
    fn page_count_bands() {
        crate::tests::i18n::init_i18n();
        let cases = [
            (1, PAGES_ORDER_ONE),
            (2, PAGES_ORDER_FEW),
            (10, PAGES_ORDER_FEW),
            (11, PAGES_ORDER_MANY),
            (100, PAGES_ORDER_MANY),
            (101, PAGES_ORDER_LOTS),
        ];
        for (n, expected) in cases {
            let m = sv(paged(n));
            assert_eq!(
                metadata_key(MetadataField::PageCount, Some(&m), now()),
                GroupKey::plain(expected),
                "{n} pages"
            );
        }
        let items = files(1);
        let g = group_meta(
            &items,
            &[Some(sv(paged(11)))],
            MetadataField::PageCount,
            false,
        );
        assert_eq!(labels(&g), vec![crate::fl!("group-pages-many")]);
    }

    /// メタデータ無し（未走査・走査済みで値なし）のファイルは値なしグループへ入る。
    #[test]
    fn unscanned_items_fall_into_none_group() {
        crate::tests::i18n::init_i18n();
        let items = vec![file("a", 1, None), file("b", 1, None)];
        for field in MetadataField::ALL {
            let g = group_meta(&items, &[None, None], field, false);
            assert_eq!(orders(&g), vec![METADATA_ORDER_NONE], "{field:?}");
            assert_eq!(g.groups[0].total, 2);
            assert_eq!(labels(&g), vec![crate::fl!("group-metadata-none")]);
        }
    }

    /// フォルダーは「値なし」へ混ぜず、専用グループで昇降どちらでも先頭（ソートのディレクトリ
    /// 優先と揃える。セルフレビュー指摘）。
    ///
    /// 落ちる条件: フォルダーが値なしグループに入って末尾へ沈む／降順の反転でフォルダーが
    /// 値グループの後ろへ回る。
    #[test]
    fn folders_get_their_own_group_first_in_both_directions() {
        crate::tests::i18n::init_i18n();
        let items = vec![dir("d"), file("a", 1, None), file("b", 1, None)];
        let metas = [None, Some(sv(paged(3))), None];
        for descending in [false, true] {
            let g = group_meta(&items, &metas, MetadataField::PageCount, descending);
            assert_eq!(
                orders(&g),
                vec![METADATA_ORDER_FOLDER, PAGES_ORDER_FEW, METADATA_ORDER_NONE],
                "descending={descending}"
            );
            assert_eq!(g.view, vec![0, 1, 2], "descending={descending}");
            assert_eq!(labels(&g)[0], crate::fl!("file-type-dir"));
        }
    }

    /// 0 ページは「1 ページ」の帯に入れず値なし（見出しが偽りになるため）。
    #[test]
    fn zero_pages_fall_into_none_group() {
        let m = sv(paged(0));
        assert_eq!(
            metadata_key(MetadataField::PageCount, Some(&m), now()),
            GroupKey::plain(METADATA_ORDER_NONE)
        );
    }

    /// 大文字小文字だけ違う表記が混ざっても、見出しは並び（昇降）に依らず同じ。
    ///
    /// 落ちる条件: 見出しを先頭メンバーの表記で決める——並び（`base`）が逆になると "bob" に揺れる。
    #[test]
    fn value_group_label_does_not_depend_on_member_order() {
        let items = files(2);
        let metas = [Some(sv(artist("bob"))), Some(sv(artist("Bob")))];
        for base in [vec![0, 1], vec![1, 0]] {
            let g = group_items(
                &items,
                |i| metas[i].as_ref(),
                &base,
                SortRole::Metadata(MetadataField::Artist),
                false,
                &HashSet::new(),
                now(),
            );
            assert_eq!(labels(&g), vec!["Bob"], "base={base:?}");
        }
    }
}
