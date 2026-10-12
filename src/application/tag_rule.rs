//! タグの自動付与ルール（#1455）。
//!
//! 名前パターンや条件（`type:` / `after:` …）に一致した項目へ、手で付けたのと同じタグを
//! **その場で**足す。Directory Opus の Label Assignments に相当する（調査 #1338）。
//!
//! # 付与表には書かない
//!
//! ルールが配るタグは**評価のたびに導く派生値**で、`tags.toml` の `[assignments]` には
//! 一切書かない。材料化（一致した時点で付与表へ書き込む形）を採らないのは 3 つの理由による:
//!
//! - **発火点が列挙しか無い。** NAS やクラウドのフォルダーを一度眺めただけで数千行の付与が
//!   書き込まれ、`tags.toml` が際限なく育つ。
//! - **ルールを直した瞬間に古くなる。** 書き込んだ付与は条件の変更に追随しないので、
//!   「前の条件で付いた分」を消して回る清算パスが別途要る。派生なら常に今の条件に一致する。
//!   `enabled = false` で止めた瞬間にきれいに消えるのも同じ性質。
//! - **移動の追従（#1319）と掃除が巻き込む。** [`TagFollowPlan`] はコピー先へも付与を複製し、
//!   「見つからない付与の掃除」は付与表を走査する。ルール由来を混ぜると、条件から外れた
//!   コピー先にタグが焼き付いたり、掃除の件数にルール由来が混ざったりする。
//!
//! [`TagFollowPlan`]: crate::application::tag_follow::TagFollowPlan
//!
//! **その代わり、横断集約ビュー（`tag://{id}`, #1318）にはルール由来の項目が出ない。**
//! 集約の供給元は付与表（[`TagManager::items_with`]）で、ルールには「どこを走査すれば
//! 一致する項目が見つかるか」という起点が無いためである（全ドライブ・全クラウドを舐めるしか
//! 手が無い）。検索の `tag:`（#1319）は歩いている項目ごとに評価するので、そちらは効く。
//!
//! [`TagManager::items_with`]: crate::application::tag_manager::TagManager::items_with
//!
//! # 条件は [`SearchQuery`] をそのまま持つ
//!
//! 検索のトークン文法（#650 / #800 / #941 / #1319 / #1356）を流用する。独自の文法を建てない
//! ので、利用者が検索で覚えた `type:image` や `after:2026-01-01` がそのまま書ける。名前部と
//! メタデータ部の分割・照合は [`ItemCondition`] が持ち（即時フィルター #642 と共用）、ここは
//! 保存前提の後始末（I/O トークンを落として報告する・場所の限定・重複タグの畳み込み）だけを
//! 追加で持つ。
//!
//! ただし**評価に I/O や走査が要るトークンは読み込み時に落とす**（[`parse_condition`]）。
//! 行の装飾は可視行ごと・再描画ごとに走るので、そこで中身を読んだり配下を数えたりはできない:
//!
//! | 落とすもの | 理由 |
//! | --- | --- |
//! | `content:` | 行を描くたびにファイルの中身を読むことになる |
//! | `empty:` | 配下の再帰走査が要る（1 行の描画で済む量ではない） |
//! | `tag:` | ルールがタグを参照すると、ルールの評価がルールの評価を呼んで循環する |
//! | `in:` `exclude:` | 走査の起点・除外は検索にしか意味が無い |
//!
//! **メタデータ条件（`width:` `taken:` `artist:` …、#2578）は落とさない。** 値の読み取りには
//! 1 件ごとの I/O が要るが、描画の側では読まない: 一覧モデルが全件走査（`MetadataScanJob`）で
//! 載せた**走査済みの値**を呼び出し側が渡し（[`tags_for`](TagRuleSet::tags_for) の `metadata`）、
//! 未走査は不一致として扱う。走査はルールが持つ場所（`under`）に入るファイルだけを対象にする
//! （[`metadata_rules_apply_to`](TagRuleSet::metadata_rules_apply_to)）。検索の `tag:` は
//! バッジと食い違わないよう、歩いた項目をその場で読んで同じ口へ渡す。
//!
//! # 名前パターン
//!
//! 名前条件は [`SearchQuery::term`] に載るが、読み方をここで再実装しない。[`ItemCondition`] が
//! `NameMatcher` への切り分けを持つので、ルールと即時フィルターで同じ `[2024]報告` の解釈が
//! 食い違うことはない。

use crate::application::item_condition::ItemCondition;
use crate::application::navigator::is_key_at_or_under;
use crate::domain::file_system::FileItem;
use crate::domain::item_metadata::MetadataSortValues;
use crate::domain::tag::TagId;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};

