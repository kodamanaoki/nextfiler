//! フォルダー同期（#940）の実行前プレビュー。
//!
//! 走査済みの [`SyncScan`] を受け取り、モード（ミラー / 更新）ごとに「これから起きること」を
//! 一覧で見せ、承認されたら [`SyncPlan`] を返す。
//!
//! モードの切り替えで再走査はしない。走査結果はモード非依存なので、ラジオを切り替えたら
//! [`SyncPlan::build`] を引き直すだけでよい。走査が 1 回きりであることが
//! 「プレビューに出したものがそのまま実行される」の裏付けで、開き直すたびに走査すると
//! その間のフォルダーの変化でプレビューと実行がずれる。
//!
//! # 判定オプションと行ごとの上書き（#1383）
//!
//! - 一覧には走査で見つかった**差分の全行**を出し、実行されない行は「何もしない」と示す。
//!   実行される行だけを出すと、更新モードで「右のほうが新しい」「右にしか無い」行が見えず、
//!   向きを変えて左へ戻す手段が無くなる。行の並びは走査順で固定し、上書きで行が動かない
//!   （選択したまま次の操作へ進める）。
//! - 行ごとの上書き（→ / ← / 除外 / 既定）は選択中の全行へ効く。逆向きにできない行
//!   （左にしか無い・種別違い、[`SyncEntry::can_reverse`]）は ← を受け付けない。
//! - 「日付を無視」は計画の段で効くのでその場で組み直す。「内容も比較」は読み取りを伴う
//!   走査の段で効くため、切り替えるとプレビューを閉じて**再走査を求める**
//!   （[`SyncPreviewOutcome::Rescan`]）。上書きは相対パスで持っているので再走査をまたいで残る。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCFMT_RIGHT, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVNI_SELECTED,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, GetDlgItem, SendMessageW,
    SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::folder_sync::{
    RowAction, RowReason, SyncChoice, SyncDirection, SyncEntry, SyncMode, SyncOptions,
    SyncOverrides, SyncPlan, SyncScan, row_action,
};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::utils::format_size;

/// `BS_AUTORADIOBUTTON`。`windows` クレートが定数を公開していないため実値で持つ
/// （`batch_rename_dialog` と同じ）。
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BST_CHECKED: usize = 1;

/// `SS_PATHELLIPSIS`。長いパスを途中で省略して末尾を残す STATIC スタイル。
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_PATHS: i32 = 100;
const ID_MODE_LABEL: i32 = 101;
const ID_MODE_UPDATE: i32 = 102;
const ID_MODE_MIRROR: i32 = 103;
const ID_LISTVIEW: i32 = 104;
const ID_SUMMARY: i32 = 105;
const ID_OPTIONS_LABEL: i32 = 106;
const ID_OPT_IGNORE_DATE: i32 = 107;
const ID_OPT_CONTENT: i32 = 108;
const ID_ROW_FORWARD: i32 = 109;
const ID_ROW_REVERSE: i32 = 110;
const ID_ROW_SKIP: i32 = 111;
const ID_ROW_DEFAULT: i32 = 112;

// レイアウト（96 DPI 基準）
const DIALOG_CLIENT_WIDTH: i32 = 640;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const PATHS_Y: i32 = 14;
const ROW_H: i32 = 20;
const MODE_Y: i32 = PATHS_Y + ROW_H + 10;
const MODE_LABEL_W: i32 = 76;
const MODE_RADIO_W: i32 = 260;
const OPTIONS_Y: i32 = MODE_Y + ROW_H + 6;
const LIST_Y: i32 = OPTIONS_Y + ROW_H + 12;
const LIST_H: i32 = 280;
const ROW_OPS_Y: i32 = LIST_Y + LIST_H + 8;
const ROW_OP_W: i32 = 132;
const ROW_OP_H: i32 = 26;
const ROW_OP_GAP: i32 = 8;
const SUMMARY_Y: i32 = ROW_OPS_Y + ROW_OP_H + 10;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 6;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 12;
const BUTTON_W: i32 = 96;
const BUTTON_H: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;

/// 操作 / 相対パス / 理由 / サイズ。相対パスが一番読みたい列なので広く取る。
const COL_WIDTHS: [i32; 4] = [100, 300, 112, 84];

fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        unsafe {
            SendMessageW(
                ctrl,
                BM_SETCHECK,
                Some(WPARAM(if checked { BST_CHECKED } else { 0 })),
                Some(LPARAM(0)),
            );
        }
    }
}

fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    unsafe {
        GetDlgItem(Some(window), ctrl_id)
            .is_ok_and(|ctrl| SendMessageW(ctrl, BM_GETCHECK, None, None).0 as usize == BST_CHECKED)
    }
}

fn set_control_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

fn mode_ctrl_id(mode: SyncMode) -> i32 {
    match mode {
        SyncMode::Update => ID_MODE_UPDATE,
        SyncMode::Mirror => ID_MODE_MIRROR,
    }
}

/// プレビューの閉じ方（#1383）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SyncPreviewOutcome {
    /// 実行が選ばれた。表示していたプランをそのまま実行する。
    Execute(SyncPlan),
    /// 「内容も比較」が切り替えられた。同じ起点をこのオプションで走査し直し、プレビューを
    /// 開き直す。モードと行ごとの上書きは引き継ぐ。
    Rescan {
        mode: SyncMode,
        options: SyncOptions,
        overrides: SyncOverrides,
    },
    /// キャンセル（閉じるボタン・Esc を含む）。
    #[default]
    Cancel,
}

fn action_label(action: RowAction) -> String {
    match action {
        RowAction::Copy {
            direction: SyncDirection::ToTarget,
            overwrite: false,
        } => crate::fl!("sync-preview-op-copy"),
        RowAction::Copy {
            direction: SyncDirection::ToTarget,
            overwrite: true,
        } => crate::fl!("sync-preview-op-overwrite"),
        RowAction::Copy {
            direction: SyncDirection::ToSource,
            overwrite: false,
        } => crate::fl!("sync-preview-op-copy-back"),
        RowAction::Copy {
            direction: SyncDirection::ToSource,
            overwrite: true,
        } => crate::fl!("sync-preview-op-overwrite-back"),
        RowAction::Delete => crate::fl!("sync-preview-op-delete"),
        RowAction::Nothing => crate::fl!("sync-preview-op-none"),
    }
}

fn reason_label(reason: RowReason) -> String {
    match reason {
        RowReason::SourceOnly => crate::fl!("sync-preview-reason-source-only"),
        RowReason::TargetOnly => crate::fl!("sync-preview-reason-target-only"),
        RowReason::ContentDiffers => crate::fl!("sync-preview-reason-content"),
        RowReason::SizeDiffers => crate::fl!("sync-preview-reason-size"),
        RowReason::SourceNewer => crate::fl!("sync-preview-reason-source-newer"),
        RowReason::TargetNewer => crate::fl!("sync-preview-reason-target-newer"),
        RowReason::Same => crate::fl!("sync-preview-reason-same"),
    }
}

/// 1 行分の表示（操作 / 相対パス / 理由 / サイズ）。
fn row_texts(
    entry: &SyncEntry,
    mode: SyncMode,
    options: SyncOptions,
    overrides: &SyncOverrides,
) -> [String; 4] {
    let action = row_action(entry, mode, options, overrides);
    let mut op = action_label(action);
    // 上書きが**既定と違う結果を生んでいる**行だけに印を付ける（印は「手で変えた」の表明）。
    if action != row_action(entry, mode, options, &SyncOverrides::default()) {
        op.push_str(&crate::fl!("sync-preview-manual-mark"));
    }
    // 右の版が運ばれる・右にしか無い行は右のサイズ。左の版のサイズを出すと、← で上書きする
    // ときに運ばれる量を読み違える。
    let shows_target = entry.source.is_none()
        || matches!(
            action,
            RowAction::Copy {
                direction: SyncDirection::ToSource,
                ..
            }
        );
    // ディレクトリのサイズは常に 0。`0 B` と出すと空フォルダーに見える。
    let size = if entry.is_dir {
        crate::fl!("sync-preview-folder")
    } else if shows_target {
        format_size(entry.target_size)
    } else {
        format_size(entry.size)
    };
    [
        op,
        entry.relative.clone(),
        reason_label(entry.reason()),
        size,
    ]
}

/// プレビュー全行の表示。並びは走査順（＝`scan.entries` の index と一致）。
///
/// 表示の組み立てを純粋な文字列へ落とす段で切っておくと、行の並びと中身をユニットテストで
/// 押さえられる（Win32 の ListView を作らずに済む）。実行順（削除 → コピー）は
/// `SyncApplyJob` が決めるので、一覧の並びとは独立している。
pub fn preview_rows(
    scan: &SyncScan,
    mode: SyncMode,
    options: SyncOptions,
    overrides: &SyncOverrides,
) -> Vec<[String; 4]> {
    scan.entries
        .iter()
        .map(|e| row_texts(e, mode, options, overrides))
        .collect()
}

