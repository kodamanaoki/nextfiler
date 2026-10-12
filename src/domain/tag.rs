//! ファイルタグ（#641 / #1317）のドメインモデル。
//!
//! フォルダー階層は 1 アイテム＝1 か所に縛るが、タグは 1 アイテムへ複数の文脈を与えられる。
//! macOS Finder / Files (files.community) のタグに相当する「場所に依らない整理軸」で、
//! 付与したアイテムはフォルダーを跨いで 1 つの一覧へ集約できる（集約ビュー自体は #1318）。
//!
//! # アイテム側のキー
//!
//! タグの付与先は **`VirtualPath::to_canonical_url()` の文字列**で持つ。ピン留め
//! （[`PinnedFolderManager`](crate::application::pinned_folder_manager)）・状態オーバーレイの
//! `dir_key`（#479）と**同じ関数**を通した文字列で、ローカルもクラウドも同列に扱える。
//! 生のパス文字列とは別物なので、入れる側と引く側は必ず同じ導出を通すこと（#479 でここを
//! 取り違えてテストが落ちている）。
//!
//! # 名前ではなく ID で参照する理由
//!
//! 付与表が持つのは [`TagId`] であって名前ではない。名前で持つと、タグを改名した瞬間に
//! すべての付与が迷子になる（あるいは改名のたびに付与表を書き換えて回ることになる）。
//! 名前は表示のためだけの属性で、同名のタグが 2 つあってもモデルとしては壊れない。

use crate::domain::file_system::FileItem;
use crate::domain::item_metadata::MetadataSortValues;
use std::fmt;

/// タグの安定 ID。改名しても変わらないので、付与表はこれで参照する。
///
/// 実体は `tags.toml` にそのまま書ける短い文字列（`t1` / `t2` …）。人が設定ファイルを
/// 読んだときに追える形にしてある。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TagId(String);

impl TagId {
    /// 保存済み文字列から復元する。
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TagId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// タグの色。**固定パレット**で、任意の色は選べない。
///
/// 自由な hex を選ばせない理由は 2 つある。ライト/ダークで別の実効色を当てられること
/// （淡い黄色は白地で消え、濃い青は暗地で沈む）と、下地に対するコントラスト比を
/// テストで検証できること（#865 / #479 の `DEFAULT_COLORS` と同じ検証を当てる）。
/// 実際の RGB 値は表示層が持つ——ドメインは「どの色か」までしか決めない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TagColor {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Gray,
}

impl TagColor {
    /// 全色（パレットの並び順＝色選択 UI の並び順）。
    pub const ALL: &'static [TagColor] = &[
        TagColor::Red,
        TagColor::Orange,
        TagColor::Yellow,
        TagColor::Green,
        TagColor::Blue,
        TagColor::Purple,
        TagColor::Gray,
    ];

    /// `tags.toml` に書く安定文字列。
    pub fn as_str(self) -> &'static str {
        match self {
            TagColor::Red => "red",
            TagColor::Orange => "orange",
            TagColor::Yellow => "yellow",
            TagColor::Green => "green",
            TagColor::Blue => "blue",
            TagColor::Purple => "purple",
            TagColor::Gray => "gray",
        }
    }

    /// 保存文字列から復元する。未知の文字列は `None`。
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.as_str() == s)
    }

    /// 色名の i18n メッセージ ID。
    ///
    /// **色そのものを唯一の手掛かりにしない**ための口（#479 の `RowOverlay.label_key` と同じ
    /// 理由）。色を区別しづらい利用者には、色選択 UI もバッジの説明も名前で伝わる必要がある。
    pub fn label_key(self) -> &'static str {
        match self {
            TagColor::Red => "tag-color-red",
            TagColor::Orange => "tag-color-orange",
            TagColor::Yellow => "tag-color-yellow",
            TagColor::Green => "tag-color-green",
            TagColor::Blue => "tag-color-blue",
            TagColor::Purple => "tag-color-purple",
            TagColor::Gray => "tag-color-gray",
        }
    }
}

/// タグ 1 件の定義。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    /// 安定 ID。付与表はこれで参照する。
    pub id: TagId,
    /// 表示名。改名しても [`id`](Self::id) は変わらない。
    pub name: String,
    /// パレット上の色。
    pub color: TagColor,
    /// 一時タグか（#1769）。真なら使い捨ての作業セットで、`tags.toml` へは**保存されず**、
    /// プロセス終了で自然に消える。永続化される定義・付与・自動付与ルールから除く扱いは
    /// [`TagManager::snapshot`](crate::application::tag_manager::TagManager::snapshot) 側で行う。
    pub temporary: bool,
}

