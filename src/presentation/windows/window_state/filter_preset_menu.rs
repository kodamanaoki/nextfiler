//! 即時フィルターのプリセットを選ぶポップアップ（#1356）。
//!
//! 「今日」「今週」「今月」「1 MB 以上」のような**組み込みの固定条件**を
//! 一覧から選ぶと、対応するトークン（`after:2026-09-22` / `size:>=1MB`）が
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
//! 「今日」は**絶対日付**（`after:YYYY-MM-DD`）として足す。相対日付のトークン（`after:7d`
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
//! # 借用の区間割り（#1725）
//!
//! 開くのはコマンドの投函先（[`AppMessage::ShowPopupMenu`]）で、[`popup_host::with_state`] が
//! メニューのモーダルループを跨いで借用を「開く前 / メニュー中 / 閉じた後」に割る。候補は
//! 固定表なので値で運ぶものは無く、選ばれた id は [`FilterPreset::from_cmd`] で表へ引き直す。
//!
//! [`AppMessage::ShowPopupMenu`]: crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use chrono::{Datelike, NaiveDate};
use windows::Win32::Foundation::HWND;

/// 組み込みのプリセット。**この並びがポップアップの並び**で、帯
/// （[`menu::FILTER_PRESET_CMD_FIRST`]）の index もこの順。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterPreset {
    /// 今日更新されたもの（`after:<今日>`）。
    Today,
    /// 今週（月曜起算）更新されたもの（`after:<今週の月曜>`）。
    ThisWeek,
    /// 今月更新されたもの（`after:<今月 1 日>`）。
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
    pub fn token(self, today: NaiveDate) -> String {
        use crate::domain::virtual_path::format_date;
        match self {
            Self::Today => format!("after:{}", format_date(today)),
            Self::ThisWeek => {
                let monday =
                    today - chrono::Days::new(u64::from(today.weekday().num_days_from_monday()));
                format!("after:{}", format_date(monday))
            }
            Self::ThisMonth => {
                // 1 日は必ず存在するので `with_day(1)` は失敗しない。
                let first = today.with_day(1).unwrap_or(today);
                format!("after:{}", format_date(first))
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

/// プリセットのポップアップを開き、選ばれたトークンを絞り込みの入力欄へ足す（#1356）。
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
                let Some(builder) = build_menu(state) else {
                    log::warn!("即時フィルターのプリセットのポップアップを作れなかった");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor))
            },
            |state, cmd, ()| {
                if let Some(preset) = FilterPreset::from_cmd(cmd) {
                    let token = preset.token(chrono::Local::now().date_naive());
                    super::OmnibarController::append_filter_token(state, window, &token);
                }
                // `activate` の `SetFocus` が同期で `CBN_SETFOCUS` を返す再入は `/` キーの
                // 経路と同じで、そのハンドラーはモードを読むだけ。絞り込みの適用自体は
                // モデルの再構築と再描画で、後回しにするものは無い。
                || {}
            },
        );
    }
}

/// 候補をポップアップへ積む。
fn build_menu(state: &WindowState) -> Option<MenuBuilder> {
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
    Some(builder)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("test date")
    }

    /// 「今日」はその日の絶対日付、「今週」は月曜起算、「今月」は 1 日。
    #[test]
    fn date_presets_resolve_against_the_given_day() {
        // 2026-09-22 は火曜日。
        let today = date("2026-09-22");
        assert_eq!(FilterPreset::Today.token(today), "after:2026-09-22");
        assert_eq!(FilterPreset::ThisWeek.token(today), "after:2026-09-21");
        assert_eq!(FilterPreset::ThisMonth.token(today), "after:2026-09-01");
        // 月曜日なら「今週」は今日そのもの。
        assert_eq!(
            FilterPreset::ThisWeek.token(date("2026-09-21")),
            "after:2026-09-21"
        );
        // 日曜日は前の月曜まで戻る（週をまたぐ・月をまたぐ）。
        assert_eq!(
            FilterPreset::ThisWeek.token(date("2026-11-01")),
            "after:2026-10-26"
        );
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
}
