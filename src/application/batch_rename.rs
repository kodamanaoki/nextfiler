//! 一括リネームのヘッドレス中核（#934, 親 #43 P0）。
//!
//! ダイアログ・プレビュー・F2 導線を持たず、ルール適用・新旧名算出・名前衝突検出・
//! 複数リネームの順次実行・一括 Undo 用の逆操作リスト構築までを提供し、ユニットテストで
//! 完結する。UI 配線（`OperationRecord::BatchRename` 化して Undo スタックへ積む等）は、
//! 呼び出し口（F2 複数選択・ダイアログ）を持つ #935 側が本モジュールの成果物を流用して行う。
//!
//! 設計方針:
//! - [`RenameRule`] は「入力名（の対象部分）＋ index → 新名」の純粋変換。置換系は固定文字列・
//!   ワイルドカード・正規表現を [`build_replace_rule`] で切り替え(#936)、既存数値の桁揃えは
//!   [`PadNumbers`] (#937)、大文字小文字は [`ConvertCase`] (#938)。連番は `{counter}` トークン
//!   （#1386。[`crate::application::rename_tokens`]）で、名前テンプレートにも置換文字列にも書ける。
//! - ダイアログが使うのは、これらを固定順（名前テンプレート → 置換 → 桁揃え → 大文字小文字）で
//!   同時に掛ける [`ComposedRule`]（#1386）。各段は既定で何もしないので、触った段だけが効く。
//! - [`build_plan`] は FS を直接触らず、存在確認だけをクロージャで注入する純粋関数。
//! - [`apply_plan`] は衝突の無い項目のみ順次 rename し、成功済みを逆操作リストへ蓄積する。
//!   部分失敗時は自動ロールバックせず成功分を残し、まとめて手動 Undo できる状態にする（#544 踏襲）。

use crate::application::rename_tokens::{
    CounterDefaults, ItemContext, RenameTemplate, TemplateError, TokenLookup, TokenUnavailable,
    ValueEscape,
};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_name::split_stem_ext;
use crate::domain::file_system::{ByteProgressScope, NameEquivalence, ProgressInfo};
use crate::domain::wildcard::wildcard_to_regex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// 入力ファイル名（と index）から新ファイル名を算出する変換の抽象。
///
/// `index` は 0 始まりのバッチ内順序。固定文字列置換では未使用だが、後続の連番付与（#937）
/// 等が使うため今から受け取る。実装は対象範囲（[`ExtensionScope`] で切り出した名前部 or
/// 全体）の文字列を受け取り、変換後の同じ範囲の文字列を返す。拡張子の再結合は呼び出し側
/// （[`build_plan`]）が行うため、実装は与えられた文字列だけを見ればよい。
pub trait RenameRule: Send + Sync {
    /// メタデータ無しで新名を算出する。トークン（#2573）を含むルールでは、値を引けないときに
    /// `input` をそのまま返す（トークンを含まないルールの挙動は変わらない）。
    fn apply(&self, input: &str, index: usize) -> String;

    /// トークン（#2573 / #1370）を展開しつつ新名を算出する。値を引けなければ理由を返し、
    /// [`build_plan`] が項目を `Pending` / `MissingValue` にする。既定実装は [`Self::apply`]。
    fn apply_with(
        &self,
        input: &str,
        index: usize,
        _meta: &TokenLookup<'_>,
    ) -> Result<String, TokenUnavailable> {
        Ok(self.apply(input, index))
    }

    /// 背景読み取り（メタデータ・日時）が要るトークンを含むルールか。`{parent}` /
    /// `{grandparent}` だけなら偽（パスから組めるので読み込みを待たない, #1370）。
    fn needs_scan(&self) -> bool {
        false
    }

    /// FS の日時（`{created}` / `{modified}`）を要るトークンを含むルールか（#1370）。背景読み取りは
    /// これが真のときだけ `fs.get_item` を呼ぶ（クラウド・接続型では 1 件ごとに往復するため）。
    fn needs_fs_times(&self) -> bool {
        false
    }
}

/// MVP 実装: 固定文字列の全置換（大文字小文字を区別）。`search` が空なら無変換。
pub struct FixedStringReplace {
    pub search: String,
    pub replace: String,
}

impl FixedStringReplace {
    pub fn new(search: impl Into<String>, replace: impl Into<String>) -> Self {
        Self {
            search: search.into(),
            replace: replace.into(),
        }
    }
}

impl RenameRule for FixedStringReplace {
    fn apply(&self, input: &str, _index: usize) -> String {
        if self.search.is_empty() {
            return input.to_string();
        }
        input.replace(&self.search, &self.replace)
    }
}

/// 検索文字列の解釈方法（#936）。
///
/// 3 モードとも「対象範囲（[`ExtensionScope`] で切り出した名前部 or 全体）の文字列を
/// 検索して置換する」点は共通で、パターンの読み方だけが異なる。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SearchMode {
    /// 固定文字列。検索文字列を literal として全置換する（従来動作）。
    #[default]
    Fixed,
    /// ワイルドカード。`*`（0 文字以上）・`?`（任意 1 文字）・`[...]`（文字集合）を解釈し、
    /// **対象範囲の全体一致**で判定する。パターンの読み方は [`crate::domain::wildcard`]
    /// に集約してあり、即時フィルターのファイルマスク（#859）と同一。置換側の `*` / `?` は検索側の `*` / `?` に
    /// 出現順で対応し、一致した実文字列へ差し替わる（DOS の `ren *.txt *.bak` と同じ感覚）。
    /// 一致しない名前は無変換（＝プレビュー上「変更なし」）。
    Wildcard,
    /// 正規表現。`regex` クレートの構文。置換側で `$1` / `${name}` のキャプチャ参照が使える。
    /// `$1` の直後に識別子文字が続くと名前付き参照として読まれる（`$1_x` は「`1_x` という
    /// 名前のグループ」）ため、区切りが要る場合は `${1}_x` と書く。
    Regex,
}

/// 検索置換ルールの入力一式。UI（ダイアログ）の入力欄と 1 対 1 に対応する。
#[derive(Clone, Debug, Default)]
pub struct ReplaceSpec {
    pub mode: SearchMode,
    pub search: String,
    pub replace: String,
    /// 大文字小文字を区別しない。全モードに効く。
    pub case_insensitive: bool,
    /// 置換文字列の `{counter}` の省略値（#1386）。
    pub counter: CounterDefaults,
}

/// パターンが不正でルールを構築できなかったことを表す。`message` はそのままユーザーへ
/// 見せる想定の 1 行メッセージ（プレビュー段階でのエラー表示・実行抑止に使う）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternError {
    pub message: String,
}

impl From<TemplateError> for PatternError {
    /// 置換文字列のテンプレート解析エラー（#2573）。文言の i18n 化は presentation 側の仕事。
    fn from(err: TemplateError) -> Self {
        PatternError {
            message: err.to_string(),
        }
    }
}

/// `regex::Error` の説明から、ユーザーに見せる 1 行を取り出す。
///
/// `regex` の構文エラーは
/// ```text
/// regex parse error:
///     a(
///     ^
/// error: unclosed group
/// ```
/// のような複数行で、最後の `error: ` 行だけが原因を端的に述べている。ダイアログの 1 行
/// ラベルに全文は載らないため、その行（無ければ全体を 1 行へ畳んだもの）を採る。
fn concise_regex_error(err: &regex::Error) -> String {
    let text = err.to_string();
    if let Some(line) = text
        .lines()
        .rev()
        .find_map(|l| l.trim_start().strip_prefix("error: "))
    {
        return line.to_string();
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 置換文字列の解釈方法。
///
/// どちらもメタデータトークン（#2573）を含みうるテンプレートで、トークンの値は項目ごとに
/// 展開する。`Expand` に入る値は `$` を `$$` へ退避するので、値がキャプチャ参照にならない。
enum Replacement {
    /// そのまま挿入する（`$` もリテラル）。固定文字列モード用。
    Literal(RenameTemplate),
    /// `$1` / `${name}` を展開する。正規表現モードと、リテラル部分の `*` / `?` を `${n}` へ
    /// 変換済みのワイルドカードモードで使う。
    Expand(RenameTemplate),
}

/// 正規表現による全置換ルール。ワイルドカードモードも変換後はこの実装に載る。
struct RegexReplace {
    re: regex::Regex,
    replacement: Replacement,
}

impl RenameRule for RegexReplace {
    fn apply(&self, input: &str, index: usize) -> String {
        self.apply_with(input, index, &TokenLookup::EMPTY)
            .unwrap_or_else(|_| input.to_string())
    }

    fn apply_with(
        &self,
        input: &str,
        _index: usize,
        meta: &TokenLookup<'_>,
    ) -> Result<String, TokenUnavailable> {
        // 一致しない項目は置換文字列を使わないので、トークンも引かない。引くと、値の無い項目が
        // 「変更なし」ではなく「値なし（スキップ）」と表示される。
        if !self.re.is_match(input) {
            return Ok(input.to_string());
        }
        Ok(match &self.replacement {
            Replacement::Literal(t) => {
                let s = t.expand(meta, ValueEscape::None)?;
                self.re.replace_all(input, regex::NoExpand(&s)).into_owned()
            }
            Replacement::Expand(t) => {
                let s = t.expand(meta, ValueEscape::Dollar)?;
                self.re.replace_all(input, s.as_str()).into_owned()
            }
        })
    }

    fn needs_scan(&self) -> bool {
        match &self.replacement {
            Replacement::Literal(t) | Replacement::Expand(t) => t.needs_scan(),
        }
    }

    fn needs_fs_times(&self) -> bool {
        match &self.replacement {
            Replacement::Literal(t) | Replacement::Expand(t) => t.needs_fs_times(),
        }
    }
}

/// 何も変えないルール。検索文字列が空のときに使う（全モード共通）。
struct IdentityRule;

impl RenameRule for IdentityRule {
    fn apply(&self, input: &str, _index: usize) -> String {
        input.to_string()
    }
}

/// ワイルドカードの置換文字列（のリテラル部分）を、[`wildcard_to_regex`] が作ったキャプチャを参照する
/// 展開用文字列へ変換する。
///
/// - `$` は `$$` へ退避する（利用者の `$` はリテラル。キャプチャ参照は `*` / `?` で書く）。
/// - `*` / `?` は出現順に `${1}`, `${2}`, … へ割り当てる。検索側のワイルドカード数
///   （`groups`）を超えた分は参照先が無いのでその文字自身をリテラルとして残す。
///
/// `used` は割り当て済みのワイルドカード数で、メタデータトークン（#2573）で区切られた複数の
/// リテラル部分の間でカウンタを共有するために外から渡す。
fn wildcard_text_to_expand(replacement: &str, groups: usize, used: &mut usize) -> String {
    let mut out = String::new();
    for c in replacement.chars() {
        match c {
            '$' => out.push_str("$$"),
            '*' | '?' if *used < groups => {
                *used += 1;
                out.push_str(&format!("${{{used}}}"));
            }
            other => out.push(other),
        }
    }
    out
}

/// 置換文字列をモードに応じたテンプレートとして解析する（#2573）。正規表現モードでは `${name}`
/// をキャプチャ参照として残し、`$1` 等の参照を区切りの明確な形へ正規化する
/// （[`RenameTemplate::parse_regex_replacement`]）。
///
/// [`build_replace_rule`] と、書式エラーを種類で拾いたい呼び出し側（ダイアログ）が同じ規則で
/// 解析するための共有点。
pub fn parse_replacement(mode: SearchMode, replace: &str) -> Result<RenameTemplate, TemplateError> {
    match mode {
        SearchMode::Regex => RenameTemplate::parse_regex_replacement(replace),
        SearchMode::Fixed | SearchMode::Wildcard => RenameTemplate::parse(replace),
    }
}

/// [`ReplaceSpec`] から検索置換ルールを構築する（#936）。
///
/// 検索文字列が空のときは全モードで無変換（従来の固定文字列置換の挙動を踏襲し、入力途中の
/// 空欄で名前が壊れないようにする）。固定文字列かつ大文字小文字を区別する組み合わせだけは
/// 正規表現エンジンを通さず [`FixedStringReplace`] をそのまま使う。
///
/// 不正な正規表現は `Err` を返す。呼び出し側（プレビュー UI）はこれを表示して実行を抑止する。
pub fn build_replace_rule(spec: &ReplaceSpec) -> Result<Box<dyn RenameRule>, PatternError> {
    if spec.search.is_empty() {
        return Ok(Box::new(IdentityRule));
    }
    let template = parse_replacement(spec.mode, &spec.replace)
        .map_err(PatternError::from)?
        .with_counter_defaults(spec.counter);
    // トークンを含まない置換文字列は、解析前の文字列と同じ意味なので従来の最適化を使う。
    if spec.mode == SearchMode::Fixed && !spec.case_insensitive && !template.has_tokens() {
        return Ok(Box::new(FixedStringReplace::new(
            spec.search.as_str(),
            spec.replace.as_str(),
        )));
    }

    let (pattern, replacement) = match spec.mode {
        SearchMode::Fixed => (regex::escape(&spec.search), Replacement::Literal(template)),
        SearchMode::Wildcard => {
            let (pattern, groups) = wildcard_to_regex(&spec.search);
            // リテラル部分だけを `*` / `?` → `${n}` へ変換する（カウンタは全部分で共有）。
            // トークンの値は展開時に `$` だけ退避され、`*` / `?` は変換されない。
            let mut used = 0usize;
            let converted =
                template.map_text(|text| wildcard_text_to_expand(text, groups, &mut used));
            (pattern, Replacement::Expand(converted))
        }
        SearchMode::Regex => (spec.search.clone(), Replacement::Expand(template)),
    };

    let re = regex::RegexBuilder::new(&pattern)
        .case_insensitive(spec.case_insensitive)
        .build()
        .map_err(|e| PatternError {
            message: concise_regex_error(&e),
        })?;
    Ok(Box::new(RegexReplace { re, replacement }))
}

/// 名前テンプレートの既定（#1386）。元の名前そのままで、何も変えない。
pub const DEFAULT_NAME_TEMPLATE: &str = "{name}";

/// 桁揃えの幅（#1386）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PadWidth {
    /// 桁揃えに入る名前（名前テンプレートと置換を通した後）の最大桁に合わせる。
    Auto,
    /// 指定の桁数。
    Fixed(usize),
}

/// 桁揃えの段の指定（#1386）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PadSpec {
    pub target: NumberTarget,
    pub width: PadWidth,
}

/// [`ComposedRule`] の入力一式（#1386）。ダイアログの各段と 1 対 1 に対応する。
#[derive(Clone, Debug)]
pub struct ComposeSpec {
    /// 名前テンプレート。空なら [`DEFAULT_NAME_TEMPLATE`] と同じ（何も変えない）——入力途中で
    /// 欄を空にした瞬間に全件が無効名にならないように。
    pub template: String,
    pub replace: ReplaceSpec,
    /// `{counter}` の省略値。名前テンプレートにも置換文字列にも効く。
    pub counter: CounterDefaults,
    /// `None` なら桁揃えしない。
    pub pad: Option<PadSpec>,
    /// `None` なら大文字小文字を変えない。
    pub case: Option<CaseMode>,
}

impl Default for ComposeSpec {
    fn default() -> Self {
        Self {
            template: DEFAULT_NAME_TEMPLATE.to_string(),
            replace: ReplaceSpec::default(),
            counter: CounterDefaults::default(),
            pad: None,
            case: None,
        }
    }
}

/// [`ComposedRule::build`] が組めなかった理由。文言の i18n は presentation 側の仕事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposeError {
    /// 名前テンプレート・置換文字列のトークンの書式が不正。
    Template(TemplateError),
    /// 検索パターンが不正（`regex` の説明の 1 行）。
    Pattern(String),
}

/// 名前テンプレート → 置換 → 桁揃え → 大文字小文字を、この順で同時に掛けるルール（#1386）。
///
/// 順は Total Commander の Multi-Rename Tool / Directory Opus の Advanced Rename と同じで、
/// 置換は名前テンプレートの結果を、桁揃えは置換の結果を見る。各段は既定で何もしない
/// （[`ComposeSpec::default`]）ので、1 つの段だけを使えば従来の排他の操作と同じ結果になる。
///
/// `{name}` / `{counter}` は、[`build_plan`] が渡す項目ではなくこのルールが受けた `input` /
/// `index` から引く。段の入力は前の段の出力なので、置換文字列の `{name}` も**元の名前**を指す。
pub struct ComposedRule {
    /// `None` なら何も変えない（[`DEFAULT_NAME_TEMPLATE`] と同じ）。
    template: Option<RenameTemplate>,
    replace: Box<dyn RenameRule>,
    pad: Option<PadNumbers>,
    case: Option<ConvertCase>,
}

