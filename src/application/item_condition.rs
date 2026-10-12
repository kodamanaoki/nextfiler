//! 名前＋メタデータ条件の照合（#1356）。即時フィルター（#642）とタグ自動付与ルール（#1455）が
//! 共用する。
//!
//! # 名前は [`NameMatcher`] に委ねる
//!
//! 名前条件は検索トークン文法の `term` に載るが、照合は即時フィルター（#642 / #859）・
//! パターン一括マーク（#860）と同じ [`NameMatcher`] に委ねる。`m/…/` の形なら正規表現
//! （#1444）、`*` / `?` を含めばワイルドカードマスクの全体一致、含まなければ部分一致で、
//! `;` 区切りは OR——**読み方をここで再実装しない**。
//!
//! 独自に判定を書くと、同じ `[2024]報告` がフィルターでは部分一致、ルールでは文字集合と
//! 読まれる、という食い違いが生まれる（`NameMatcher` がモード切替の目印を `*` / `?` に
//! 限っているのはまさにその理由で、角括弧を目印に足すとそういう名前のファイルを部分一致で
//! 探せなくなる）。
//!
//! 検索の `term` も #2217 から同じ [`NameMatcher`] で読む（[`SearchQuery::matcher`] が
//! 委ねる）ので、名前の読み方はアプリ全体で 1 つになった。それでもここが名前を `rest` から
//! 分けて持つのは、呼び出し側（一覧の再描画・ルール評価）が小文字化済みの `name_lower` を
//! 1 回だけ畳んで渡すためで、`term` を空にした `SearchQuery` から組んだ `rest` の照合器は
//! 名前を見ない（項目ごとの `to_lowercase` を繰り返さない）。
//!
//! # 落とすトークン
//!
//! 評価に I/O や走査が要るトークンは [`ItemCondition::parse`] が落とす（呼び出し側がその場で
//! 使う——保存前提の呼び出し元は結果の `dropped` を利用者へ伝える）:
//!
//! | 落とすもの | 理由 |
//! | --- | --- |
//! | `content:` | 中身を読む必要がある |
//! | `empty:` | 配下の再帰走査が要る |
//! | `tag:` | 付与表を参照する（ルールの評価がルールの評価を呼ぶ循環になりうる） |
//! | `in:` | 走査の起点は検索にしか意味が無い（#1400。転送の展開は名前しか見ない） |
//! | `exclude:` | 配下を除く判定は検索の走査が担う（#1400。転送の展開は名前しか見ない） |
//! | `width:` `height:` `pages:` `taken:` `title:` `artist:` `album:` | 値の読み取りに 1 件ごとの I/O が要る（#2572）。[`ItemCondition::parse_for_listing`] で残す呼び出し側は、一覧の即時フィルター・パターン一括マーク・タグ自動付与ルール・ユーザーコマンドの `when`（#2578）なら全件走査（`MetadataScanJob`）の走査済みの値で、条件付きのコピー / 移動 / 削除と保持スコープの操作（#2577）ならジョブが 1 件ずつ読んで評価する |

use crate::domain::file_system::FileItem;
use crate::domain::item_metadata::MetadataSortValues;
use crate::domain::name_matcher::NameMatcher;
use crate::domain::virtual_path::{
    MetadataConditions, MetadataMatcher, SearchMatcher, SearchQuery,
};

/// 名前条件とメタデータ条件を分けて持つ。
pub struct ItemCondition {
    /// 名前条件。`None` なら名前で絞らない。
    name: Option<NameMatcher>,
    /// 名前条件を抜いた残り（`type:` / `after:` / `before:` / `size:` / `attr:` …）。
    /// 条件が残っていなければ `None` で、その場合は照合器を組まない。
    rest: Option<SearchQuery>,
    /// メタデータ条件（`width:` / `title:` …、#2572）。値の読み取りに I/O が要るので、
    /// 評価は値を渡せる [`ItemConditionMatcher::matches_with_metadata`] だけが行う。
    /// [`ItemCondition::parse`] は常に `None` にする。
    metadata: Option<MetadataConditions>,
}

