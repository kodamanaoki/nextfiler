//! パターンマークの入力書式（#1487）。
//!
//! `G`（パターンでマーク）の入力欄 1 本に、**何を対象にするか**（種別限定）・**マークをどう
//! 動かすか**（付与 / 解除 / 反転）・**名前をどう読むか**（従来の照合規則 / 正規表現）の 3 つを
//! 載せる。書式は
//!
//! ```text
//! [スイッチ...] パターン
//! ```
//!
//! | スイッチ | 意味 |
//! | --- | --- |
//! | `-D` | フォルダーだけを対象にする |
//! | `-F` | ファイルだけを対象にする |
//! | `-U` | 該当行のマークを**外す** |
//! | `-!` | 該当行のマークを**各々反転する** |
//! | `--` | スイッチ区間をここで終える（以降は全部パターン） |
//!
//! パターンの読み方は即時フィルター・検索の `term` と共通の [`NameMatcher`] に丸ごと委ねる
//! （#1444）——`m/…/` の形なら正規表現（あふw 由来）、`*` / `?` を含めばマスクの全体一致、
//! 含まなければ部分一致。
//!
//! # 条件トークン（#1459）
//!
//! スイッチを除いたパターン部は、名前だけでなく [`ItemCondition`] の検索トークン文法
//! （`size:>1MB` `after:2026-01-01` `before:…` `type:file` `attr:hidden` とその別名）も読む。
//! 名前部は省略でき、`size:>1MB` だけでも成立する。読み方は即時フィルター・検索と 1 か所
//! （`ItemCondition` / `SearchQuery`）に揃えてあり、ここで 2 度目の解析はしない
//! （条件を書く言語を増やさない、#1474）。
//!
//! メタデータ条件（`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`、#2572 /
//! #2578）は残す。値は一覧の全件走査（`MetadataScanJob`）が比較キーへ載せたものを、
//! [`MarkPatternMatcher::matches`] の `metadata` 引数で受けて評価する（未走査・値なしは不一致）。
//! 走査が済んでいない行があるときに走査を待つのは呼び出し側の仕事で、[`MarkPatternSpec::reads_metadata`]
//! が真のときに判断する。
//!
//! 評価に I/O や走査が要るその他のトークン（`content:` / `empty:` / `tag:` / `in:` / `exclude:`）は
//! [`MarkPatternError::UnsupportedToken`] で断る。既知キーなのに値が読めないトークン
//! （`size:big` 等）は [`MarkPatternError::UnreadableToken`] で断る——どちらも**黙って
//! 条件なしへ倒すと、絞ったつもりのまま全件へマークが走る**ため、モードを畳まずトーストで
//! 知らせる（判定順は [`MarkPatternSpec::parse`] の実装を見よ）。
//!
//! `size:` はフォルダーの容量を表さないため、`size:` を含む条件はフォルダーへは常に不一致
//! （`SearchQuery` の既存仕様。#1487 の `-D` と組み合わせても、`-D` 側の判定が先に落ちる
//! わけではなく両方が効いた結果として不一致になる）。
//!
//! **正規表現の中に空白と既知キーの綴りが並ぶと衝突する制約がある**（`m/^img type:\d+$/` 等）:
//! `SearchQuery::parse_omnibar_text` はパターン全体を空白区切りのトークン列として読んでから
//! 名前部（`term`）を組み立てるため、`m/…/` は 1 つの継続したトークンとして扱われず、正規表現の
//! 途中の空白のあとに `type:` のような既知キーの綴りが来ると、そこだけが条件トークンとして
//! 食われて `term` から抜け落ちる（正規表現としては壊れた形で再構成される）。空白を含まない
//! `m/…/` にはこの制約は掛からない。
//!
//! **条件トークンを 1 つでも書いた入力では、名前部の連続した空白は 1 つに畳まれる**（即時
//! フィルター・検索と同じ読み方——`SearchQuery::parse_omnibar_text` が空白区切りのトークン列を
//! `join(" ")` で組み直すため）。**名前だけの入力（条件トークンが無い）は、この畳みを経由せず
//! 元のパターン文字列をそのまま照合する**ので、連続空白や `m/a  b/` の中の空白はそのまま残る。
//!
//! # スイッチと見分けが付かない名前
//!
//! スイッチとして食うのは**上表の綴りに丸ごと一致するトークンだけ**で、`-old*.txt` のような
//! 未知の綴りはそこでスイッチ区間を終わらせてパターンの先頭になる。`-D` という名前そのものを
//! 狙いたいときのために `--` を置いてある（`-- -D`）。「知らないスイッチは黙って無視する」形に
//! すると、綴りを 1 文字打ち間違えただけでスイッチが消え、**利用者は限定したつもりのまま全件へ
//! マークが走る**——落ちる方向を「パターンとして扱う（＝ほぼ何も該当しない）」側へ倒す。
//! `--` の後ろは丸ごとパターン部として扱われるので、条件トークン（`size:` / `after:` /
//! `before:` 等）もここまでと同じく読む（`-- size:>1MB` は `size:>1MB` という名前ではなく条件
//! として解釈される。それ自体を名前にしたいときは名前部の読み方自体を変えられないので、
//! パターンに条件トークンと衝突しない綴りを選ぶしかない）。
//!
//! # 空とエラーを分ける
//!
//! 空入力（従来からある「何も適用せず畳む」経路）と、スイッチだけ書いてパターンが無い入力は
//! 別のものとして返す（[`MarkPatternError`]）。後者は利用者が**何か打った**のに一件も動かない
//! ので、黙って畳むと打ち間違いに気付けない。