impl ComposedRule {
    /// `spec` からルールを組む。
    ///
    /// 桁揃えの「自動」はバッチ全体の名前を見ないと幅が決まらないので、ここで `items` の全項目に
    /// 名前テンプレートと置換を掛け、その結果の最大桁で幅を確定する（[`RenameRule::apply`] は
    /// 1 件ずつしか見られない）。値の無い・読み込み中の項目は幅の計算から外す。`lookup` と
    /// `scope` は [`build_plan`] へ渡すものと同じにすること。
    pub fn build<'m>(
        spec: &ComposeSpec,
        items: &[(PathBuf, String)],
        scope: ExtensionScope,
        lookup: &dyn Fn(usize) -> TokenLookup<'m>,
    ) -> Result<Self, ComposeError> {
        let template = if spec.template.is_empty() || spec.template == DEFAULT_NAME_TEMPLATE {
            None
        } else {
            Some(
                RenameTemplate::parse(&spec.template)
                    .map_err(ComposeError::Template)?
                    .with_counter_defaults(spec.counter),
            )
        };
        // 置換文字列の書式エラーは、`build_replace_rule` の Err（正規表現の構文エラー）と混ざらない
        // よう先に解析して拾う。検索文字列が空のとき置換は何もしないので、書式も見ない。
        if !spec.replace.search.is_empty() {
            parse_replacement(spec.replace.mode, &spec.replace.replace)
                .map_err(ComposeError::Template)?;
        }
        let replace = build_replace_rule(&ReplaceSpec {
            counter: spec.counter,
            ..spec.replace.clone()
        })
        .map_err(|e| ComposeError::Pattern(e.message))?;
        let mut rule = Self {
            template,
            replace,
            pad: None,
            case: spec.case.map(|mode| ConvertCase { mode }),
        };
        rule.pad = spec.pad.map(|pad| PadNumbers {
            target: pad.target,
            width: match pad.width {
                PadWidth::Fixed(width) => width,
                PadWidth::Auto => rule.auto_pad_width(items, scope, lookup, pad.target),
            },
        });
        Ok(rule)
    }

    /// 桁揃えより前の段（名前テンプレート・置換）を全項目に掛け、その結果の最大桁を返す。
    /// 呼ぶ時点で `self.pad` と `self.case` は効いていてもよい——前の段だけを掛ける。
    fn auto_pad_width<'m>(
        &self,
        items: &[(PathBuf, String)],
        scope: ExtensionScope,
        lookup: &dyn Fn(usize) -> TokenLookup<'m>,
        target: NumberTarget,
    ) -> usize {
        let names: Vec<String> = items
            .iter()
            .enumerate()
            .filter_map(|(i, (_, name))| {
                let meta = item_lookup(lookup(i), name, scope, i);
                self.before_pad(scoped_part(name, scope), i, &meta).ok()
            })
            .collect();
        // 既に対象範囲で切り出した名前なので、さらに拡張子を外さない。
        auto_pad_width(
            names.iter().map(String::as_str),
            ExtensionScope::FullName,
            target,
        )
    }

    /// 名前テンプレートと置換だけを掛ける。
    fn before_pad(
        &self,
        input: &str,
        index: usize,
        meta: &TokenLookup<'_>,
    ) -> Result<String, TokenUnavailable> {
        // `{name}` / `{counter}` はこのルールが受けた名前と順序から引く。拡張子だけは
        // [`build_plan`] が渡す項目にしか無い（`input` は拡張子を外した後でありうる）。
        let meta = meta.with_item(ItemContext {
            original: input,
            ext: meta.item.map_or("", |item| item.ext),
            index,
        });
        let named = match &self.template {
            Some(template) => template.expand(&meta, ValueEscape::None)?,
            None => input.to_string(),
        };
        self.replace.apply_with(&named, index, &meta)
    }
}

impl RenameRule for ComposedRule {
    fn apply(&self, input: &str, index: usize) -> String {
        self.apply_with(input, index, &TokenLookup::EMPTY)
            .unwrap_or_else(|_| input.to_string())
    }

    fn apply_with(
        &self,
        input: &str,
        index: usize,
        meta: &TokenLookup<'_>,
    ) -> Result<String, TokenUnavailable> {
        let mut name = self.before_pad(input, index, meta)?;
        if let Some(pad) = &self.pad {
            name = pad.apply(&name, index);
        }
        if let Some(case) = &self.case {
            name = case.apply(&name, index);
        }
        Ok(name)
    }

    fn needs_scan(&self) -> bool {
        self.template
            .as_ref()
            .is_some_and(RenameTemplate::needs_scan)
            || self.replace.needs_scan()
    }

    fn needs_fs_times(&self) -> bool {
        self.template
            .as_ref()
            .is_some_and(RenameTemplate::needs_fs_times)
            || self.replace.needs_fs_times()
    }
}

/// `base` に項目そのもの（`{name}` / `{ext}` / `{counter}` の出所, #1386）を足す。`original` は
/// `scope` で切り出した旧名、`ext` は旧名の拡張子（`.` 付き）。
fn item_lookup<'x>(
    base: TokenLookup<'x>,
    old_name: &'x str,
    scope: ExtensionScope,
    index: usize,
) -> TokenLookup<'x> {
    base.with_item(ItemContext {
        original: scoped_part(old_name, scope),
        ext: split_stem_ext(old_name).1,
        index,
    })
}

/// ゼロ埋め桁数の上限（[`PadNumbers`] と `{counter}` 共通）。
///
/// ゼロ埋めは指定桁数ぶんの文字を実際に確保するため、上限が無いと呼び出し側が
/// `usize::MAX` 相当を渡しただけでメモリを食い潰す。UI 側でも入力を制限しているが、
/// application は presentation に依存しない層なので、ここでも頭打ちにしておく
/// （`start`/`step` を `saturating_*` で守っているのと同じ趣旨）。
/// ファイル名に現実的な桁数として 32 を採る。
pub const MAX_ZERO_PAD_WIDTH: usize = 32;

/// 名前の中に数値が複数あるとき、桁揃えの対象をどれにするか（#937）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NumberTarget {
    /// 全ての数値。
    All,
    /// 先頭（左端）の数値のみ。
    First,
    /// 末尾（右端）の数値のみ。
    Last,
    /// 左から n 番目の数値のみ（**1 始まり**）。`0` や範囲外は対象なし。
    Nth(usize),
}

/// 既存の名前に含まれる数値の桁をゼロパディングで揃えるルール（#937）。
///
/// 対象の数字列を「**先頭ゼロを落として `width` までゼロ埋め**」で正規化する
/// （`img1` → `img01`、`img007` を `width = 2` なら `img07`）。`width` 以上の桁を持つ数値は
/// 切り詰めず、そのまま残す。`width == 0` は無変換。
///
/// 数値としてパースせず文字列のまま扱うのは、`u64` に収まらない長さの数字列
/// （`20250722123456789012345`）で桁が壊れるのを避けるため。
pub struct PadNumbers {
    pub target: NumberTarget,
    pub width: usize,
}

/// 文字列中の ASCII 数字の連なりをバイト範囲で列挙する。
///
/// ASCII 数字は UTF-8 で 1 バイトなので、返す範囲は常に文字境界に一致する
/// （マルチバイト文字の途中を指すことはない）。
fn digit_runs(s: &str) -> Vec<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            runs.push((start, i));
        } else {
            i += 1;
        }
    }
    runs
}

/// 数字列から先頭ゼロを除いた「有効桁」の部分を返す。全て `0` なら `"0"`。
fn significant_digits(digits: &str) -> &str {
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() { "0" } else { trimmed }
}

/// [`NumberTarget`] が選ぶ数字ランの添字を返す。対象が無ければ空。
fn selected_runs(run_count: usize, target: NumberTarget) -> Vec<usize> {
    if run_count == 0 {
        return Vec::new();
    }
    match target {
        NumberTarget::All => (0..run_count).collect(),
        NumberTarget::First => vec![0],
        NumberTarget::Last => vec![run_count - 1],
        // Nth は 1 始まり。0 と範囲外は対象なし。
        NumberTarget::Nth(n) if n >= 1 && n <= run_count => vec![n - 1],
        NumberTarget::Nth(_) => Vec::new(),
    }
}

impl RenameRule for PadNumbers {
    fn apply(&self, input: &str, _index: usize) -> String {
        let width = self.width.min(MAX_ZERO_PAD_WIDTH);
        if width == 0 {
            return input.to_string();
        }
        let runs = digit_runs(input);
        let targets = selected_runs(runs.len(), self.target);
        if targets.is_empty() {
            return input.to_string();
        }
        let mut out = String::with_capacity(input.len());
        let mut cursor = 0;
        for idx in targets {
            let (start, end) = runs[idx];
            out.push_str(&input[cursor..start]);
            let sig = significant_digits(&input[start..end]);
            for _ in sig.len()..width {
                out.push('0');
            }
            out.push_str(sig);
            cursor = end;
        }
        out.push_str(&input[cursor..]);
        out
    }
}

/// 大文字小文字変換の種類（#938）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CaseMode {
    /// すべて大文字。
    #[default]
    Upper,
    /// すべて小文字。
    Lower,
    /// 単語の先頭だけ大文字、残りは小文字。
    Title,
}

/// 大文字小文字を変換するルール（#938）。
///
/// 変換は Unicode 対応の [`str::to_uppercase`] / [`str::to_lowercase`] に委ねる。1 文字が
/// 複数文字へ展開される場合（`ß` → `SS`）もそのまま通し、長さが変わることを許容する
/// （ファイル名として妥当なら [`build_plan`] が通し、そうでなければ衝突として弾かれる）。
///
/// [`CaseMode::Title`] は「**英数字の連なりが 1 単語**」と定義する（[`char::is_alphanumeric`]）。
/// `my_file-name 2nd.txt` → `My_File-Name 2nd`（`2` の直後の `n` は同じ単語なので小文字のまま）。
/// 区切り記号を列挙する方式ではなく英数字の側を定義することで、`_`・`-`・空白・記号のいずれでも
/// 同じ規則で切れる。例外は語中のアポストロフィだけで、両隣が英数字なら単語をまたぐ
/// （`john's` → `John's`。これが無いと `John'S` になる）。裏返しに `o'brien` は `O'brien` に
/// しかならないが、人名だけを大文字化するには辞書が要るため、誤変換が目立つ所有格・短縮形の側を採る。
pub struct ConvertCase {
    pub mode: CaseMode,
}

impl RenameRule for ConvertCase {
    fn apply(&self, input: &str, _index: usize) -> String {
        match self.mode {
            CaseMode::Upper => input.to_uppercase(),
            CaseMode::Lower => input.to_lowercase(),
            CaseMode::Title => to_title_case(input),
        }
    }
}

/// 単語頭のみ大文字・残りは小文字へ変換する（[`CaseMode::Title`]）。
///
/// 小文字化は 1 文字ずつではなく**単語全体を** [`str::to_lowercase`] に通す。[`char::to_lowercase`] は
/// 文脈非依存でギリシャ語の語末シグマを扱えず、`ΟΔΟΣ` が `Οδοσ`（正しくは `Οδος`）になって
/// [`CaseMode::Lower`] の結果と食い違うため。「先頭を除いた残り」を小文字化するのでも不十分で、
/// `ΑΣ` のような 2 文字語では Σ の直前に文字が無くなり語末条件が成立しない。
///
/// 先頭の大文字化は、小文字化した結果からではなく**元の 1 文字**から作る。`İ`(U+0130) は小文字化で
/// `i` + U+0307 の 2 文字へ伸びる唯一の文字で、そこから大文字へ戻すと `İ` ではなく `I` + U+0307 に
/// なる。見た目は同じでもこの結合文字は次の変換で単語区切りとして読まれ、もう一度タイトルケースを
/// 掛けると `İstanbul` → `İStanbul` と割れてしまう（冪等でなくなる）。語中の `İ` は小文字化で
/// 分解されたまま残るため、[`COMBINING_DOT_ABOVE`] を単語の一部として扱って同じ割れ方を塞ぐ
/// （`ŞEHİR` → `Şehi̇r` が再変換で `Şehi̇R` にならない）。
///
/// 既知の制限:
/// - 結合文字（NFD の `e` + U+0301 など）は [`char::is_alphanumeric`] が false なので区切り扱いに
///   なり、`école` が NFD のままだと `ÉCole` になる。std だけでは Unicode の Mark カテゴリを判定
///   できず、専用クレートを足す価値がこの頻度に見合わないため未対応とする（Windows のファイル名は
///   通常 NFC で、[`CaseMode::Upper`] / [`CaseMode::Lower`] は影響を受けない）。
/// - 語頭には Uppercase_Mapping（[`char::to_uppercase`]）を使う。std に Titlecase_Mapping が無い
///   ためで、両者が異なる 98 文字（`ß` → `SS`／正しくは `Ss`、`ǰ` → `J` + U+030C 等）では 1 回目の
///   出力が Unicode 既定のタイトルケースと異なり、再変換でも安定しない。いずれもドイツ語・
///   ギリシャ語の綴り規則上、語頭には現れない文字。
fn to_title_case(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_alphanumeric() {
            // 単語の外（区切り記号）。大小を持たないのでそのまま通す。
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < chars.len()
            && (chars[i].is_alphanumeric()
                || is_word_apostrophe(&chars, i)
                || chars[i] == COMBINING_DOT_ABOVE)
        {
            i += 1;
        }
        // `chars[start]` は単語の先頭 1 文字。上のループは英数字でしか単語を開始しないので必ずある。
        let first = chars[start];
        let lowered = chars[start..i].iter().collect::<String>().to_lowercase();
        out.extend(first.to_uppercase());
        // 小文字化された先頭文字が占める分だけ読み飛ばして残りを繋ぐ。単語の先頭には「直前の
        // cased 文字」が無く語末シグマの条件も絡まないので、`lowered` の頭は必ず
        // `first.to_lowercase()` と一致する。
        out.extend(lowered.chars().skip(first.to_lowercase().count()));
    }
    out
}

/// 結合文字 COMBINING DOT ABOVE。[`str::to_lowercase`] が結合文字を生むのは `İ`(U+0130) →
/// `i` + この文字だけなので、単語の一部として扱う対象もこれだけでよい（[`to_title_case`] が
/// 自分の出力を再入力されたときに単語を割らないための最小限の例外）。
const COMBINING_DOT_ABOVE: char = '\u{307}';

/// `chars[i]` が語中のアポストロフィか（両隣が英数字）。`john's` を 1 単語として扱うための例外。
/// タイプライター用の `'` と、テキストからコピーされがちな約物 `’` の双方を見る。
fn is_word_apostrophe(chars: &[char], i: usize) -> bool {
    matches!(chars[i], '\'' | '\u{2019}')
        && i > 0
        && chars[i - 1].is_alphanumeric()
        && chars.get(i + 1).is_some_and(|c| c.is_alphanumeric())
}

/// ルールが実際に見る範囲（[`ExtensionScope`] で切り出した部分）を返す。
fn scoped_part(name: &str, scope: ExtensionScope) -> &str {
    match scope {
        ExtensionScope::FullName => name,
        ExtensionScope::Stem => split_stem_ext(name).0,
    }
}

/// 「バッチ内の最大桁に自動で合わせる」ための桁数を求める（#937）。
///
/// [`RenameRule::apply`] は 1 件ずつしか見られないため、バッチ全体を要する自動桁揃えは
/// **ルールを組み立てる前に**この関数で幅を確定し、[`PadNumbers`] の `width` へ渡す。
/// トレイトに「事前にバッチ全体を渡す」段階を足すと他ルール（#936/#938）へ波及するため、
/// 呼び出し側の 1 パスに寄せている。
///
/// 返すのは対象数値の**有効桁（先頭ゼロを除いた桁数）の最大**。対象の数値が 1 つも無ければ
/// `0`（＝[`PadNumbers`] は無変換）。
///
/// 見るのは名前だけ。呼び出し元は [`ComposedRule`] で、名前テンプレートと置換を掛けた後の
/// 中間名を（既に対象範囲で切り出してあるので）`ExtensionScope::FullName` として渡す。
pub fn auto_pad_width<'a, I>(names: I, scope: ExtensionScope, target: NumberTarget) -> usize
where
    I: IntoIterator<Item = &'a str>,
{
    names
        .into_iter()
        .flat_map(|name| {
            let part = scoped_part(name, scope);
            let runs = digit_runs(part);
            selected_runs(runs.len(), target)
                .into_iter()
                .map(move |idx| {
                    let (start, end) = runs[idx];
                    significant_digits(&part[start..end]).len()
                })
                .collect::<Vec<_>>()
        })
        .max()
        .unwrap_or(0)
}

/// ルールを名前のどの範囲に適用するか（拡張子の扱い）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExtensionScope {
    /// 拡張子を除く名前部のみに適用する（`a.txt` の `a`）。変換後に拡張子を再結合する。
    Stem,
    /// 拡張子を含む名前全体に適用する。
    FullName,
}

