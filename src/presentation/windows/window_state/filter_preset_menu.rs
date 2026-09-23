//! 即時フィルターのプリセットを選ぶポップアップ（#1356）。
//!
//! 「今日」「今週」「今月」「1 MB 以上」のような**組み込みの固定条件**を
//! 一覧から選ぶと、対応するトークン（`after:2026-09-22 before:2026-09-23` / `size:>=1MB`）が
//! 絞り込みの入力欄へ足される（As/R の日付・サイズのプリセットメニューに相当。調査 #1332）。
//! 打鍵で書ける文法のショートカットにすぎないので、選んだ後の入力欄には**打ったのと同じ
//! 文字列**が残り、続けて手で足したり削ったりできる。
//!
//! # なぜ Omnibar のドロップダウンではないのか
//!
//! [`mark_preset_menu`](super::mark_preset_menu) と同じ 2 つの理由——フィルターモードのキー
//! 処理は `F4` / `↑` / `↓` を握り潰す（#644）のでキーボードで選べず、COMBOBOX は選んだ行の
//! 文字列を編集欄へ自分で写すので「今日」という見出しが照合語に化ける。ポップアップには
//! どちらの制約も無い。
//!
//! # 日付は開いた時点で解決する
//!
//! 「今日」は**絶対日付**（`after:YYYY-MM-DD before:YYYY-MM-DD`）として足す。相対日付のトークン（`after:7d`
//! 等）は検索の URL・タブ名・保存条件（#1451 / #1455）の意味論を先に決める必要があり、この
//! ポップアップの都合で文法を増やさない。その場限りの絞り込みなら、選んだ瞬間の日付で足りる。
//! 「今週」は**月曜起算**（ISO 週）。
//!
//! # `attr:hidden` のプリセットは置かない
//!
//! 隠し項目は「隠しファイルを表示」（#835）が OFF だと**一覧に載る前に**落ちる
//! （`StreamingSink` の `VisibilityFilter`）。既定は OFF なので、プリセットで `attr:hidden` を
//! 足しても既定状態では常に 0 件になり、「隠しファイルが無い」と誤読させる。トグルを裏で
//! ON にするのはフォルダー単位の設定（`ViewProperties.show_hidden`）を書き換える副作用で、
//! 絞り込みの操作が持つには重い。`attr:hidden` 自体は打てる（表示を ON にしていれば効く）。
//!
//! # 保存したフィルター（#1451）は同じポップアップの下段
//!
//! 固定表の下に、`[[saved_filters]]` に登録した利用者定義の条件を「名前 — 条件」の見出しで
//! 続けて並べる（[`mark_preset_menu`] のラベル流儀に揃えてある）。帯（[`menu::FILTER_PRESET_CMD_FIRST`]）
//! は固定表・保存段を通しで振り、選択の解決は [`PresetChoice`] が担う。呼び出しは
//! [`OmnibarController::replace_filter_query`] で、[`OmnibarController::append_filter_token`]
//! と違って**入力欄を置き換える**——保存したフィルターの名前は条件全体を指すので、残っている
//! 照合語へ単純に足すと名前と中身が食い違う。
//!
//! # 借用の区間割り（#1725）
//!
//! 開くのはコマンドの投函先（[`AppMessage::ShowPopupMenu`]）で、[`popup_host::with_state`] が
//! メニューのモーダルループを跨いで借用を「開く前 / メニュー中 / 閉じた後」に割る。固定表は
//! 値で運ぶものが無いが、保存したフィルターは件数・中身が設定次第なので
//! [`OmnibarController::resolve_saved_filters`] で読んだ結果を値で運ぶ（`PopupRequest::with_data`）。
//!
//! [`AppMessage::ShowPopupMenu`]: crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu
//! [`OmnibarController::replace_filter_query`]: super::OmnibarController::replace_filter_query
//! [`OmnibarController::append_filter_token`]: super::OmnibarController::append_filter_token
//! [`OmnibarController::resolve_saved_filters`]: super::OmnibarController::resolve_saved_filters
//! [`mark_preset_menu`]: super::mark_preset_menu

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use crate::domain::config::SavedFilterConfig;
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use chrono::{Datelike, NaiveDate};
use windows::Win32::Foundation::HWND;