use crate::application::item_condition::{ItemCondition, ItemConditionMatcher};
use crate::application::item_model::MetadataKey;
use crate::domain::file_system::FileItem;
use crate::domain::name_matcher::{NameMatcher, NamePatternError};
use crate::domain::virtual_path::SearchQuery;

/// スイッチ区間の明示終端。
const SWITCH_TERMINATOR: &str = "--";

/// 対象を種別で絞るか（`-D` / `-F`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KindScope {
    /// 限定しない（スイッチ無しの既定）。
    #[default]
    All,
    /// フォルダーだけ（`-D`）。
    DirsOnly,
    /// ファイルだけ（`-F`）。
    FilesOnly,
}

impl KindScope {
    /// この種別の行を対象に含めるか。
    fn accepts(self, is_dir: bool) -> bool {
        match self {
            Self::All => true,
            Self::DirsOnly => is_dir,
            Self::FilesOnly => !is_dir,
        }
    }
}

/// 該当行のマークをどう動かすか（`-U` / `-!`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarkAction {
    /// 付与する（スイッチ無しの既定, #860 からの挙動）。既存のマークは外さない。
    #[default]
    Mark,
    /// 外す（`-U`）。
    Unmark,
    /// 各行を個別に反転する（`-!`）。
    ///
    /// 「該当行が全部マーク済みなら解除、そうでなければ付与」という**集合**トグル
    /// （`mark-pattern-toggle`）とは別物である。こちらは行ごとに反転するので、半分マーク済みの
    /// 状態に当てると付いていた分と付いていなかった分が入れ替わる。
    Invert,
}

/// `G` の入力 1 本を解析した結果（#1487 / #1444 / #1459）。
pub struct MarkPatternSpec {
    scope: KindScope,
    action: MarkAction,
    condition: ItemCondition,
}

/// 入力を照合器にできなかった理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkPatternError {
    /// 入力が空白のみ。**利用者は何も打っていない**ので、呼び出し側は黙って畳んでよい
    /// （#860 からの既存動作）。
    Blank,
    /// スイッチだけでパターンが無い（`-D` だけ、`m//` など）、または条件トークンを落とした
    /// 結果、名前・条件のどちらも残らない（`-D` だけ・`content:x` だけ 等）。
    MissingPattern,
    /// `m/` で始まるのに閉じの `/` が無い。
    UnterminatedRegex,
    /// 正規表現としてコンパイルできない。中身は regex クレートのメッセージ。
    InvalidRegex(String),
    /// 既知キーなのに値が読めない条件トークン（`size:big` 等、入力の綴りのまま）。
    UnreadableToken(Vec<String>),
    /// 評価に I/O や走査が要るため照合から落ちるトークン（`content` / `empty` / `tag` /
    /// `in` / `exclude`）。メタデータ条件はここへ入らない（走査を待って評価する、#2578）。
    UnsupportedToken(Vec<&'static str>),
}

