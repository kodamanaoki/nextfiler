//! 「一般 > ファイル操作」パネル（#1583 / #1486）。コピー / 移動でのアクセス権（ACL）の扱いと、
//! フォルダーの更新日時を保持するかどうかを選ぶ。
//!
//! 選択肢は並び順ではなく [`CopyAclChoice`] / [`MoveAclChoice`] が単一ソースで、表示名は
//! 型そのものから `match` で引き、保存値は `as_config_str` が書く——並び順と綴りを別々に
//! 書き並べると、選択肢を 1 つ挟んだ瞬間にラベルと保存値が入れ違い、しかも
//! 「index ↔ config 文字列の往復」テストは両方が同じ配列由来なので緑のまま通る
//! （アイコンパネル #1374 で実際に素通りした形）。
//!
//! **どれも既定は現行挙動**。アクセス権はどちらの選択にも事故の方向があるので、利用者が
//! 選んだときだけ書き換える（[`crate::domain::acl`] のドキュメント参照）。フォルダーの
//! 更新日時（#1486）も、既にあるフォルダーへ混ぜて運ぶと宛先フォルダー自身の日時まで出所の
//! ものになるため、同じくオプトインにしてある。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::acl::{CopyAclChoice, MoveAclChoice};
use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::scale_to_dpi as s;
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// コントロール id はパネルごとに 100 番台の帯を分ける（1500 番台はアイコン）。
pub const ID_FILEOPS_DESC_LABEL: i32 = 1600;
pub const ID_FILEOPS_COPY_LABEL: i32 = 1601;
pub const ID_FILEOPS_COPY_COMBO: i32 = 1602;
pub const ID_FILEOPS_MOVE_LABEL: i32 = 1603;
pub const ID_FILEOPS_MOVE_COMBO: i32 = 1604;
pub const ID_FILEOPS_DIR_TIMES_CHECK: i32 = 1605;
pub const ID_FILEOPS_DIR_TIMES_DESC: i32 = 1606;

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

/// コピー側コンボの並び（**単一ソース**）。
const COPY_CHOICES: [CopyAclChoice; 2] = [CopyAclChoice::Inherit, CopyAclChoice::Preserve];
/// 移動側コンボの並び（**単一ソース**）。
const MOVE_CHOICES: [MoveAclChoice; 2] = [MoveAclChoice::Keep, MoveAclChoice::Reinherit];

/// コピー側の選択肢 1 つの表示名。並び順とは独立に、選択肢そのものから引く。
fn copy_label(choice: CopyAclChoice) -> String {
    match choice {
        CopyAclChoice::Inherit => crate::fl!("settings-file-operations-copy-acl-inherit"),
        CopyAclChoice::Preserve => crate::fl!("settings-file-operations-copy-acl-preserve"),
    }
}

/// 移動側の選択肢 1 つの表示名。規約は [`copy_label`] と同じ。
fn move_label(choice: MoveAclChoice) -> String {
    match choice {
        MoveAclChoice::Keep => crate::fl!("settings-file-operations-move-acl-keep"),
        MoveAclChoice::Reinherit => crate::fl!("settings-file-operations-move-acl-reinherit"),
    }
}

// 行送りは 96dpi 換算で 20px（アイコンパネルと同じ見積もり）。説明は 5 行ぶん取る——幅 460 は
// 全角およそ 30 文字で、ja の文面は実測 4 行。自動更新パネルが 3 行ぶんで日本語 4 行目を切ったのと
// 同じ見積もり誤りを避けるため 1 行ぶん余らせてある。
const DESC: (i32, i32, i32, i32) = (16, 12, 460, 100);
const COPY_LABEL: (i32, i32, i32, i32) = (16, 120, 460, 20);
// コンボは高さにドロップダウンぶんを含める（`CBS_DROPDOWNLIST` の慣例。閉じた高さは自動）。
const COPY_COMBO: (i32, i32, i32, i32) = (16, 142, 460, 200);
const MOVE_LABEL: (i32, i32, i32, i32) = (16, 174, 460, 20);
const MOVE_COMBO: (i32, i32, i32, i32) = (16, 196, 460, 200);
// フォルダーの更新日時（#1486）。コンボの閉じた高さぶんを空けた下に置く。チェックボックスの
// ラベルは 1 行（ja で全角 22 文字＝幅 460 に収まる）。
//
// 説明は **7 行ぶん**。幅 442 は全角およそ 27 文字で、ja の文面は実測 5 行・en はそれより
// 長い。最初 3 行ぶんで作ったところ実機で 4 行目以降が切れた（上の説明ラベルと同じ見積もり
// 誤り）ので、en のぶんと 1 行の余裕まで含めて取ってある。STATIC は余った高さを描かない。
const DIR_TIMES: (i32, i32, i32, i32) = (16, 232, 460, 20);
const DIR_TIMES_DESC: (i32, i32, i32, i32) = (34, 254, 442, 140);