/// [`ItemCondition::parse`] の結果。落としたトークンを添えて返す。
pub struct ParsedCondition {
    /// 名前部とメタデータ部に分けた照合条件。
    pub condition: ItemCondition,
    /// 落とした後の `SearchQuery`。保存する側（タグ自動付与ルール）が条件文字列へ戻すために持つ。
    pub query: SearchQuery,
    /// 落としたトークンのキー（`content` / `empty` / `tag` / `in` / `exclude` と、メタデータ条件の
    /// キー）。落とさなかったときは空。
    pub dropped: Vec<&'static str>,
}

impl ItemCondition {
    /// 検索トークン文法（`*.jpg size:>1MB type:file after:… before:… attr:hidden`）でテキストを
    /// 解釈し、評価に I/O や走査が要るトークン（`content:` / `empty:` / `tag:`）を落として報告
    /// する。メタデータ条件（`width:` …、#2572）も値の読み取りに I/O が要るので落とす。
    pub fn parse(text: &str) -> ParsedCondition {
        Self::parse_inner(text, false)
    }

    /// [`parse`](Self::parse) と同じだが、メタデータ条件（#2572）を落とさず残す。一覧の即時
    /// フィルターが、全件走査（`MetadataScanJob`）で載った値を評価するために使う。
    pub fn parse_for_listing(text: &str) -> ParsedCondition {
        Self::parse_inner(text, true)
    }

    fn parse_inner(text: &str, keep_metadata: bool) -> ParsedCondition {
        let mut query = SearchQuery::parse_omnibar_text(text);
        let mut dropped = Vec::new();
        if !query.content.is_empty() {
            query.content = String::new();
            dropped.push("content");
        }
        if query.empty_folders {
            query.empty_folders = false;
            dropped.push("empty");
        }
        if !query.tags.is_empty() {
            query.tags = Vec::new();
            dropped.push("tag");
        }
        if !query.roots.is_empty() {
            query.roots = Vec::new();
            dropped.push("in");
        }
        if !query.exclude.is_empty() {
            query.exclude = String::new();
            dropped.push("exclude");
        }
        if !keep_metadata && !query.metadata.is_empty() {
            dropped.extend(query.metadata.present_keys());
            query.metadata = MetadataConditions::default();
        }
        let condition = Self::from_query(&query);
        ParsedCondition {
            condition,
            query,
            dropped,
        }
    }

    /// 落とし済みの `SearchQuery` から組む。`term` を [`NameMatcher`] へ、残りを `rest` へ分ける。
    pub fn from_query(query: &SearchQuery) -> Self {
        let mut rest = query.clone();
        rest.term = String::new();
        rest.metadata = MetadataConditions::default();
        Self {
            name: NameMatcher::parse(&query.term),
            rest: (!rest.is_empty()).then_some(rest),
            metadata: (!query.metadata.is_empty()).then(|| query.metadata.clone()),
        }
    }

    /// 名前条件もメタデータ条件も無いか。
    pub fn is_empty(&self) -> bool {
        self.name.is_none() && self.rest.is_none() && self.metadata.is_none()
    }

    /// メタデータ条件（#2572）を持つか。真なら照合には走査済みの値が要る。
    pub fn reads_metadata(&self) -> bool {
        self.metadata.is_some()
    }

    /// 名前条件。`None` なら名前で絞らない。
    pub fn name(&self) -> Option<&NameMatcher> {
        self.name.as_ref()
    }

    /// 名前と種類（[`SearchQuery::file_type`]）だけで判定できるか。
    ///
    /// サイズ・日付・属性は実体（実サイズ・実際の更新日時・Win32 属性）を要求するので、
    /// 実体が無い対象（ツリーのノード・タブが指す「場所」）を合成 `FileItem` で照合すると
    /// 常に不一致になり、掲載が黙って消える。呼び出し側はこれが偽なら照合自体をやめる。
    pub fn reads_only_name_and_kind(&self) -> bool {
        if self.metadata.is_some() {
            return false;
        }
        let Some(rest) = &self.rest else {
            return true;
        };
        let mut without_kind = rest.clone();
        without_kind.file_type = None;
        without_kind.is_empty()
    }

    /// 1 回の走査で使い回す照合器を組む。項目ごとに組むと、`SearchMatcher` が行う小文字化と
    /// 日付のタイムゾーン解決が項目数ぶん繰り返される。
    pub fn matcher(&self) -> ItemConditionMatcher<'_> {
        ItemConditionMatcher {
            name: self.name.as_ref(),
            rest: self.rest.as_ref().map(SearchQuery::matcher),
            metadata: self.metadata.as_ref().map(MetadataConditions::matcher),
        }
    }
}