impl MarkPatternSpec {
    /// 生の入力から解析する。
    ///
    /// 判定の順は「読めない値のトークン → 落ちるトークン → 条件が 1 つも残らない →
    /// 読めない名前（正規表現）」——条件付きコピー / 移動（#1451）の
    /// `filtered_transfer_refusal`（`file_operation_controller::operations`）と同じ順序（条件を
    /// 書く言語は `ItemCondition` に一本化してあり、ここで 2 度目の解析はしない）。
    pub fn parse(input: &str) -> Result<Self, MarkPatternError> {
        if input.trim().is_empty() {
            return Err(MarkPatternError::Blank);
        }
        let (scope, action, pattern) = split_switches(input);
        if pattern.is_empty() {
            return Err(MarkPatternError::MissingPattern);
        }
        let unreadable = SearchQuery::unreadable_condition_tokens(pattern);
        if !unreadable.is_empty() {
            return Err(MarkPatternError::UnreadableToken(unreadable));
        }
        let parsed = ItemCondition::parse_for_listing(pattern);
        if !parsed.dropped.is_empty() {
            return Err(MarkPatternError::UnsupportedToken(parsed.dropped));
        }
        if parsed.condition.is_empty() {
            return Err(MarkPatternError::MissingPattern);
        }
        // 条件トークンが 1 つも無い（名前だけの）入力では、`SearchQuery::parse_omnibar_text`
        // が空白区切り→`join(" ")` で畳んだ結果ではなく、元のパターン文字列をそのまま名前部に
        // 使う——連続空白や `m/a  b/` の中の空白が黙って 1 つに畳まれる退行を避ける
        // （モジュール doc「連続した空白」を見よ）。条件トークンがあるときは現行どおり畳む。
        let mut without_term = parsed.query.clone();
        without_term.term = String::new();
        let (condition, name_term) = if without_term.is_empty() {
            let mut query = parsed.query;
            query.term = pattern.to_string();
            (ItemCondition::from_query(&query), pattern)
        } else {
            (parsed.condition, parsed.query.term.as_str())
        };
        if let Err(e) = NameMatcher::try_parse(name_term) {
            return Err(match e {
                NamePatternError::UnterminatedRegex => MarkPatternError::UnterminatedRegex,
                // `m//` は従来どおり「パターンが無い」として報告する。
                NamePatternError::EmptyRegex => MarkPatternError::MissingPattern,
                NamePatternError::InvalidRegex(reason) => MarkPatternError::InvalidRegex(reason),
            });
        }
        Ok(Self {
            scope,
            action,
            condition,
        })
    }

    /// メタデータ条件（#2572）を持つか。真なら照合には走査済みの値が要る。
    pub fn reads_metadata(&self) -> bool {
        self.condition.reads_metadata()
    }

    /// 該当行のマークをどう動かすか。
    pub fn action(&self) -> MarkAction {
        self.action
    }

    /// 1 回の走査で使い回す照合器を組む。項目ごとに組むと `ItemCondition` 側の小文字化・
    /// 日付のタイムゾーン解決が項目数ぶん繰り返される。
    pub fn matcher(&self) -> MarkPatternMatcher<'_> {
        MarkPatternMatcher {
            scope: self.scope,
            condition: self.condition.matcher(),
        }
    }
}

/// [`MarkPatternSpec::matcher`] で作る、1 回の走査で使い回す照合器。
pub struct MarkPatternMatcher<'a> {
    scope: KindScope,
    condition: ItemConditionMatcher<'a>,
}

