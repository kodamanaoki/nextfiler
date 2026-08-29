//! 「一般 > 確認と自動化 > 操作前の確認」パネル（#1484）。
//!
//! 操作を始める前に確認を出すかを種別ごとに選び、あわせて「マーク（チェック）を 1 つも
//! 付けずに操作キーを押したとき」の既定動作を選ぶ。
//!
//! **「確認と自動化」は枝**で、その下に確認を**増やす**側（ここ）と**減らす**側
//! （[`panel_unattended`](super::panel_unattended), #1448）が並ぶ。1 枚に収めなかったのは
//! 高さが足りなかったからで、同じ枝に並べることで #1448 の「増やす設定と減らす設定が別の
//! 場所にあると、利用者はどちらか一方しか見つけられない」は保っている。
//!
//! **チェックボックスの並びと既定値は [`ConfirmableOp`] が単一ソース**。初期チェックは
//! [`ConfirmableOp::default_enabled`] から引くので、config 側の既定（`None` の解釈）と
//! ここの初期表示が食い違えない。**削除の 2 つだけ既定がオン**——削除の確認はもともと
//! 常に出ているので、ここは確認を減らす側のトグルになる。
//!
//! 「マークが無いとき」の選択肢も並び順ではなく [`UnmarkedAction`] が単一ソースで、表示名は
//! 型から `match` で引き、保存値は `as_config_str` が書く（無人モードのコンボと同じ規約。
//! 並び順と綴りを別々に書き並べると、選択肢を 1 つ挟んだ瞬間にラベルと保存値が入れ違い、
//! しかも「index ↔ config 文字列の往復」テストは両方が同じ配列由来なので緑のまま通る）。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::domain::confirm_policy::{ConfirmableOp, ConfirmationPolicy, UnmarkedAction};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに帯を分ける（1900 番台は無人モード）。
pub const ID_CONFIRM_BEFORE_DESC_LABEL: i32 = 2000;
pub const ID_CONFIRM_BEFORE_CHECK_BASE: i32 = 2001;
pub const ID_CONFIRM_BEFORE_CHECKS_DESC: i32 = 2005;
pub const ID_CONFIRM_BEFORE_UNMARKED_LABEL: i32 = 2006;
pub const ID_CONFIRM_BEFORE_UNMARKED_COMBO: i32 = 2007;
pub const ID_CONFIRM_BEFORE_UNMARKED_DESC: i32 = 2008;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;
// `windows` crate はボタンのスタイル・メッセージ定数を出していないので、他のパネルと同じく
// ここで定義する（値は winuser.h）。
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// 「マークが無いとき」コンボの並び（**単一ソース**）。先頭は現行挙動。
const UNMARKED_CHOICES: [UnmarkedAction; 3] = [
    UnmarkedAction::Operate,
    UnmarkedAction::Mark,
    UnmarkedAction::Nothing,
];

/// チェックボックス 1 つの表示名。並び順とは独立に、種別そのものから引く。
fn op_label(op: ConfirmableOp) -> String {
    match op {
        ConfirmableOp::Copy => crate::fl!("settings-confirm-before-copy"),
        ConfirmableOp::Move => crate::fl!("settings-confirm-before-move"),
        ConfirmableOp::Delete => crate::fl!("settings-confirm-before-delete"),
        ConfirmableOp::PermanentDelete => crate::fl!("settings-confirm-before-delete-permanent"),
    }
}

/// 「マークが無いとき」の選択肢 1 つの表示名。規約は [`op_label`] と同じ。
fn unmarked_label(action: UnmarkedAction) -> String {
    match action {
        UnmarkedAction::Operate => crate::fl!("settings-confirm-before-unmarked-operate"),
        UnmarkedAction::Mark => crate::fl!("settings-confirm-before-unmarked-mark"),
        UnmarkedAction::Nothing => crate::fl!("settings-confirm-before-unmarked-nothing"),
    }
}

