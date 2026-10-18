//! 「一般 > ファイル操作 > アクセス権」パネル（#1583）。コピー / 移動でのアクセス権（ACL）の
//! 扱いを選ぶ。
//!
//! 選択肢は並び順ではなく [`CopyAclChoice`] / [`MoveAclChoice`] が単一ソースで、表示名は
//! 型そのものから `match` で引き、保存値は `as_config_str` が書く——並び順と綴りを別々に
//! 書き並べると、選択肢を 1 つ挟んだ瞬間にラベルと保存値が入れ違い、しかも
//! 「index ↔ config 文字列の往復」テストは両方が同じ配列由来なので緑のまま通る
//! （アイコンパネル #1374 で実際に素通りした形）。
//!
//! **既定はどちらも現行挙動**。アクセス権はどちらの選択にも事故の方向があるので、利用者が
//! 選んだときだけ書き換える（[`crate::domain::acl`] のドキュメント参照）。
//!
//! 更新日時まわり（フォルダーの更新日時の保持 #1486・比較の許容差 #1485）は
//! [`panel_timestamps`](super::panel_timestamps) が持つ。**同じ `[file_operations]` を
//! 触る 2 枚のページ**になるので、書き戻しはどちらも clone-modify-write
//! （[`SettingsPanel::write_to_config`] の規約）——自分が持っていないキーを踏まない。
//!
//! 1 枚に収めなかったのはパネル領域の高さが足りないため。96dpi 換算 446px に対して
//! ACL の 2 コンボ + 説明で 394px を使っており、許容差の行（ラベル + 数値入力 + 説明）は
//! 入らない。#1448 が「確認と自動化」を枝に割ったのと同じ理由・同じ形にしてある。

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

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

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

const ALL_IDS: [i32; 5] = [
    ID_FILEOPS_DESC_LABEL,
    ID_FILEOPS_COPY_LABEL,
    ID_FILEOPS_COPY_COMBO,
    ID_FILEOPS_MOVE_LABEL,
    ID_FILEOPS_MOVE_COMBO,
];

/// アクセス権パネル。
pub struct FileOperationsPanel {
    container: HWND,
    copy: HWND,
    r#move: HWND,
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

/// アクセス権パネルのコントロールを生成する。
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

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(FileOperationsPanel {
        container: parent,
        copy,
        r#move,
    }))
}

impl SettingsPanel for FileOperationsPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write（`SettingsPanel::write_to_config` の規約）。同じセクションを
        // `panel_timestamps` も触るので、**自分が持つキーだけ**を書き換える。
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
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.copy, COPY_COMBO);
        place(self.r#move, MOVE_COMBO);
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
            flatten_separator: None,
            copy_acl: Some(CopyAclChoice::Preserve.as_config_str().to_string()),
            move_acl: Some(MoveAclChoice::Reinherit.as_config_str().to_string()),
            preserve_dir_timestamps: None,
            parallel_transfers: None,
            verify_after_copy: None,
            verify_after_move: None,
            attention_flash_taskbar: None,
            attention_restore_minimized: None,
            paste_name_format: None,
            clipboard_history_size: None,
            unattended: None,
            timestamp_tolerance_secs: None,
            virtual_trash_days: None,
            virtual_trash_max_mb: None,
            operation_log_max_entries: None,
        };
        assert_eq!(copy_index(saved.copy_acl.as_deref()), 1);
        assert_eq!(move_index(saved.move_acl.as_deref()), 1);
    }
}