/// 組み込みのプリセット。**この並びがポップアップの並び**で、帯
/// （[`menu::FILTER_PRESET_CMD_FIRST`]）の index もこの順。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterPreset {
    /// 今日更新されたもの（`after:<今日> before:<翌日>`）。
    Today,
    /// 今週（月曜起算）更新されたもの（`after:<今週の月曜> before:<次の月曜>`）。
    ThisWeek,
    /// 今月更新されたもの（`after:<今月 1 日> before:<翌月 1 日>`）。
    ThisMonth,
    /// 1 MB 以上（`size:>=1MB`）。
    AtLeast1Mb,
    /// 10 MB 以上（`size:>=10MB`）。
    AtLeast10Mb,
    /// 100 MB 以上（`size:>=100MB`）。
    AtLeast100Mb,
}

impl FilterPreset {
    /// 表示順の全件。
    pub const ALL: [FilterPreset; 6] = [
        Self::Today,
        Self::ThisWeek,
        Self::ThisMonth,
        Self::AtLeast1Mb,
        Self::AtLeast10Mb,
        Self::AtLeast100Mb,
    ];

    /// ポップアップの行ラベルの i18n キー。
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Today => "filter-preset-today",
            Self::ThisWeek => "filter-preset-this-week",
            Self::ThisMonth => "filter-preset-this-month",
            Self::AtLeast1Mb => "filter-preset-min-1mb",
            Self::AtLeast10Mb => "filter-preset-min-10mb",
            Self::AtLeast100Mb => "filter-preset-min-100mb",
        }
    }

    /// 入力欄へ足すトークン。日付系は `today` を基準に絶対日付へ解決する。
    ///
    /// 日付は **`after:` と `before:` の対**（半開区間 `[開始, 終端)`）で足す。開始だけだと
    /// 「今日」に未来の更新日時（時計のずれ・書庫から展開した項目）まで一致し、ラベルと
    /// 食い違う（PR#2215 レビュー）。終端は「今日」なら翌日、「今週」なら次の月曜、
    /// 「今月」なら翌月 1 日で、`before:` がその日の 00:00 より前を取るので端はちょうど収まる。
    pub fn token(self, today: NaiveDate) -> String {
        use crate::domain::virtual_path::format_date;
        let range = |start: NaiveDate, end: NaiveDate| {
            format!("after:{} before:{}", format_date(start), format_date(end))
        };
        match self {
            Self::Today => range(today, today + chrono::Days::new(1)),
            Self::ThisWeek => {
                let monday =
                    today - chrono::Days::new(u64::from(today.weekday().num_days_from_monday()));
                range(monday, monday + chrono::Days::new(7))
            }
            Self::ThisMonth => {
                // 1 日は必ず存在するので `with_day(1)` は失敗しない。翌月 1 日は 12 月だけ年を繰り上げる。
                let first = today.with_day(1).unwrap_or(today);
                let next_first = if first.month() == 12 {
                    first
                        .with_year(first.year() + 1)
                        .and_then(|d| d.with_month(1))
                } else {
                    first.with_month(first.month() + 1)
                }
                .unwrap_or(first);
                range(first, next_first)
            }
            Self::AtLeast1Mb => "size:>=1MB".to_string(),
            Self::AtLeast10Mb => "size:>=10MB".to_string(),
            Self::AtLeast100Mb => "size:>=100MB".to_string(),
        }
    }

    /// 帯の中でのコマンド id。
    fn cmd_id(self) -> usize {
        let index = Self::ALL
            .iter()
            .position(|p| *p == self)
            .expect("ALL に載っている");
        menu::FILTER_PRESET_CMD_FIRST + index
    }

    /// 選ばれたコマンド id をプリセットへ引き直す。帯の外（0 = 未選択・他のコマンド）と
    /// 帯の中でも表に無い位置は `None`。
    pub fn from_cmd(cmd: usize) -> Option<Self> {
        let index = menu::filter_preset_cmd_index(cmd)?;
        Self::ALL.get(index).copied()
    }
}

/// 選ばれたコマンド id の解決結果。固定表（[`FilterPreset`]）か、保存したフィルターの段
/// （`saved` 配列の index）かを区別する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresetChoice {
    /// 組み込みの固定プリセット。
    Builtin(FilterPreset),
    /// 保存したフィルター段の index（`resolve_choice` を呼んだときの一覧の中でだけ意味を持つ）。
    Saved(usize),
}