/// ルール 1 件。
///
/// 参照するのは [`TagId`] であって名前ではない（付与表と同じ理由——改名で迷子にならない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagRule {
    /// 配るタグ。定義に無い ID のルールは評価時に無視される。
    pub tag: TagId,
    /// 一致条件。[`parse_condition`] を通ったもの（I/O トークンは含まない）。
    pub query: SearchQuery,
    /// 場所の限定。この正規 URL の**配下**（自身を含む）だけを対象にする。`None` なら場所で
    /// 絞らない。DOpus の「特定フォルダー限定ルール」に相当する。
    pub under: Option<String>,
    /// 有効か。偽なら評価しない（条件を消さずに一時的に止められる）。
    pub enabled: bool,
}

impl TagRule {
    /// 条件文字列と場所から組む。どちらも解釈・正規化を通す。
    pub fn new(tag: TagId, condition: &str, under: &str, enabled: bool) -> Self {
        Self {
            tag,
            query: parse_condition(condition).query,
            under: normalize_under(under),
            enabled,
        }
    }

    /// 条件の表記（[`parse_condition`] で元へ戻る）。ダイアログの編集欄と `tags.toml` が使う。
    pub fn condition_text(&self) -> String {
        self.query.to_omnibar_text()
    }

    /// 条件も場所も無いか。真なら**すべての項目に一致してしまう**ので評価しない。
    ///
    /// 検索が「条件が 1 つも無ければ走査を打ち切る」（[`SearchQuery::is_empty`]）のと同じ
    /// 判断。場所だけのルール（`under` のみ）は「このフォルダー配下は全部このタグ」という
    /// 意味のある指定なので、こちらは残す。
    pub fn is_unbounded(&self) -> bool {
        self.query.is_empty() && self.under.is_none()
    }
}

/// 場所の指定を正規 URL へ揃える。空欄は `None`。
///
/// [`VirtualPath::to_canonical_url`] を通すのは、比較相手が項目の**所在**（`item_canonical_url`）
/// だから。ここは**利用者が手で打つ唯一のロケーション**なので、素の変換だけでは足りず
/// 2 段の始末が要る。どちらも欠くと、一覧にも `tags.toml` にも正しく見えるのに
/// **1 件も一致しないルール**ができ、原因が画面から一切読めない。
///
/// 1. [`normalize`](VirtualPath::normalize) を通す。末尾の区切り（`C:\work\` →
///    `file:///C:/work/`）とスラッシュ区切り（`C:/work` → `file:///C%3A%2Fwork`）は、
///    素の変換では別物の文字列になる。どちらもエクスプローラーからの貼り付けで普通に起きる。
/// 2. **末尾の `/` を 1 つ落とす。** ドライブルート（`C:\`）の正規 URL は `file:///C:/` で、
///    配下の判定（[`is_key_at_or_under`]）は「接頭辞一致かつ直後が `/`」なので、末尾に `/` が
///    残っていると子（`file:///C:/a.txt`）が**必ず外れる**——ドライブ全体を対象にするルールが
///    絶対に発火しない。落とせば `file:///C:` になり、区切りを足す判定にそのまま乗る。
///
/// **大文字小文字は畳まない。** `is_key_at_or_under` はバイト比較で、項目の所在も一覧が
/// 辿った経路の綴りをそのまま持つ（アプリのどこにもドライブレターを揃える処理は無い）。
/// ここだけ揃えると、小文字で辿っている一覧に対して**新たに**一致しなくなる。
fn normalize_under(under: &str) -> Option<String> {
    let trimmed = under.trim();
    if trimmed.is_empty() {
        return None;
    }
    let url = VirtualPath::from_string(trimmed)
        .normalize()
        .to_canonical_url();
    Some(url.strip_suffix('/').unwrap_or(&url).to_string())
}

/// [`parse_condition`] の結果（[`ItemCondition::parse`] のそれと同じ型。`query` / `dropped` を読む）。
pub use crate::application::item_condition::ParsedCondition;

/// 条件文字列を解釈し、**評価に I/O や走査が要るトークンを落とす**。
///
/// 黙って落とさずキーを返すのは、編集した利用者に「書いたのに効かない条件」を伝えるため。
/// 保存されるのは落とした後の形なので、`tags.toml` には評価できる条件しか残らない。
/// メタデータ条件（#2578）は走査済みの値で評価できるので落とさない。
///
/// 分割・落とし方の実体は [`ItemCondition::parse_for_listing`] が持つ。ここはルールの入口
/// としての名前を残す薄い委譲。
pub fn parse_condition(text: &str) -> ParsedCondition {
    ItemCondition::parse_for_listing(text)
}

