//! フォルダー同期（#940）の実行前プレビュー。
//!
//! 走査済みの [`SyncScan`] を受け取り、モード（ミラー / 更新）ごとに「これから起きること」を
//! 一覧で見せ、承認されたら [`SyncPlan`] を返す。
//!
//! モードの切り替えで再走査はしない。走査結果はモード非依存なので、ラジオを切り替えたら
//! [`SyncPlan::from_scan`] を引き直すだけでよい。走査が 1 回きりであることが
//! 「プレビューに出したものがそのまま実行される」の裏付けで、開き直すたびに走査すると
//! その間のフォルダーの変化でプレビューと実行がずれる。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCFMT_RIGHT, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_DEFPUSHBUTTON, GetDlgItem, SendMessageW, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU,
    WS_VISIBLE,
};
use windows::core::w;

use crate::application::folder_sync::{SyncMode, SyncPlan, SyncScan};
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

// レイアウト（96 DPI 基準）
const DIALOG_CLIENT_WIDTH: i32 = 640;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const PATHS_Y: i32 = 14;
const ROW_H: i32 = 20;
const MODE_Y: i32 = PATHS_Y + ROW_H + 10;
const MODE_LABEL_W: i32 = 76;
const MODE_RADIO_W: i32 = 260;
const LIST_Y: i32 = MODE_Y + ROW_H + 12;
const LIST_H: i32 = 280;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 10;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 6;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 12;
const BUTTON_W: i32 = 96;
const BUTTON_H: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;

/// 操作 / 相対パス / サイズ。相対パスが一番読みたい列なので広く取る。
const COL_WIDTHS: [i32; 3] = [96, 400, 96];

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

/// プレビュー 1 行分（操作 / 相対パス / サイズ）。
///
/// 表示の組み立てを [`SyncPlan`] から純粋な文字列へ落とす段で切っておくと、行の並びと
/// 中身をユニットテストで押さえられる（Win32 の ListView を作らずに済む）。
pub fn preview_rows(plan: &SyncPlan) -> Vec<[String; 3]> {
    // 削除を先に並べる。実行順（削除 → コピー）と一致させ、「何が消えるか」を最初に見せる。
    let deletes = plan.deletes.iter().map(|d| {
        [
            crate::fl!("sync-preview-op-delete"),
            d.relative.clone(),
            if d.is_dir {
                crate::fl!("sync-preview-folder")
            } else {
                String::new()
            },
        ]
    });
    let copies = plan.copies.iter().map(|c| {
        [
            if c.overwrite {
                crate::fl!("sync-preview-op-overwrite")
            } else {
                crate::fl!("sync-preview-op-copy")
            },
            c.relative.clone(),
            if c.is_dir {
                crate::fl!("sync-preview-folder")
            } else {
                format_size(c.size)
            },
        ]
    });
    deletes.chain(copies).collect()
}