// 行送りは 96dpi 換算で 20px（他のパネルと同じ見積もり）。パネル領域の高さは 446px
// （`layout::BUTTON_AREA_TOP`）で、下端 12px を余白に残すため**中身は 434px まで**。
//
// 説明は 3 行ぶん。幅 460 は全角およそ 30 文字。
const DESC: (i32, i32, i32, i32) = (16, 12, 460, 60);
/// チェックボックス 1 個の高さと行送り（96dpi）。ラベルは 1 行で収まる長さにしてある。
const CHECK_HEIGHT: i32 = 20;
const CHECK_PITCH: i32 = 22;
const CHECK_FIRST_Y: i32 = 84;
const CHECK_X: i32 = 16;
const CHECK_WIDTH: i32 = 460;
// チェック群の補足。**4 行ぶん**——幅 442 は全角およそ 27 文字で、削除の既定がオンである
// ことと、ごみ箱の中の恒久削除には効かないことを書くので ja でも 3 行になる。
// en はそれより長い（#1448 は ja だけ見て en の 1 行を切った）。
const CHECKS_DESC: (i32, i32, i32, i32) = (34, 176, 442, 80);
// **2 行ぶん取る**（#1448 と同じ理由）。en の文言はこのパネルで最長になりうるので、
// 1 行ちょうどに収まっても余裕 0px なら 2 行ぶん確保する。
const UNMARKED_LABEL: (i32, i32, i32, i32) = (16, 264, 460, 40);
// コンボは高さにドロップダウンぶんを含める（`CBS_DROPDOWNLIST` の慣例。閉じた高さは自動）。
const UNMARKED_COMBO: (i32, i32, i32, i32) = (16, 308, 460, 200);
// 説明はコンボの**閉じた**高さぶんを空けた下。**5 行ぶん**。STATIC は余った高さを描かないが、
// 足りない行は黙って切るので、実機（144DPI / Yu Gothic UI）で ja / en 両方を測って決める。
const UNMARKED_DESC: (i32, i32, i32, i32) = (16, 336, 460, 96);

/// チェックボックスの id（種別の並び順）。
fn check_id(index: usize) -> i32 {
    ID_CONFIRM_BEFORE_CHECK_BASE + index as i32
}

/// チェックボックスの矩形（種別の並び順）。
fn check_rect(index: usize) -> (i32, i32, i32, i32) {
    (
        CHECK_X,
        CHECK_FIRST_Y + CHECK_PITCH * index as i32,
        CHECK_WIDTH,
        CHECK_HEIGHT,
    )
}

/// フォント適用・再配置が触る id の全部。**チェックボックスは種別の数から導く**ので、
/// 種別を 1 つ足したときに書き足し忘れができない。
fn all_ids() -> Vec<i32> {
    let mut ids: Vec<i32> = (0..ConfirmableOp::ALL.len()).map(check_id).collect();
    ids.extend([
        ID_CONFIRM_BEFORE_DESC_LABEL,
        ID_CONFIRM_BEFORE_CHECKS_DESC,
        ID_CONFIRM_BEFORE_UNMARKED_LABEL,
        ID_CONFIRM_BEFORE_UNMARKED_COMBO,
        ID_CONFIRM_BEFORE_UNMARKED_DESC,
    ]);
    ids
}

/// 操作前の確認カテゴリのパネル。
pub struct ConfirmBeforePanel {
    container: HWND,
    /// 種別の並び順のチェックボックス。
    checks: Vec<HWND>,
    unmarked: HWND,
}

/// 動作をコンボの選択 index にする。並びに無い値は先頭（現行挙動）へ倒れる。
///
/// 綴り → 動作の解決は [`UnmarkedAction::from_config_str`] が単独で持つので、ここは
/// 「動作 → 並びの位置」だけを答える。両方をここで書くと、未知の綴りの倒し方が 2 か所に
/// 散る（#1885 の「読む場所は 1 か所」と同じ規約）。
fn unmarked_index(action: UnmarkedAction) -> usize {
    UNMARKED_CHOICES
        .iter()
        .position(|c| *c == action)
        .unwrap_or(0)
}