/// 前処理済みのルール 1 件。
struct CompiledRule {
    tag: TagId,
    /// 名前条件とメタデータ条件の分割・照合。読み方は即時フィルターと共通（[`ItemCondition`]）。
    condition: ItemCondition,
    under: Option<String>,
}

/// ルールを 1 度だけ前処理して持つ。正規表現のコンパイルを項目ごとに繰り返さないための形。
///
/// 行の装飾は可視行ごと・再描画ごとに走るので、ここを都度組むと打鍵のたびに正規表現を
/// コンパイルすることになる。組み直すのは
/// [`TagManager`](crate::application::tag_manager::TagManager) がルールを差し替えたときだけ。
#[derive(Default)]
pub struct TagRuleSet {
    rules: Vec<CompiledRule>,
}

impl TagRuleSet {
    /// 有効で意味のあるルールだけを前処理して持つ。
    ///
    /// 無効なルールと[条件の無いルール](TagRule::is_unbounded)はここで落とすので、
    /// [`is_empty`](Self::is_empty) は「評価すべきものが 1 つも無い」を意味する。
    pub fn compile(rules: &[TagRule]) -> Self {
        Self {
            rules: rules
                .iter()
                .filter(|r| r.enabled && !r.is_unbounded())
                .map(|r| CompiledRule {
                    tag: r.tag.clone(),
                    condition: ItemCondition::from_query(&r.query),
                    under: r.under.clone(),
                })
                .collect(),
        }
    }

    /// 評価すべきルールが 1 つも無いか。真なら呼び出し側は同一性キーを組む前に抜けられる。
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// この項目へルールが配るタグ ID を、**ルールの定義順**で返す（重複は畳む）。
    ///
    /// `scope` は場所の限定を判定する**祖先の証人**（`scope_witness` が組む）。項目の `path`
    /// は FS 境界パスなのでクラウドでは使えず、付与表の**同一性キーでも駄目**——Google Drive /
    /// Box のそれは項目自身の不透明 ID（`gdrive://abc123`）で祖先を持たないため、祖先判定が
    /// 全件外れる。判定材料が無い場所では `None` で、そのとき**場所つきのルールは一致しない**
    /// （確かめられないものは除外する、という更新日時と同じ倒し方）。場所を持たないルールは
    /// `None` でも通常どおり効く。
    ///
    /// **安い判定から順に当てる**（場所 → 名前・その他の条件）。場所で落ちる行は
    /// [`ItemCondition::matcher`] を組まずに済む（照合器はクエリを借りるのでここへ持てず、
    /// 項目ごとに組む）。名前とその他の条件は 1 つの照合器の中で名前 → 残りの順に当たる。
    ///
    /// `metadata` はメタデータ条件（#2578）を持つルールのための**値の提供口**。呼ばれるのは
    /// 場所・名前・その他の条件を通った後だけで、1 回の呼び出しで高々 1 度（結果を使い回す）。
    /// `None` を返す（未走査・値なし）と、メタデータ条件を持つルールは一致しない。
    pub fn tags_for(
        &self,
        scope: Option<&str>,
        item: &FileItem,
        metadata: &dyn Fn() -> Option<MetadataSortValues>,
    ) -> Vec<TagId> {
        let mut out: Vec<TagId> = Vec::new();
        // 名前の小文字化は 1 回だけ（[`NameMatcher::matches`] は小文字化済みを前提に取る）。
        // ルールごとに畳むと、ルールの本数ぶん割り当てが走る。名前条件を持つルールが 1 つも
        // 無ければ、そもそも畳む必要が無い。
        let mut name_lower: Option<String> = None;
        // メタデータの値は最初に必要になったときに 1 度だけ引く（外側の `Option` が「引いたか」）。
        let mut fetched: Option<Option<MetadataSortValues>> = None;
        for rule in &self.rules {
            if out.contains(&rule.tag) {
                continue; // 同じタグを配る 2 本目は評価するまでもない。
            }
            if let Some(under) = &rule.under
                && !scope.is_some_and(|s| is_key_at_or_under(s, under))
            {
                continue;
            }
            let lower = if rule.condition.name().is_some() {
                name_lower
                    .get_or_insert_with(|| item.name.to_lowercase())
                    .as_str()
            } else {
                "" // 名前条件が無いルールは名前を見ないので、畳まずに済ませる。
            };
            let matcher = rule.condition.matcher();
            if !matcher.matches_ignoring_metadata(item, lower) {
                continue;
            }
            if rule.condition.reads_metadata() {
                let values = fetched.get_or_insert_with(metadata);
                if !matcher.matches_with_metadata(item, lower, values.as_ref()) {
                    continue;
                }
            }
            out.push(rule.tag.clone());
        }
        out
    }