/// 生成名が実行に適さない理由。プレビュー UI（#935）が赤字表示・実行可否判定に使う。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConflictKind {
    /// 同一バッチ内で新名が他項目と重複する。
    DuplicateInBatch,
    /// 既存のファイル/フォルダー（自分自身を除く）と衝突する。
    ExistsOnDisk,
    /// 空・不正文字・予約名等でファイル名として無効。
    Invalid,
}

/// プラン 1 項目の状態。
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum EntryStatus {
    /// 実行対象（衝突なし・名前が変化する）。
    Ok,
    /// 変化なし（新名 == 旧名）。実行しない。
    Unchanged,
    /// 衝突あり。実行しない。
    Conflict(ConflictKind),
    /// メタデータの読み込みが未完了でトークンを展開できない（#2573）。実行しない。
    /// 呼び出し側は [`RenamePlan::has_pending`] で実行そのものを止める。
    Pending,
    /// トークンの参照先に値が無いのでこの項目だけスキップする（#2573）。実行しない。
    /// 衝突ではないので [`RenamePlan::has_conflicts`] には数えず、実行は止めない。
    MissingValue,
}

/// プラン 1 項目。`old_path`/`old_name` は入力、`new_name`/`new_path` は算出結果。
#[derive(Clone, Debug)]
pub struct RenamePlanEntry {
    pub old_path: PathBuf,
    pub old_name: String,
    pub new_name: String,
    pub new_path: PathBuf,
    pub status: EntryStatus,
}

impl RenamePlanEntry {
    /// 実行対象（`Ok`）か。
    pub fn is_applicable(&self) -> bool {
        self.status == EntryStatus::Ok
    }
}

/// 一括リネームのプラン。入力と同順の [`RenamePlanEntry`] 列。
#[derive(Clone, Debug, Default)]
pub struct RenamePlan {
    pub entries: Vec<RenamePlanEntry>,
}

impl RenamePlan {
    /// 実行対象（`Ok`）項目のイテレータ。
    pub fn applicable(&self) -> impl Iterator<Item = &RenamePlanEntry> {
        self.entries.iter().filter(|e| e.is_applicable())
    }

    /// 1 件でも衝突があるか（プレビュー UI の実行可否判定に使う）。
    pub fn has_conflicts(&self) -> bool {
        self.entries
            .iter()
            .any(|e| matches!(e.status, EntryStatus::Conflict(_)))
    }

    /// 実行対象が 1 件以上あるか。
    pub fn has_applicable(&self) -> bool {
        self.entries.iter().any(|e| e.is_applicable())
    }

    /// メタデータの読み込み待ちの項目が 1 件でもあるか（#2573）。あるうちは実行しない。
    pub fn has_pending(&self) -> bool {
        self.entries
            .iter()
            .any(|e| e.status == EntryStatus::Pending)
    }

    /// 値が無くスキップされる項目の数（#2573）。
    pub fn skipped_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.status == EntryStatus::MissingValue)
            .count()
    }
}

/// ルールとスコープから 1 項目の新名を算出する。トークンを展開できなければ理由を返す。
fn compute_new_name(
    rule: &dyn RenameRule,
    old_name: &str,
    scope: ExtensionScope,
    index: usize,
    meta: &TokenLookup<'_>,
) -> Result<String, TokenUnavailable> {
    match scope {
        ExtensionScope::FullName => rule.apply_with(old_name, index, meta),
        ExtensionScope::Stem => {
            let (stem, ext) = split_stem_ext(old_name);
            Ok(format!("{}{}", rule.apply_with(stem, index, meta)?, ext))
        }
    }
}

/// 旧パスと新名から新パスを算出する。階層パス FS は親配下の新名、親を持たない
/// （ルート直下等）場合は新名そのもの。
fn compute_new_path(old_path: &Path, new_name: &str) -> PathBuf {
    match old_path.parent() {
        Some(parent) => parent.join(new_name),
        None => PathBuf::from(new_name),
    }
}

/// ファイル名として無効か（Windows）。空・`.`/`..`・不正文字・末尾スペース/ドット。
fn is_invalid_name(name: &str) -> bool {
    name.is_empty()
        || name == "."
        || name == ".."
        || name
            .chars()
            .any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        || name.ends_with(' ')
        || name.ends_with('.')
}

/// 選択項目とルールから [`RenamePlan`] を算出する純粋関数。
///
/// `items` は `(旧パス, 旧名)` の列。`exists` は「そのパスが既に FS 上に存在するか」を返す
/// クロージャで、既存ファイル衝突検出に使う（テストは任意集合、presentation は
/// ディレクトリ列挙のスナップショットか `fs.exists`）。
///
/// `case` は対象 FS の大小区別（[`FileSystem::name_equivalence`]）。バッチ内重複・既存衝突・
/// 「自分自身への改名か」の判定はすべて [`NameEquivalence::key`] のキーで行うため、
/// 区別する FS では `readme.txt` → `README.TXT` が別パスとして扱われ、既存衝突の検査対象に
/// なる（#970）。`exists` を集合引きで組む呼び出し側は、その集合も**同じ `case`** で正規化
/// すること。ずれると大小違いの既存ファイルを取りこぼす。
///
/// 衝突検出は保守的に行う:
/// - **[`ConflictKind::Invalid`]**: 生成名が無効。
/// - **[`ConflictKind::DuplicateInBatch`]**: 生成名がバッチ内の他項目の新パス（変化なし項目が
///   留まる位置も含む）と重複する。
/// - **[`ConflictKind::ExistsOnDisk`]**: 生成名が自分以外の既存 FS 上パスと衝突する。バッチ内で
///   移動して空くはずの位置も衝突扱いとする（A↔B のスワップ等を安全側で弾く）。真の入れ替えは
///   一時名を要し本 P0 の非スコープ。
///
/// `lookup` は項目の添字（`items` の添字）からトークン値の引き当て口を返す（#2573 / #1370）。
/// 所在の名前（`{parent}`）は背景読み取りを待たずに引けるので、ルールが読み取りを要るか
/// （[`RenameRule::needs_scan`]）に関わらず全項目で呼ぶ——引き当て自体は安い。項目そのもの
/// （`{name}` / `{ext}` / `{counter}` の出所, #1386）は返った引き当て口へここで足す。トークンを展開できない
/// 項目は新名＝旧名のまま [`EntryStatus::Pending`]（読み込み未完了。`Pending` が優先）または
/// [`EntryStatus::MissingValue`]（値なし。その項目だけスキップ）になり、元の位置に留まるものとして
/// バッチ内重複の判定に数える。
pub fn build_plan<'m, E>(
    items: &[(PathBuf, String)],
    rule: &dyn RenameRule,
    scope: ExtensionScope,
    case: NameEquivalence,
    exists: E,
    lookup: &dyn Fn(usize) -> TokenLookup<'m>,
) -> RenamePlan
where
    E: Fn(&Path) -> bool,
{
    // 1st pass: 新名・新パス・暫定 status（Invalid / Unchanged / Ok / Pending / MissingValue）
    // を算出する。
    let mut entries: Vec<RenamePlanEntry> = items
        .iter()
        .enumerate()
        .map(|(i, (old_path, old_name))| {
            let meta = item_lookup(lookup(i), old_name, scope, i);
            let (new_name, status) = match compute_new_name(rule, old_name, scope, i, &meta) {
                Ok(new_name) => {
                    let status = if is_invalid_name(&new_name) {
                        EntryStatus::Conflict(ConflictKind::Invalid)
                    } else if &new_name == old_name {
                        EntryStatus::Unchanged
                    } else {
                        EntryStatus::Ok
                    };
                    (new_name, status)
                }
                Err(TokenUnavailable::Pending) => (old_name.clone(), EntryStatus::Pending),
                Err(TokenUnavailable::Missing) => (old_name.clone(), EntryStatus::MissingValue),
            };
            let new_path = match status {
                EntryStatus::Pending | EntryStatus::MissingValue => old_path.clone(),
                _ => compute_new_path(old_path, &new_name),
            };
            RenamePlanEntry {
                old_path: old_path.clone(),
                old_name: old_name.clone(),
                new_name,
                new_path,
                status,
            }
        })
        .collect();

    // 2nd pass: バッチ内重複。Ok/Unchanged/Pending/MissingValue の新パスを数え、2 件以上共有する
    // Ok を DuplicateInBatch とする（Unchanged とスキップ項目はその場に留まる既存位置なので、
    // そこへ改名する Ok は衝突とみなす）。
    let mut counts: HashMap<String, usize> = HashMap::new();
    for e in &entries {
        if matches!(
            e.status,
            EntryStatus::Ok
                | EntryStatus::Unchanged
                | EntryStatus::Pending
                | EntryStatus::MissingValue
        ) {
            *counts.entry(case.key(&e.new_path)).or_insert(0) += 1;
        }
    }
    for e in entries.iter_mut() {
        if e.status == EntryStatus::Ok
            && counts.get(&case.key(&e.new_path)).copied().unwrap_or(0) > 1
        {
            e.status = EntryStatus::Conflict(ConflictKind::DuplicateInBatch);
        }
    }

    // 3rd pass: 既存ディスク衝突。自分自身（無変化の位置）を除く既存パスと衝突する Ok を弾く。
    // 大小を区別する FS では「大小のみ違う新名」は自分自身ではないため、ここで exists の
    // 検査対象に入る（#970）。
    for e in entries.iter_mut() {
        if e.status == EntryStatus::Ok
            && case.key(&e.new_path) != case.key(&e.old_path)
            && exists(&e.new_path)
        {
            e.status = EntryStatus::Conflict(ConflictKind::ExistsOnDisk);
        }
    }

    RenamePlan { entries }
}

/// 実行に成功した 1 件の rename（前向き情報を保持し Undo/Redo 双方へ使う）。
#[derive(Clone, Debug)]
pub struct RenamedEntry {
    pub old_path: PathBuf,
    pub old_name: String,
    pub new_path: PathBuf,
    pub new_name: String,
}

/// 一括リネームの逆操作リスト（1 バッチ = 1 Undo 単位）。実行に成功した各 rename を
/// 前向き順で保持し、まとめて 1 操作として戻せる。#935 が `OperationRecord` 化して Undo
/// スタックへ積む際にこの情報を流用する。部分失敗時も成功分だけを保持する（#544）。
#[derive(Clone, Debug, Default)]
pub struct BatchRenameUndo {
    pub entries: Vec<RenamedEntry>,
}