impl MarkPatternMatcher<'_> {
    /// `item` が種別・名前・条件のすべてに該当するか。
    ///
    /// 小文字化は内側で行う。正規表現（`m/…/`）は元の綴りの名前を見るため、呼び出し側で
    /// 先に小文字化してはいけない。
    ///
    /// `metadata` はその行の走査状態つきの値。メタデータ条件があるとき、`None`・未走査・値なしは
    /// 不一致（条件が無ければ見ない）。
    pub fn matches(&self, item: &FileItem, metadata: Option<&MetadataKey>) -> bool {
        if !self.scope.accepts(item.is_dir()) {
            return false;
        }
        let name_lower = item.name.to_lowercase();
        self.condition.matches_with_metadata(
            item,
            &name_lower,
            metadata.and_then(MetadataKey::value),
        )
    }
}

/// 先頭のスイッチ群を食い、`(種別, 動作, 残りのパターン)` を返す。
///
/// 同じ軸のスイッチを 2 つ書いたときは**後勝ち**（`-D -F` はファイルのみ）。打ち直しの途中で
/// 前のスイッチが残った入力を「矛盾」として弾くより、最後に書いたものを効かせる方が直しやすい。
fn split_switches(input: &str) -> (KindScope, MarkAction, &str) {
    let mut scope = KindScope::default();
    let mut action = MarkAction::default();
    let mut rest = input.trim_start();

    loop {
        let token = rest.split_whitespace().next().unwrap_or("");
        if token.is_empty() {
            break;
        }
        let consumed = if token == SWITCH_TERMINATOR {
            true
        } else if let Some(next) = switch_scope(token) {
            scope = next;
            false
        } else if let Some(next) = switch_action(token) {
            action = next;
            false
        } else {
            break;
        };
        rest = rest[token.len()..].trim_start();
        if consumed {
            break;
        }
    }

    (scope, action, rest.trim_end())
}

/// 種別スイッチの綴り（大文字小文字は無視）。
fn switch_scope(token: &str) -> Option<KindScope> {
    match token.to_ascii_lowercase().as_str() {
        "-d" => Some(KindScope::DirsOnly),
        "-f" => Some(KindScope::FilesOnly),
        _ => None,
    }
}