/// 行ごとの操作ボタンで選ばれたものを選択行へ当てる。`None` は「既定に戻す」。
///
/// `source_writable` が偽（左＝同期元が読み取り専用の FS）なら ← を一切積まない。#1383 より
/// 前の同期は左を読むだけだったが、← は左を書き込み先にする。書けない左へのコピーは実行時に
/// 失敗し、後続の → のコピーまで打ち切られる（削除は先に済んでいるので部分同期で終わる）。
fn apply_choice(
    overrides: &mut SyncOverrides,
    scan: &SyncScan,
    rows: &[usize],
    choice: Option<SyncChoice>,
    source_writable: bool,
) {
    for entry in rows.iter().filter_map(|&i| scan.entries.get(i)) {
        match choice {
            None => overrides.clear(entry),
            // 逆向きにできない行へは積まない（積んでも既定のまま実行されるだけで、
            // 再走査をまたいで残るゴミになる）。
            Some(SyncChoice::Reverse) if !source_writable || !entry.can_reverse() => {}
            Some(choice) => overrides.set(entry, choice),
        }
    }
}

struct DialogState {
    /// 走査結果（モード非依存）。モード切り替えではこれを引き直すだけ。
    scan: SyncScan,
    /// 左右の起点（見出し表示用）。
    source_path: String,
    target_path: String,
    mode: SyncMode,
    /// 判定オプション。`compare_content` は常に `scan.compared_content`（走査が実際にしたこと）。
    options: SyncOptions,
    overrides: SyncOverrides,
    /// 左（同期元）へ書けるか。偽なら ← を塞ぐ（[`apply_choice`]）。
    source_writable: bool,
    /// 現在のモード・オプション・上書きで組んだプラン。OK 時にそのまま返る。
    plan: SyncPlan,
    result: SyncPreviewOutcome,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!(
                "sync-preview-paths",
                source = self.source_path.clone(),
                target = self.target_path.clone()
            ))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, PATHS_Y, CONTENT_W, ROW_H)
            .id(ID_PATHS)
            .build()?;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("sync-preview-mode"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, MODE_Y + 2, MODE_LABEL_W, ROW_H)
            .id(ID_MODE_LABEL)
            .build()?;

        // ラジオ群は 2 個目以降だけが続きを宣言する（矢印キーで群内移動・Tab は群をまたぐ
        // Win32 の作法）。群の終端は次のコントロール（オプションの見出し・チェックボックス）が
        // 既定で入れる（#1697）。終端が無いと自動ラジオの相互排他が後続へ及ぶ（#936）。
        for (index, (ctrl_id, text)) in [
            (ID_MODE_UPDATE, crate::fl!("sync-preview-mode-update")),
            (ID_MODE_MIRROR, crate::fl!("sync-preview-mode-mirror")),
        ]
        .iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
                .rect(
                    MARGIN_H + MODE_LABEL_W + MODE_RADIO_W * index as i32,
                    MODE_Y + 2,
                    MODE_RADIO_W,
                    ROW_H,
                )
                .id(*ctrl_id);
            let builder = if index == 0 {
                builder
            } else {
                builder.group_member(GroupMember::Radio)
            };
            builder.build()?;
        }

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("sync-preview-options"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, OPTIONS_Y + 2, MODE_LABEL_W, ROW_H)
            .id(ID_OPTIONS_LABEL)
            .build()?;
        for (index, (ctrl_id, text)) in [
            (
                ID_OPT_IGNORE_DATE,
                crate::fl!("sync-preview-opt-ignore-date"),
            ),
            (ID_OPT_CONTENT, crate::fl!("sync-preview-opt-content")),
        ]
        .iter()
        .enumerate()
        {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WINDOW_STYLE(
                    WS_CHILD.0 | WS_VISIBLE.0 | BS_AUTOCHECKBOX as u32,
                ))
                .rect(
                    MARGIN_H + MODE_LABEL_W + MODE_RADIO_W * index as i32,
                    OPTIONS_Y + 2,
                    MODE_RADIO_W,
                    ROW_H,
                )
                .id(*ctrl_id)
                .build()?;
        }

        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS,
            ))
            .rect(MARGIN_H, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("sync-preview-col-action"),
                    crate::fl!("sync-preview-col-path"),
                    crate::fl!("sync-preview-col-reason"),
                    crate::fl!("sync-preview-col-size"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                        // サイズは右揃え（桁が揃わないと大小を読み取れない）。
                        fmt: if index == 3 {
                            LVCFMT_RIGHT
                        } else {
                            Default::default()
                        },
                        cx: s(COL_WIDTHS[index], dpi),
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        ..Default::default()
                    };
                    SendMessageW(
                        lv,
                        LVM_INSERTCOLUMNW,
                        Some(WPARAM(index)),
                        Some(LPARAM(&mut col as *mut _ as isize)),
                    );
                }
            }
        }

        // 行ごとの操作。2 個目以降はボタン帯の続き（矢印キーで隣へ移れる）。
        for (index, (ctrl_id, text)) in [
            (ID_ROW_FORWARD, crate::fl!("sync-preview-row-forward")),
            (ID_ROW_REVERSE, crate::fl!("sync-preview-row-reverse")),
            (ID_ROW_SKIP, crate::fl!("sync-preview-row-skip")),
            (ID_ROW_DEFAULT, crate::fl!("sync-preview-row-default")),
        ]
        .iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(
                    MARGIN_H + (ROW_OP_W + ROW_OP_GAP) * index as i32,
                    ROW_OPS_Y,
                    ROW_OP_W,
                    ROW_OP_H,
                )
                .id(*ctrl_id);
            let builder = if index == 0 {
                builder
            } else {
                builder.group_member(GroupMember::Button)
            };
            builder.build()?;
        }

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        let btn_y = s(BUTTON_Y, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("sync-preview-execute"))
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | BS_DEFPUSHBUTTON as u32,
            ))
            .rect_raw(btn_xs[0], btn_y, s(BUTTON_W, dpi), s(BUTTON_H, dpi))
            .id(id::ID_OK)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(btn_xs[1], btn_y, s(BUTTON_W, dpi), s(BUTTON_H, dpi))
            .id(id::ID_CANCEL)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_PATHS,
                ID_MODE_LABEL,
                ID_MODE_UPDATE,
                ID_MODE_MIRROR,
                ID_OPTIONS_LABEL,
                ID_OPT_IGNORE_DATE,
                ID_OPT_CONTENT,
                ID_LISTVIEW,
                ID_ROW_FORWARD,
                ID_ROW_REVERSE,
                ID_ROW_SKIP,
                ID_ROW_DEFAULT,
                ID_SUMMARY,
                id::ID_OK,
                id::ID_CANCEL,
            ],
            self.h_font,
        );
        Ok(())
    }

    /// 選択中のモード・オプション・上書きでプランを組み直し、一覧・サマリ・実行ボタンを更新する。
    fn refresh(&mut self, window: HWND) {
        self.plan = SyncPlan::build(&self.scan, self.mode, self.options, &self.overrides);
        self.fill_list(window, false);
        self.refresh_summary(window);
    }

    /// 一覧の文字を書く。`insert` は初回（行を作る）だけ真。
    ///
    /// 2 回目以降は行を作り直さず文字だけ差し替える。作り直すと選択が消え、複数行へ続けて
    /// 上書きを当てる操作のたびに選び直しになる。行数は走査結果で決まり、変わらない。
    fn fill_list(&self, window: HWND, insert: bool) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            let rows = preview_rows(&self.scan, self.mode, self.options, &self.overrides);
            for (row, cols) in rows.iter().enumerate() {
                for (col_index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row as i32,
                        iSubItem: col_index as i32,
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        cchTextMax: wide.len() as i32,
                        ..Default::default()
                    };
                    let msg = if insert && col_index == 0 {
                        LVM_INSERTITEMW
                    } else {
                        LVM_SETITEMW
                    };
                    SendMessageW(
                        lv,
                        msg,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
        }
    }

    fn selected_rows(&self, window: HWND) -> Vec<usize> {
        let Ok(lv) = (unsafe { GetDlgItem(Some(window), ID_LISTVIEW) }) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut index: isize = -1;
        loop {
            index = unsafe {
                SendMessageW(
                    lv,
                    LVM_GETNEXTITEM,
                    Some(WPARAM(index as usize)),
                    Some(LPARAM(LVNI_SELECTED as isize)),
                )
            }
            .0;
            if index < 0 {
                break;
            }
            out.push(index as usize);
        }
        out
    }

    fn refresh_summary(&self, window: HWND) {
        set_control_text(window, ID_SUMMARY, &summary_text(&self.plan, &self.scan));
        unsafe {
            if let Ok(btn) = GetDlgItem(Some(window), id::ID_OK) {
                // 何も起きないプランで実行させない（進捗ダイアログだけが出て終わる）。
                let _ = EnableWindow(btn, !self.plan.is_empty());
            }
        }
    }
}