impl BatchRenameUndo {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 逆操作（Undo）を FS へ適用する: `new_path → old_name` を**逆順**に実行する。
    /// 途中失敗しても残りを試み、最初のエラーを返す（best-effort）。テストが 1 バッチ一括 Undo の
    /// 検証に使う。
    ///
    /// **本番の Undo の代わりに使わない。** 本番は [`to_undo_plan`] を
    /// [`RenameIntent::RestoreName`] で [`apply_plan`] へ流す（#2366）。こちらは `rename`（前向きの
    /// 検証）を呼ぶので、ローカル FS では異常名（`dot.`）を直した改名を戻せない。
    ///
    /// [`to_undo_plan`]: Self::to_undo_plan
    /// [`RenameIntent::RestoreName`]: crate::domain::file_system::RenameIntent::RestoreName
    pub fn apply_undo(&self, fs: &Arc<dyn FileSystem>) -> Result<(), AppError> {
        let w = fs.as_writable().ok_or_else(unsupported_write_err)?;
        let mut first_err = None;
        for e in self.entries.iter().rev() {
            if let Err(err) = w.rename(&e.new_path, &e.old_name, None) {
                first_err.get_or_insert(err);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// 逆操作（Undo）を [`RenamePlan`] として表現する（#935）。
    ///
    /// 各項目を「`new_path` を `old_name` へ戻す」1 件の実行対象エントリへ写し、[`apply_undo`]
    /// と同じ**逆順**で並べる。UI 側（Undo スタック）が専用ジョブを追加せず既存の
    /// `request_batch_rename` へそのまま投入できるようにするためのアダプタ。
    ///
    /// 全エントリを [`EntryStatus::Ok`] とするのは、この逆操作が「衝突検出を通過した前向き
    /// 操作の実績」から作られるため。前向きが成功した時点で旧名の位置は空いており、再判定は要らない。
    ///
    /// [`apply_undo`]: Self::apply_undo
    pub fn to_undo_plan(&self) -> RenamePlan {
        RenamePlan {
            entries: self
                .entries
                .iter()
                .rev()
                .map(|e| RenamePlanEntry {
                    old_path: e.new_path.clone(),
                    old_name: e.new_name.clone(),
                    new_name: e.old_name.clone(),
                    new_path: e.old_path.clone(),
                    status: EntryStatus::Ok,
                })
                .collect(),
        }
    }

    /// 再適用（Redo）を [`RenamePlan`] として表現する（#935）。[`to_undo_plan`] と対称で、
    /// 「`old_path` を `new_name` へ」を**前向き順**に並べる。
    ///
    /// [`to_undo_plan`]: Self::to_undo_plan
    pub fn to_redo_plan(&self) -> RenamePlan {
        RenamePlan {
            entries: self
                .entries
                .iter()
                .map(|e| RenamePlanEntry {
                    old_path: e.old_path.clone(),
                    old_name: e.old_name.clone(),
                    new_name: e.new_name.clone(),
                    new_path: e.new_path.clone(),
                    status: EntryStatus::Ok,
                })
                .collect(),
        }
    }

    /// 再適用（Redo）を FS へ適用する: `old_path → new_name` を**前向き順**に実行する。
    pub fn apply_redo(&self, fs: &Arc<dyn FileSystem>) -> Result<(), AppError> {
        let w = fs.as_writable().ok_or_else(unsupported_write_err)?;
        let mut first_err = None;
        for e in &self.entries {
            if let Err(err) = w.rename(&e.old_path, &e.new_name, None) {
                first_err.get_or_insert(err);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// 一括リネーム実行の結果。
pub struct BatchRenameOutcome {
    /// 成功した rename の逆操作リスト（1 バッチ = 1 Undo 単位。部分失敗でも成功分を保持）。
    pub undo: BatchRenameUndo,
    /// 最初に発生したエラー（部分失敗）。全件成功なら `None`。
    pub error: Option<AppError>,
}

impl BatchRenameOutcome {
    /// リネームに成功した件数。
    pub fn renamed_count(&self) -> usize {
        self.undo.len()
    }

    /// エラーなく完了したか。
    pub fn is_full_success(&self) -> bool {
        self.error.is_none()
    }
}

/// プランの実行対象（`Ok`）項目を [`WritableFileSystem::rename_batch`] へ**まとめて 1 回**渡して
/// 改名する（#2346）。改名できた項目だけを `undo` に残し、最初のエラーを載せて返す（自動
/// ロールバックはせず、成功分を手動 Undo できる状態にする。#544 踏襲）。`cancel` が立つと
/// `OperationCancelled` を載せて止まる。
///
/// **まとめて渡す理由**: 項目ごとに改名すると、管理者の権限が要る場所ではシェルの確認と UAC が
/// 項目数だけ出る。ローカル FS は 1 本のシェル操作にまとめるので確認は 1 回で済む。`owner` はその
/// 確認ダイアログの親窓（無いと確認が親なしで出る）。
///
/// **失敗時の止まり方は FS しだい。** 既定実装は最初の失敗で停止するが、ローカル FS は利用者の
/// 選択（スキップ / 続行）でシェルが残りを続けるので、失敗のあとに成功した項目も `undo` に載る。
/// どちらでも `undo` は**実際に改名できた項目だけ**（`rename_batch` が返す添字）から plan 順に組む
/// ——プランで衝突を除外済みなので、順序に依存する中間状態は無い。
///
/// `progress` は進捗通知。UI 側のキャンセルボタンは進捗ダイアログ上にあり、そのダイアログは
/// 進捗通知を受けて初めて生成されるため、**これを通知しないと `cancel` を立てる手段がユーザーに
/// 無い**（大量件数の一括リネームが中断不能になる）。開始時に `processed_items == 0` で 1 度
/// 通知してダイアログを用意させ、以降は FS が完了件数を送る。
///
/// `intent` は新しい名前の検証の厳しさ（#2366）。Undo / Redo の逆プランで改名前の名前へ戻す
/// ときは `RestoreName`、利用者がこれから作る名前なら `NewName`。
///
/// [`WritableFileSystem::rename_batch`]: crate::domain::file_system::WritableFileSystem::rename_batch
pub fn apply_plan(
    fs: &Arc<dyn FileSystem>,
    plan: &RenamePlan,
    intent: crate::domain::file_system::RenameIntent,
    owner: Option<isize>,
    cancel: Option<&AtomicBool>,
    progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
) -> BatchRenameOutcome {
    let mut undo = BatchRenameUndo::default();
    let writable = match fs.as_writable() {
        Some(w) => w,
        None => {
            return BatchRenameOutcome {
                undo,
                error: Some(unsupported_write_err()),
            };
        }
    };
    let applicable: Vec<&RenamePlanEntry> = plan.applicable().collect();
    // 実処理前に 1 度通知し、進捗ダイアログを生成させる（`processed_items == 0` の間は
    // 表示されないため、一瞬で終わるバッチでダイアログがちらつくことはない）。
    if let Some(p) = progress {
        p(ProgressInfo {
            total_items: applicable.len(),
            processed_items: 0,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: String::new(),
            byte_scope: ByteProgressScope::Item,
        });
    }

    let items: Vec<(PathBuf, String)> = applicable
        .iter()
        .map(|e| (e.old_path.clone(), e.new_name.clone()))
        .collect();
    let outcome = writable.rename_batch(&items, intent, owner, cancel, progress);
    // 添字は昇順の約束だが、FS 実装に依存して順序を崩さないよう plan 順へ揃える。
    let mut renamed = outcome.renamed;
    renamed.sort_unstable();
    renamed.dedup();
    for index in renamed {
        let Some(e) = applicable.get(index) else {
            continue;
        };
        // FS が実際の宛先を知っていれば（衝突回避でシェルが付けた名前。#2353）それを記録する。
        // 計画上のパスで Undo すると、衝突した他人のファイルを改名してしまう。
        let (new_path, new_name) = match outcome.actual_paths.get(&index) {
            Some(actual) => (
                actual.clone(),
                actual
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| e.new_name.clone()),
            ),
            None => (e.new_path.clone(), e.new_name.clone()),
        };
        undo.entries.push(RenamedEntry {
            old_path: e.old_path.clone(),
            old_name: e.old_name.clone(),
            new_path,
            new_name,
        });
    }
    BatchRenameOutcome {
        undo,
        error: outcome.error,
    }
}

fn unsupported_write_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support write operations",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::RenameIntent;
    use crate::tests::mocks::file_system_mock::{CallLog, MockFileSystem};

    fn items(pairs: &[(&str, &str)]) -> Vec<(PathBuf, String)> {
        pairs
            .iter()
            .map(|(p, n)| (PathBuf::from(p), n.to_string()))
            .collect()
    }

    /// 大小非区別（Windows ローカル FS 相当）でプランを組む。大半のテストはこの前提なので、
    /// 能力を明示したい #970 系のテストだけが [`build_plan`] を直接呼ぶ。
    fn plan_ci<E>(
        items: &[(PathBuf, String)],
        rule: &dyn RenameRule,
        scope: ExtensionScope,
        exists: E,
    ) -> RenamePlan
    where
        E: Fn(&Path) -> bool,
    {
        build_plan(
            items,
            rule,
            scope,
            NameEquivalence::IgnoreCase,
            exists,
            &|_| TokenLookup::EMPTY,
        )
    }

    // ---- RenameRule / FixedStringReplace ----

    #[test]
    fn fixed_replace_replaces_all_occurrences() {
        let rule = FixedStringReplace::new("a", "X");
        assert_eq!(rule.apply("banana", 0), "bXnXnX");
    }

    #[test]
    fn fixed_replace_empty_search_is_identity() {
        let rule = FixedStringReplace::new("", "X");
        assert_eq!(rule.apply("banana", 0), "banana");
    }

    #[test]
    fn fixed_replace_is_case_sensitive() {
        let rule = FixedStringReplace::new("IMG", "photo");
        assert_eq!(rule.apply("IMG_img.jpg", 0), "photo_img.jpg");
    }

    // ---- build_replace_rule: モード切替（#936） ----

    fn spec(mode: SearchMode, search: &str, replace: &str, ci: bool) -> ReplaceSpec {
        ReplaceSpec {
            mode,
            search: search.to_string(),
            replace: replace.to_string(),
            case_insensitive: ci,
            ..ReplaceSpec::default()
        }
    }

    /// `build_replace_rule` を通して 1 件の名前を変換する（index は 0 固定）。
    fn rename_with(spec: &ReplaceSpec, input: &str) -> String {
        build_replace_rule(spec)
            .expect("valid pattern")
            .apply(input, 0)
    }

    #[test]
    fn empty_search_is_identity_in_every_mode() {
        for mode in [SearchMode::Fixed, SearchMode::Wildcard, SearchMode::Regex] {
            assert_eq!(rename_with(&spec(mode, "", "X", false), "banana"), "banana");
            assert_eq!(rename_with(&spec(mode, "", "X", true), "banana"), "banana");
        }
    }

    #[test]
    fn fixed_mode_ignores_case_when_requested() {
        // 区別あり: 大文字の IMG だけ置換。
        assert_eq!(
            rename_with(&spec(SearchMode::Fixed, "IMG", "photo", false), "IMG_img"),
            "photo_img"
        );
        // 区別なし: 両方置換。
        assert_eq!(
            rename_with(&spec(SearchMode::Fixed, "IMG", "photo", true), "IMG_img"),
            "photo_photo"
        );
    }

    /// 固定文字列モードでは検索も置換も literal。正規表現メタ文字やキャプチャ参照記法が
    /// 混ざっても、その文字自身として扱う（大小無視で内部的に正規表現へ載せても同じ）。
    #[test]
    fn fixed_mode_treats_metacharacters_literally() {
        assert_eq!(
            rename_with(&spec(SearchMode::Fixed, "a.c", "X", true), "a.c abc"),
            "X abc"
        );
        assert_eq!(
            rename_with(&spec(SearchMode::Fixed, "AB", "$1", true), "ab"),
            "$1"
        );
    }

    // ---- ワイルドカード ----

    #[test]
    fn wildcard_maps_stars_positionally() {
        // DOS の `ren IMG_* photo_*` と同じ感覚。
        assert_eq!(
            rename_with(
                &spec(SearchMode::Wildcard, "IMG_*", "photo_*", false),
                "IMG_001"
            ),
            "photo_001"
        );
    }

    #[test]
    fn wildcard_maps_multiple_wildcards_in_order() {
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "*_*", "*-*", false), "a_b"),
            "a-b"
        );
        // 置換側で順序を入れ替えることはできない（出現順に対応）。`?` は 1 文字。
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "?_*", "*[?]", false), "a_bc"),
            "a[bc]"
        );
    }

    /// 全体一致なので、パターンに合わない名前は無変換（プレビュー上「変更なし」）。
    #[test]
    fn wildcard_is_anchored_to_whole_input() {
        assert_eq!(
            rename_with(
                &spec(SearchMode::Wildcard, "IMG_*", "photo_*", false),
                "xIMG_1"
            ),
            "xIMG_1"
        );
        // `*` 単体は全体に 1 度だけ一致する（部分一致だと末尾の空一致で 2 度置換されてしまう）。
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "*", "X", false), "abc"),
            "X"
        );
    }

    #[test]
    fn wildcard_supports_char_class_and_negation() {
        let s = spec(SearchMode::Wildcard, "img[0-9].txt", "ok", false);
        assert_eq!(rename_with(&s, "img3.txt"), "ok");
        assert_eq!(rename_with(&s, "imgX.txt"), "imgX.txt");

        let neg = spec(SearchMode::Wildcard, "img[!0-9].txt", "ok", false);
        assert_eq!(rename_with(&neg, "imgX.txt"), "ok");
        assert_eq!(rename_with(&neg, "img3.txt"), "img3.txt");
    }

    /// 閉じ `]` の無い `[` はエラーにせずリテラル `[` として扱う。
    #[test]
    fn wildcard_unclosed_class_is_literal() {
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "a[b", "ok", false), "a[b"),
            "ok"
        );
    }

    /// 文字集合として成立しない `[...]`（逆順レンジ）も、正規表現のエラーを見せずに
    /// リテラル `[` へフォールバックする。未閉じ `[` と同じ扱い。
    #[test]
    fn wildcard_invalid_class_range_falls_back_to_literal() {
        let s = spec(SearchMode::Wildcard, "img[9-0].txt", "ok", false);
        assert!(
            build_replace_rule(&s).is_ok(),
            "逆順レンジで PatternError になっている"
        );
        // リテラル扱いなので、その名前そのものだけに一致する。
        assert_eq!(rename_with(&s, "img[9-0].txt"), "ok");
        assert_eq!(rename_with(&s, "img5.txt"), "img5.txt");
    }

    /// 置換側の `$` はリテラル。ワイルドカードの位置参照は `*` / `?` で書くため、
    /// `$1` のような記法をユーザーが書いても展開しない。
    #[test]
    fn wildcard_replacement_dollar_is_literal() {
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "*", "$1-*", false), "abc"),
            "$1-abc"
        );
    }

    /// 検索側より置換側のワイルドカードが多い場合、余った分はその文字自身として残す。
    #[test]
    fn wildcard_extra_replacement_wildcards_are_literal() {
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "a*", "*-*", false), "abc"),
            "bc-*"
        );
    }

    #[test]
    fn wildcard_honors_case_insensitive() {
        let s = spec(SearchMode::Wildcard, "img_*", "photo_*", true);
        assert_eq!(rename_with(&s, "IMG_1"), "photo_1");
    }

    // ---- 正規表現 ----

    #[test]
    fn regex_mode_supports_capture_references() {
        assert_eq!(
            rename_with(
                &spec(SearchMode::Regex, r"(\d+)_(\w+)", "$2-$1", false),
                "001_report"
            ),
            "report-001"
        );
    }

    /// `$1` 直後に識別子文字が続くと名前付き参照として読まれる（`$2_` は「`2_` という名前の
    /// グループ」）。`regex` クレートの仕様どおりで、波括弧で区切れば意図どおりになる。
    /// 利用者がつまずきやすい点なので挙動を固定しておく。
    #[test]
    fn regex_capture_reference_needs_braces_before_word_chars() {
        let ambiguous = spec(SearchMode::Regex, r"(\d+)_(\w+)", "$2_$1", false);
        // `$2_` は存在しない名前 → 空。続く `$1` だけが展開される。
        assert_eq!(rename_with(&ambiguous, "001_report"), "001");

        let braced = spec(SearchMode::Regex, r"(\d+)_(\w+)", "${2}_${1}", false);
        assert_eq!(rename_with(&braced, "001_report"), "report_001");
    }

    #[test]
    fn regex_mode_supports_named_captures() {
        assert_eq!(
            rename_with(
                &spec(SearchMode::Regex, r"(?<num>\d+)", "[${num}]", false),
                "a12b"
            ),
            "a[12]b"
        );
    }

    #[test]
    fn regex_mode_replaces_all_occurrences() {
        assert_eq!(
            rename_with(&spec(SearchMode::Regex, r"\d", "#", false), "a1b2"),
            "a#b#"
        );
    }

    #[test]
    fn regex_mode_honors_case_insensitive() {
        assert_eq!(
            rename_with(&spec(SearchMode::Regex, "img", "photo", true), "IMG_img"),
            "photo_photo"
        );
    }

    /// 不正な正規表現は簡潔な 1 行メッセージ付きで `Err`。UI はこれを表示して実行を抑止する。
    #[test]
    fn invalid_regex_returns_concise_error() {
        let err = build_replace_rule(&spec(SearchMode::Regex, "a(", "x", false))
            .err()
            .expect("should fail");
        assert!(!err.message.is_empty());
        assert!(!err.message.contains('\n'), "1 行に畳まれていない: {err:?}");
        // `regex` の説明そのままではなく、原因の行を取り出せている。
        assert!(
            err.message.contains("unclosed group"),
            "原因が読み取れない: {err:?}"
        );
    }

    /// 正規表現のメタ文字を含む入力でも、ワイルドカード/固定文字列はパターンエラーに
    /// ならない（メタ文字はエスケープ済み・成立しない `[...]` はリテラル扱い）。
    ///
    /// なお「絶対に失敗しない」ことまでは主張しない。極端に多数の `*` を並べれば変換後の
    /// 正規表現がコンパイルサイズ上限に触れ得る（ファイル名パターンとしては非現実的）。
    #[test]
    fn wildcard_and_fixed_tolerate_regex_metacharacters() {
        for pat in ["a(", "*[", r"\", "+++", "[a-", "$1", "[9-0]", "x[b-a]y"] {
            for mode in [SearchMode::Fixed, SearchMode::Wildcard] {
                assert!(
                    build_replace_rule(&spec(mode, pat, "x", true)).is_ok(),
                    "{mode:?} / {pat} で失敗した"
                );
            }
        }
    }

    /// 拡張子スコープとの組み合わせ。`Stem` なら拡張子は保護され、`FullName` なら
    /// ワイルドカードの全体一致に拡張子まで含まれる。
    #[test]
    fn plan_applies_wildcard_within_extension_scope() {
        let stem_rule =
            build_replace_rule(&spec(SearchMode::Wildcard, "IMG_*", "photo_*", false)).unwrap();
        let plan = plan_ci(
            &items(&[("C:\\d\\IMG_001.jpg", "IMG_001.jpg")]),
            stem_rule.as_ref(),
            ExtensionScope::Stem,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "photo_001.jpg");

        // 全体対象では拡張子まで含めて一致させる必要がある。
        let full_rule = build_replace_rule(&spec(
            SearchMode::Wildcard,
            "IMG_*.jpg",
            "photo_*.png",
            false,
        ))
        .unwrap();
        let plan = plan_ci(
            &items(&[("C:\\d\\IMG_001.jpg", "IMG_001.jpg")]),
            full_rule.as_ref(),
            ExtensionScope::FullName,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "photo_001.png");
    }

    /// 正規表現でも衝突検出は共通経路を通る（生成名が無効ならプレビューで弾かれる）。
    #[test]
    fn plan_flags_invalid_name_produced_by_regex() {
        let rule = build_replace_rule(&spec(SearchMode::Regex, "_", "\\\\", false)).unwrap();
        let plan = plan_ci(
            &items(&[("C:\\d\\a_b.txt", "a_b.txt")]),
            rule.as_ref(),
            ExtensionScope::Stem,
            |_| false,
        );
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::Invalid)
        );
    }

    // ---- 連番（#937 の連番付与を #1386 で `{counter}` へ移した） ----

    /// `prefix{counter}suffix` の名前テンプレートだけを持つ合成ルール（#937 の連番操作と同じ結果）。
    /// `prefix` / `suffix` にはトークンも書ける。
    fn seq(prefix: &str, suffix: &str, start: u64, step: u64, width: usize) -> ComposedRule {
        ComposedRule::build(
            &ComposeSpec {
                template: format!("{prefix}{{counter}}{suffix}"),
                counter: CounterDefaults { start, step, width },
                ..ComposeSpec::default()
            },
            &[],
            ExtensionScope::Stem,
            &|_| TokenLookup::EMPTY,
        )
        .expect("valid template")
    }

    #[test]
    fn sequence_composes_prefix_number_suffix() {
        let rule = seq("photo_", "", 1, 1, 3);
        // 元の名前は捨てて合成する。index がそのまま採番に効く。
        assert_eq!(rule.apply("whatever", 0), "photo_001");
        assert_eq!(rule.apply("whatever", 1), "photo_002");
        assert_eq!(rule.apply("whatever", 9), "photo_010");
    }

    #[test]
    fn sequence_honors_start_and_step() {
        let rule = seq("", "", 10, 5, 0);
        assert_eq!(rule.apply("a", 0), "10");
        assert_eq!(rule.apply("a", 1), "15");
        assert_eq!(rule.apply("a", 3), "25");
    }

    #[test]
    fn sequence_width_zero_does_not_pad() {
        let rule = seq("v", "", 7, 1, 0);
        assert_eq!(rule.apply("a", 0), "v7");
    }

    #[test]
    fn sequence_keeps_digits_beyond_width() {
        // 桁数指定より大きい値は切り詰めない。
        let rule = seq("", "", 1234, 1, 2);
        assert_eq!(rule.apply("a", 0), "1234");
    }

    #[test]
    fn sequence_appends_suffix() {
        let rule = seq("shot", "_final", 1, 1, 2);
        assert_eq!(rule.apply("a", 0), "shot01_final");
    }

    /// ゼロ埋め桁数は上限で頭打ちにする。上限が無いと呼び出し側の 1 値でメモリを食い潰す。
    #[test]
    fn zero_pad_width_is_capped() {
        let rule = seq("", "", 1, 1, usize::MAX);
        assert_eq!(rule.apply("a", 0).len(), MAX_ZERO_PAD_WIDTH);

        let rule = pad(NumberTarget::All, usize::MAX);
        assert_eq!(rule.apply("x1", 0).len(), 1 + MAX_ZERO_PAD_WIDTH);
    }

    #[test]
    fn sequence_saturates_on_overflow() {
        // 巨大な start/step でも panic しない（飽和させる）。
        let rule = seq("", "", u64::MAX, 10, 0);
        assert_eq!(rule.apply("a", 5), u64::MAX.to_string());
    }

    #[test]
    fn plan_sequence_stem_scope_keeps_extension() {
        // Stem スコープなら build_plan が拡張子を再結合するので photo_001.jpg になる。
        let rule = seq("photo_", "", 1, 1, 3);
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a.jpg", "a.jpg"),
                ("C:\\d\\b.jpg", "b.jpg"),
                ("C:\\d\\c.png", "c.png"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let names: Vec<&str> = plan.entries.iter().map(|e| e.new_name.as_str()).collect();
        assert_eq!(
            names,
            vec!["photo_001.jpg", "photo_002.jpg", "photo_003.png"]
        );
        assert!(plan.entries.iter().all(|e| e.status == EntryStatus::Ok));
    }

    #[test]
    fn plan_sequence_fullname_scope_drops_extension() {
        // 拡張子も対象にすると拡張子ごと置き換わる（suffix で補うのはユーザーの責任）。
        let rule = seq("photo_", ".jpg", 1, 1, 2);
        let plan = plan_ci(
            &items(&[("C:\\d\\a.png", "a.png")]),
            &rule,
            ExtensionScope::FullName,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "photo_01.jpg");
    }

    #[test]
    fn plan_sequence_step_zero_collides_in_batch() {
        // 増分 0 は全件同名になるため、バッチ内重複として弾かれる。
        let rule = seq("x", "", 1, 0, 2);
        let plan = plan_ci(
            &items(&[("C:\\d\\a.txt", "a.txt"), ("C:\\d\\b.txt", "b.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        assert!(
            plan.entries
                .iter()
                .all(|e| e.status == EntryStatus::Conflict(ConflictKind::DuplicateInBatch))
        );
    }

    // ---- digit_runs / significant_digits ----

    #[test]
    fn digit_runs_finds_maximal_ascii_runs() {
        assert_eq!(digit_runs("img1"), vec![(3, 4)]);
        assert_eq!(digit_runs("a12b345"), vec![(1, 3), (4, 7)]);
        assert_eq!(digit_runs("noDigits"), vec![]);
        assert_eq!(digit_runs("007"), vec![(0, 3)]);
    }

    #[test]
    fn digit_runs_skips_multibyte_characters() {
        // 全角数字や日本語は対象外（ASCII 数字のみ）。範囲は文字境界に一致する。
        let s = "写真１２3";
        let runs = digit_runs(s);
        assert_eq!(runs.len(), 1);
        let (start, end) = runs[0];
        assert_eq!(&s[start..end], "3");
    }

    #[test]
    fn significant_digits_strips_leading_zeros() {
        assert_eq!(significant_digits("007"), "7");
        assert_eq!(significant_digits("0"), "0");
        assert_eq!(significant_digits("000"), "0");
        assert_eq!(significant_digits("120"), "120");
    }

    // ---- PadNumbers（#937 既存数値の桁揃え） ----

    fn pad(target: NumberTarget, width: usize) -> PadNumbers {
        PadNumbers { target, width }
    }

    #[test]
    fn pad_zero_fills_to_width() {
        let rule = pad(NumberTarget::All, 2);
        assert_eq!(rule.apply("img1", 0), "img01");
        assert_eq!(rule.apply("img10", 0), "img10");
    }

    #[test]
    fn pad_renormalizes_existing_zero_padding() {
        // 既存のゼロ埋めも一度剥がしてから揃え直す（桁の「統一」が目的）。
        let rule = pad(NumberTarget::All, 2);
        assert_eq!(rule.apply("img007", 0), "img07");
        assert_eq!(rule.apply("img000", 0), "img00");
    }

    #[test]
    fn pad_keeps_numbers_longer_than_width() {
        let rule = pad(NumberTarget::All, 2);
        assert_eq!(rule.apply("img12345", 0), "img12345");
    }

    #[test]
    fn pad_width_zero_is_identity() {
        let rule = pad(NumberTarget::All, 0);
        assert_eq!(rule.apply("img007", 0), "img007");
    }

    #[test]
    fn pad_without_digits_is_identity() {
        let rule = pad(NumberTarget::All, 3);
        assert_eq!(rule.apply("readme", 0), "readme");
    }

    #[test]
    fn pad_targets_select_expected_run() {
        let name = "a1b2c3";
        assert_eq!(pad(NumberTarget::All, 2).apply(name, 0), "a01b02c03");
        assert_eq!(pad(NumberTarget::First, 2).apply(name, 0), "a01b2c3");
        assert_eq!(pad(NumberTarget::Last, 2).apply(name, 0), "a1b2c03");
        assert_eq!(pad(NumberTarget::Nth(2), 2).apply(name, 0), "a1b02c3");
    }

    #[test]
    fn pad_nth_out_of_range_is_identity() {
        let name = "a1b2";
        // 1 始まりなので 0 は対象なし。件数を超える指定も対象なし。
        assert_eq!(pad(NumberTarget::Nth(0), 3).apply(name, 0), "a1b2");
        assert_eq!(pad(NumberTarget::Nth(3), 3).apply(name, 0), "a1b2");
    }

    #[test]
    fn pad_preserves_surrounding_text() {
        // 区切り文字・空白はそのまま。幅を超える 2026 は切り詰めない。
        let rule = pad(NumberTarget::All, 3);
        assert_eq!(rule.apply("2026-7-8 report", 0), "2026-007-008 report");
    }

    // ---- auto_pad_width ----

    /// `auto_pad_width` は名前だけを見るので、テストもパスを組み立てず名前の列で渡す。
    fn widths(names: &[&str], scope: ExtensionScope, target: NumberTarget) -> usize {
        auto_pad_width(names.iter().copied(), scope, target)
    }

    #[test]
    fn auto_pad_width_uses_batch_max_significant_digits() {
        assert_eq!(
            widths(
                &["img1.jpg", "img10.jpg", "img9.jpg"],
                ExtensionScope::Stem,
                NumberTarget::All
            ),
            2
        );
    }

    #[test]
    fn auto_pad_width_ignores_existing_zero_padding() {
        // 既存の 007 は有効桁 1 桁として数える（見かけの桁数に引きずられない）。
        assert_eq!(
            widths(
                &["img007.jpg", "img10.jpg"],
                ExtensionScope::Stem,
                NumberTarget::All
            ),
            2
        );
    }

    #[test]
    fn auto_pad_width_respects_scope() {
        // FullName なら拡張子内の数字（mp3 の 3）も数える。Stem なら数えない。
        assert_eq!(
            widths(&["a.mp3"], ExtensionScope::Stem, NumberTarget::All),
            0
        );
        assert_eq!(
            widths(&["a.mp3"], ExtensionScope::FullName, NumberTarget::All),
            1
        );
    }

    #[test]
    fn auto_pad_width_respects_target() {
        // 先頭だけ見れば 1 桁、末尾だけ見れば 3 桁、2 番目は 2 桁。
        let batch = ["1-22-100.txt"];
        assert_eq!(widths(&batch, ExtensionScope::Stem, NumberTarget::First), 1);
        assert_eq!(widths(&batch, ExtensionScope::Stem, NumberTarget::Last), 3);
        assert_eq!(
            widths(&batch, ExtensionScope::Stem, NumberTarget::Nth(2)),
            2
        );
        // 範囲外の n はどの数値も選ばないので 0（＝無変換）。
        assert_eq!(
            widths(&batch, ExtensionScope::Stem, NumberTarget::Nth(9)),
            0
        );
    }

    #[test]
    fn auto_pad_width_is_zero_without_digits() {
        assert_eq!(
            widths(&["readme.txt"], ExtensionScope::Stem, NumberTarget::All),
            0
        );
    }

    /// 拡張子も対象にすると拡張子内の数字まで書き換わる（`a.mp3` → `a.mp03`）。
    /// 意図した挙動なのでテストで固定しておく。
    #[test]
    fn plan_pad_fullname_scope_touches_extension_digits() {
        let rule = pad(NumberTarget::All, 2);
        let plan = plan_ci(
            &items(&[("C:\\d\\a.mp3", "a.mp3")]),
            &rule,
            ExtensionScope::FullName,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "a.mp03");
    }

    #[test]
    fn plan_auto_pad_unifies_batch_digits() {
        // 自動桁揃えの典型: img1/img10 -> img01/img10。
        let batch = items(&[
            ("C:\\d\\img1.jpg", "img1.jpg"),
            ("C:\\d\\img10.jpg", "img10.jpg"),
        ]);
        let width = auto_pad_width(
            batch.iter().map(|(_, n)| n.as_str()),
            ExtensionScope::Stem,
            NumberTarget::All,
        );
        let rule = pad(NumberTarget::All, width);
        let plan = plan_ci(&batch, &rule, ExtensionScope::Stem, |_| false);
        assert_eq!(plan.entries[0].new_name, "img01.jpg");
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
        // 既に最大桁の項目は変化なし。
        assert_eq!(plan.entries[1].new_name, "img10.jpg");
        assert_eq!(plan.entries[1].status, EntryStatus::Unchanged);
    }

    // ---- ConvertCase（#938 大文字小文字変換） ----

    fn convert(mode: CaseMode, input: &str) -> String {
        ConvertCase { mode }.apply(input, 0)
    }

    #[test]
    fn convert_case_upper_and_lower() {
        assert_eq!(convert(CaseMode::Upper, "My File-01"), "MY FILE-01");
        assert_eq!(convert(CaseMode::Lower, "My File-01"), "my file-01");
    }

    /// タイトルケースは「英数字の連なりが 1 単語」。`_`・`-`・空白・記号のいずれでも切れる
    /// （語中アポストロフィだけが例外で、`convert_case_title_keeps_words_together_across_apostrophes`
    /// が見ている）。
    #[test]
    fn convert_case_title_capitalizes_word_heads() {
        assert_eq!(
            convert(CaseMode::Title, "my_file-name report(final)"),
            "My_File-Name Report(Final)"
        );
    }

    /// 単語の途中は必ず小文字へ落とす（元が大文字でも揃える）。
    #[test]
    fn convert_case_title_lowercases_rest_of_word() {
        assert_eq!(convert(CaseMode::Title, "IMG_FILE"), "Img_File");
    }

    /// 数字は英数字なので単語の一部。数字の直後の文字は単語頭にならない。
    #[test]
    fn convert_case_title_treats_digits_as_word_characters() {
        assert_eq!(convert(CaseMode::Title, "file 2nd draft"), "File 2nd Draft");
    }

    /// 先頭が区切り文字でも落ちない。空文字も同様。
    #[test]
    fn convert_case_title_handles_leading_delimiter_and_empty() {
        assert_eq!(convert(CaseMode::Title, "_abc"), "_Abc");
        assert_eq!(convert(CaseMode::Title, ""), "");
    }

    /// 語中のアポストロフィは単語を切らない（`John'S` にならない）。所有格・短縮形は
    /// ファイル名で普通に出るため、ここを取り違えると目立つ誤変換になる。
    #[test]
    fn convert_case_title_keeps_words_together_across_apostrophes() {
        assert_eq!(convert(CaseMode::Title, "john's photo"), "John's Photo");
        assert_eq!(convert(CaseMode::Title, "don't stop"), "Don't Stop");
        // 約物のアポストロフィ（U+2019）も同じ扱い。
        assert_eq!(
            convert(CaseMode::Title, "it\u{2019}s fine"),
            "It\u{2019}s Fine"
        );
        // 単語の外にあるアポストロフィは区切り。次の英数字が単語頭になる。
        assert_eq!(convert(CaseMode::Title, "'quoted word'"), "'Quoted Word'");
    }

    /// タイトルケースの小文字化も、小文字モードと同じ文脈規則に従う（ギリシャ語の語末シグマ）。
    /// 文字単位に小文字化すると `Οδοσ` になり、同じダイアログ内で結果が食い違う。
    #[test]
    fn convert_case_title_matches_lower_for_final_sigma() {
        assert_eq!(convert(CaseMode::Lower, "ΟΔΟΣ"), "οδος");
        assert_eq!(convert(CaseMode::Title, "ΟΔΟΣ ΑΘΗΝΑΣ"), "Οδος Αθηνας");
        // 2 文字語。先頭を除いた残りだけを小文字化すると、Σ の直前に文字が無くなって
        // 語末条件が成立せず `Ασ` になる（ギリシャ語では `ως` `ας` `ος` 等が頻出）。
        assert_eq!(convert(CaseMode::Lower, "ΩΣ ΑΣ"), "ως ας");
        assert_eq!(convert(CaseMode::Title, "ΩΣ ΑΣ"), "Ως Ας");
    }

    /// タイトルケースは繰り返し掛けても結果が変わらない（冪等）。同じフォルダーを二度処理する、
    /// プレビューの結果に再度掛ける、といった操作で名前が変質しないことを保証する。
    ///
    /// `İ`(U+0130) は小文字化で `i` + 結合文字へ伸びるため、素朴に書くと 2 度目の変換でそこから
    /// 単語が割れる（語頭なら `İStanbul`、語中なら `Şehi̇R`）。例外は
    /// `convert_case_title_is_not_idempotent_for_word_initial_sharp_s` を参照。
    #[test]
    fn convert_case_title_is_idempotent() {
        for input in [
            "İSTANBUL",
            "ŞEHİR REHBERİ",
            "ΟΔΟΣ ΑΘΗΝΑΣ",
            "ΩΣ ΑΣ",
            "john's photo",
            "straße",
            "IMG_001",
            "写真 photo",
        ] {
            let once = convert(CaseMode::Title, input);
            assert_eq!(
                convert(CaseMode::Title, &once),
                once,
                "{input:?} の 2 度目の変換で結果が変わった"
            );
        }
        assert_eq!(convert(CaseMode::Title, "İSTANBUL"), "İstanbul");
    }

    /// 冪等性の既知の例外: 語頭に Uppercase_Mapping と Titlecase_Mapping が異なる文字が来る場合。
    /// std に Titlecase_Mapping が無いため `ß` は `SS`（Unicode 既定は `Ss`）になり、その `SS` を
    /// 再変換すると `Ss` に落ちる。ドイツ語で語頭に `ß` は現れないので実害はないが、限界を
    /// テストで見えるようにしておく（塞いだらこのテストが落ちるので、そのとき更新すればよい）。
    #[test]
    fn convert_case_title_is_not_idempotent_for_word_initial_sharp_s() {
        let once = convert(CaseMode::Title, "ßeta");
        assert_eq!(once, "SSeta");
        assert_eq!(convert(CaseMode::Title, &once), "Sseta");
    }

    /// 非 ASCII は Unicode の規則に従う。1 文字が複数文字へ展開されるケース（`ß` → `SS`）も
    /// そのまま通し、日本語のように大小の無い文字は素通しする。
    #[test]
    fn convert_case_handles_non_ascii() {
        assert_eq!(convert(CaseMode::Upper, "straße"), "STRASSE");
        assert_eq!(convert(CaseMode::Upper, "café"), "CAFÉ");
        assert_eq!(convert(CaseMode::Lower, "ÉCOLE"), "école");
        assert_eq!(convert(CaseMode::Title, "写真 photo"), "写真 Photo");
    }

    /// 名前部だけのスコープでは拡張子の大小が変わらない（[`ExtensionScope`] は共通の枠組み）。
    #[test]
    fn plan_case_conversion_respects_extension_scope() {
        let batch = items(&[("C:\\d\\Photo.JPG", "Photo.JPG")]);
        let rule = ConvertCase {
            mode: CaseMode::Lower,
        };
        let stem = plan_ci(&batch, &rule, ExtensionScope::Stem, |_| false);
        assert_eq!(stem.entries[0].new_name, "photo.JPG");
        let full = plan_ci(&batch, &rule, ExtensionScope::FullName, |_| false);
        assert_eq!(full.entries[0].new_name, "photo.jpg");
    }

    /// 大小を区別しない FS では、大小だけが変わる改名は「自分自身」なので、既存パスが全て
    /// 存在する状況でも [`ConflictKind::ExistsOnDisk`] にしない
    /// （[`NameEquivalence::IgnoreCase`] のキーが大小を無視する）。
    /// 置換ルールでの同じ性質は `plan_case_only_rename_is_ok_despite_exists` が見ている。
    /// [`ConvertCase`] は**ほぼ全件がこの経路**を通るため、変換ルール側でも固定しておく。
    #[test]
    fn plan_case_only_change_is_not_existing_conflict() {
        let plan = plan_ci(
            &items(&[("C:\\d\\a.txt", "a.txt")]),
            &ConvertCase {
                mode: CaseMode::Upper,
            },
            ExtensionScope::FullName,
            |_| true,
        );
        assert_eq!(plan.entries[0].new_name, "A.TXT");
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
    }

    /// #970: 大小を区別する FS（`sftp://` 等）では、大小だけが変わる新名は自分自身ではない。
    /// 同名（大小違い）の既存ファイルがあるなら [`ConflictKind::ExistsOnDisk`] として弾き、
    /// 実行時に rename が失敗する（FTP のサーバーによっては黙って上書きする）のを防ぐ。
    #[test]
    fn plan_case_only_change_is_existing_conflict_when_case_sensitive() {
        let existing = PathBuf::from("C:\\d\\A.TXT");
        let plan = build_plan(
            &items(&[("C:\\d\\a.txt", "a.txt")]),
            &ConvertCase {
                mode: CaseMode::Upper,
            },
            ExtensionScope::FullName,
            NameEquivalence::Exact,
            |p| p == existing,
            &|_| TokenLookup::EMPTY,
        );
        assert_eq!(plan.entries[0].new_name, "A.TXT");
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk)
        );
        assert!(!plan.entries[0].is_applicable(), "実行対象から外れる");
        assert!(plan.has_conflicts(), "プレビューは衝突ありになる");
    }

    /// #970: リモート FS（`/` 区切り）でも既存衝突を引けること。
    ///
    /// `build_plan` の新パスは `Path::join` 由来で `\` を含む（`/d` + `README.TXT` →
    /// `/d\README.TXT`）ため、ダイアログと同じく [`NameEquivalence::key`] で正規化した集合で
    /// 引かないと、区切りの違いだけで衝突を取りこぼす。`sftp://` / `webdav://` は
    /// まさにこの形のパスを扱うので、本 Issue の受け入れ条件そのもの。
    #[test]
    fn plan_detects_existing_conflict_on_slash_separated_remote_paths() {
        use std::collections::HashSet;
        let case = NameEquivalence::Exact;
        // ダイアログの `collect_existing` 相当（列挙結果を同じキーで正規化した集合）。
        let existing: HashSet<String> = ["/d/readme.txt", "/d/README.TXT"]
            .iter()
            .map(|p| case.key(Path::new(p)))
            .collect();
        let plan = build_plan(
            &items(&[("/d/readme.txt", "readme.txt")]),
            &ConvertCase {
                mode: CaseMode::Upper,
            },
            ExtensionScope::FullName,
            case,
            |p| existing.contains(&case.key(p)),
            &|_| TokenLookup::EMPTY,
        );
        assert_eq!(plan.entries[0].new_name, "README.TXT");
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk)
        );
    }

    /// 区切りの正規化は大小非区別の判定にも効く。リモート FS 上の**通常の**改名でも、
    /// 同名の既存ファイルを既存衝突として引けること（#970 の副産物として塞いだ穴）。
    #[test]
    fn plan_detects_existing_conflict_on_remote_paths_when_case_insensitive() {
        use std::collections::HashSet;
        let case = NameEquivalence::IgnoreCase;
        let existing: HashSet<String> = ["/d/a.txt", "/d/b.txt"]
            .iter()
            .map(|p| case.key(Path::new(p)))
            .collect();
        let plan = build_plan(
            &items(&[("/d/a.txt", "a.txt")]),
            &FixedStringReplace::new("a", "b"),
            ExtensionScope::Stem,
            case,
            |p| existing.contains(&case.key(p)),
            &|_| TokenLookup::EMPTY,
        );
        assert_eq!(plan.entries[0].new_name, "b.txt");
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk)
        );
    }

    /// #970: 区別する FS でも、大小違いの既存ファイルが**無ければ**従来どおり実行できる。
    /// 「区別する FS では case-only 改名を一律に禁止する」実装になっていないことを固定する。
    #[test]
    fn plan_case_only_change_is_ok_when_case_sensitive_and_target_absent() {
        let plan = build_plan(
            &items(&[("C:\\d\\a.txt", "a.txt")]),
            &ConvertCase {
                mode: CaseMode::Upper,
            },
            ExtensionScope::FullName,
            NameEquivalence::Exact,
            // 旧パス自身は存在するが、新名（大小違い）は存在しない。
            |p| p == Path::new("C:\\d\\a.txt"),
            &|_| TokenLookup::EMPTY,
        );
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
    }

    /// 大小違いで共存していた名前を同じ大小へ寄せると、Windows では同名になるため衝突。
    #[test]
    fn plan_case_conversion_detects_batch_duplicates() {
        let plan = plan_ci(
            &items(&[("C:\\d\\a.txt", "a.txt"), ("C:\\d\\A.txt", "A.txt")]),
            &ConvertCase {
                mode: CaseMode::Upper,
            },
            ExtensionScope::FullName,
            |_| false,
        );
        for e in &plan.entries {
            assert_eq!(
                e.status,
                EntryStatus::Conflict(ConflictKind::DuplicateInBatch),
                "{} が衝突扱いになっていない",
                e.old_name
            );
        }
    }

    // ---- build_plan: scope ----

    #[test]
    fn plan_stem_scope_preserves_extension() {
        let rule = FixedStringReplace::new("photo", "image");
        let plan = plan_ci(
            &items(&[("C:\\d\\photo.jpg", "photo.jpg")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "image.jpg");
        assert_eq!(plan.entries[0].new_path, PathBuf::from("C:\\d\\image.jpg"));
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
    }

    #[test]
    fn plan_fullname_scope_touches_extension() {
        // 全体対象なら拡張子内の一致も置換する。
        let rule = FixedStringReplace::new("jpg", "jpeg");
        let plan = plan_ci(
            &items(&[("C:\\d\\a.jpg", "a.jpg")]),
            &rule,
            ExtensionScope::FullName,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "a.jpeg");
    }

    // ---- build_plan: status classification ----

    #[test]
    fn plan_marks_unchanged_when_name_is_identical() {
        let rule = FixedStringReplace::new("zzz", "yyy"); // ヒットしない
        let plan = plan_ci(
            &items(&[("C:\\d\\a.txt", "a.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        assert_eq!(plan.entries[0].status, EntryStatus::Unchanged);
        assert!(!plan.has_applicable());
    }

    #[test]
    fn plan_marks_invalid_name() {
        // 置換で `/` が混入 → 無効名。
        let rule = FixedStringReplace::new("_", "/");
        let plan = plan_ci(
            &items(&[("C:\\d\\a_b.txt", "a_b.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::Invalid)
        );
        assert!(plan.has_conflicts());
    }

    #[test]
    fn plan_detects_duplicate_in_batch() {
        // 改名項目 report_old.txt -> report.txt が、無変化で同位置に留まる report.txt と衝突する。
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\report_old.txt", "report_old.txt"),
                ("C:\\d\\report.txt", "report.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        // report_old.txt -> report.txt（既存の report.txt は Unchanged で同位置に留まる）
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::DuplicateInBatch)
        );
        assert_eq!(plan.entries[1].status, EntryStatus::Unchanged);
    }

    #[test]
    fn plan_detects_two_ok_entries_colliding() {
        // 2 件とも改名され、同一の新名になるケース。
        let rule = FixedStringReplace::new("_draft", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a_draft.txt", "a_draft.txt"),
                ("C:\\d\\a.txt", "a.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            // a.txt は Unchanged。a_draft.txt -> a.txt。
            |_| false,
        );
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::DuplicateInBatch)
        );
    }

    #[test]
    fn plan_detects_exists_on_disk() {
        let rule = FixedStringReplace::new("draft", "final");
        let existing = PathBuf::from("C:\\d\\final.txt");
        let plan = plan_ci(
            &items(&[("C:\\d\\draft.txt", "draft.txt")]),
            &rule,
            ExtensionScope::Stem,
            |p| p == existing,
        );
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk)
        );
    }

    #[test]
    fn plan_identical_name_is_unchanged_even_if_exists() {
        // 新名 == 旧名 は Unchanged（Ok ではないため 3rd pass の exists チェックの対象外）。
        let rule = FixedStringReplace::new("a", "a"); // 実質無変化
        let plan = plan_ci(
            &items(&[("C:\\d\\a.txt", "a.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| true, // すべて存在するとみなす
        );
        assert_eq!(plan.entries[0].status, EntryStatus::Unchanged);
    }

    #[test]
    fn plan_case_only_rename_is_ok_despite_exists() {
        // case のみ変える改名（FILE.txt -> file.txt）は Ok 分岐を通る（新名 != 旧名）。
        // 新パスは case 無視では自分の旧パスと一致するため、exists(new)=true でも
        // 3rd pass の `case.key(new) != case.key(old)` ガードで ExistsOnDisk にならない。
        let rule = FixedStringReplace::new("FILE", "file");
        let new_path = PathBuf::from("C:\\d\\file.txt");
        let plan = plan_ci(
            &items(&[("C:\\d\\FILE.txt", "FILE.txt")]),
            &rule,
            ExtensionScope::Stem,
            // 改名先（case 違い）が既に存在するとみなしても、自分自身なので衝突扱いしない。
            |p| p == new_path,
        );
        assert_eq!(plan.entries[0].new_name, "file.txt");
        assert_eq!(plan.entries[0].new_path, new_path);
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
    }

    #[test]
    fn plan_case_insensitive_duplicate() {
        // Windows は大文字小文字を区別しないため A.txt と a.txt は重複。
        let rule = FixedStringReplace::new("X", ""); // 片方だけ変える
        let plan = plan_ci(
            &items(&[("C:\\d\\AX.txt", "AX.txt"), ("C:\\d\\a.txt", "a.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        // AX.txt -> A.txt、a.txt は Unchanged。A.txt と a.txt は case 無視で衝突。
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::DuplicateInBatch)
        );
    }

    /// #970: 大小を区別する FS では `A.txt` と `a.txt` は別物なのでバッチ内重複にしない。
    /// 3rd pass だけでなく 2nd pass（バッチ内重複）も能力依存であることを固定する。
    #[test]
    fn plan_case_differing_names_are_not_batch_duplicates_when_case_sensitive() {
        let rule = FixedStringReplace::new("X", "");
        let plan = build_plan(
            &items(&[("C:\\d\\AX.txt", "AX.txt"), ("C:\\d\\a.txt", "a.txt")]),
            &rule,
            ExtensionScope::Stem,
            NameEquivalence::Exact,
            |_| false,
            &|_| TokenLookup::EMPTY,
        );
        assert_eq!(plan.entries[0].new_name, "A.txt");
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
        assert_eq!(plan.entries[1].status, EntryStatus::Unchanged);
    }

    // ---- apply_plan: execution ----

    /// 具象 `Arc<MockFileSystem>` を保持し、`as Arc<dyn FileSystem>` へ渡しつつ呼び出し記録を
    /// 直接参照できるようにする（`FileSystem` に `as_any` は無いためダウンキャストは使わない）。
    fn arc_mock(paths: Vec<&str>) -> Arc<MockFileSystem> {
        Arc::new(MockFileSystem::new(paths))
    }

    fn rename_calls(mock: &MockFileSystem) -> Vec<(PathBuf, String)> {
        mock.get_calls()
            .iter()
            .filter_map(|c| match c {
                CallLog::Rename(p, n) => Some((p.clone(), n.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn apply_plan_renames_only_applicable_entries() {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\old1.txt", "old1.txt"),
                ("C:\\d\\keep.txt", "keep.txt"), // Unchanged
                ("C:\\d\\old2.txt", "old2.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert!(outcome.is_full_success());
        assert_eq!(outcome.renamed_count(), 2);

        assert_eq!(
            rename_calls(&mock),
            vec![
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
                (PathBuf::from("C:\\d\\old2.txt"), "new2.txt".to_string()),
            ]
        );
    }

    #[test]
    fn apply_plan_stops_on_error_and_keeps_partial_undo() {
        let mock = arc_mock(vec![]);
        // 2 番目の rename を失敗させる。
        mock.set_error(PathBuf::from("C:\\d\\b_old.txt"), "boom".to_string());
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a_old.txt", "a_old.txt"),
                ("C:\\d\\b_old.txt", "b_old.txt"),
                ("C:\\d\\c_old.txt", "c_old.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert!(!outcome.is_full_success());
        // a_old のみ成功、b_old で停止、c_old は未実行。成功分だけ Undo に残る。
        assert_eq!(outcome.renamed_count(), 1);
        assert_eq!(outcome.undo.entries[0].old_name, "a_old.txt");
        assert_eq!(outcome.undo.entries[0].new_name, "a.txt");
    }

    /// #2346: 昇格確認の親窓（`owner`）が `rename_batch` まで届く。
    #[test]
    fn apply_plan_passes_owner_to_rename_batch() {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a_old.txt", "a_old.txt"),
                ("C:\\d\\b_old.txt", "b_old.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, Some(0x1234), None, None);
        assert!(outcome.is_full_success());
        assert_eq!(
            *mock.rename_owners.lock().unwrap(),
            vec![Some(0x1234), Some(0x1234)]
        );
    }

    /// #2346: 既定の `rename_batch`（逐次）は 2 件目の失敗で止まり、3 件目の `rename` を呼ばない。
    #[test]
    fn default_rename_batch_stops_at_first_failure() {
        let mock = arc_mock(vec![]);
        mock.set_error(PathBuf::from("C:\\d\\b.txt"), "boom".to_string());
        let fs: Arc<dyn FileSystem> = mock.clone();
        let outcome = fs.as_writable().unwrap().rename_batch(
            &items(&[
                ("C:\\d\\a.txt", "a2.txt"),
                ("C:\\d\\b.txt", "b2.txt"),
                ("C:\\d\\c.txt", "c2.txt"),
            ]),
            RenameIntent::NewName,
            None,
            None,
            None,
        );
        assert_eq!(outcome.renamed, vec![0]);
        assert!(outcome.error.is_some());
        let called: Vec<PathBuf> = mock
            .get_calls()
            .into_iter()
            .filter_map(|c| match c {
                CallLog::Rename(p, _) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(
            called,
            vec![PathBuf::from("C:\\d\\a.txt"), PathBuf::from("C:\\d\\b.txt")]
        );
    }

    /// #2346: FS が返した `renamed`（1 件目をスキップした 0 と 2）だけが Undo に載り、エラーも残る。
    #[test]
    fn apply_plan_records_only_renamed_indices() {
        let mock = arc_mock(vec![]);
        *mock.rename_batch_script.lock().unwrap() = Some((vec![0, 2], "skipped".to_string()));
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a_old.txt", "a_old.txt"),
                ("C:\\d\\b_old.txt", "b_old.txt"),
                ("C:\\d\\c_old.txt", "c_old.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert!(outcome.error.is_some());
        let names: Vec<&str> = outcome
            .undo
            .entries
            .iter()
            .map(|e| e.old_name.as_str())
            .collect();
        assert_eq!(names, vec!["a_old.txt", "c_old.txt"]);
    }

    /// `rename_batch` が実宛先（`actual_paths`）を返す FS（ローカルのシェル経路の模写。#2353）。
    /// 他のメソッドは使わない。
    struct ActualDestFs {
        actual: HashMap<usize, PathBuf>,
    }

    impl FileSystem for ActualDestFs {
        fn list_directory(
            &self,
            _path: &Path,
            _sink: &mut dyn crate::domain::file_system::ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }
        fn exists(&self, _path: &Path) -> bool {
            false
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }
        fn get_item(&self, _path: &Path) -> Result<crate::domain::FileItem, AppError> {
            Err(AppError::Unknown("unused".into()))
        }
        fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
            Some(self)
        }
    }

    impl crate::domain::file_system::WritableFileSystem for ActualDestFs {
        fn create_dir_impl(
            &self,
            _parent: &Path,
            _name: &str,
            _owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            unreachable!()
        }
        fn delete_items(
            &self,
            _paths: &[PathBuf],
            _names: Option<&[String]>,
            _owner: Option<isize>,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::file_system::TrashedItem>, AppError> {
            unreachable!()
        }
        #[allow(clippy::too_many_arguments)]
        fn copy_items(
            &self,
            _srcs: &[PathBuf],
            _names: Option<&[String]>,
            _dest_names: Option<&[Option<String>]>,
            _dest: &Path,
            _owner: Option<isize>,
            _conflict: &mut crate::domain::job_ui::ConflictResolver,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::file_system::TransferDest>, AppError> {
            unreachable!()
        }
        #[allow(clippy::too_many_arguments)]
        fn move_items(
            &self,
            _srcs: &[PathBuf],
            _names: Option<&[String]>,
            _dest_names: Option<&[Option<String>]>,
            _dest: &Path,
            _owner: Option<isize>,
            _conflict: &mut crate::domain::job_ui::ConflictResolver,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::file_system::TransferDest>, AppError> {
            unreachable!()
        }
        fn duplicate_item(
            &self,
            _src: &Path,
            _dest_dir: &Path,
            _new_name: &str,
            _owner: Option<isize>,
            _cancel: Option<&AtomicBool>,
        ) -> (Option<PathBuf>, Result<(), AppError>) {
            unreachable!()
        }
        fn update_timestamps(
            &self,
            _path: &Path,
            _created: Option<std::time::SystemTime>,
            _modified: Option<std::time::SystemTime>,
            _accessed: Option<std::time::SystemTime>,
            _owner: Option<isize>,
        ) -> Result<(), AppError> {
            unreachable!()
        }
        fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
            unreachable!()
        }
        fn create_file(
            &self,
            _parent: &Path,
            _base: &str,
            _owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            unreachable!()
        }
        fn rename(&self, _t: &Path, _n: &str, _o: Option<isize>) -> Result<(), AppError> {
            unreachable!()
        }
        fn rename_batch(
            &self,
            items: &[(PathBuf, String)],
            _intent: RenameIntent,
            _owner: Option<isize>,
            _cancel: Option<&AtomicBool>,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        ) -> crate::domain::file_system::RenameBatchOutcome {
            crate::domain::file_system::RenameBatchOutcome {
                renamed: (0..items.len()).collect(),
                actual_paths: self.actual.clone(),
                error: None,
            }
        }
    }

    /// #2353: FS が実宛先（衝突回避で付いた `b (2).txt`）を返したら、Undo 記録はそちらを持つ。
    /// 計画上の `b.txt` のままだと、Undo が衝突した他人のファイルを改名する。実宛先が無い項目は
    /// 計画どおり。
    #[test]
    fn apply_plan_records_actual_destination() {
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a_old.txt", "a_old.txt"),
                ("C:\\d\\b_old.txt", "b_old.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let fs: Arc<dyn FileSystem> = Arc::new(ActualDestFs {
            actual: [(1, PathBuf::from("C:\\d\\b (2).txt"))].into(),
        });
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert!(outcome.is_full_success());
        let e = &outcome.undo.entries;
        assert_eq!(e[0].new_path, PathBuf::from("C:\\d\\a.txt"));
        assert_eq!(e[0].new_name, "a.txt");
        assert_eq!(e[1].new_path, PathBuf::from("C:\\d\\b (2).txt"));
        assert_eq!(e[1].new_name, "b (2).txt");
    }

    /// #2353: 実宛先を返さない FS（既定の逐次実装）では計画どおり。
    #[test]
    fn apply_plan_keeps_planned_destination_without_actual() {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[("C:\\d\\a_old.txt", "a_old.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert_eq!(
            outcome.undo.entries[0].new_path,
            PathBuf::from("C:\\d\\a.txt")
        );
        assert_eq!(outcome.undo.entries[0].new_name, "a.txt");
    }

    /// 進捗通知（#935 レビュー指摘）。開始時に `processed_items == 0` を 1 度送って進捗
    /// ダイアログを生成させ、以降は完了件数を送る。これが無いとダイアログ＝キャンセル手段が
    /// 出ないため、大量件数の一括リネームを中断できなくなる。
    #[test]
    fn apply_plan_reports_progress_for_each_item() {
        use std::sync::Mutex;
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\old1.txt", "old1.txt"),
                ("C:\\d\\keep.txt", "keep.txt"), // Unchanged: 進捗の分母に含めない
                ("C:\\d\\old2.txt", "old2.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );

        let seen: Mutex<Vec<(usize, usize, String)>> = Mutex::new(Vec::new());
        let sink = |info: ProgressInfo| {
            seen.lock().unwrap().push((
                info.total_items,
                info.processed_items,
                info.current_item_name,
            ));
        };
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, Some(&sink));
        assert!(outcome.is_full_success());

        // 分母は実行対象（Ok）の 2 件。先頭は 0 件目の通知（ダイアログ生成用）。
        assert_eq!(
            seen.into_inner().unwrap(),
            vec![
                (2, 0, String::new()),
                (2, 1, "new1.txt".to_string()),
                (2, 2, "new2.txt".to_string()),
            ]
        );
    }

    #[test]
    fn apply_plan_honors_cancellation() {
        let fs: Arc<dyn FileSystem> = arc_mock(vec![]);
        let cancel = AtomicBool::new(true);
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[("C:\\d\\old.txt", "old.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, Some(&cancel), None);
        assert!(matches!(outcome.error, Some(AppError::OperationCancelled)));
        assert_eq!(outcome.renamed_count(), 0);
    }

    // ---- 一括 Undo / Redo ----

    #[test]
    fn batch_undo_reverses_all_renames() {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\old1.txt", "old1.txt"),
                ("C:\\d\\old2.txt", "old2.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert_eq!(outcome.renamed_count(), 2);

        // 一括 Undo: new_path -> old_name を逆順で戻す。
        outcome.undo.apply_undo(&fs).expect("undo ok");

        // 前向き 2 件 + Undo 2 件（逆順: new2 -> old2, new1 -> old1）。
        assert_eq!(
            rename_calls(&mock),
            vec![
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
                (PathBuf::from("C:\\d\\old2.txt"), "new2.txt".to_string()),
                (PathBuf::from("C:\\d\\new2.txt"), "old2.txt".to_string()),
                (PathBuf::from("C:\\d\\new1.txt"), "old1.txt".to_string()),
            ]
        );
    }

    #[test]
    fn batch_redo_reapplies_all_renames() {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[("C:\\d\\old1.txt", "old1.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        outcome.undo.apply_redo(&fs).expect("redo ok");

        // 前向き + Redo（old_path -> new_name 再適用）。
        assert_eq!(
            rename_calls(&mock),
            vec![
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
            ]
        );
    }

    // ---- Undo/Redo のプラン表現（#935: 既存 request_batch_rename への投入アダプタ） ----

    /// 2 件のリネームを実行し、その逆操作リストを返す共通セットアップ。
    fn two_rename_undo() -> (Arc<MockFileSystem>, BatchRenameUndo) {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\old1.txt", "old1.txt"),
                ("C:\\d\\old2.txt", "old2.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert_eq!(outcome.renamed_count(), 2);
        (mock, outcome.undo)
    }

    #[test]
    fn to_undo_plan_reverses_direction_and_order() {
        let (_mock, undo) = two_rename_undo();
        let plan = undo.to_undo_plan();

        // 全件が実行対象で、apply_undo と同じ逆順（new2 -> old2, new1 -> old1）。
        assert!(plan.entries.iter().all(|e| e.status == EntryStatus::Ok));
        let steps: Vec<(PathBuf, String)> = plan
            .entries
            .iter()
            .map(|e| (e.old_path.clone(), e.new_name.clone()))
            .collect();
        assert_eq!(
            steps,
            vec![
                (PathBuf::from("C:\\d\\new2.txt"), "old2.txt".to_string()),
                (PathBuf::from("C:\\d\\new1.txt"), "old1.txt".to_string()),
            ]
        );
    }

    #[test]
    fn to_redo_plan_reapplies_forward_in_order() {
        let (_mock, undo) = two_rename_undo();
        let plan = undo.to_redo_plan();

        assert!(plan.entries.iter().all(|e| e.status == EntryStatus::Ok));
        let steps: Vec<(PathBuf, String)> = plan
            .entries
            .iter()
            .map(|e| (e.old_path.clone(), e.new_name.clone()))
            .collect();
        assert_eq!(
            steps,
            vec![
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
                (PathBuf::from("C:\\d\\old2.txt"), "new2.txt".to_string()),
            ]
        );
    }

    /// プラン経由（`apply_plan`）でも直接 `apply_undo` と同じ rename 列になること。
    /// Undo スタックが専用ジョブでなく `request_batch_rename` を再利用できる根拠。
    #[test]
    fn undo_plan_execution_matches_apply_undo() {
        let (mock, undo) = two_rename_undo();
        let fs: Arc<dyn FileSystem> = mock.clone();

        let outcome = apply_plan(
            &fs,
            &undo.to_undo_plan(),
            RenameIntent::RestoreName,
            None,
            None,
            None,
        );
        assert!(outcome.is_full_success());

        // 前向き 2 件の後に、逆順の戻し 2 件が続く。
        assert_eq!(
            rename_calls(&mock),
            vec![
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
                (PathBuf::from("C:\\d\\old2.txt"), "new2.txt".to_string()),
                (PathBuf::from("C:\\d\\new2.txt"), "old2.txt".to_string()),
                (PathBuf::from("C:\\d\\new1.txt"), "old1.txt".to_string()),
            ]
        );
    }

    #[test]
    fn empty_undo_produces_empty_plans() {
        let undo = BatchRenameUndo::default();
        assert!(!undo.to_undo_plan().has_applicable());
        assert!(!undo.to_redo_plan().has_applicable());
    }

    // ---- メタデータトークン（#2573） ----

    use crate::application::rename_tokens::{ItemFacts, PathNames, Scanned};
    use crate::domain::item_metadata::ItemMetadata;

    fn titled(title: &str) -> ItemMetadata {
        ItemMetadata {
            title: Some(title.to_string()),
            ..ItemMetadata::default()
        }
    }

    fn facts(m: ItemMetadata) -> ItemFacts {
        ItemFacts {
            metadata: Some(std::sync::Arc::new(m)),
            ..ItemFacts::default()
        }
    }

    fn ready(f: &ItemFacts) -> TokenLookup<'_> {
        TokenLookup::scanned(Scanned::Ready(Some(f)))
    }

    const PENDING: TokenLookup<'static> = TokenLookup {
        names: PathNames {
            parent: None,
            grandparent: None,
        },
        scanned: Scanned::Pending,
        item: None,
    };

    /// `build_replace_rule` を通した 1 件の変換を、タイトルだけ持つメタデータで行う。
    fn apply_titled(spec: &ReplaceSpec, input: &str, title: &str) -> String {
        let f = facts(titled(title));
        build_replace_rule(spec)
            .expect("valid pattern")
            .apply_with(input, 0, &ready(&f))
            .expect("value available")
    }

    fn plan_with_metas(
        items: &[(PathBuf, String)],
        rule: &dyn RenameRule,
        metas: &[Option<ItemMetadata>],
    ) -> RenamePlan {
        let facts: Vec<Option<ItemFacts>> = metas.iter().cloned().map(|m| m.map(facts)).collect();
        build_plan(
            items,
            rule,
            ExtensionScope::Stem,
            NameEquivalence::IgnoreCase,
            |_| false,
            &|i| TokenLookup::scanned(Scanned::Ready(facts[i].as_ref())),
        )
    }

    #[test]
    fn missing_value_is_skipped_not_blocking() {
        let rule = build_replace_rule(&spec(SearchMode::Fixed, "_", "{title}", false)).unwrap();
        let plan = plan_with_metas(
            &items(&[("C:\\d\\p_1.txt", "p_1.txt"), ("C:\\d\\p_2.txt", "p_2.txt")]),
            rule.as_ref(),
            &[Some(titled("T")), None],
        );
        assert_eq!(plan.entries[0].new_name, "pT1.txt");
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
        assert_eq!(plan.entries[1].status, EntryStatus::MissingValue);
        assert_eq!(plan.entries[1].new_name, "p_2.txt");
        assert_eq!(plan.entries[1].new_path, PathBuf::from("C:\\d\\p_2.txt"));
        assert!(!plan.entries[1].is_applicable());
        assert!(!plan.has_conflicts(), "スキップは衝突に数えない");
        assert!(!plan.has_pending());
        assert!(plan.has_applicable());
        assert_eq!(plan.skipped_count(), 1);
    }

    /// 検索に一致しない項目は置換文字列を使わないので、値が無くても読み込み待ちでも
    /// 「変更なし」のまま（「値なし（スキップ）」や「読み込み中」と表示しない）。
    #[test]
    fn unmatched_item_is_unchanged_regardless_of_metadata() {
        for mode in [SearchMode::Fixed, SearchMode::Wildcard, SearchMode::Regex] {
            let rule = build_replace_rule(&spec(mode, "IMG*", "{title}", true)).unwrap();
            let plan = plan_with_metas(
                &items(&[("C:\\d\\memo.txt", "memo.txt")]),
                rule.as_ref(),
                &[None],
            );
            assert_eq!(plan.entries[0].status, EntryStatus::Unchanged, "{mode:?}");
            let plan = build_plan(
                &items(&[("C:\\d\\memo.txt", "memo.txt")]),
                rule.as_ref(),
                ExtensionScope::Stem,
                NameEquivalence::IgnoreCase,
                |_| false,
                &|_| PENDING,
            );
            assert_eq!(plan.entries[0].status, EntryStatus::Unchanged, "{mode:?}");
            assert!(!plan.has_pending(), "{mode:?}");
        }
    }

    #[test]
    fn pending_blocks_execution() {
        let rule = build_replace_rule(&spec(SearchMode::Fixed, "_", "{title}", false)).unwrap();
        let f = facts(titled("T"));
        let plan = build_plan(
            &items(&[("C:\\d\\p_1.txt", "p_1.txt"), ("C:\\d\\p_2.txt", "p_2.txt")]),
            rule.as_ref(),
            ExtensionScope::Stem,
            NameEquivalence::IgnoreCase,
            |_| false,
            &|i| {
                if i == 0 { ready(&f) } else { PENDING }
            },
        );
        assert!(plan.has_pending());
        assert_eq!(plan.entries[1].status, EntryStatus::Pending);
        assert!(!plan.entries[1].is_applicable());
        assert_eq!(plan.entries[1].new_name, "p_2.txt");
        assert!(!plan.has_conflicts());
        assert_eq!(plan.skipped_count(), 0);
    }

    #[test]
    fn skipped_item_still_occupies_its_name() {
        let rule = build_replace_rule(&spec(SearchMode::Regex, "^(keep|other)$", "{title}", false))
            .unwrap();
        let plan = plan_with_metas(
            &items(&[
                ("C:\\d\\keep.txt", "keep.txt"),
                ("C:\\d\\other.txt", "other.txt"),
            ]),
            rule.as_ref(),
            &[None, Some(titled("keep"))],
        );
        assert_eq!(plan.entries[0].status, EntryStatus::MissingValue);
        assert_eq!(plan.entries[1].new_name, "keep.txt");
        assert_eq!(
            plan.entries[1].status,
            EntryStatus::Conflict(ConflictKind::DuplicateInBatch)
        );
    }

    #[test]
    fn regex_mode_escapes_dollar_in_values() {
        let s = spec(SearchMode::Regex, r"(\d+)", "{title}", false);
        assert_eq!(apply_titled(&s, "p1", "a$1"), "pa$1");
        // ユーザーが書いた `$1` は従来どおりキャプチャ参照。
        let s = spec(SearchMode::Regex, r"(\d+)", "[$1]{title}", false);
        assert_eq!(apply_titled(&s, "p1", "a$1"), "p[1]a$1");
    }

    /// キャプチャ参照の直後にトークンを書いても参照が値と連結されて別名にならない
    /// （`$1` + `Sunset` → `$1Sunset` という名前のグループ → 空、を防ぐ）。
    #[test]
    fn regex_capture_ref_followed_by_token_keeps_the_ref() {
        let s = spec(SearchMode::Regex, r"^(\d+)_.*", "$1{title}", false);
        assert_eq!(apply_titled(&s, "001_x", "Sunset"), "001Sunset");
        // 名前付き参照も同じ。
        let s = spec(SearchMode::Regex, r"^(?P<n>\d+)_.*", "$n-{title}", false);
        assert_eq!(apply_titled(&s, "001_x", "S"), "001-S");
        // 単独の `$` の直後に値が来ても参照にならない。
        let s = spec(SearchMode::Regex, r"x", "a$ {title}", false);
        assert_eq!(apply_titled(&s, "x", "T"), "a$ T");
        let s = spec(SearchMode::Regex, r"x", "a$${title}x$", false);
        assert_eq!(apply_titled(&s, "x", "T"), "a$Tx$");
        let s = spec(SearchMode::Regex, r"x", "a$-{title}", false);
        assert_eq!(apply_titled(&s, "x", "T"), "a$-T");
    }

    /// 正規表現モードの `${title}` は名前付きキャプチャ参照であって、トークンではない
    /// （既存のプリセットの意味を変えない）。`$${title}` は退避された `$` ＋トークン。
    #[test]
    fn regex_dollar_brace_is_capture_not_token() {
        let s = spec(SearchMode::Regex, r"^(?P<title>.+)_x$", "${title}!", false);
        let rule = build_replace_rule(&s).unwrap();
        assert!(!rule.needs_scan(), "`${{title}}` は参照");
        assert_eq!(rule.apply("abc_x", 0), "abc!");
        let s = spec(SearchMode::Regex, r"x", "$${title}", false);
        assert!(build_replace_rule(&s).unwrap().needs_scan());
        assert_eq!(apply_titled(&s, "x", "T"), "$T");
        // 固定・ワイルドカードでは `$` は常にリテラルなので、`${title}` は `$` ＋トークン。
        let s = spec(SearchMode::Fixed, "x", "${title}", true);
        assert_eq!(apply_titled(&s, "x", "T"), "$T");
    }

    /// トークンを含まない正規表現の置換文字列は、正規化しても結果が従来と同じ。
    #[test]
    fn regex_replacement_without_tokens_is_unchanged_by_normalization() {
        for (search, replace, input, want) in [
            (r"(\d+)_(\w+)", "${2}_${1}", "12_ab", "ab_12"),
            (r"(\d+)", "<$1>", "a7", "a<7>"),
            (r"(\d+)", "$$1", "a7", "a$1"),
            (r"(\d+)", "a$", "7", "a$"),
            (r"(\d+)", "$1_", "7", ""), // `$1_` は従来どおり「`1_` という名前」で空
        ] {
            let s = spec(SearchMode::Regex, search, replace, false);
            assert_eq!(
                build_replace_rule(&s).unwrap().apply(input, 0),
                want,
                "{replace}"
            );
        }
    }

    #[test]
    fn wildcard_value_with_star_is_literal() {
        let s = spec(SearchMode::Wildcard, "*_x", "[*]{title}", false);
        // 値の `$` は退避され、`*` / `?` は正規化で `_` になる。リテラル部の `*` は参照になる。
        assert_eq!(apply_titled(&s, "foo_x", "c$1d*e"), "[foo]c$1d_e");
        // リテラル部の `$` はそのまま。
        let s = spec(SearchMode::Wildcard, "*_x", "$*{title}", false);
        assert_eq!(apply_titled(&s, "foo_x", "t"), "$foot");
        // カウンタはトークンをまたいで共有される。
        let s = spec(SearchMode::Wildcard, "*_*", "*{title}*", false);
        assert_eq!(apply_titled(&s, "a_b", "T"), "aTb");
    }

    #[test]
    fn fixed_mode_inserts_value_verbatim() {
        for ci in [false, true] {
            let s = spec(SearchMode::Fixed, "x", "{title}", ci);
            assert_eq!(apply_titled(&s, "xx", "a$1"), "a$1a$1");
        }
    }

    #[test]
    fn sequence_prefix_expands_tokens() {
        let rule = seq("{title}_", "-{pages}", 1, 1, 2);
        assert!(rule.needs_scan());
        let f = facts(ItemMetadata {
            page_count: Some(7),
            ..titled("T")
        });
        assert_eq!(rule.apply_with("ignored", 2, &ready(&f)).unwrap(), "T_03-7");
        let only_title = facts(titled("T"));
        assert_eq!(
            rule.apply_with("ignored", 0, &ready(&only_title)),
            Err(TokenUnavailable::Missing)
        );
        assert_eq!(
            rule.apply_with("ignored", 0, &PENDING),
            Err(TokenUnavailable::Pending)
        );
    }

    #[test]
    fn rules_without_tokens_do_not_use_metadata() {
        for replace in ["b", "{foo}", "{", "$1"] {
            let rule = build_replace_rule(&spec(SearchMode::Regex, "a", replace, false)).unwrap();
            assert!(!rule.needs_scan(), "{replace}");
        }
        for mode in [SearchMode::Fixed, SearchMode::Wildcard, SearchMode::Regex] {
            assert!(
                !build_replace_rule(&spec(mode, "a", "b", false))
                    .unwrap()
                    .needs_scan()
            );
            assert!(
                build_replace_rule(&spec(mode, "a", "{width}", true))
                    .unwrap()
                    .needs_scan()
            );
        }
        assert!(!seq("p", "s", 1, 1, 2).needs_scan());
        assert!(
            !ConvertCase {
                mode: CaseMode::Upper
            }
            .needs_scan()
        );
        // 空の検索文字列は置換文字列のトークンがあっても無変換のまま（メタデータも要らない）。
        assert!(
            !build_replace_rule(&spec(SearchMode::Fixed, "", "{title}", false))
                .unwrap()
                .needs_scan()
        );
        // 不正な書式は PatternError。
        assert!(build_replace_rule(&spec(SearchMode::Fixed, "a", "{taken:%Q}", false)).is_err());
    }

    // ---- 日時・所在のトークン（#1370） ----

    fn in_trip<'a>(scanned: Scanned<'a>) -> TokenLookup<'a> {
        TokenLookup {
            names: PathNames {
                parent: Some("Trip"),
                grandparent: None,
            },
            scanned,
            item: None,
        }
    }

    /// 落ちる条件: `{parent}` だけのルールが背景読み取りを要求する／読み込み中に「読み込み中」
    /// になる／固定文字列の最適化（トークンを解釈しない）へ落ちて `{parent}` が文字のまま残る。
    #[test]
    fn parent_only_rule_needs_no_scan_and_expands_while_pending() {
        for (mode, search, replace) in [
            (SearchMode::Fixed, "IMG", "{parent}"),
            // ワイルドカードは全体一致なので、残りを `*` で受けて書き戻す。
            (SearchMode::Wildcard, "IMG*", "{parent}*"),
            (SearchMode::Regex, "IMG", "{parent}"),
        ] {
            let rule = build_replace_rule(&spec(mode, search, replace, false)).unwrap();
            assert!(!rule.needs_scan(), "{mode:?}");
            let plan = build_plan(
                &items(&[("C:\\Trip\\IMG_1.jpg", "IMG_1.jpg")]),
                rule.as_ref(),
                ExtensionScope::Stem,
                NameEquivalence::IgnoreCase,
                |_| false,
                &|_| in_trip(Scanned::Pending),
            );
            assert_eq!(plan.entries[0].status, EntryStatus::Ok, "{mode:?}");
            assert_eq!(plan.entries[0].new_name, "Trip_1.jpg", "{mode:?}");
        }
        let seq_rule = seq("{parent}_", "", 1, 1, 2);
        assert!(!seq_rule.needs_scan());
        assert_eq!(
            seq_rule
                .apply_with("x", 0, &in_trip(Scanned::Pending))
                .unwrap(),
            "Trip_01"
        );
    }

    /// 落ちる条件: 連番の前置きが値なしのとき、後置きの読み込み中を見ずに「値なし」を返す
    /// （読み込み中が優先、の契約が前置き/後置きの間で崩れる）。
    #[test]
    fn sequence_pending_suffix_wins_over_missing_prefix() {
        let rule = seq("{grandparent}", "{modified:%Y}", 1, 1, 0);
        assert!(rule.needs_scan());
        assert!(rule.needs_fs_times());
        assert!(
            !build_replace_rule(&spec(SearchMode::Fixed, "a", "{taken}", false))
                .unwrap()
                .needs_fs_times()
        );
        assert!(
            build_replace_rule(&spec(SearchMode::Regex, "a", "{created}", false))
                .unwrap()
                .needs_fs_times()
        );
        assert_eq!(
            rule.apply_with("x", 0, &in_trip(Scanned::Pending)),
            Err(TokenUnavailable::Pending)
        );
        assert_eq!(
            rule.apply_with("x", 0, &in_trip(Scanned::Ready(None))),
            Err(TokenUnavailable::Missing)
        );
    }

    /// 落ちる条件: 連番の前置きの `{modified:…}` が項目ごとの更新日時で展開されない。
    #[test]
    fn sequence_prefix_uses_modified_time() {
        use chrono::TimeZone;
        let rule = seq("{modified:%Y%m%d}_", "", 1, 1, 0);
        let f = ItemFacts {
            modified: Some(
                chrono::Local
                    .with_ymd_and_hms(2024, 1, 2, 3, 4, 5)
                    .unwrap()
                    .into(),
            ),
            ..ItemFacts::default()
        };
        assert_eq!(rule.apply_with("x", 0, &ready(&f)).unwrap(), "20240102_1");
    }

    // ---- 合成ルール（#1386） ----

    fn compose(
        spec: &ComposeSpec,
        items: &[(PathBuf, String)],
        scope: ExtensionScope,
    ) -> ComposedRule {
        ComposedRule::build(spec, items, scope, &|_| TokenLookup::EMPTY).expect("valid spec")
    }

    fn new_names(
        spec: &ComposeSpec,
        items: &[(PathBuf, String)],
        scope: ExtensionScope,
    ) -> Vec<String> {
        let rule = compose(spec, items, scope);
        plan_ci(items, &rule, scope, |_| false)
            .entries
            .into_iter()
            .map(|e| e.new_name)
            .collect()
    }

    /// 落ちる条件: 名前テンプレート・置換・大文字小文字のどれかが同時に効かない（Issue の例
    /// 「日付+連番+拡張子小文字化」が 1 回で組めない）。
    #[test]
    fn composed_applies_all_steps_at_once() {
        use chrono::TimeZone;
        let items = items(&[
            ("C:\\d\\Report A.TXT", "Report A.TXT"),
            ("C:\\d\\Report B.TXT", "Report B.TXT"),
        ]);
        let spec = ComposeSpec {
            template: "{counter}_{name}".into(),
            replace: spec(SearchMode::Fixed, " ", "_", false),
            counter: CounterDefaults {
                start: 1,
                step: 1,
                width: 2,
            },
            case: Some(CaseMode::Lower),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&spec, &items, ExtensionScope::FullName),
            vec!["01_report_a.txt", "02_report_b.txt"]
        );

        let f = ItemFacts {
            modified: Some(
                chrono::Local
                    .with_ymd_and_hms(2024, 1, 2, 3, 4, 5)
                    .unwrap()
                    .into(),
            ),
            ..ItemFacts::default()
        };
        let spec = ComposeSpec {
            template: "{modified:%Y%m%d}_{counter}{ext}".into(),
            case: Some(CaseMode::Lower),
            ..ComposeSpec::default()
        };
        let rule =
            ComposedRule::build(&spec, &items, ExtensionScope::FullName, &|_| ready(&f)).unwrap();
        assert!(rule.needs_fs_times());
        let plan = build_plan(
            &items,
            &rule,
            ExtensionScope::FullName,
            NameEquivalence::IgnoreCase,
            |_| false,
            &|_| ready(&f),
        );
        let names: Vec<&str> = plan.entries.iter().map(|e| e.new_name.as_str()).collect();
        assert_eq!(names, vec!["20240102_1.txt", "20240102_2.txt"]);
    }

    /// 落ちる条件: 置換が名前テンプレートの結果でなく元の名前を見る（段の順が崩れる）、
    /// または置換文字列の `{name}` が元の名前でなく途中の名前を指す。
    #[test]
    fn replace_sees_template_output() {
        let items = items(&[("C:\\d\\a.txt", "a.txt")]);
        let spec = ComposeSpec {
            template: "x_{name}".into(),
            replace: spec(SearchMode::Regex, "^x_", "[{name}]", false),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&spec, &items, ExtensionScope::Stem),
            vec!["[a]a.txt"]
        );
    }

    /// 拡張子を対象に含めない（`Stem`）とき、`build_plan` は結果に拡張子を付け直すので、
    /// 名前テンプレートの `{ext}` は二重になる。`{ext}` は拡張子を含める（`FullName`）とき用。
    ///
    /// 落ちる条件: `Stem` で `{ext}` が二重にならなくなる（付け直しの挙動が変わる）、または
    /// `FullName` で `{ext}` が拡張子を落とす／余計に付く。
    #[test]
    fn ext_token_doubles_extension_under_stem_scope() {
        let items = items(&[("C:\\d\\a.txt", "a.txt")]);
        let stem = ComposeSpec {
            template: "{name}{ext}".into(),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&stem, &items, ExtensionScope::Stem),
            vec!["a.txt.txt"]
        );
        let full = ComposeSpec {
            template: "{counter}{ext}".into(),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&full, &items, ExtensionScope::FullName),
            vec!["1.txt"]
        );
        let same = ComposeSpec {
            template: "{name}".into(),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&same, &items, ExtensionScope::FullName),
            vec!["a.txt"]
        );
    }

    /// 落ちる条件: 自動の桁揃えが、名前テンプレートと置換を通した後の名前でなく元の名前の
    /// 桁で幅を決める（`{name}{counter}` で増えた桁が揃わない）。
    #[test]
    fn auto_pad_uses_intermediate_names() {
        let items = items(&[("C:\\d\\a.txt", "a.txt"), ("C:\\d\\b.txt", "b.txt")]);
        let spec = ComposeSpec {
            template: "{name}{counter}".into(),
            counter: CounterDefaults {
                start: 9,
                step: 91,
                width: 0,
            },
            pad: Some(PadSpec {
                target: NumberTarget::All,
                width: PadWidth::Auto,
            }),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&spec, &items, ExtensionScope::Stem),
            vec!["a009.txt", "b100.txt"]
        );
    }

    /// 落ちる条件: 既定の入力（テンプレート `{name}`・検索欄が空・桁揃えと大小なし）が名前を
    /// 変える、または名前テンプレートの空欄を「名前を消す」と読む。
    #[test]
    fn identity_spec_changes_nothing() {
        let items = items(&[("C:\\d\\a.txt", "a.txt"), ("C:\\d\\B 1.JPG", "B 1.JPG")]);
        for template in [DEFAULT_NAME_TEMPLATE, ""] {
            let spec = ComposeSpec {
                template: template.into(),
                ..ComposeSpec::default()
            };
            let rule = compose(&spec, &items, ExtensionScope::FullName);
            assert!(!rule.needs_scan());
            let plan = plan_ci(&items, &rule, ExtensionScope::FullName, |_| false);
            assert!(
                plan.entries
                    .iter()
                    .all(|e| e.status == EntryStatus::Unchanged),
                "{template:?}"
            );
        }
    }

    /// 落ちる条件: 置換文字列の `{counter}` に「連番」行の既定が当たらない、または採番が
    /// 一覧の並びに従わない。
    #[test]
    fn counter_usable_in_replacement() {
        let items = items(&[
            ("C:\\d\\IMG_a.jpg", "IMG_a.jpg"),
            ("C:\\d\\IMG_b.jpg", "IMG_b.jpg"),
        ]);
        let spec = ComposeSpec {
            replace: spec(SearchMode::Fixed, "IMG", "P{counter}", false),
            counter: CounterDefaults {
                start: 5,
                step: 5,
                width: 3,
            },
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&spec, &items, ExtensionScope::Stem),
            vec!["P005_a.jpg", "P010_b.jpg"]
        );
    }

    /// 落ちる条件: どちらかの段だけが背景読み取りを要るときに、合成ルールが要らないと答える
    /// （ダイアログが読み取りを始めず、永久に「読み込み中」か値なしになる）。
    #[test]
    fn composed_needs_scan_is_union() {
        let with = |template: &str, replace: &str| {
            compose(
                &ComposeSpec {
                    template: template.into(),
                    replace: spec(SearchMode::Fixed, "a", replace, false),
                    ..ComposeSpec::default()
                },
                &[],
                ExtensionScope::Stem,
            )
        };
        assert!(with("{title}", "b").needs_scan());
        assert!(with("{name}", "{title}").needs_scan());
        assert!(!with("{name}_{counter}{parent}", "{name}").needs_scan());
        assert!(with("{created}", "b").needs_fs_times());
        assert!(with("{name}", "{modified}").needs_fs_times());
        assert!(!with("{taken}", "{title}").needs_fs_times());
    }

    /// 落ちる条件: 名前テンプレートの読み込み中・値なしが後の段で握り潰される。
    #[test]
    fn pending_and_missing_propagate_through_pipeline() {
        let items = items(&[("C:\\d\\a.txt", "a.txt")]);
        let spec = ComposeSpec {
            template: "{title}".into(),
            case: Some(CaseMode::Upper),
            ..ComposeSpec::default()
        };
        let rule = compose(&spec, &items, ExtensionScope::Stem);
        let plan = build_plan(
            &items,
            &rule,
            ExtensionScope::Stem,
            NameEquivalence::IgnoreCase,
            |_| false,
            &|_| PENDING,
        );
        assert_eq!(plan.entries[0].status, EntryStatus::Pending);
        let plan = plan_with_metas(&items, &rule, &[None]);
        assert_eq!(plan.entries[0].status, EntryStatus::MissingValue);
        let plan = plan_with_metas(&items, &rule, &[Some(titled("t"))]);
        assert_eq!(plan.entries[0].new_name, "T.txt");
    }

    /// 落ちる条件: 名前テンプレートと置換文字列の書式エラーが種類（トークン / 検索パターン）を
    /// 取り違えて返る（ダイアログが別の文言を出す）。
    #[test]
    fn compose_errors_keep_their_kind() {
        let build = |template: &str, search: &str, replace: &str, mode: SearchMode| {
            ComposedRule::build(
                &ComposeSpec {
                    template: template.into(),
                    replace: spec(mode, search, replace, false),
                    ..ComposeSpec::default()
                },
                &[],
                ExtensionScope::Stem,
                &|_| TokenLookup::EMPTY,
            )
            .err()
        };
        assert_eq!(
            build("{counter:+}", "", "", SearchMode::Fixed),
            Some(ComposeError::Template(TemplateError::InvalidToken(
                "{counter:+}".into()
            )))
        );
        assert_eq!(
            build("{name}", "a", "{taken:%Q}", SearchMode::Fixed),
            Some(ComposeError::Template(TemplateError::InvalidDateFormat(
                "%Q".into()
            )))
        );
        assert!(matches!(
            build("{name}", "a(", "", SearchMode::Regex),
            Some(ComposeError::Pattern(_))
        ));
        // 検索欄が空の間は置換文字列の書式を見ない（置換は何もしない）。
        assert_eq!(build("{name}", "", "{taken:%Q}", SearchMode::Fixed), None);
    }
}