struct DialogState {
    /// 走査結果（モード非依存）。モード切り替えではこれを引き直すだけ。
    scan: SyncScan,
    /// 左右の起点（見出し表示用）。
    source_path: String,
    target_path: String,
    mode: SyncMode,
    /// 現在のモードで組んだプラン。OK 時にそのまま返る。
    plan: SyncPlan,
    result: Option<SyncPlan>,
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
        // Win32 の作法）。群の終端は次のコントロール（ListView）が既定で入れる（#1697）。
        // 終端が無いと自動ラジオの相互排他が後続へ及ぶ（#936）。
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
                    crate::fl!("sync-preview-col-size"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                        // サイズは右揃え（桁が揃わないと大小を読み取れない）。
                        fmt: if index == 2 {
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
                ID_LISTVIEW,
                ID_SUMMARY,
                id::ID_OK,
                id::ID_CANCEL,
            ],
            self.h_font,
        );
        Ok(())
    }

    /// 選択中のモードでプランを組み直し、一覧・サマリ・実行ボタンを更新する。
    fn refresh(&mut self, window: HWND) {
        self.plan = SyncPlan::from_scan(&self.scan, self.mode);
        self.refresh_list(window);
        self.refresh_summary(window);
    }

    fn refresh_list(&self, window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
            for (row, cols) in preview_rows(&self.plan).iter().enumerate() {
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
                    let msg = if col_index == 0 {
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

/// 件数サマリ。走査で飛ばしたもの（reparse point / 読めなかったフォルダー）があれば添える。
///
/// 黙って飛ばすと「同期したのに中身が違う」に見えるため、0 件でない限り必ず出す。とくに
/// 読めなかったフォルダーは**プレビューが不完全である**ことの表明で、これが出ている間は
/// 一覧が同期対象の全体像ではない。
pub fn summary_text(plan: &SyncPlan, scan: &SyncScan) -> String {
    let mut text = crate::fl!(
        "sync-preview-summary",
        copies = plan.copies.len(),
        deletes = plan.deletes.len()
    );
    if scan.unreadable > 0 {
        text.push_str(&crate::fl!(
            "sync-preview-unreadable",
            count = scan.unreadable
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
            id::ID_OK => {
                self.result = Some(self.plan.clone());
                DialogHelper::restore_parent_and_close(window);
            }
            id::ID_CANCEL => {
                self.result = None;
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

pub struct SyncPreviewDialog {
    parent: HWND,
}

impl SyncPreviewDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// プレビューを表示し、承認されたプランを返す（キャンセルなら `None`）。
    ///
    /// `initial` は最初に選ばれているモード（前回の選択を引き継ぐ）。
    pub fn show(
        &self,
        scan: SyncScan,
        source_path: &str,
        target_path: &str,
        initial: SyncMode,
        h_font: HFONT,
    ) -> anyhow::Result<Option<SyncPlan>> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            scan,
            source_path: source_path.to_string(),
            target_path: target_path.to_string(),
            mode: initial,
            plan: SyncPlan::default(),
            result: None,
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
    use crate::application::folder_sync::{SyncCopy, SyncDelete, SyncDirection};
    use crate::domain::virtual_path::VirtualPath;
    use std::path::PathBuf;

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(path))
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
                    source: vpath(r"C:\src\upd.txt"),
                    dest_dir: vpath(r"D:\dst"),
                    relative: "sub/upd.txt".to_string(),
                    is_dir: false,
                    size: 10,
                    overwrite: true,
                    direction: SyncDirection::ToTarget,
                },
                SyncCopy {
                    source: vpath(r"C:\src\folder"),
                    dest_dir: vpath(r"D:\dst"),
                    relative: "folder".to_string(),
                    is_dir: true,
                    size: 0,
                    overwrite: false,
                    direction: SyncDirection::ToTarget,
                },
            ],
            ..SyncPlan::default()
        }
    }

    #[test]
    fn rows_list_deletions_before_copies() {
        // 実行順（削除 → コピー）と同じ並びにして、「何が消えるか」を先に見せる。
        let rows = preview_rows(&plan());
        assert_eq!(
            rows.iter().map(|r| r[1].as_str()).collect::<Vec<_>>(),
            vec!["gone.txt", "new.txt", "sub/upd.txt", "folder"]
        );
    }

    #[test]
    fn rows_distinguish_new_copies_from_overwrites() {
        crate::tests::i18n::init_i18n();
        // 「上書き」と「新規」が同じ表示だと、消えるデータがあるかを読み取れない。
        let rows = preview_rows(&plan());
        assert_ne!(rows[1][0], rows[2][0]);
        assert_eq!(rows[0][0], crate::fl!("sync-preview-op-delete"));
        assert_eq!(rows[1][0], crate::fl!("sync-preview-op-copy"));
        assert_eq!(rows[2][0], crate::fl!("sync-preview-op-overwrite"));
    }

    #[test]
    fn size_column_shows_folders_as_such() {
        crate::tests::i18n::init_i18n();
        // ディレクトリのサイズは常に 0。`0 B` と出すと空フォルダーに見える。
        let rows = preview_rows(&plan());
        assert_eq!(rows[1][2], format_size(2048));
        assert_eq!(rows[3][2], crate::fl!("sync-preview-folder"));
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
    fn summary_reports_folders_that_could_not_be_read() {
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