const ALL_IDS: [i32; 7] = [
    ID_FILEOPS_DESC_LABEL,
    ID_FILEOPS_COPY_LABEL,
    ID_FILEOPS_COPY_COMBO,
    ID_FILEOPS_MOVE_LABEL,
    ID_FILEOPS_MOVE_COMBO,
    ID_FILEOPS_DIR_TIMES_CHECK,
    ID_FILEOPS_DIR_TIMES_DESC,
];

/// ファイル操作カテゴリのパネル。
pub struct FileOperationsPanel {
    container: HWND,
    copy: HWND,
    r#move: HWND,
    dir_times: HWND,
}

/// 保存済みの綴りをコンボの選択 index にする。未知の文字列は既定へ倒れる
/// （[`CopyAclChoice::from_config_str`] と同じ扱い）。
fn copy_index(value: Option<&str>) -> usize {
    let resolved = CopyAclChoice::from_config_str(value);
    COPY_CHOICES
        .iter()
        .position(|c| *c == resolved)
        .unwrap_or(0)
}

/// 移動側の同じもの。
fn move_index(value: Option<&str>) -> usize {
    let resolved = MoveAclChoice::from_config_str(value);
    MOVE_CHOICES
        .iter()
        .position(|c| *c == resolved)
        .unwrap_or(0)
}

/// コンボを 1 つ作り、`labels` を並び順に入れて `selected` を選ぶ。
fn make_combo(
    parent: HWND,
    dpi: u32,
    id: i32,
    rect: (i32, i32, i32, i32),
    labels: [String; 2],
    selected: usize,
) -> anyhow::Result<HWND> {
    let combo = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(rect.0, rect.1, rect.2, rect.3)
        .id(id)
        .build()?;
    for label in labels {
        let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` は NUL 終端で、`SendMessageW` の呼び出し中は生存している。
        unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    // SAFETY: `combo` は直前に作った有効なコンボボックス。
    unsafe {
        SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(selected)), Some(LPARAM(0)));
    }
    Ok(combo)
}

/// チェックボックスが入っているか。
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` はこのパネルが保持する有効なチェックボックス。
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// コンボの選択 index を選択肢へ戻す。範囲外（未選択の -1 を含む）は既定へ倒す。
fn selected<T: Copy + Default>(combo: HWND, choices: &[T]) -> T {
    // SAFETY: `combo` はこのパネルが保持する有効なコンボボックス。
    let index = unsafe { SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
    usize::try_from(index)
        .ok()
        .and_then(|i| choices.get(i))
        .copied()
        .unwrap_or_default()
}

/// ファイル操作パネルのコントロールを生成する。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-file-operations-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_FILEOPS_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-file-operations-copy-acl-label"))
        .rect(COPY_LABEL.0, COPY_LABEL.1, COPY_LABEL.2, COPY_LABEL.3)
        .id(ID_FILEOPS_COPY_LABEL)
        .build()?;

    let copy = make_combo(
        parent,
        dpi,
        ID_FILEOPS_COPY_COMBO,
        COPY_COMBO,
        COPY_CHOICES.map(copy_label),
        copy_index(file_operations.copy_acl.as_deref()),
    )?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-file-operations-move-acl-label"))
        .rect(MOVE_LABEL.0, MOVE_LABEL.1, MOVE_LABEL.2, MOVE_LABEL.3)
        .id(ID_FILEOPS_MOVE_LABEL)
        .build()?;

    let r#move = make_combo(
        parent,
        dpi,
        ID_FILEOPS_MOVE_COMBO,
        MOVE_COMBO,
        MOVE_CHOICES.map(move_label),
        move_index(file_operations.move_acl.as_deref()),
    )?;

    let dir_times = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!(
            "settings-file-operations-preserve-dir-timestamps"
        ))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(DIR_TIMES.0, DIR_TIMES.1, DIR_TIMES.2, DIR_TIMES.3)
        .id(ID_FILEOPS_DIR_TIMES_CHECK)
        .build()?;
    // SAFETY: `dir_times` は直前に作った有効なチェックボックス。
    unsafe {
        let check = if file_operations.preserve_dir_timestamps.unwrap_or(false) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(dir_times, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-file-operations-preserve-dir-timestamps-description"
        ))
        .rect(
            DIR_TIMES_DESC.0,
            DIR_TIMES_DESC.1,
            DIR_TIMES_DESC.2,
            DIR_TIMES_DESC.3,
        )
        .id(ID_FILEOPS_DIR_TIMES_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(FileOperationsPanel {
        container: parent,
        copy,
        r#move,
        dir_times,
    }))
}

