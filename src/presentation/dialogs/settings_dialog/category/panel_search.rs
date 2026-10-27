//! 「検索 > 索引」パネル（#651）。`search://` の実行で voidtools Everything の索引を使うか。
//!
//! [`panel_migemo`](super::panel_migemo) と同じく、設定したのに効いているか分からないままに
//! しないため、常駐している Everything の版を実行時に読んで状態行へ出す
//! （[`crate::infrastructure::everything_search::probe_version`]）。索引の有無は結果を変えない
//! ——Everything が居なければ従来どおりの走査に落ちるだけなので、既定はオンにしてある
//! （[`initial_check`] の doc を参照）。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（2600 番台までは使用済み）。
pub const ID_SEARCH_EVERYTHING_CHECK: i32 = 2600;
pub const ID_SEARCH_EVERYTHING_DESC: i32 = 2601;
pub const ID_SEARCH_EVERYTHING_STATUS: i32 = 2602;

// `windows` crate はボタンのスタイル・メッセージ定数を出していないので、他のパネルと同じく
// ここで定義する（値は winuser.h）。
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

// 96dpi 換算。
const CHECK: (i32, i32, i32, i32) = (16, 12, 460, 20);
const STATUS: (i32, i32, i32, i32) = (34, 34, 442, 20);
const DESC: (i32, i32, i32, i32) = (34, 60, 442, 200);

const ALL_IDS: [i32; 3] = [
    ID_SEARCH_EVERYTHING_CHECK,
    ID_SEARCH_EVERYTHING_DESC,
    ID_SEARCH_EVERYTHING_STATUS,
];

/// 検索カテゴリのパネル。
pub struct SearchPanel {
    container: HWND,
    check: HWND,
}

/// チェックボックスが入っているか。
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` はこのパネルが保持する有効なチェックボックス。
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// 読み込み時の初期チェック状態。
///
/// `None` は**チェック済み**（既定オン）にする——`panel_parallel` の「既定オフ」とは逆になる。
/// 並列実行は媒体次第で悪化しうる能動的な変更だが、Everything の索引利用は結果を変えない
/// （行の集合は走査と同じ）うえ、常駐していなければ何も起きず従来どおり走査へ落ちるだけ
/// なので、害の無い既定をオンにできる。
fn initial_check(value: Option<bool>) -> bool {
    value.unwrap_or(true)
}

/// 常駐している Everything の版に応じた状態文。
fn status_text(version: Option<&str>) -> String {
    match version {
        Some(version) => crate::fl!(
            "settings-search-everything-status-running",
            version = version
        ),
        None => crate::fl!("settings-search-everything-status-missing"),
    }
}

/// 検索パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let search = config.search.clone().unwrap_or_default();

    let check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-search-everything-check"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(CHECK.0, CHECK.1, CHECK.2, CHECK.3)
        .id(ID_SEARCH_EVERYTHING_CHECK)
        .build()?;
    // SAFETY: `check` は直前に作った有効なチェックボックス。
    unsafe {
        let state = if initial_check(search.everything) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
    }

    // UI スレッドで同期に問い合わせる（全パネルはダイアログを開く前にまとめて作られる）。
    // 待ちは `probe_version` 側の合計予算（300ms）で頭打ちなので、migemo のように背景
    // スレッドと状態セルを置くほどではない——超えたら「起動していない」側の表示になるだけ。
    let version = crate::infrastructure::everything_search::probe_version();
    ControlBuilder::new(parent, dpi)
        .text(&status_text(version.as_deref()))
        .rect(STATUS.0, STATUS.1, STATUS.2, STATUS.3)
        .id(ID_SEARCH_EVERYTHING_STATUS)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-search-everything-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_SEARCH_EVERYTHING_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(SearchPanel {
        container: parent,
        check,
    }))
}

impl SettingsPanel for SearchPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。
        let mut search = config.search.clone().unwrap_or_default();
        search.everything = Some(is_checked(self.check));
        config.search = Some(search);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let place = |ctrl: HWND, r: (i32, i32, i32, i32)| unsafe {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(r.0, dpi),
                s(r.1, dpi),
                s(r.2, dpi),
                s(r.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_SEARCH_EVERYTHING_STATUS) {
                place(ctrl, STATUS);
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_SEARCH_EVERYTHING_DESC) {
                place(ctrl, DESC);
            }
        }
        place(self.check, CHECK);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 読み込み時の初期表示は保存値どおり。`None` は既定オンなのでチェック済み——
    /// ここがずれると、開いて閉じるだけで既定と違う値が書き戻される。
    #[test]
    fn initial_check_follows_the_saved_value() {
        assert!(initial_check(None));
        assert!(!initial_check(Some(false)));
        assert!(initial_check(Some(true)));
    }

    /// 常駐していれば版を、いなければ「走査に戻る」ことを伝える文になる。
    ///
    /// i18n のローダーはプロセス全体で 1 つで、同じテストバイナリの別のテストが途中で
    /// 初期化しうる（#1663）。期待値は産出の**前後 2 回**引き、どちらかと一致すればよい
    /// （`i18n::resolved_like` と同じ形。引数つきのキーは `tr` で引けないので手で 2 回引く）。
    #[test]
    fn status_text_names_the_version_when_running() {
        crate::tests::i18n::init_i18n();
        let expect_running = || {
            crate::fl!(
                "settings-search-everything-status-running",
                version = "1.4.1.1032"
            )
        };
        let before = expect_running();
        let running = status_text(Some("1.4.1.1032"));
        let after = expect_running();
        assert!(
            running == before || running == after,
            "{running:?} は running の解決結果ではない（前 {before:?} / 後 {after:?}）"
        );

        let missing = crate::infrastructure::i18n::resolved_like(
            "settings-search-everything-status-missing",
            || status_text(None),
        )
        .unwrap();
        assert_ne!(running, missing);
    }
}