/// 帯の総容量（固定表 + 保存段）。
const CMD_CAPACITY: usize = menu::FILTER_PRESET_CMD_LAST - menu::FILTER_PRESET_CMD_FIRST + 1;

/// 保存したフィルター段に載せられる最大件数（固定表の分を引いた残り）。
const SAVED_SLOT_CAPACITY: usize = CMD_CAPACITY - FilterPreset::ALL.len();

/// 選ばれたコマンド id を [`PresetChoice`] へ解決する。`saved_len` は開いた時点で読んだ
/// 保存したフィルターの件数——帯に収まらない index（`saved_len` 以上）は `None`。
/// 帯の外（0 = 未選択・他のコマンド）も `None`。
fn resolve_choice(cmd: usize, saved_len: usize) -> Option<PresetChoice> {
    let index = menu::filter_preset_cmd_index(cmd)?;
    if let Some(preset) = FilterPreset::ALL.get(index) {
        return Some(PresetChoice::Builtin(*preset));
    }
    let saved_index = index - FilterPreset::ALL.len();
    let shown = saved_len.min(SAVED_SLOT_CAPACITY);
    (saved_index < shown).then_some(PresetChoice::Saved(saved_index))
}

/// プリセットのポップアップを開き、選ばれたトークンを絞り込みの入力欄へ足す（#1356 / #1451）。
///
/// # Safety
///
/// UI スレッドから呼ぶこと。`window` はメインウィンドウで、`GWLP_USERDATA` に有効な
/// `WindowState`（または null）が載っていること。
pub unsafe fn open(window: HWND) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let anchor = popup_host::active_list_anchor(state, window);
                let saved = super::OmnibarController::resolve_saved_filters(state);
                let Some(builder) = build_menu(state, &saved) else {
                    log::warn!("即時フィルターのプリセットのポップアップを作れなかった");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor).with_data(saved))
            },
            |state, cmd, saved: Vec<SavedFilterConfig>| {
                match resolve_choice(cmd, saved.len()) {
                    Some(PresetChoice::Builtin(preset)) => {
                        let token = preset.token(chrono::Local::now().date_naive());
                        super::OmnibarController::append_filter_token(state, window, &token);
                    }
                    Some(PresetChoice::Saved(index)) => {
                        if let Some(preset) = saved.get(index) {
                            super::OmnibarController::replace_filter_query(
                                state,
                                window,
                                preset.query(),
                            );
                        }
                    }
                    None => {}
                }
                // `activate` の `SetFocus` が同期で `CBN_SETFOCUS` を返す再入は `/` キーの
                // 経路と同じで、そのハンドラーはモードを読むだけ。絞り込みの適用自体は
                // モデルの再構築と再描画で、後回しにするものは無い。
                || {}
            },
        );
    }
}

/// 候補をポップアップへ積む。固定表の後に、1 件以上あれば区切りを入れて保存したフィルターを
/// 続ける。
fn build_menu(state: &WindowState, saved: &[SavedFilterConfig]) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));
    for (index, preset) in FilterPreset::ALL.iter().enumerate() {
        // 日付とサイズの間に区切りを入れる（種類ごとの帯）。
        if matches!(preset, FilterPreset::AtLeast1Mb) {
            builder = builder.add_separator();
        }
        let label = numbered_label(index, &crate::infrastructure::i18n::tr(preset.label_key()));
        builder = builder.add_item(preset.cmd_id(), &label);
    }

    let (items, dropped) = saved_menu_items(saved);
    if !items.is_empty() || dropped > 0 {
        builder = builder.add_separator();
    }
    for (id, label) in &items {
        builder = builder.add_item(*id, label);
    }
    if dropped > 0 {
        builder = builder
            .add_separator()
            // 無効項目の id は「何も選ばれなかった」と同じ 0 にする（`mark_preset_menu` と同型）。
            .add_disabled_item(0, &crate::fl!("mark-preset-truncated", count = dropped));
    }
    Some(builder)
}