impl SettingsPanel for FileOperationsPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        file_operations.copy_acl = Some(
            selected::<CopyAclChoice>(self.copy, &COPY_CHOICES)
                .as_config_str()
                .to_string(),
        );
        file_operations.move_acl = Some(
            selected::<MoveAclChoice>(self.r#move, &MOVE_CHOICES)
                .as_config_str()
                .to_string(),
        );
        file_operations.preserve_dir_timestamps = Some(is_checked(self.dir_times));
        config.file_operations = Some(file_operations);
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
                (ID_FILEOPS_DESC_LABEL, DESC),
                (ID_FILEOPS_COPY_LABEL, COPY_LABEL),
                (ID_FILEOPS_MOVE_LABEL, MOVE_LABEL),
                (ID_FILEOPS_DIR_TIMES_DESC, DIR_TIMES_DESC),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.copy, COPY_COMBO);
        place(self.r#move, MOVE_COMBO);
        place(self.dir_times, DIR_TIMES);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::FileOperationsConfig;

    /// コンボの並びと config 文字列が 1 対 1 で往復する。並び順と保存値を別々に書くと、
    /// 選択肢を 1 つ挟んだ瞬間に別の設定が保存される。
    #[test]
    fn choice_index_and_config_string_round_trip() {
        for (index, choice) in COPY_CHOICES.iter().enumerate() {
            assert_eq!(
                copy_index(Some(choice.as_config_str())),
                index,
                "{choice:?}"
            );
        }
        for (index, choice) in MOVE_CHOICES.iter().enumerate() {
            assert_eq!(
                move_index(Some(choice.as_config_str())),
                index,
                "{choice:?}"
            );
        }
    }

    /// 未設定・未知の綴りは先頭（＝現行挙動）を選ぶ。**先頭が現行挙動であること自体**を
    /// 固定する——並びを入れ替えると、設定を触っていない利用者の転送が権限を書き換え始める。
    #[test]
    fn the_first_choice_is_the_current_behaviour() {
        assert_eq!(copy_index(None), 0);
        assert_eq!(copy_index(Some("bogus")), 0);
        assert_eq!(move_index(None), 0);
        assert_eq!(move_index(Some("bogus")), 0);
        assert_eq!(COPY_CHOICES[0], CopyAclChoice::Inherit);
        assert_eq!(MOVE_CHOICES[0], MoveAclChoice::Keep);
        assert!(COPY_CHOICES[0].action().is_noop());
        assert!(MOVE_CHOICES[0].action().is_noop());
    }

    /// 設定に既に入っている値がコンボの初期選択になる。
    #[test]
    fn saved_values_select_their_own_entry() {
        let saved = FileOperationsConfig {
            copy_acl: Some(CopyAclChoice::Preserve.as_config_str().to_string()),
            move_acl: Some(MoveAclChoice::Reinherit.as_config_str().to_string()),
            preserve_dir_timestamps: None,
            unattended: None,
        };
        assert_eq!(copy_index(saved.copy_acl.as_deref()), 1);
        assert_eq!(move_index(saved.move_acl.as_deref()), 1);
    }
}