    /// メタデータ条件（#2578）を読むルールが 1 本でもあるか。真なら一覧は全件走査を要する。
    pub fn reads_metadata(&self) -> bool {
        self.rules.iter().any(|r| r.condition.reads_metadata())
    }

    /// メタデータ条件を読むルールのうち、`item`（`scope` は [`tags_for`](Self::tags_for) と同じ
    /// 祖先の証人）へ効きうるものがあるか。場所（`tags_for` と同じ [`is_key_at_or_under`]。証人が
    /// 無ければ場所つきは効かない）と、メタデータ以外の安い条件（名前・種類・日付など。
    /// [`ItemConditionMatcher::matches_ignoring_metadata`]）を通るルールだけを数える。
    ///
    /// 走査を「値を読めばタグが変わりうるファイルだけ」に絞るための問い。`tags_for` が値を引くのと
    /// 同じ条件で絞るので、`*.jpg width:>1000` のルールで `.txt` を読むことはない。
    ///
    /// [`ItemConditionMatcher::matches_ignoring_metadata`]: crate::application::item_condition::ItemConditionMatcher::matches_ignoring_metadata
    pub fn metadata_rules_apply_to(&self, scope: Option<&str>, item: &FileItem) -> bool {
        let mut name_lower: Option<String> = None;
        self.rules.iter().any(|r| {
            if !r.condition.reads_metadata() {
                return false;
            }
            if let Some(under) = &r.under
                && !scope.is_some_and(|s| is_key_at_or_under(s, under))
            {
                return false;
            }
            let lower = if r.condition.name().is_some() {
                name_lower
                    .get_or_insert_with(|| item.name.to_lowercase())
                    .as_str()
            } else {
                ""
            };
            r.condition.matcher().matches_ignoring_metadata(item, lower)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::{FileItem, FileType};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    fn tag(id: &str) -> TagId {
        TagId::new(id)
    }

    fn item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\work\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn key(name: &str) -> String {
        VirtualPath::from_string(&format!(r"C:\work\{name}")).to_canonical_url()
    }

    fn rule(condition: &str, under: &str) -> TagRule {
        TagRule::new(tag("t1"), condition, under, true)
    }

    fn applied(rules: &[TagRule], name: &str) -> Vec<TagId> {
        TagRuleSet::compile(rules).tags_for(Some(&key(name)), &item(name), &|| None)
    }

    // ---- 名前パターン ----

    /// ワイルドカードは**全体一致**。部分一致のままだと `*.bak` が `a.bak.txt` にも当たる。
    #[test]
    fn a_wildcard_pattern_matches_the_whole_name() {
        let rules = [rule("*.bak", "")];
        assert_eq!(applied(&rules, "report.bak"), vec![tag("t1")]);
        assert!(applied(&rules, "report.bak.txt").is_empty());
    }

    /// ワイルドカードを含まない語は検索と同じ**部分一致**。`term` の意味を変えないための
    /// 切り分けそのものを固定する。
    #[test]
    fn a_plain_term_still_matches_a_substring() {
        let rules = [rule("report", "")];
        assert_eq!(applied(&rules, "monthly report v2.txt"), vec![tag("t1")]);
    }

    #[test]
    fn name_matching_ignores_case_in_both_modes() {
        assert_eq!(applied(&[rule("*.BAK", "")], "report.bak"), vec![tag("t1")]);
        assert_eq!(
            applied(&[rule("REPORT", "")], "report.txt"),
            vec![tag("t1")]
        );
    }

    /// 文字集合はマスクの**中で**だけ効く。`*` / `?` が無ければ角括弧だけでマスクへ倒さない。
    #[test]
    fn a_character_class_works_inside_a_mask() {
        let rules = [rule("img[0-9]?.png", "")];
        assert_eq!(applied(&rules, "img3a.png"), vec![tag("t1")]);
        assert!(applied(&rules, "imgxa.png").is_empty());
    }

    /// **角括弧だけではマスクにしない**（`NameMatcher` #859 と同じ判断）。ここを揃えないと、
    /// 同じ `[2024]報告` が即時フィルターでは部分一致で引けるのにルールでは文字集合と読まれ、
    /// `[2024]報告書.xlsx` に一生当たらない。
    #[test]
    fn brackets_alone_do_not_switch_to_mask_mode() {
        let rules = [rule("[2024]報告", "")];
        assert_eq!(applied(&rules, "[2024]報告書.xlsx"), vec![tag("t1")]);
        assert!(
            applied(&rules, "2報告").is_empty(),
            "文字集合として読んでいない"
        );
    }

    /// `;` 区切りの OR も即時フィルターと同じに効く（読み方を `NameMatcher` へ委ねた結果）。
    #[test]
    fn semicolon_separated_masks_are_ored() {
        let rules = [rule("*.jpg;*.png", "")];
        assert_eq!(applied(&rules, "a.jpg"), vec![tag("t1")]);
        assert_eq!(applied(&rules, "a.png"), vec![tag("t1")]);
        assert!(applied(&rules, "a.gif").is_empty());
    }

    // ---- 条件トークン ----

    /// `type:` は [`SearchQuery`] の解釈をそのまま使う。ここが通れば #1356 が足すトークンも
    /// 同じ経路で効く。
    #[test]
    fn the_type_token_is_evaluated_through_the_search_query() {
        let rules = [rule("type:png", "")];
        assert_eq!(applied(&rules, "a.png"), vec![tag("t1")]);
        assert!(applied(&rules, "a.txt").is_empty());
    }

    #[test]
    fn the_after_token_excludes_items_without_a_timestamp() {
        let rules = [rule("after:2020-01-01", "")];
        let mut fresh = item("a.txt");
        fresh.last_modified = Some(SystemTime::now());
        let set = TagRuleSet::compile(&rules);
        assert_eq!(
            set.tags_for(Some(&key("a.txt")), &fresh, &|| None),
            vec![tag("t1")]
        );
        // 更新日時が取れない項目は「条件を満たすと確認できない」ので落とす（検索と同じ倒し方）。
        assert!(
            set.tags_for(Some(&key("a.txt")), &item("a.txt"), &|| None)
                .is_empty()
        );
    }

    /// 名前と条件は AND。片方だけ通った項目に付けてはいけない。
    #[test]
    fn the_name_and_the_other_conditions_are_anded() {
        let rules = [rule("report type:txt", "")];
        assert_eq!(applied(&rules, "report.txt"), vec![tag("t1")]);
        assert!(applied(&rules, "report.png").is_empty());
        assert!(applied(&rules, "notes.txt").is_empty());
    }

    /// #1356 で足した `size:` / `attr:` もルール側は何もせず追随する（[`ItemCondition`] 経由）。
    #[test]
    fn rules_honour_size_and_attr() {
        let rules = [rule("size:>1KB attr:hidden", "")];
        let set = TagRuleSet::compile(&rules);

        let mut big_hidden = item("a.txt");
        big_hidden.size = 5000;
        big_hidden.attributes = 0x2; // FILE_ATTRIBUTE_HIDDEN
        assert_eq!(
            set.tags_for(Some(&key("a.txt")), &big_hidden, &|| None),
            vec![tag("t1")]
        );

        let mut small_hidden = item("a.txt");
        small_hidden.size = 100;
        small_hidden.attributes = 0x2;
        assert!(
            set.tags_for(Some(&key("a.txt")), &small_hidden, &|| None)
                .is_empty()
        );
    }

    // ---- 落とすトークン ----

    /// 評価に I/O や走査が要るトークンは保存前に落とす。残すと行の描画でファイルを読む
    /// ことになり、`tag:` は評価の循環になる。
    #[test]
    fn conditions_that_need_io_or_recursion_are_dropped() {
        let parsed = parse_condition("report content:secret empty:folders tag:作業中");
        assert!(parsed.query.content.is_empty());
        assert!(!parsed.query.empty_folders);
        assert!(parsed.query.tags.is_empty());
        assert_eq!(parsed.dropped, vec!["content", "empty", "tag"]);
        // 落ちるのは 3 つだけ。残りはそのまま効く。
        assert_eq!(parsed.query.term, "report");
    }

    #[test]
    fn a_clean_condition_drops_nothing() {
        let parsed = parse_condition("*.bak type:txt after:2026-01-01");
        assert!(parsed.dropped.is_empty());
    }

    /// 保存される形（[`TagRule::condition_text`]）は解釈で元へ戻る。戻らないと、開いて
    /// 保存しただけで条件が変わる。
    #[test]
    fn the_stored_condition_round_trips() {
        let original = "*.bak type:txt after:2026-01-01";
        let rule = TagRule::new(tag("t1"), original, "", true);
        let again = TagRule::new(tag("t1"), &rule.condition_text(), "", true);
        assert_eq!(rule.query, again.query);
    }

    // ---- メタデータ条件（#2578） ----

    fn width(w: u32) -> MetadataSortValues {
        MetadataSortValues::from(std::sync::Arc::new(
            crate::domain::item_metadata::ItemMetadata {
                width: Some(w),
                ..Default::default()
            },
        ))
    }

    /// メタデータ条件のルールは、渡された値で判定する。値を無視する（常に配る・常に配らない）と落ちる。
    #[test]
    fn metadata_rule_matches_with_value() {
        let set = TagRuleSet::compile(&[rule("*.jpg width:>1000", "")]);
        let it = item("a.jpg");
        let k = key("a.jpg");
        assert_eq!(
            set.tags_for(Some(&k), &it, &|| Some(width(2000))),
            vec![tag("t1")]
        );
        assert!(set.tags_for(Some(&k), &it, &|| Some(width(10))).is_empty());
    }

    /// 未走査・値なし（提供口が `None`）は不一致。配ってしまうと走査前に全部のバッジが付く。
    #[test]
    fn metadata_rule_without_value_does_not_match() {
        let set = TagRuleSet::compile(&[rule("*.jpg width:>1000", "")]);
        assert!(
            set.tags_for(Some(&key("a.jpg")), &item("a.jpg"), &|| None)
                .is_empty()
        );
    }

    /// 提供口は安い条件を通った行でだけ、1 回の呼び出しで高々 1 度呼ぶ。名前で落ちる行で呼ぶ・
    /// 一致ルールの数だけ呼ぶと落ちる（行の描画のたびにファイルを読むことになる）。
    #[test]
    fn metadata_provider_called_once_and_only_after_cheap_checks() {
        let calls = std::cell::Cell::new(0);
        let provider = || {
            calls.set(calls.get() + 1);
            Some(width(2000))
        };
        let rules = [
            TagRule::new(tag("t1"), "*.jpg width:>1000", "", true),
            TagRule::new(tag("t2"), "*.jpg width:>1500", "", true),
        ];
        let set = TagRuleSet::compile(&rules);

        // 名前で落ちる行では呼ばない。
        assert!(
            set.tags_for(Some(&key("a.png")), &item("a.png"), &provider)
                .is_empty()
        );
        assert_eq!(calls.get(), 0);

        // 2 本とも一致しても 1 度だけ。
        assert_eq!(
            set.tags_for(Some(&key("a.jpg")), &item("a.jpg"), &provider),
            vec![tag("t1"), tag("t2")]
        );
        assert_eq!(calls.get(), 1);

        // 場所で落ちるルールだけなら呼ばない。
        calls.set(0);
        let scoped =
            TagRuleSet::compile(&[TagRule::new(tag("t1"), "width:>1", r"D:\elsewhere", true)]);
        assert!(
            scoped
                .tags_for(Some(&key("a.jpg")), &item("a.jpg"), &provider)
                .is_empty()
        );
        assert_eq!(calls.get(), 0);
    }

    /// メタデータ条件は落とさず、保存形（`condition_text`）で往復する。落とすと `width:` が
    /// 黙って消え、ルールが全 jpg に効く。
    #[test]
    fn parse_condition_keeps_metadata() {
        let parsed = parse_condition("*.jpg width:>1000");
        assert!(parsed.dropped.is_empty());
        assert!(!parsed.query.metadata.is_empty());

        let rule = TagRule::new(tag("t1"), "*.jpg width:>1000", "", true);
        assert!(rule.condition_text().contains("width:"));
        let again = TagRule::new(tag("t1"), &rule.condition_text(), "", true);
        assert_eq!(rule.query, again.query);
    }

    /// 走査の需要は「メタデータを読むルールがあり、その場所に効く」ときだけ。
    #[test]
    fn metadata_rules_apply_only_within_their_scope() {
        let jpg = item("a.jpg");
        let none = TagRuleSet::compile(&[rule("*.jpg", "")]);
        assert!(!none.reads_metadata());
        assert!(!none.metadata_rules_apply_to(Some(&key("a.jpg")), &jpg));

        let scoped = TagRuleSet::compile(&[rule("width:>1", r"C:\work")]);
        assert!(scoped.reads_metadata());
        assert!(scoped.metadata_rules_apply_to(Some(&key("a.jpg")), &jpg));
        let other = VirtualPath::from_string(r"D:\elsewhere\a.jpg").to_canonical_url();
        assert!(!scoped.metadata_rules_apply_to(Some(&other), &jpg));
        assert!(!scoped.metadata_rules_apply_to(None, &jpg));

        let global = TagRuleSet::compile(&[rule("width:>1", "")]);
        assert!(global.metadata_rules_apply_to(None, &jpg));
    }

    /// 走査の需要は、ルールのメタデータ以外の条件（名前など）を通るファイルにだけ立つ。
    /// 落ちる条件: 場所だけで判定する（`*.jpg width:>1000` のルールで `.txt` まで読む）。
    #[test]
    fn metadata_rules_apply_only_to_items_passing_cheap_conditions() {
        let set = TagRuleSet::compile(&[rule("*.jpg width:>1000", "")]);
        assert!(set.metadata_rules_apply_to(Some(&key("a.jpg")), &item("a.jpg")));
        assert!(!set.metadata_rules_apply_to(Some(&key("a.txt")), &item("a.txt")));
    }

    // ---- 場所の限定 ----

    /// 生のパスで書かれた場所も付与表と同じ正規 URL へ揃える。揃えないと一生一致しない。
    #[test]
    fn the_scope_is_normalized_to_a_canonical_url() {
        let rule = TagRule::new(tag("t1"), "*.txt", r"C:\work", true);
        assert_eq!(
            rule.under,
            Some(VirtualPath::from_string(r"C:\work").to_canonical_url())
        );
    }

    /// **ドライブルートを対象にできる。** 素の正規 URL は `file:///C:/` で末尾に `/` が残り、
    /// 「接頭辞一致かつ直後が `/`」の配下判定から子が必ず外れる——ドライブ全体のルールが
    /// 絶対に発火しない状態になっていた。
    #[test]
    fn a_drive_root_scope_matches_everything_on_that_drive() {
        let set = TagRuleSet::compile(&[rule("*.txt", r"C:\")]);
        for path in [r"C:\a.txt", r"C:\work\a.txt", r"C:\work\docs\a.txt"] {
            let key = VirtualPath::from_string(path).to_canonical_url();
            assert_eq!(
                set.tags_for(Some(&key), &item("a.txt"), &|| None),
                vec![tag("t1")],
                "{path} が対象から外れている"
            );
        }
        // 別のドライブは対象外（区切りを足す判定がそのまま効く）。
        let other = VirtualPath::from_string(r"D:\a.txt").to_canonical_url();
        assert!(
            set.tags_for(Some(&other), &item("a.txt"), &|| None)
                .is_empty()
        );
    }

    /// 末尾に区切りを付けて書いても同じ場所として扱う（貼り付けで普通に起きる形）。
    #[test]
    fn a_trailing_separator_in_the_scope_is_ignored() {
        let with = TagRule::new(tag("t1"), "*.txt", r"C:\work\", true);
        let without = TagRule::new(tag("t1"), "*.txt", r"C:\work", true);
        assert_eq!(with.under, without.under);
    }

    /// スラッシュ区切りで書いても同じ場所として扱う。素の変換ではセグメント全体が
    /// パーセントエンコードされて（`file:///C%3A%2Fwork`）別物になる。
    #[test]
    fn a_forward_slash_scope_resolves_to_the_same_place() {
        let slash = TagRule::new(tag("t1"), "*.txt", "C:/work", true);
        let backslash = TagRule::new(tag("t1"), "*.txt", r"C:\work", true);
        assert_eq!(slash.under, backslash.under);
    }

    /// 配下の判定は区切りを足して行う。足さないと `C:\work2` が `C:\work` の配下に見え、
    /// 隣のフォルダーまでルールが効く（#1319 の追従と同じ罠）。
    #[test]
    fn the_scope_does_not_leak_into_a_sibling_with_a_shared_prefix() {
        let set = TagRuleSet::compile(&[rule("*.txt", r"C:\work")]);
        let inside = VirtualPath::from_string(r"C:\work\a.txt").to_canonical_url();
        let sibling = VirtualPath::from_string(r"C:\work2\a.txt").to_canonical_url();
        assert_eq!(
            set.tags_for(Some(&inside), &item("a.txt"), &|| None),
            vec![tag("t1")]
        );
        assert!(
            set.tags_for(Some(&sibling), &item("a.txt"), &|| None)
                .is_empty()
        );
    }

    /// **フラット ID のクラウドでも場所の限定が効く。** 判定材料に付与表の同一性キー
    /// （Google Drive なら `gdrive://abc123` ＝祖先を持たない不透明 ID）を使うと、直下の項目に
    /// も子孫にも一致しない。所在（`item_canonical_url` の形）を渡すことが要件そのもの。
    #[test]
    fn a_scope_works_on_a_flat_id_cloud() {
        let folder = VirtualPath::from_string("gdrive://root:Google%20Drive/fld123:報告");
        let set = TagRuleSet::compile(&[rule("*.txt", &folder.to_canonical_url())]);

        // 所在は祖先と表示名を連ねた形なので、接頭辞 + 区切りの判定に乗る。
        let inside = format!("{}/abc123:a.txt", folder.to_canonical_url());
        assert_eq!(
            set.tags_for(Some(&inside), &item("a.txt"), &|| None),
            vec![tag("t1")]
        );

        // 同じ項目の**同一性キー**は不透明 ID 単体。これを渡すと一致しない——ここが
        // 取り違えると場所限定ルールが全件外れる分岐である。
        assert!(
            set.tags_for(Some("gdrive://abc123"), &item("a.txt"), &|| None)
                .is_empty()
        );

        // 別フォルダーの配下は対象外（区切りを足す判定がそのまま効く）。
        let outside = "gdrive://root:Google%20Drive/other:別/def456:a.txt";
        assert!(
            set.tags_for(Some(outside), &item("a.txt"), &|| None)
                .is_empty()
        );
    }

    /// 証人が無い場所（横断集約のフラット ID 行など）では、**場所つきのルールだけ**が
    /// 一致しなくなる。確かめられないものを除外する倒し方で、場所を持たないルールは通常
    /// どおり効く——ここを「全部一致」にすると、限定したはずのタグが無関係な場所へ広がる。
    #[test]
    fn without_a_witness_only_the_scoped_rules_stop_matching() {
        let scoped = TagRule::new(tag("t1"), "*.txt", r"C:\work", true);
        let unscoped = TagRule::new(tag("t2"), "*.txt", "", true);
        let set = TagRuleSet::compile(&[scoped, unscoped]);
        assert_eq!(
            set.tags_for(None, &item("a.txt"), &|| None),
            vec![tag("t2")]
        );
    }

    /// 場所だけのルールは意味がある（「この配下は全部このタグ」）ので落とさない。
    #[test]
    fn a_scope_only_rule_is_kept() {
        let rule = TagRule::new(tag("t1"), "", r"C:\work", true);
        assert!(!rule.is_unbounded());
        let set = TagRuleSet::compile(&[rule]);
        let inside = VirtualPath::from_string(r"C:\work\a.txt").to_canonical_url();
        assert_eq!(
            set.tags_for(Some(&inside), &item("a.txt"), &|| None),
            vec![tag("t1")]
        );
    }

    // ---- 評価しないルール ----

    /// 条件も場所も無いルールは**全項目に当たってしまう**ので評価しない。打ちかけのルールを
    /// 保存しただけで一覧が一色になるのを防ぐ。
    #[test]
    fn a_rule_with_no_condition_at_all_is_not_evaluated() {
        let rule = TagRule::new(tag("t1"), "", "", true);
        assert!(rule.is_unbounded());
        assert!(TagRuleSet::compile(&[rule]).is_empty());
    }

    #[test]
    fn a_disabled_rule_is_not_evaluated() {
        let rule = TagRule::new(tag("t1"), "*.txt", "", false);
        assert!(TagRuleSet::compile(&[rule]).is_empty());
    }

    /// 解釈で条件が空になる指定（`after:tomorrow` のような不正値）も、結果として全項目に
    /// 当たる形なので落とす。
    #[test]
    fn a_condition_that_parses_to_nothing_is_not_evaluated() {
        assert!(TagRuleSet::compile(&[rule("after:tomorrow", "")]).is_empty());
    }

    // ---- 複数ルール ----

    /// 複数のタグを重ね掛けできる（DOpus と同じ）。並びはルールの定義順。
    #[test]
    fn several_rules_can_stack_their_tags_on_one_item() {
        let rules = [
            TagRule::new(tag("t1"), "*.txt", "", true),
            TagRule::new(tag("t2"), "report*", "", true),
        ];
        assert_eq!(applied(&rules, "report.txt"), vec![tag("t1"), tag("t2")]);
    }

    /// 同じタグを配るルールが 2 本あっても 1 つに畳む。畳まないとバッジが二重に描かれ、
    /// 「タグ」列に同じ名前が 2 度出る。
    #[test]
    fn two_rules_granting_the_same_tag_yield_it_once() {
        let rules = [
            TagRule::new(tag("t1"), "*.txt", "", true),
            TagRule::new(tag("t1"), "report*", "", true),
        ];
        assert_eq!(applied(&rules, "report.txt"), vec![tag("t1")]);
    }

    /// 一致しない項目には何も配らない（`term` が空でないルールで `contains("")` に落ちない）。
    #[test]
    fn an_item_matching_nothing_gets_no_tag() {
        assert!(applied(&[rule("*.bak", "")], "report.txt").is_empty());
    }

    #[test]
    fn a_time_based_rule_uses_the_items_own_timestamp() {
        let rules = [rule("after:2026-01-01", "")];
        let set = TagRuleSet::compile(&rules);
        let mut old = item("a.txt");
        old.last_modified = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000));
        assert!(set.tags_for(Some(&key("a.txt")), &old, &|| None).is_empty());
    }
}