/// 保存したフィルターから (コマンド id, ラベル) の並びと、**帯に載りきらず落とした件数**を作る。
/// 番号付けは固定表から通しで続ける（`FilterPreset::ALL.len()` から始まる）。
fn saved_menu_items(saved: &[SavedFilterConfig]) -> (Vec<(usize, String)>, usize) {
    let shown = saved.len().min(SAVED_SLOT_CAPACITY);
    let items = saved[..shown]
        .iter()
        .enumerate()
        .map(|(i, preset)| {
            let index = FilterPreset::ALL.len() + i;
            (
                menu::FILTER_PRESET_CMD_FIRST + index,
                numbered_label(index, &super::saved_filter_menu::display_label(preset)),
            )
        })
        .collect();
    (items, saved.len() - shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("test date")
    }

    /// 「今日」はその日から翌日、「今週」は月曜起算で次の月曜まで、「今月」は 1 日から翌月 1 日まで
    /// （いずれも `before:` は含まない半開区間。未来の更新日時は一致しない）。
    #[test]
    fn date_presets_resolve_against_the_given_day() {
        // 2026-09-22 は火曜日。
        let today = date("2026-09-22");
        assert_eq!(
            FilterPreset::Today.token(today),
            "after:2026-09-22 before:2026-09-23"
        );
        assert_eq!(
            FilterPreset::ThisWeek.token(today),
            "after:2026-09-21 before:2026-09-28"
        );
        assert_eq!(
            FilterPreset::ThisMonth.token(today),
            "after:2026-09-01 before:2026-10-01"
        );
        // 月曜日なら「今週」は今日から。
        assert_eq!(
            FilterPreset::ThisWeek.token(date("2026-09-21")),
            "after:2026-09-21 before:2026-09-28"
        );
        // 日曜日は前の月曜まで戻る（週をまたぐ・月をまたぐ）。終端は翌日。
        assert_eq!(
            FilterPreset::ThisWeek.token(date("2026-11-01")),
            "after:2026-10-26 before:2026-11-02"
        );
        // 年末: 「今日」「今月」の終端は年を繰り上げる。
        assert_eq!(
            FilterPreset::Today.token(date("2026-12-31")),
            "after:2026-12-31 before:2027-01-01"
        );
        assert_eq!(
            FilterPreset::ThisMonth.token(date("2026-12-31")),
            "after:2026-12-01 before:2027-01-01"
        );
    }

    /// 日付プリセットは未来の更新日時を通さない（`before:` が効く）。
    #[test]
    fn date_presets_exclude_future_timestamps() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::SearchQuery;
        let today = date("2026-09-22");
        let query = SearchQuery::parse_omnibar_text(&FilterPreset::Today.token(today));
        let matcher = query.matcher();
        let at = |d: &str| {
            let naive = date(d).and_hms_opt(12, 0, 0).expect("noon");
            let local = chrono::TimeZone::from_local_datetime(&chrono::Local, &naive)
                .earliest()
                .expect("local noon");
            std::time::SystemTime::from(local)
        };
        let item = |d: &str| {
            let mut item = FileItem::new(
                "a.txt".to_string(),
                std::path::PathBuf::from(r"C:\work\a.txt"),
                FileType::File,
                0,
                None,
                0,
            );
            item.last_modified = Some(at(d));
            item
        };
        assert!(matcher.matches(&item("2026-09-22")));
        assert!(
            !matcher.matches(&item("2026-09-23")),
            "翌日は「今日」ではない"
        );
        assert!(!matcher.matches(&item("2026-09-21")));
    }

    /// サイズのプリセットは日付に依らない固定トークン。
    #[test]
    fn size_presets_are_fixed_tokens() {
        let today = date("2026-09-22");
        assert_eq!(FilterPreset::AtLeast1Mb.token(today), "size:>=1MB");
        assert_eq!(FilterPreset::AtLeast10Mb.token(today), "size:>=10MB");
        assert_eq!(FilterPreset::AtLeast100Mb.token(today), "size:>=100MB");
    }

    /// `attr:hidden` のプリセットは置かない（既定の「隠しファイルを表示 OFF」では列挙時点で
    /// 落ちていて常に 0 件になる）。
    #[test]
    fn no_preset_emits_attr_hidden() {
        let today = date("2026-09-22");
        assert!(
            FilterPreset::ALL
                .iter()
                .all(|p| !p.token(today).starts_with("attr:")),
            "attr: のプリセットは表示トグルの副作用が要るので置かない"
        );
    }

    /// 全プリセットのトークンは検索の文法として読めて、条件として残る（黙って落ちない）。
    #[test]
    fn every_preset_token_parses_into_a_condition() {
        use crate::domain::virtual_path::SearchQuery;
        let today = date("2026-09-22");
        for preset in FilterPreset::ALL {
            let query = SearchQuery::parse_omnibar_text(&preset.token(today));
            assert!(!query.is_empty(), "{preset:?}");
            assert!(query.term.is_empty(), "{preset:?} が検索語へ落ちている");
        }
    }

    /// 帯の id は表の並びと 1:1 で往復し、帯の外は何も返さない。
    #[test]
    fn cmd_ids_round_trip_through_the_band() {
        for (index, preset) in FilterPreset::ALL.iter().enumerate() {
            assert_eq!(preset.cmd_id(), menu::FILTER_PRESET_CMD_FIRST + index);
            assert_eq!(FilterPreset::from_cmd(preset.cmd_id()), Some(*preset));
        }
        assert_eq!(FilterPreset::from_cmd(0), None);
        assert_eq!(
            FilterPreset::from_cmd(menu::FILTER_PRESET_CMD_FIRST + FilterPreset::ALL.len()),
            None
        );
        assert_eq!(FilterPreset::from_cmd(menu::MARK_PRESET_CMD_FIRST), None);
        assert!(
            FilterPreset::ALL.len()
                <= menu::FILTER_PRESET_CMD_LAST - menu::FILTER_PRESET_CMD_FIRST + 1
        );
    }

    fn saved(name: &str, query: &str) -> SavedFilterConfig {
        SavedFilterConfig {
            name: Some(name.to_string()),
            query: Some(query.to_string()),
        }
    }

    /// 固定表の index は `Builtin`、それ以降は `Saved(i)` に解決する。`saved_len` を超える
    /// index・帯の外は `None`（落ちる＝固定表と保存段の境界ずれ）。
    #[test]
    fn resolve_choice_splits_builtin_and_saved() {
        assert_eq!(
            resolve_choice(FilterPreset::Today.cmd_id(), 2),
            Some(PresetChoice::Builtin(FilterPreset::Today))
        );
        assert_eq!(
            resolve_choice(FilterPreset::AtLeast100Mb.cmd_id(), 2),
            Some(PresetChoice::Builtin(FilterPreset::AtLeast100Mb))
        );
        let saved_first = menu::FILTER_PRESET_CMD_FIRST + FilterPreset::ALL.len();
        assert_eq!(resolve_choice(saved_first, 2), Some(PresetChoice::Saved(0)));
        assert_eq!(
            resolve_choice(saved_first + 1, 2),
            Some(PresetChoice::Saved(1))
        );
        // saved_len を超える index は帯の中でも None。
        assert_eq!(resolve_choice(saved_first + 2, 2), None);
        // 帯の外・未選択。
        assert_eq!(resolve_choice(0, 2), None);
        assert_eq!(resolve_choice(menu::MARK_PRESET_CMD_FIRST, 2), None);
        assert_eq!(resolve_choice(menu::FILTER_PRESET_CMD_LAST + 1, 2), None);
    }

    /// 保存したフィルターは固定表から通し番号で続き、帯の容量を超えた分は落とす。
    #[test]
    fn saved_menu_items_continue_numbering_and_drop_overflow() {
        let (items, dropped) = saved_menu_items(&[saved("大きい画像", "*.jpg size:>=1MB")]);
        assert_eq!(dropped, 0);
        let expected_index = FilterPreset::ALL.len();
        assert_eq!(
            items,
            vec![(
                menu::FILTER_PRESET_CMD_FIRST + expected_index,
                format!("&{} 大きい画像 — *.jpg size:>=1MB", expected_index + 1)
            )]
        );

        let many: Vec<SavedFilterConfig> = (0..SAVED_SLOT_CAPACITY + 3)
            .map(|i| saved(&format!("p{i}"), "*"))
            .collect();
        let (items, dropped) = saved_menu_items(&many);
        assert_eq!(items.len(), SAVED_SLOT_CAPACITY);
        assert_eq!(dropped, 3);
        assert_eq!(items.last().expect("末尾").0, menu::FILTER_PRESET_CMD_LAST);
    }
}