/// [`ItemCondition::matcher`] で作る、1 回の走査で使い回す照合器。
pub struct ItemConditionMatcher<'a> {
    name: Option<&'a NameMatcher>,
    rest: Option<SearchMatcher<'a>>,
    metadata: Option<MetadataMatcher>,
}

impl ItemConditionMatcher<'_> {
    /// 項目が名前・メタデータの両条件を満たすか（AND）。`name_lower` は小文字化済みの表示名
    /// （呼び出し側が 1 回だけ畳んで渡す）。
    ///
    /// メタデータ条件（#2572）があるときは**常に偽**。値を渡されない経路は満たすと確認できない
    /// ので除外する。値を持っている呼び出し側は
    /// [`matches_with_metadata`](Self::matches_with_metadata) を使う。
    pub fn matches(&self, item: &FileItem, name_lower: &str) -> bool {
        if self.metadata.is_some() {
            return false;
        }
        self.matches_name_and_rest(item, name_lower)
    }

    /// [`matches`](Self::matches) に加えてメタデータ条件（#2572）を `metadata` で評価する。
    /// 条件があるのに `metadata` が `None`（未走査・値なし）なら不一致。条件が無ければ
    /// `metadata` は見ない。
    pub fn matches_with_metadata(
        &self,
        item: &FileItem,
        name_lower: &str,
        metadata: Option<&MetadataSortValues>,
    ) -> bool {
        if let Some(matcher) = &self.metadata
            && !metadata.is_some_and(|values| matcher.matches(values))
        {
            return false;
        }
        self.matches_name_and_rest(item, name_lower)
    }

    /// メタデータ条件（#2572）を**見ずに**、名前とそれ以外の条件だけで判定する。呼び出し側が
    /// 安い条件を先に当て、通った項目にだけ値を引く（`matches_with_metadata` に渡す値を
    /// 読みに行く）ための口。メタデータ条件の有無にかかわらず結果は同じ。
    pub fn matches_ignoring_metadata(&self, item: &FileItem, name_lower: &str) -> bool {
        self.matches_name_and_rest(item, name_lower)
    }

    fn matches_name_and_rest(&self, item: &FileItem, name_lower: &str) -> bool {
        if let Some(name) = self.name
            && !name.matches(&item.name, name_lower)
        {
            return false;
        }
        if let Some(rest) = &self.rest
            && !rest.matches(item)
        {
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use std::path::PathBuf;

    fn item(name: &str, file_type: FileType, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\work\{name}")),
            file_type,
            size,
            None,
            0,
        )
    }

    fn matches(condition: &ItemCondition, item: &FileItem) -> bool {
        let lower = item.name.to_lowercase();
        condition.matcher().matches(item, &lower)
    }

    #[test]
    fn parse_drops_io_tokens_and_reports_them() {
        let parsed = ItemCondition::parse("*.bak content:x empty:folders tag:a type:txt");
        assert_eq!(parsed.dropped, vec!["content", "empty", "tag"]);
        assert!(parsed.query.file_type.is_some());
        assert!(!parsed.condition.is_empty());
    }

    fn values(width: u32) -> MetadataSortValues {
        MetadataSortValues::from(std::sync::Arc::new(
            crate::domain::item_metadata::ItemMetadata {
                width: Some(width),
                ..Default::default()
            },
        ))
    }

    #[test]
    fn parse_drops_metadata_tokens_and_reports_them() {
        let parsed = ItemCondition::parse("*.jpg width:>1 artist:x");
        assert_eq!(parsed.dropped, vec!["width", "artist"]);
        assert!(!parsed.condition.reads_metadata());
        assert!(!parsed.condition.is_empty());
        assert!(parsed.condition.name().is_some());
        assert!(parsed.query.metadata.is_empty());
    }

    #[test]
    fn parse_for_listing_keeps_metadata() {
        let parsed = ItemCondition::parse_for_listing("*.jpg width:>1 artist:x");
        assert!(parsed.dropped.is_empty());
        assert!(parsed.condition.reads_metadata());
        assert!(!parsed.condition.reads_only_name_and_kind());
        assert!(
            !ItemCondition::parse_for_listing("width:>1")
                .condition
                .is_empty()
        );
    }

    #[test]
    fn plain_matches_rejects_when_metadata_condition_present() {
        let parsed = ItemCondition::parse_for_listing("width:>1");
        let it = item("a.jpg", FileType::File, 0);
        let m = parsed.condition.matcher();
        assert!(!m.matches(&it, "a.jpg"));
        assert!(m.matches_with_metadata(&it, "a.jpg", Some(&values(2))));
        assert!(!m.matches_with_metadata(&it, "a.jpg", Some(&values(1))));
        assert!(!m.matches_with_metadata(&it, "a.jpg", None));
        // 条件が無ければ値は見ない。
        let plain = ItemCondition::parse_for_listing("a.jpg");
        assert!(
            plain
                .condition
                .matcher()
                .matches_with_metadata(&it, "a.jpg", None)
        );
    }

    #[test]
    fn name_part_keeps_wildcard_semantics() {
        let parsed = ItemCondition::parse("*.bak");
        assert!(matches(
            &parsed.condition,
            &item("x.bak", FileType::File, 0)
        ));
        assert!(!matches(
            &parsed.condition,
            &item("x.bak.txt", FileType::File, 0)
        ));

        let parsed = ItemCondition::parse("bak");
        assert!(matches(
            &parsed.condition,
            &item("x.bak", FileType::File, 0)
        ));
        assert!(matches(
            &parsed.condition,
            &item("x.bak.txt", FileType::File, 0)
        ));
    }

    #[test]
    fn metadata_conditions_apply_without_a_name() {
        let parsed = ItemCondition::parse("type:folder");
        assert!(matches(
            &parsed.condition,
            &item("work", FileType::Directory, 0)
        ));
        assert!(!matches(
            &parsed.condition,
            &item("a.txt", FileType::File, 0)
        ));
    }

    #[test]
    fn size_and_attr_reach_the_matcher() {
        let parsed = ItemCondition::parse("size:>1KB attr:hidden");
        let mut big_hidden = item("a.txt", FileType::File, 5000);
        big_hidden.attributes = 0x2; // FILE_ATTRIBUTE_HIDDEN
        assert!(matches(&parsed.condition, &big_hidden));

        let mut small_hidden = item("b.txt", FileType::File, 100);
        small_hidden.attributes = 0x2;
        assert!(!matches(&parsed.condition, &small_hidden));
    }

    #[test]
    fn in_and_exclude_are_dropped() {
        let parsed = ItemCondition::parse("*.bak in:src;other exclude:node_modules/ type:txt");
        assert_eq!(parsed.dropped, vec!["in", "exclude"]);
        assert!(parsed.query.roots.is_empty());
        assert!(parsed.query.exclude.is_empty());
        assert!(parsed.query.file_type.is_some());
        assert!(!parsed.condition.is_empty());
    }

    #[test]
    fn empty_text_is_empty() {
        assert!(ItemCondition::parse("").condition.is_empty());
        assert!(ItemCondition::parse("content:x").condition.is_empty());
    }

    #[test]
    fn a_regex_name_condition_sees_the_original_case() {
        // `matches` が `name_lower` だけを渡していたら、`(?-i)` と `[A-Z]` の区別が死んで
        // このテストが落ちる（#1444）。
        let parsed = ItemCondition::parse("m/(?-i)^R/");
        assert!(matches(
            &parsed.condition,
            &item("Report.txt", FileType::File, 0)
        ));
        assert!(!matches(
            &parsed.condition,
            &item("report.txt", FileType::File, 0)
        ));
    }

    #[test]
    fn reads_only_name_and_kind_distinguishes_metadata() {
        assert!(
            ItemCondition::parse("*.png type:image")
                .condition
                .reads_only_name_and_kind(),
            "名前 + 種類だけの条件は真であるべき"
        );
        assert!(
            ItemCondition::parse("")
                .condition
                .reads_only_name_and_kind(),
            "空条件は真であるべき"
        );
        assert!(
            !ItemCondition::parse("size:>1")
                .condition
                .reads_only_name_and_kind(),
            "size を含むと偽であるべき"
        );
        assert!(
            !ItemCondition::parse("attr:hidden")
                .condition
                .reads_only_name_and_kind(),
            "attr を含むと偽であるべき"
        );
        assert!(
            !ItemCondition::parse("after:2026-01-01")
                .condition
                .reads_only_name_and_kind(),
            "日付を含むと偽であるべき"
        );
    }
}