/// チェックボックスが入っているか。
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` はこのパネルが保持する有効なチェックボックス。
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// 操作前の確認パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    // **既定の解決は config 側と同じ 1 か所**（`ConfirmationPolicy::from_config`）。
    // ここで `unwrap_or(false)` などと書くと、削除の既定オンがパネルにだけ反映されない。
    let policy = ConfirmationPolicy::from_config(config);

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-before-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_CONFIRM_BEFORE_DESC_LABEL)
        .build()?;

    let mut checks = Vec::with_capacity(ConfirmableOp::ALL.len());
    for (index, op) in ConfirmableOp::ALL.iter().enumerate() {
        let rect = check_rect(index);
        let check = ControlBuilder::new(parent, dpi)
            .class(w!("BUTTON"))
            .text(&op_label(*op))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
            .rect(rect.0, rect.1, rect.2, rect.3)
            .id(check_id(index))
            .build()?;
        // SAFETY: `check` は直前に作った有効なチェックボックス。
        unsafe {
            let state = if policy.before(*op) {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            };
            SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
        }
        checks.push(check);
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-before-checks-description"))
        .rect(CHECKS_DESC.0, CHECKS_DESC.1, CHECKS_DESC.2, CHECKS_DESC.3)
        .id(ID_CONFIRM_BEFORE_CHECKS_DESC)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-before-unmarked-label"))
        .rect(
            UNMARKED_LABEL.0,
            UNMARKED_LABEL.1,
            UNMARKED_LABEL.2,
            UNMARKED_LABEL.3,
        )
        .id(ID_CONFIRM_BEFORE_UNMARKED_LABEL)
        .build()?;

    let unmarked = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(
            UNMARKED_COMBO.0,
            UNMARKED_COMBO.1,
            UNMARKED_COMBO.2,
            UNMARKED_COMBO.3,
        )
        .id(ID_CONFIRM_BEFORE_UNMARKED_COMBO)
        .build()?;
    for choice in UNMARKED_CHOICES {
        let wide: Vec<u16> = unmarked_label(choice)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` は NUL 終端で、`SendMessageW` の呼び出し中は生存している。
        unsafe {
            SendMessageW(
                unmarked,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    // SAFETY: `unmarked` は直前に作った有効なコンボボックス。
    unsafe {
        SendMessageW(
            unmarked,
            CB_SETCURSEL,
            Some(WPARAM(unmarked_index(policy.unmarked))),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-before-unmarked-description"))
        .rect(
            UNMARKED_DESC.0,
            UNMARKED_DESC.1,
            UNMARKED_DESC.2,
            UNMARKED_DESC.3,
        )
        .id(ID_CONFIRM_BEFORE_UNMARKED_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &all_ids(), h_font);

    Ok(Box::new(ConfirmBeforePanel {
        container: parent,
        checks,
        unmarked,
    }))
}

impl SettingsPanel for ConfirmBeforePanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。
        let mut confirmations = config.confirmations.clone().unwrap_or_default();
        // 種別と保存先の対応は**ここ 1 か所**。並び順の index で書くと、種別を 1 つ挟んだ
        // 瞬間に別のトグルへ保存される（#1344 / #1440 と同じ形）。
        for (op, ctrl) in ConfirmableOp::ALL.iter().zip(&self.checks) {
            let value = Some(is_checked(*ctrl));
            match op {
                ConfirmableOp::Copy => confirmations.before_copy = value,
                ConfirmableOp::Move => confirmations.before_move = value,
                ConfirmableOp::Delete => confirmations.before_delete = value,
                ConfirmableOp::PermanentDelete => confirmations.before_permanent_delete = value,
            }
        }
        // SAFETY: `self.unmarked` はこのパネルが保持する有効なコンボボックス。
        let index = unsafe {
            SendMessageW(
                self.unmarked,
                CB_GETCURSEL,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0
        };
        // 範囲外（未選択の -1 を含む）は先頭＝現行挙動へ倒す。
        let action = usize::try_from(index)
            .ok()
            .and_then(|i| UNMARKED_CHOICES.get(i))
            .copied()
            .unwrap_or_default();
        confirmations.unmarked_action = Some(action.as_config_str().to_string());
        config.confirmations = Some(confirmations);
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
            for (id, rect) in [
                (ID_CONFIRM_BEFORE_DESC_LABEL, DESC),
                (ID_CONFIRM_BEFORE_CHECKS_DESC, CHECKS_DESC),
                (ID_CONFIRM_BEFORE_UNMARKED_LABEL, UNMARKED_LABEL),
                (ID_CONFIRM_BEFORE_UNMARKED_DESC, UNMARKED_DESC),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        for (index, ctrl) in self.checks.iter().enumerate() {
            place(*ctrl, check_rect(index));
        }
        place(self.unmarked, UNMARKED_COMBO);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &all_ids(), font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ConfirmationsConfig;

    /// 保存した綴りを読み戻すと、同じ選択肢の index に戻る。並び順と保存値を別々に書くと、
    /// 選択肢を 1 つ挟んだ瞬間に別の動作が保存される。
    #[test]
    fn unmarked_index_and_config_string_round_trip() {
        for (index, choice) in UNMARKED_CHOICES.iter().enumerate() {
            let resolved = UnmarkedAction::from_config_str(Some(choice.as_config_str()));
            assert_eq!(unmarked_index(resolved), index, "{choice:?}");
        }
    }

    /// 未設定・未知の綴りは先頭（＝現行挙動）を選ぶ。**先頭が現行挙動であること自体**を
    /// 固定する——並びを入れ替えると、設定を触っていない利用者の操作キーが黙って効かなくなる。
    #[test]
    fn the_first_unmarked_choice_is_the_current_behaviour() {
        assert_eq!(unmarked_index(UnmarkedAction::from_config_str(None)), 0);
        assert_eq!(
            unmarked_index(UnmarkedAction::from_config_str(Some("bogus"))),
            0
        );
        assert_eq!(UNMARKED_CHOICES[0], UnmarkedAction::Operate);
    }

    /// 設定に既に入っている値がコンボの初期選択になる。**パネルが読むのと同じ
    /// [`ConfirmationPolicy`] を通す**——ここで `from_config_str` を直に呼ぶと、
    /// `create` が実際に見ている経路（config → policy → index）を測らない。
    #[test]
    fn a_saved_unmarked_action_selects_its_own_entry() {
        let config = Config {
            confirmations: Some(ConfirmationsConfig {
                unmarked_action: Some(UnmarkedAction::Nothing.as_config_str().to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let policy = ConfirmationPolicy::from_config(&config);
        assert_eq!(unmarked_index(policy.unmarked), UNMARKED_CHOICES.len() - 1);
    }

    /// 設定を触っていない利用者のパネルは、削除の 2 つだけチェックが入る。
    ///
    /// **`create` が初期チェックを引くのと同じ 1 か所**（`ConfirmationPolicy::from_config`）を
    /// 通す。パネル側に既定を書き写すと、config の既定を変えたときに表示だけ取り残される。
    #[test]
    fn an_untouched_config_checks_only_the_two_delete_boxes() {
        let policy = ConfirmationPolicy::from_config(&Config::default());
        let checked: Vec<ConfirmableOp> = ConfirmableOp::ALL
            .iter()
            .copied()
            .filter(|op| policy.before(*op))
            .collect();
        assert_eq!(
            checked,
            vec![ConfirmableOp::Delete, ConfirmableOp::PermanentDelete]
        );
    }

    /// 表示名は選択肢ごとに違う。同じ文言が 2 つ並ぶと、利用者はどちらを選んだか分からない
    /// まま設定を保存する（i18n キーの写し間違いはこの形で出る）。
    #[test]
    fn every_label_is_distinct() {
        let checks: Vec<String> = ConfirmableOp::ALL.iter().map(|op| op_label(*op)).collect();
        let unique: std::collections::BTreeSet<&String> = checks.iter().collect();
        assert_eq!(unique.len(), checks.len(), "{checks:?}");

        let choices: Vec<String> = UNMARKED_CHOICES
            .iter()
            .map(|c| unmarked_label(*c))
            .collect();
        let unique: std::collections::BTreeSet<&String> = choices.iter().collect();
        assert_eq!(unique.len(), choices.len(), "{choices:?}");
    }

    /// チェックボックスの id と矩形が種別ごとに重ならない。**id が重なると 2 つの種別が
    /// 同じコントロールを指し**、矩形が重なると片方が隠れて押せなくなる。
    #[test]
    fn every_checkbox_gets_its_own_id_and_row() {
        let ids: Vec<i32> = (0..ConfirmableOp::ALL.len()).map(check_id).collect();
        let unique: std::collections::BTreeSet<&i32> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "{ids:?}");
        assert!(
            ids.iter().all(|id| *id < ID_CONFIRM_BEFORE_CHECKS_DESC),
            "チェックボックスの id が他のコントロールの帯へ食い込んでいる: {ids:?}"
        );

        for index in 1..ConfirmableOp::ALL.len() {
            let previous = check_rect(index - 1);
            let current = check_rect(index);
            assert!(
                previous.1 + previous.3 <= current.1,
                "{index} 行目が前の行に重なっている"
            );
        }
    }

    /// 全コントロールがパネル領域（96dpi 換算で高さ 446px）に収まる。
    ///
    /// **足りない高さは STATIC が黙って切る**（#1448 は実機で en の最後の 1 語を落とした）。
    /// はみ出しはそれ以前の問題で、コントロールごと画面の外に出る。下端 12px は余白。
    #[test]
    fn every_control_fits_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        let bottom = BUTTON_AREA_TOP - 12;
        let last_check = check_rect(ConfirmableOp::ALL.len() - 1);
        // コンボは矩形の高さにドロップダウンぶんを含むので、閉じた高さ（≒ 24px）で見る。
        let combo_closed = (UNMARKED_COMBO.0, UNMARKED_COMBO.1, UNMARKED_COMBO.2, 24);
        for (name, r) in [
            ("説明", DESC),
            ("最後のチェックボックス", last_check),
            ("チェック群の補足", CHECKS_DESC),
            ("マーク無しのラベル", UNMARKED_LABEL),
            ("マーク無しのコンボ", combo_closed),
            ("マーク無しの説明", UNMARKED_DESC),
        ] {
            assert!(
                r.1 + r.3 <= bottom,
                "{name} の下端 {} がパネル（{bottom}）を超えている",
                r.1 + r.3
            );
        }
        // 上から下へ、重ならずに並ぶ。
        assert!(DESC.1 + DESC.3 <= CHECK_FIRST_Y);
        assert!(last_check.1 + last_check.3 <= CHECKS_DESC.1);
        assert!(CHECKS_DESC.1 + CHECKS_DESC.3 <= UNMARKED_LABEL.1);
        assert!(UNMARKED_LABEL.1 + UNMARKED_LABEL.3 <= UNMARKED_COMBO.1);
        assert!(combo_closed.1 + combo_closed.3 <= UNMARKED_DESC.1);
    }
}