/// 動作スイッチの綴り（大文字小文字は無視）。
fn switch_action(token: &str) -> Option<MarkAction> {
    match token.to_ascii_lowercase().as_str() {
        "-u" => Some(MarkAction::Unmark),
        "-!" => Some(MarkAction::Invert),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use crate::domain::item_metadata::MetadataSortValues;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    fn spec(input: &str) -> MarkPatternSpec {
        MarkPatternSpec::parse(input).expect("解析できる入力")
    }

    fn err(input: &str) -> MarkPatternError {
        MarkPatternSpec::parse(input)
            .err()
            .expect("解析できない入力")
    }

    fn file(name: &str, is_dir: bool) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\work\{name}")),
            if is_dir {
                FileType::Directory
            } else {
                FileType::File
            },
            0,
            None,
            0,
        )
    }

    fn sized(mut item: FileItem, size: u64) -> FileItem {
        item.size = size;
        item
    }

    fn modified(mut item: FileItem, at: SystemTime) -> FileItem {
        item.last_modified = Some(at);
        item
    }

    /// 表示名 `name`・種別 `is_dir` の項目に対して照合する（既存テストとの互換用ヘルパー）。
    fn matches(spec: &MarkPatternSpec, name: &str, is_dir: bool) -> bool {
        spec.matcher().matches(&file(name, is_dir), None)
    }

    #[test]
    fn a_bare_pattern_keeps_the_previous_behaviour() {
        // スイッチ無しは #860 からの挙動そのまま——全種別・付与・NameMatcher の規則。
        let s = spec("*.txt");
        assert_eq!(s.action(), MarkAction::Mark);
        assert!(matches(&s, "notes.txt", false));
        assert!(matches(&s, "notes.txt", true), "種別を限定していない");
        assert!(!matches(&s, "notes.txt.bak", false), "マスクは全体一致");
    }

    #[test]
    fn kind_switches_limit_the_target() {
        assert!(matches(&spec("-D *"), "src", true));
        assert!(!matches(&spec("-D *"), "a.txt", false));
        assert!(matches(&spec("-F *"), "a.txt", false));
        assert!(!matches(&spec("-F *"), "src", true));
    }

    #[test]
    fn action_switches_choose_how_marks_move() {
        assert_eq!(spec("*.txt").action(), MarkAction::Mark);
        assert_eq!(spec("-U *.txt").action(), MarkAction::Unmark);
        assert_eq!(spec("-! *.txt").action(), MarkAction::Invert);
    }

    #[test]
    fn switches_are_case_insensitive_and_combine() {
        let s = spec("-d -u *");
        assert_eq!(s.action(), MarkAction::Unmark);
        assert!(matches(&s, "src", true));
        assert!(!matches(&s, "a.txt", false));
    }

    #[test]
    fn the_last_switch_on_an_axis_wins() {
        // 打ち直しの途中を弾かず、最後に書いたものを効かせる。
        assert!(matches(&spec("-D -F *"), "a.txt", false));
        assert!(!matches(&spec("-D -F *"), "src", true));
        assert_eq!(spec("-U -! *").action(), MarkAction::Invert);
        assert_eq!(spec("-! -U *").action(), MarkAction::Unmark);
    }

    #[test]
    fn an_unknown_switch_starts_the_pattern() {
        // 綴りを打ち間違えたスイッチを黙って捨てると、限定したつもりで全件へ走る。
        let s = spec("-Z *.txt");
        assert_eq!(s.action(), MarkAction::Mark);
        assert!(
            !matches(&s, "notes.txt", false),
            "`-Z *.txt` 全体がパターン"
        );
        // 先頭がハイフンのマスクもそのまま書ける。
        assert!(matches(&spec("-old*.txt"), "-old1.txt", false));
    }

    #[test]
    fn a_switch_after_the_pattern_is_part_of_the_pattern() {
        // スイッチ区間は先頭だけ。途中の `-D` はパターンの一部になる。
        let s = spec("*.txt -D");
        assert!(!matches(&s, "notes.txt", false));
        assert!(matches(&s, "notes.txt -d", false));
    }

    #[test]
    fn the_terminator_lets_a_switch_spelling_be_the_pattern() {
        let s = spec("-- -D");
        assert_eq!(s.action(), MarkAction::Mark);
        // `-D` は `*` / `?` を含まないので部分一致（NameMatcher の規則）。
        assert!(matches(&s, "-d", false));
        assert!(matches(&s, "x-D.txt", false));
        // 終端の前に書いたスイッチはちゃんと効く。
        assert!(matches(&spec("-F -- -D"), "-d", false));
        assert!(!matches(&spec("-F -- -D"), "-d", true));
    }

    #[test]
    fn a_regex_pattern_uses_the_whole_name_untouched() {
        let s = spec(r"m/^img\d+\.jpg$/");
        assert!(matches(&s, "img012.jpg", false));
        assert!(!matches(&s, "ximg012.jpg", false));
        // 既定は大文字小文字を無視する。
        assert!(matches(&s, "IMG012.JPG", false));
    }

    #[test]
    fn a_regex_can_opt_out_of_case_insensitivity() {
        // 小文字化済みの名前を渡していたらこの区別は作れない（`MarkPatternMatcher` の注記）。
        let s = spec(r"m/(?-i)^IMG/");
        assert!(matches(&s, "IMG_0001.jpg", false));
        assert!(!matches(&s, "img_0001.jpg", false));
    }

    #[test]
    fn a_regex_matches_anywhere_unless_anchored() {
        // マスク（全体一致）と違い、正規表現は部分一致が既定。
        assert!(matches(&spec("m/report/"), "monthly_report.txt", false));
        assert!(!matches(&spec("m/^report/"), "monthly_report.txt", false));
    }

    #[test]
    fn regex_combines_with_the_switches() {
        let s = spec(r"-D -U m/^\d{4}$/");
        assert_eq!(s.action(), MarkAction::Unmark);
        assert!(matches(&s, "2026", true));
        assert!(!matches(&s, "2026", false));
    }

    #[test]
    fn a_slash_inside_the_regex_body_needs_no_escaping() {
        // 閉じは末尾の `/` 1 つだけを見る（Windows のファイル名に `/` は入らないので、
        // 中身の `/` は文字集合などの中にしか現れない）。
        let s = spec("m/^[a-z/]+$/");
        assert!(matches(&s, "ab/cd", false));
    }

    #[test]
    fn blank_input_is_not_an_error_the_user_can_see() {
        // 空入力は「何も適用せず畳む」経路（#860）へ回す。
        assert_eq!(err(""), MarkPatternError::Blank);
        assert_eq!(err("   "), MarkPatternError::Blank);
    }

    #[test]
    fn switches_without_a_pattern_are_reported() {
        // 何か打ったのに一件も動かない入力は、黙って畳むと打ち間違いに気付けない。
        assert_eq!(err("-D"), MarkPatternError::MissingPattern);
        assert_eq!(err("-d -u"), MarkPatternError::MissingPattern);
        assert_eq!(err("--"), MarkPatternError::MissingPattern);
        assert_eq!(err("m//"), MarkPatternError::MissingPattern);
    }

    #[test]
    fn an_unterminated_regex_is_reported() {
        assert_eq!(err("m/^img"), MarkPatternError::UnterminatedRegex);
        // `m/` だけも閉じが無い扱い（`strip_suffix` は前置きを取った後の空文字を見る）。
        assert_eq!(err("m/"), MarkPatternError::UnterminatedRegex);
    }

    #[test]
    fn an_invalid_regex_is_reported_with_the_reason() {
        let MarkPatternError::InvalidRegex(message) = err("m/[a-/") else {
            panic!("正規表現の誤りとして報告されるべき");
        };
        // 空でないことだけを見ると、`regex parse error:` の 1 行目でも通ってしまう
        // ——トーストに載せたいのは理由の 1 行で、先頭の `regex parse error:` では理由が届かない。
        assert_eq!(message, "error: unclosed character class");
        assert!(
            !message.contains('\n'),
            "トーストの文面に改行を含めない（折り返しと別に行が割れる）"
        );
    }

    #[test]
    fn a_name_pattern_never_reaches_the_regex_reader() {
        // `m` で始まるだけの普通のパターンを正規表現と読み違えない。
        let s = spec("main*");
        assert!(matches(&s, "main.rs", false));
        assert!(!matches(&s, "submain.rs", false));
    }

    #[test]
    fn size_and_date_tokens_limit_the_target() {
        let s = spec("size:>1KB");
        assert!(!s.matcher().matches(&sized(file("a.txt", false), 100), None));
        assert!(
            s.matcher()
                .matches(&sized(file("a.txt", false), 5000), None)
        );

        // タイムゾーン解決の境界そのものは見ず、十分に離れた過去/未来で判定する
        // （`before:` / `after:` はローカルタイムのその日 00:00 へ解決される）。
        let far_past = SystemTime::UNIX_EPOCH;
        let far_future = SystemTime::now() + Duration::from_secs(365 * 86_400 * 50);

        let s = spec("before:2026-01-01");
        assert!(
            s.matcher()
                .matches(&modified(file("old.txt", false), far_past), None)
        );
        assert!(
            !s.matcher()
                .matches(&modified(file("new.txt", false), far_future), None)
        );

        let s = spec("after:2026-01-01");
        assert!(
            s.matcher()
                .matches(&modified(file("new.txt", false), far_future), None)
        );
        assert!(
            !s.matcher()
                .matches(&modified(file("old.txt", false), far_past), None)
        );
    }

    fn with_width(width: u32) -> MetadataKey {
        MetadataKey::Scanned(Some(MetadataSortValues::from(std::sync::Arc::new(
            crate::domain::item_metadata::ItemMetadata {
                width: Some(width),
                ..Default::default()
            },
        ))))
    }

    /// 落ちる条件: メタデータ条件を `UnsupportedToken` で断る（`parse` を使い続ける）／他の
    /// 落とすトークン（`content:`）まで通してしまう。
    #[test]
    fn metadata_condition_is_kept() {
        let s = spec("width:>1");
        assert!(s.reads_metadata());
        assert!(!spec("*.jpg").reads_metadata());
        assert!(spec("*.jpg title:abc").reads_metadata());
        assert_eq!(
            err("content:x width:>1"),
            MarkPatternError::UnsupportedToken(vec!["content"])
        );
    }

    /// 落ちる条件: 未走査・値なし・`None` の行が一致する／値で判定しない。
    #[test]
    fn metadata_unscanned_row_does_not_match() {
        let s = spec("width:>1000");
        let m = s.matcher();
        let item = file("a.jpg", false);
        assert!(!m.matches(&item, None));
        assert!(!m.matches(&item, Some(&MetadataKey::Unscanned)));
        assert!(!m.matches(&item, Some(&MetadataKey::Scanned(None))));
        assert!(!m.matches(&item, Some(&with_width(10))));
        assert!(m.matches(&item, Some(&with_width(2000))));
        // 条件が無ければ値は見ない。
        assert!(spec("*.jpg").matcher().matches(&item, None));
    }

    #[test]
    fn a_condition_without_a_name_is_accepted() {
        // 名前部が無くても条件だけで成立する。
        let s = spec("size:>0");
        assert!(s.matcher().matches(&sized(file("a.txt", false), 10), None));
        assert!(!s.matcher().matches(&sized(file("a.txt", false), 0), None));
    }

    #[test]
    fn unreadable_value_is_refused() {
        // 条件なしへ黙って倒れると全件マークになるため、断る。
        assert_eq!(
            err("size:big"),
            MarkPatternError::UnreadableToken(vec!["size:big".to_string()])
        );
    }

    #[test]
    fn io_tokens_are_refused() {
        assert_eq!(
            err("content:x"),
            MarkPatternError::UnsupportedToken(vec!["content"])
        );
    }

    #[test]
    fn switches_combine_with_conditions() {
        let s = spec("-U -F after:2026-01-01");
        assert_eq!(s.action(), MarkAction::Unmark);
        let far_past = SystemTime::UNIX_EPOCH;
        let far_future = SystemTime::now() + Duration::from_secs(365 * 86_400 * 50);
        // フォルダーは種別で不一致（条件を満たしていても）。
        assert!(
            !s.matcher()
                .matches(&modified(file("src", true), far_future), None)
        );
        // ファイルは条件が効く。
        assert!(
            s.matcher()
                .matches(&modified(file("a.txt", false), far_future), None)
        );
        assert!(
            !s.matcher()
                .matches(&modified(file("a.txt", false), far_past), None)
        );
    }

    #[test]
    fn a_name_with_spaces_still_matches() {
        // トークン分割で名前部の空白が失われていないことの確認。
        let s = spec("foo bar");
        assert!(matches(&s, "a foo bar.txt", false));
        assert!(!matches(&s, "foobar.txt", false));
    }

    #[test]
    fn consecutive_spaces_are_kept_without_condition_tokens() {
        // 条件トークンが 1 つも無い入力は、`SearchQuery::parse_omnibar_text` の
        // 空白畳み（join(" ")）を経由せず、元のパターン文字列をそのまま照合する
        // （セルフレビュー #1459: 畳まれると #1459 以前の G と挙動が変わる）。
        let s = spec("Copy  of*");
        assert!(matches(&s, "Copy  of report.txt", false));
        assert!(
            !matches(&s, "Copy of report.txt", false),
            "空白 1 つには当たらない"
        );

        let s = spec("m/a  b/");
        assert!(matches(&s, "a  b.txt", false));
        assert!(!matches(&s, "a b.txt", false), "空白 1 つには当たらない");
    }
}