/// 件数サマリ。走査で飛ばしたもの（reparse point / 読めなかったフォルダー・ファイル）が
/// あれば添える。
///
/// 黙って飛ばすと「同期したのに中身が違う」に見えるため、0 件でない限り必ず出す。とくに
/// 読めなかったフォルダーは**プレビューが不完全である**ことの表明で、これが出ている間は
/// 一覧が同期対象の全体像ではない。内容を読めなかったファイル（#1383）は日付で判定したまま
/// 並んでいるので、その件数も添える。
///
/// 右 → 左のコピー（#1383）は別に数える。「コピー N 件」に混ぜると、**左（同期元）の
/// データが書き換わる**ことを読み取れない。
pub fn summary_text(plan: &SyncPlan, scan: &SyncScan) -> String {
    let back = plan
        .copies
        .iter()
        .filter(|c| c.direction == SyncDirection::ToSource)
        .count();
    let forward = plan.copies.len() - back;
    let mut text = crate::fl!(
        "sync-preview-summary",
        copies = forward,
        deletes = plan.deletes.len()
    );
    if back > 0 {
        text.push_str(&crate::fl!("sync-preview-summary-back", count = back));
    }
    if scan.unreadable > 0 {
        text.push_str(&crate::fl!(
            "sync-preview-unreadable",
            count = scan.unreadable
        ));
    }
    if scan.unreadable_files > 0 {
        text.push_str(&crate::fl!(
            "sync-preview-unreadable-files",
            count = scan.unreadable_files
        ));
    }
    if scan.skipped_links > 0 {
        text.push_str(&crate::fl!(
            "sync-preview-skipped-links",
            count = scan.skipped_links
        ));
    }
    text
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        set_checked(window, mode_ctrl_id(self.mode), true);
        set_checked(window, ID_OPT_IGNORE_DATE, self.options.ignore_date);
        set_checked(window, ID_OPT_CONTENT, self.options.compare_content);
        if !self.source_writable
            && let Ok(btn) = unsafe { GetDlgItem(Some(window), ID_ROW_REVERSE) }
        {
            // 左へ書けないなら ← は押せても何も積まない（`apply_choice`）。押せる見た目に
            // しておくと、効かない理由が分からない。
            unsafe {
                let _ = EnableWindow(btn, false);
            }
        }
        self.fill_list(window, true);
        self.refresh(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            ID_MODE_UPDATE | ID_MODE_MIRROR => {
                // 実際のチェック状態から読み直す（押された ID から決め打つと、キーボードで
                // 群内を移動したときの選択と食い違う）。
                self.mode = if is_checked(window, ID_MODE_MIRROR) {
                    SyncMode::Mirror
                } else {
                    SyncMode::Update
                };
                self.refresh(window);
            }
            ID_OPT_IGNORE_DATE => {
                self.options.ignore_date = is_checked(window, ID_OPT_IGNORE_DATE);
                self.refresh(window);
            }
            ID_OPT_CONTENT => {
                // 内容比較は走査の段で効く。今の走査結果からは組み直せないので、閉じて
                // 走査し直してもらう（オフへ戻すときも同じ——一致で外した行は今の結果に無い）。
                self.result = SyncPreviewOutcome::Rescan {
                    mode: self.mode,
                    options: SyncOptions {
                        compare_content: is_checked(window, ID_OPT_CONTENT),
                        ..self.options
                    },
                    overrides: self.overrides.clone(),
                };
                DialogHelper::restore_parent_and_close(window);
            }
            ID_ROW_FORWARD | ID_ROW_REVERSE | ID_ROW_SKIP | ID_ROW_DEFAULT => {
                let choice = match ctrl_id {
                    ID_ROW_FORWARD => Some(SyncChoice::Forward),
                    ID_ROW_REVERSE => Some(SyncChoice::Reverse),
                    ID_ROW_SKIP => Some(SyncChoice::Skip),
                    _ => None,
                };
                let rows = self.selected_rows(window);
                apply_choice(
                    &mut self.overrides,
                    &self.scan,
                    &rows,
                    choice,
                    self.source_writable,
                );
                self.refresh(window);
            }
            id::ID_OK => {
                self.result = SyncPreviewOutcome::Execute(self.plan.clone());
                DialogHelper::restore_parent_and_close(window);
            }
            id::ID_CANCEL => {
                self.result = SyncPreviewOutcome::Cancel;
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// [`SyncPreviewDialog::show`] へ渡す初期状態（#1383）。
pub struct SyncPreviewRequest<'a> {
    pub scan: SyncScan,
    pub source_path: &'a str,
    pub target_path: &'a str,
    /// 最初に選ばれているモード（前回の選択を引き継ぐ）。
    pub mode: SyncMode,
    /// 判定オプション。`compare_content` は見ずに `scan.compared_content` を使う
    /// （チェックの状態は走査が実際にしたことを表す）。
    pub options: SyncOptions,
    /// 再走査をまたいで引き継いだ行ごとの上書き。
    pub overrides: SyncOverrides,
    /// 左（同期元）の FS へ書けるか（`as_writable().is_some()`）。偽なら ← を塞ぐ。
    pub source_writable: bool,
}

pub struct SyncPreviewDialog {
    parent: HWND,
}

impl SyncPreviewDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// プレビューを表示し、閉じ方を返す。
    pub fn show(
        &self,
        request: SyncPreviewRequest<'_>,
        h_font: HFONT,
    ) -> anyhow::Result<SyncPreviewOutcome> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let options = SyncOptions {
            compare_content: request.scan.compared_content,
            ..request.options
        };
        let state = Rc::new(RefCell::new(DialogState {
            scan: request.scan,
            source_path: request.source_path.to_string(),
            target_path: request.target_path.to_string(),
            mode: request.mode,
            options,
            overrides: request.overrides,
            source_writable: request.source_writable,
            plan: SyncPlan::default(),
            result: SyncPreviewOutcome::Cancel,
            h_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerSyncPreviewDialog"),
            title: &crate::fl!("sync-preview-title"),
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        let result = state.borrow().result.clone();
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::folder_compare::ItemDiff;
    use crate::application::folder_sync::{ContentVerdict, SyncCopy, SyncDelete};
    use crate::domain::virtual_path::VirtualPath;
    use std::path::PathBuf;

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(path))
    }

    fn entry(relative: &str, left: bool, right: bool, diff: ItemDiff) -> SyncEntry {
        SyncEntry {
            relative: relative.to_string(),
            is_dir: false,
            size: 2048,
            source: left.then(|| vpath(&format!(r"C:\src\{relative}"))),
            target: right.then(|| vpath(&format!(r"D:\dst\{relative}"))),
            target_parent: vpath(r"D:\dst"),
            diff,
            source_parent: vpath(r"C:\src"),
            target_size: if right { 10 } else { 0 },
            kind_mismatch: false,
            target_is_link: false,
            content: ContentVerdict::NotCompared,
        }
    }

    /// 左へ書ける前提で上書きを当てる（テストの大半はこちら）。
    fn choose(
        overrides: &mut SyncOverrides,
        scan: &SyncScan,
        rows: &[usize],
        choice: Option<SyncChoice>,
    ) {
        apply_choice(overrides, scan, rows, choice, true);
    }

    /// 左（同期元）が読み取り専用の FS なら ← を積まない（#1383）。
    ///
    /// 落ちる条件: `apply_choice` が `source_writable` を見ない（書けない左へのコピーが実行時に
    /// 失敗し、後続の → まで打ち切られる）。
    #[test]
    fn reverse_is_not_recorded_when_the_source_is_read_only() {
        let scan = scan();
        let mut overrides = SyncOverrides::default();
        apply_choice(
            &mut overrides,
            &scan,
            &[1, 2, 3],
            Some(SyncChoice::Reverse),
            false,
        );
        assert!(overrides.is_empty());
        // ← 以外は左を書き込み先にしないので、読み取り専用でも当てられる。
        apply_choice(&mut overrides, &scan, &[1], Some(SyncChoice::Skip), false);
        assert_eq!(overrides.get(&scan.entries[1]), Some(SyncChoice::Skip));
    }

    /// 左のみ / 左が新しい / 右が新しい / 右のみ の 4 行。
    fn scan() -> SyncScan {
        SyncScan {
            entries: vec![
                entry(
                    "new.txt",
                    true,
                    false,
                    ItemDiff {
                        missing: true,
                        ..ItemDiff::default()
                    },
                ),
                entry(
                    "upd.txt",
                    true,
                    true,
                    ItemDiff {
                        newer: true,
                        ..ItemDiff::default()
                    },
                ),
                entry(
                    "theirs.txt",
                    true,
                    true,
                    ItemDiff {
                        older: true,
                        ..ItemDiff::default()
                    },
                ),
                entry("gone.txt", false, true, ItemDiff::default()),
            ],
            ..SyncScan::default()
        }
    }

    fn update_rows(scan: &SyncScan, overrides: &SyncOverrides) -> Vec<[String; 4]> {
        preview_rows(scan, SyncMode::Update, SyncOptions::default(), overrides)
    }

    #[test]
    fn rows_follow_the_scan_order_and_include_rows_that_do_nothing() {
        crate::tests::i18n::init_i18n();
        // 更新モードでも右が新しい行・右のみの行を出す（出さないと ← で戻せない）。並びは
        // 走査順で、上書きで行が動かない。
        let rows = update_rows(&scan(), &SyncOverrides::default());
        assert_eq!(
            rows.iter().map(|r| r[1].as_str()).collect::<Vec<_>>(),
            vec!["new.txt", "upd.txt", "theirs.txt", "gone.txt"]
        );
        assert_eq!(
            rows.iter().map(|r| r[0].clone()).collect::<Vec<_>>(),
            vec![
                crate::fl!("sync-preview-op-copy"),
                crate::fl!("sync-preview-op-overwrite"),
                crate::fl!("sync-preview-op-none"),
                crate::fl!("sync-preview-op-none"),
            ]
        );
    }

    #[test]
    fn mirror_mode_shows_the_deletion_on_the_target_only_row() {
        crate::tests::i18n::init_i18n();
        let rows = preview_rows(
            &scan(),
            SyncMode::Mirror,
            SyncOptions::default(),
            &SyncOverrides::default(),
        );
        assert_eq!(rows[2][0], crate::fl!("sync-preview-op-overwrite"));
        assert_eq!(rows[3][0], crate::fl!("sync-preview-op-delete"));
    }

    #[test]
    fn rows_name_the_reason_of_each_difference() {
        crate::tests::i18n::init_i18n();
        let rows = update_rows(&scan(), &SyncOverrides::default());
        assert_eq!(rows[0][2], crate::fl!("sync-preview-reason-source-only"));
        assert_eq!(rows[1][2], crate::fl!("sync-preview-reason-source-newer"));
        assert_eq!(rows[2][2], crate::fl!("sync-preview-reason-target-newer"));
        assert_eq!(rows[3][2], crate::fl!("sync-preview-reason-target-only"));
    }

    #[test]
    fn reversed_rows_are_marked_and_show_the_size_of_the_target_version() {
        crate::tests::i18n::init_i18n();
        // ← で運ばれるのは右の版。サイズ列も右の版にしないと運ぶ量を読み違える。
        let scan = scan();
        let mut overrides = SyncOverrides::default();
        choose(&mut overrides, &scan, &[2, 3], Some(SyncChoice::Reverse));
        let rows = update_rows(&scan, &overrides);
        let mark = crate::fl!("sync-preview-manual-mark");
        assert_eq!(
            rows[2][0],
            crate::fl!("sync-preview-op-overwrite-back") + &mark
        );
        assert_eq!(rows[3][0], crate::fl!("sync-preview-op-copy-back") + &mark);
        assert_eq!(rows[2][3], format_size(10));
        assert_eq!(rows[1][3], format_size(2048));
    }

    #[test]
    fn an_override_that_cannot_take_effect_is_not_recorded() {
        crate::tests::i18n::init_i18n();
        // 左にしか無い行の ← は左の削除を意味するので受け付けない。積むと再走査をまたいで
        // 残るゴミになる。
        let scan = scan();
        let mut overrides = SyncOverrides::default();
        choose(&mut overrides, &scan, &[0], Some(SyncChoice::Reverse));
        assert!(overrides.is_empty());
        assert_eq!(
            update_rows(&scan, &overrides)[0][0],
            crate::fl!("sync-preview-op-copy")
        );
    }

    #[test]
    fn skip_and_default_round_trip_on_the_selected_rows() {
        crate::tests::i18n::init_i18n();
        let scan = scan();
        let mut overrides = SyncOverrides::default();
        choose(&mut overrides, &scan, &[0, 1], Some(SyncChoice::Skip));
        let rows = update_rows(&scan, &overrides);
        let skipped = crate::fl!("sync-preview-op-none") + &crate::fl!("sync-preview-manual-mark");
        assert_eq!(rows[0][0], skipped);
        assert_eq!(rows[1][0], skipped);
        choose(&mut overrides, &scan, &[0, 1], None);
        assert!(overrides.is_empty());
    }

    #[test]
    fn an_override_matching_the_default_is_not_marked() {
        crate::tests::i18n::init_i18n();
        // 既定でも → の行に → を当てても見え方は変わらない（印は「既定と違う」の表明）。
        let scan = scan();
        let mut overrides = SyncOverrides::default();
        choose(&mut overrides, &scan, &[1], Some(SyncChoice::Forward));
        assert_eq!(
            update_rows(&scan, &overrides)[1][0],
            crate::fl!("sync-preview-op-overwrite")
        );
    }

    #[test]
    fn size_column_shows_folders_as_such() {
        crate::tests::i18n::init_i18n();
        // ディレクトリのサイズは常に 0。`0 B` と出すと空フォルダーに見える。
        let mut scan = scan();
        scan.entries[0].is_dir = true;
        let rows = update_rows(&scan, &SyncOverrides::default());
        assert_eq!(rows[0][3], crate::fl!("sync-preview-folder"));
        assert_eq!(rows[1][3], format_size(2048));
    }

    fn plan() -> SyncPlan {
        SyncPlan {
            mode: SyncMode::Mirror,
            deletes: vec![SyncDelete {
                target: vpath(r"D:\dst\gone.txt"),
                relative: "gone.txt".to_string(),
                is_dir: false,
            }],
            copies: vec![
                SyncCopy {
                    source: vpath(r"C:\src\new.txt"),
                    dest_dir: vpath(r"D:\dst"),
                    relative: "new.txt".to_string(),
                    is_dir: false,
                    size: 2048,
                    overwrite: false,
                    direction: SyncDirection::ToTarget,
                },
                SyncCopy {
                    source: vpath(r"D:\dst\upd.txt"),
                    dest_dir: vpath(r"C:\src"),
                    relative: "upd.txt".to_string(),
                    is_dir: false,
                    size: 10,
                    overwrite: true,
                    direction: SyncDirection::ToSource,
                },
            ],
            ..SyncPlan::default()
        }
    }

    #[test]
    fn summary_counts_reverse_copies_separately() {
        crate::tests::i18n::init_i18n();
        // 右→左は左のデータを書き換える。「コピー N 件」に混ぜると左が変わることを読み取れない。
        let text = summary_text(&plan(), &SyncScan::default());
        let forward = crate::fl!("sync-preview-summary", copies = 1usize, deletes = 1usize);
        assert!(text.starts_with(&forward), "{text}");
        assert!(text.contains(&crate::fl!("sync-preview-summary-back", count = 1usize)));

        let forward_only = SyncPlan {
            copies: plan().copies[..1].to_vec(),
            ..plan()
        };
        assert_eq!(summary_text(&forward_only, &SyncScan::default()), forward);
    }

    #[test]
    fn summary_mentions_skipped_links_only_when_there_are_any() {
        let scan = SyncScan::default();
        let plain = summary_text(&plan(), &scan);
        let with_links = summary_text(
            &plan(),
            &SyncScan {
                skipped_links: 2,
                ..SyncScan::default()
            },
        );
        assert!(with_links.starts_with(&plain));
        assert!(with_links.len() > plain.len());
    }

    #[test]
    fn summary_reports_folders_and_files_that_could_not_be_read() {
        // 読めなかった枝がある間、この一覧は同期対象の全体像ではない。必ず添える。
        // （文言そのものは i18n が持つため、ここでは「件数の行が増える」ことだけを見る）
        let plain = summary_text(&plan(), &SyncScan::default());
        let with_unreadable = summary_text(
            &plan(),
            &SyncScan {
                unreadable: 3,
                ..SyncScan::default()
            },
        );
        assert!(with_unreadable.starts_with(&plain));
        assert!(with_unreadable.len() > plain.len());

        // 内容を読めなかったファイル（#1383）も同じく添え、フォルダー側を隠さない。
        let with_files = summary_text(
            &plan(),
            &SyncScan {
                unreadable: 3,
                unreadable_files: 1,
                ..SyncScan::default()
            },
        );
        assert!(with_files.starts_with(&with_unreadable));
        assert!(with_files.len() > with_unreadable.len());

        // 読めなかった枝とリンクの除外は同時にも起こる。片方が他方を隠さないこと。
        let with_both = summary_text(
            &plan(),
            &SyncScan {
                unreadable: 3,
                skipped_links: 2,
                ..SyncScan::default()
            },
        );
        assert!(with_both.starts_with(&with_unreadable));
        assert!(with_both.len() > with_unreadable.len());
    }
}