/// タグ定義と「アイテム → タグ」の付与を保持・問い合わせする口。
///
/// 実装は [`TagManager`](crate::application::tag_manager::TagManager)。永続化そのものは
/// infrastructure 側（`tags.toml`）が担い、この trait は**メモリ上の現在値**だけを扱う。
///
/// `&self` で変更できる（内部可変性）のは、UI スレッドが `Arc` 越しに 1 つの実体を共有し、
/// 付与と表示の両方から触るため。
pub trait TagStore: Send + Sync {
    /// 定義済みタグを表示順（作成順）で返す。
    fn tags(&self) -> Vec<Tag>;

    /// 指定アイテム（正規 URL）に**手で付けた**タグを、定義の表示順で返す。
    ///
    /// 定義から消えた ID は返さない（付与表に残骸があっても表示には出さない）。
    ///
    /// 自動付与ルール（#1455）は含まない。付け外し（[`assign`](Self::assign) /
    /// [`unassign`](Self::unassign)）が動かせるのはこちらだけなので、**メニューの
    /// チェック状態と「押したら変わるもの」を一致させる**にはこの口が要る。表示と検索が
    /// 見るのはルール込みの [`tags_for_item`](Self::tags_for_item) のほう。
    fn tags_for(&self, key: &str) -> Vec<Tag>;

    /// 指定アイテムに付いているタグを、**手動付与と自動付与ルールを合わせて**定義の表示順で
    /// 返す（#1455）。一覧のバッジ・「タグ」列・インフォチップ・検索の `tag:` が見るのは
    /// こちら。
    ///
    /// 引数が 3 つあるのは、ルールが**同一性**と**所在**の両方を見るため:
    ///
    /// - `key` は付与表の同一性キー（`item_identity_key`）。手動付与を引くのはこちら。
    /// - `scope` はルールの「場所」の限定を判定する**祖先の証人**（`scope_witness`）。同一性
    ///   キーで代用できないのは、Google Drive / Box のそれが項目自身の不透明 ID
    ///   （`gdrive://abc123`）＝祖先を持たないためで、そちらで祖先を辿ると場所を限定した
    ///   ルールが全件外れる。判定材料が無い場所では `None`——場所つきのルールだけが effect を
    ///   失い、場所を持たないルールは通常どおり効く。
    /// - `item` は種別・更新日時の条件に要る。
    /// - `metadata` はメタデータ条件（`width:` `artist:` …、#2578）を持つルールのための値の
    ///   提供口。呼ぶのは実装が安い条件を通した後だけで、1 回の呼び出しで高々 1 度。`None` を
    ///   返す（未走査・値なし）とメタデータ条件のルールは一致しない。
    ///
    /// **既定実装は [`tags_for`](Self::tags_for) へ委譲する**ので、ルールを持たない実装
    /// （テストのスタブ）は何も書かなくてよい。
    fn tags_for_item(
        &self,
        key: &str,
        _scope: Option<&str>,
        _item: &FileItem,
        _metadata: &dyn Fn() -> Option<MetadataSortValues>,
    ) -> Vec<Tag> {
        self.tags_for(key)
    }

    /// 付与する。既に付いていれば何もせず `false`。
    fn assign(&self, key: &str, tag: &TagId) -> bool;

    /// 解除する。付いていなければ `false`。
    fn unassign(&self, key: &str, tag: &TagId) -> bool;
}

/// 付与表を**その都度**引く口（#1319）。
///
/// 検索の `tag:` 絞り込みが使う。バックエンドのレジストリはアプリ起動時に 1 度だけ組むのに
/// 対し、付与表はその後で差し込まれる——値で受け取るとレジストリを組んだ時点の `None` が
/// 焼き付き、`tag:` が永久に効かなくなる。「まだ無いかもしれないもの」を渡すための形。
pub trait TagStoreSource: Send + Sync {
    /// 現在の付与表。タグ機能が配線されていなければ `None`。
    fn tag_store(&self) -> Option<std::sync::Arc<dyn TagStore>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_strings_round_trip() {
        for color in TagColor::ALL {
            assert_eq!(TagColor::parse(color.as_str()), Some(*color));
        }
        assert_eq!(TagColor::parse("chartreuse"), None);
    }

    /// 保存文字列とラベルキーは色ごとに一意。取り違えると、設定ファイル上で 2 色が同じ色に
    /// 化けたり、色選択 UI に同じ名前が 2 つ並んだりする。
    #[test]
    fn every_color_has_a_distinct_string_and_label() {
        let strings: std::collections::HashSet<_> =
            TagColor::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(strings.len(), TagColor::ALL.len());
        let labels: std::collections::HashSet<_> =
            TagColor::ALL.iter().map(|c| c.label_key()).collect();
        assert_eq!(labels.len(), TagColor::ALL.len());
    }
}
