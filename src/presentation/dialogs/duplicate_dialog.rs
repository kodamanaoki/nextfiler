//! 重複ファイル検索（#879）の結果ダイアログ。
//!
//! 走査済みの [`DuplicateScan`] を受け取って重複グループを一覧で見せ、選んだファイルを
//! 返す。削除はここでは行わない（呼び出し側が既存の削除ジョブへ渡す）ので、ダイアログの
//! 中でファイルが消えることはない。
//!
//! **チェックボックスではなく選択（`LVIS_SELECTED`）で対象を決める。** チェックボックス
//! （`LVS_EX_CHECKBOXES`）はアプリ内に前例が無く、ダークテーマ・ハイコントラストでの
//! チェック印の描画を新たに抱えることになる。選択なら `file_verify_dialog` が既に通している
//! 経路（`LVM_SETITEMSTATE`）で済み、Shift / Ctrl での絞り込みもそのまま効く。
//!
//! 行の組み立ては [`duplicate_rows`] / [`summary_text`] / [`selection_text`] という純粋関数へ
//! 落としてある（`sync_preview_dialog` / `file_verify_dialog` と同じ形）。Win32 のコントロールを
//! 作らずに並びと文言をユニットテストで押さえられる。

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    BCM_GETIDEALSIZE, ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
    LIST_VIEW_ITEM_STATE_FLAGS, LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCFMT_RIGHT, LVCOLUMNW,
    LVIF_STATE, LVIF_TEXT, LVIS_SELECTED, LVITEMW, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVM_SETITEMW, LVN_ITEMCHANGED,
    LVN_ITEMCHANGING, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT,
    LVS_SHOWSELALWAYS, NMHDR, NMLISTVIEW, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, GetDlgItem, MoveWindow, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_NOTIFY, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::duplicate_finder::DuplicateScan;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::utils::format_size;

/// 削除へ渡す 1 件分。表示名を添えるのは、パスから名前を導けない FS があるため（#467）と、
/// 削除の確認ダイアログが名前で一覧を出すため。
pub type DeleteTarget = (PathBuf, String);

/// `SS_PATHELLIPSIS`。長いパスを途中で省略して末尾を残す STATIC スタイル。
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_ROOT: i32 = 100;
const ID_LISTVIEW: i32 = 101;
const ID_SUMMARY: i32 = 102;
const ID_SELECTION: i32 = 103;
const ID_SELECT_EXTRAS: i32 = 104;
const ID_CLEAR_SELECTION: i32 = 105;
const ID_DELETE: i32 = 106;

// レイアウト（96 DPI 基準）
const DIALOG_CLIENT_WIDTH: i32 = 720;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const ROOT_Y: i32 = 14;
const LIST_Y: i32 = ROOT_Y + ROW_H + 8;
const LIST_H: i32 = 300;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const SELECTION_Y: i32 = SUMMARY_Y + ROW_H + 4;
const BUTTON_AREA_TOP: i32 = SELECTION_Y + ROW_H + 6;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 12;
const BUTTON_H: i32 = 30;
/// 左側の 2 ボタン（選択の操作）の初期幅。実際の幅は `BCM_GETIDEALSIZE` の実測へ詰め直すので、
/// これは「詰め直す前に見えている幅」でしかない（実測が取れなかったときの退避値でもある）。
const WIDE_BUTTON_W: i32 = 170;
/// 実測した文字幅に足す余白（96 DPI 基準）。`BCM_GETIDEALSIZE` は文字にちょうどの幅を返すため、
/// そのまま当てるとフォーカス枠と下線付きアクセスキーが縁に接する。
const BUTTON_TEXT_SLACK: i32 = 16;
const BUTTON_GAP: i32 = 8;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;

/// グループ / 名前 / 場所 / サイズ。場所（フォルダー）が一番読みたい列——**同じ名前の
/// ファイルが並ぶのがこの画面の常態**なので、名前だけでは 1 行を識別できない。
const COL_WIDTHS: [i32; 4] = [60, 200, 316, 112];

fn set_control_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

/// 一覧 1 行分。
///
/// 表示用の文字列と削除対象のパスを**同じ 1 つの値から**作る。別々に組み立てると、並べ替えや
/// 絞り込みを足したときに「画面の N 行目」と「削除する N 番目」がずれ、選んだのと違うファイルを
/// 消すことになる。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateRow {
    /// 何番目の重複グループか（1 起点。表示用）。
    pub group: usize,
    /// グループ内での位置（0 起点）。0 が「残す既定の 1 件」。
    pub index_in_group: usize,
    pub name: String,
    /// 置かれているフォルダー（走査起点からの相対パス。起点直下なら空）。走査が組み立てた値を
    /// そのまま運ぶ——パスから導き直すと ID ベースのクラウド FS で全行が同じ文字列になる。
    pub location: String,
    pub size: u64,
    pub path: PathBuf,
    /// 基準ファイルの行か（#1466）。基準は削除対象にならない（選択できず、削除対象にも入らない）。
    pub is_reference: bool,
}

impl DuplicateRow {
    /// 一覧へ流す 4 列。基準行は場所列の先頭に目印を付ける。
    pub fn columns(&self) -> [String; 4] {
        let location = if self.is_reference {
            format!(
                "{}{}",
                crate::fl!("duplicate-reference-marker"),
                self.location
            )
        } else {
            self.location.clone()
        };
        [
            self.group.to_string(),
            self.name.clone(),
            location,
            format_size(self.size),
        ]
    }
}

/// 走査結果を一覧の行へ落とす。
///
/// グループの順序は走査順のまま保つ。**大きい順に並べ替えない**——同じフォルダーを 2 回
/// 調べたときに同じ画面になることの方が、目視で追ううえでは効く。
pub fn duplicate_rows(scan: &DuplicateScan) -> Vec<DuplicateRow> {
    let mut rows = Vec::new();
    for (index, group) in scan.groups.iter().enumerate() {
        for (position, file) in group.files.iter().enumerate() {
            rows.push(DuplicateRow {
                group: index + 1,
                index_in_group: position,
                name: file.name.clone(),
                location: file.location.clone(),
                size: group.size,
                path: file.path.clone(),
                is_reference: file.is_reference,
            });
        }
    }
    rows
}

/// 件数サマリ。読めなかったもの・対象外にしたものがあれば必ず添える。
///
/// 黙って伏せると、一覧に出ている分だけを見て「配下の重複は全部出ている」と受け取られる
/// （`sync_preview_dialog` の `unreadable` / `skipped_links` と同じ考え方）。
pub fn summary_text(scan: &DuplicateScan) -> String {
    let files: usize = scan.groups.iter().map(|g| g.files.len()).sum();
    // 基準を含む走査では「各組 1 個だけ残す」ではなく「基準を残す」が実際にできる操作
    // （基準の行は選択も削除もできない）。空く量も基準をすべて残した値で数える。
    let size = format_size(scan.total_reclaimable_bytes());
    let mut text = if scan
        .groups
        .iter()
        .any(|g| g.files.iter().any(|c| c.is_reference))
    {
        crate::fl!(
            "duplicate-summary-reference",
            groups = scan.groups.len(),
            files = files,
            size = size
        )
    } else {
        crate::fl!(
            "duplicate-summary",
            groups = scan.groups.len(),
            files = files,
            size = size
        )
    };
    if scan.unreadable_files > 0 {
        text.push_str(&crate::fl!(
            "duplicate-summary-unreadable-files",
            count = scan.unreadable_files
        ));
    }
    if scan.unreadable_dirs > 0 {
        text.push_str(&crate::fl!(
            "duplicate-summary-unreadable-dirs",
            count = scan.unreadable_dirs
        ));
    }
    if scan.skipped_links > 0 {
        text.push_str(&crate::fl!(
            "duplicate-summary-skipped-links",
            count = scan.skipped_links
        ));
    }
    text
}

/// 選択状況の 1 行。**空くバイト数まで出す**のが要点で、これが無いと「何件消すか」しか
/// 分からず、この機能を使う動機（容量を空ける）に対して答えていない。
pub fn selection_text(selected: &[&DuplicateRow]) -> String {
    // 基準行は選べない（`blocks_selection`）が、数え間違いを表示に出さないよう数えない。
    let selected: Vec<&&DuplicateRow> = selected.iter().filter(|r| !r.is_reference).collect();
    if selected.is_empty() {
        return crate::fl!("duplicate-selection-none");
    }
    crate::fl!(
        "duplicate-selection",
        count = selected.len(),
        size = format_size(selected.iter().map(|r| r.size).sum::<u64>())
    )
}

/// 各グループの先頭 1 件を残して他を選ぶときの、選択すべき行の位置。
///
/// 「1 件残す」を機械的に決めるので、**全グループが丸ごと消える選び方は作れない**。どれを
/// 残すかの根拠は無い（走査順の先頭というだけ）ので、押したあとに手で調整できることが前提。
pub fn extra_row_indices(rows: &[DuplicateRow]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, r)| r.index_in_group > 0)
        .map(|(i, _)| i)
        .collect()
}

/// 基準を含む走査か（基準モードの結果か）。
pub fn has_reference(rows: &[DuplicateRow]) -> bool {
    rows.iter().any(|r| r.is_reference)
}

/// 「まとめて選択」ボタンで選ぶ行の位置。
///
/// 基準を含む走査では**基準以外をすべて**（基準は何件あっても残る）。全重複の走査では
/// 従来どおり各組の 1 個目以外（[`extra_row_indices`]）。
pub fn extras_to_select(rows: &[DuplicateRow]) -> Vec<usize> {
    if has_reference(rows) {
        rows.iter()
            .enumerate()
            .filter(|(_, r)| !r.is_reference)
            .map(|(i, _)| i)
            .collect()
    } else {
        extra_row_indices(rows)
    }
}

/// 選択された行から削除対象を作る。**基準行は入れない**（選択を拒否する門番
/// [`blocks_selection`] と二重の防御）。
pub fn delete_targets(selected: &[&DuplicateRow]) -> Vec<DeleteTarget> {
    selected
        .iter()
        .filter(|r| !r.is_reference)
        .map(|r| (r.path.clone(), r.name.clone()))
        .collect()
}

/// `LVN_ITEMCHANGING` で変更を拒否すべきか。基準行に `LVIS_SELECTED` が**新たに付く**変更だけを
/// 拒否する（解除や他の状態変更は通す）。`item` が範囲外（全項目を指す -1 を含む）は通す。
pub fn blocks_selection(
    rows: &[DuplicateRow],
    item: i32,
    old_selected: bool,
    new_selected: bool,
) -> bool {
    new_selected
        && !old_selected
        && usize::try_from(item)
            .ok()
            .and_then(|i| rows.get(i))
            .is_some_and(|r| r.is_reference)
}

struct DialogState {
    rows: Vec<DuplicateRow>,
    scan: DuplicateScan,
    /// 走査した起点（表示用）。
    root: String,
    /// 「削除」で確定した対象。閉じただけなら `None`。
    result: Option<Vec<DeleteTarget>>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;

        ControlBuilder::new(window, dpi)
            .text(&self.root)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, ROOT_Y, CONTENT_W, ROW_H)
            .id(ID_ROOT)
            .build()?;

        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        // `LVS_SINGLESEL` は付けない。削除対象を複数選ぶのがこの画面の本題で、
        // Shift / Ctrl での絞り込みがそのまま使える。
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
                    crate::fl!("duplicate-col-group"),
                    crate::fl!("duplicate-col-name"),
                    crate::fl!("duplicate-col-location"),
                    crate::fl!("duplicate-col-size"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                        // サイズは右揃え（桁を揃えないと大小が読み取れない）。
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

        for (ctrl_id, y) in [(ID_SUMMARY, SUMMARY_Y), (ID_SELECTION, SELECTION_Y)] {
            ControlBuilder::new(window, dpi)
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
                .rect(MARGIN_H, y, CONTENT_W, ROW_H)
                .id(ctrl_id)
                .build()?;
        }

        let btn_y = s(BUTTON_Y, dpi);
        // 選択を操作する 2 つは左に置く。右端の「削除」の隣に並べると、押し間違いが
        // そのままファイルを消す操作になる。
        for (index, (ctrl_id, text)) in [
            (
                ID_SELECT_EXTRAS,
                if has_reference(&self.rows) {
                    crate::fl!("duplicate-select-non-reference")
                } else {
                    crate::fl!("duplicate-select-extras")
                },
            ),
            (ID_CLEAR_SELECTION, crate::fl!("duplicate-clear-selection")),
        ]
        .iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(
                    MARGIN_H + index as i32 * (WIDE_BUTTON_W + BUTTON_GAP),
                    BUTTON_Y,
                    WIDE_BUTTON_W,
                    BUTTON_H,
                )
                .id(*ctrl_id);
            // 帯の 2 個目以降は矢印キーで隣へ移れるよう同じ群に置く。
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        for (index, (ctrl_id, text, default)) in [
            (ID_DELETE, crate::fl!("duplicate-delete"), false),
            (id::ID_CANCEL, crate::fl!("common-close"), true),
        ]
        .iter()
        .enumerate()
        {
            // 既定ボタンは「閉じる」。一覧で Enter を押したときに削除が走るのは、
            // 取り消しの利く操作であっても意図から遠い。
            let style = WS_CHILD | WS_VISIBLE;
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(if *default {
                    style | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32)
                } else {
                    style
                })
                .rect_raw(btn_xs[index], btn_y, s(BUTTON_WIDTH, dpi), s(BUTTON_H, dpi))
                .id(*ctrl_id);
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_ROOT,
                ID_LISTVIEW,
                ID_SUMMARY,
                ID_SELECTION,
                ID_SELECT_EXTRAS,
                ID_CLEAR_SELECTION,
                ID_DELETE,
                id::ID_CANCEL,
            ],
            self.h_font,
        );
        // フォントを当てた**後**に左の 2 ボタンを実測幅へ詰め直す（当てる前に測ると既定の
        // システムフォントで測ることになり、実際の描画幅と合わない）。
        self.fit_left_buttons(window);
        Ok(())
    }

    /// 左の 2 ボタンを、文字が収まる幅へ詰め直して並べ直す。
    ///
    /// **文字数から幅を決め打つ方法は成立しない**（#643 のハッシュ列と同じ）。UI フォントは
    /// 比例フォントで、1 文字あたりの幅は言語と DPI で変わる——96 DPI 基準の 170 を与えたところ、
    /// 150% の実機で「各組の 1 個目以外を選択(&K)」が右端で切れた。`BCM_GETIDEALSIZE` は
    /// ListView の `LVSCW_AUTOSIZE` に相当し、実際のフォントで測った必要幅を返す。
    ///
    /// 右端の「削除」に食い込まないよう上限を設ける。切り詰めた結果また文字が切れるが、
    /// **ボタンが重なって押し間違えるよりはまし**（この画面の右端はファイルを消すボタンである）。
    fn fit_left_buttons(&self, window: HWND) {
        let dpi = self.dpi;
        // 右端のボタン群の左端。ここより手前で収める。
        let right_limit =
            DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi)[0];
        let mut x = s(MARGIN_H, dpi);
        for ctrl_id in [ID_SELECT_EXTRAS, ID_CLEAR_SELECTION] {
            let Ok(btn) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
                continue;
            };
            let mut ideal = SIZE::default();
            unsafe {
                SendMessageW(
                    btn,
                    BCM_GETIDEALSIZE,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut ideal as *mut _ as isize)),
                );
            }
            // 実測が取れなければ元の幅のまま（取れないのは異常系で、そこで 0 幅にしない）。
            let wanted = if ideal.cx > 0 {
                ideal.cx + s(BUTTON_TEXT_SLACK, dpi)
            } else {
                s(WIDE_BUTTON_W, dpi)
            };
            let width = wanted.min((right_limit - s(BUTTON_GAP, dpi) - x).max(s(BUTTON_GAP, dpi)));
            unsafe {
                let _ = MoveWindow(btn, x, s(BUTTON_Y, dpi), width, s(BUTTON_H, dpi), true);
            }
            x += width + s(BUTTON_GAP, dpi);
        }
    }

    fn fill_list(&self, window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            for (row, cols) in self.rows.iter().map(|r| r.columns()).enumerate() {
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

    /// 指定した位置の行だけを選択状態にする（他は解除する）。
    fn set_selection(&self, window: HWND, selected: &[usize]) {
        let Ok(lv) = (unsafe { GetDlgItem(Some(window), ID_LISTVIEW) }) else {
            return;
        };
        for index in 0..self.rows.len() {
            let on = selected.contains(&index);
            let state = LVITEMW {
                mask: LVIF_STATE,
                state: if on {
                    LVIS_SELECTED
                } else {
                    LIST_VIEW_ITEM_STATE_FLAGS(0)
                },
                stateMask: LVIS_SELECTED,
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    lv,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(index)),
                    Some(LPARAM(&state as *const _ as isize)),
                );
            }
        }
    }

    /// 現在選択されている行。
    fn selected_rows(&self, window: HWND) -> Vec<&DuplicateRow> {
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
            if let Some(row) = self.rows.get(index as usize)
                && !row.is_reference
            {
                out.push(row);
            }
        }
        out
    }

    /// 選択状況の行と「削除」の有効・無効を現在の選択に合わせる。
    fn refresh_selection(&self, window: HWND) {
        let selected = self.selected_rows(window);
        set_control_text(window, ID_SELECTION, &selection_text(&selected));
        // 選択が無いのに押せる「削除」は、押しても何も起きないボタンになる。
        if let Ok(btn) = unsafe { GetDlgItem(Some(window), ID_DELETE) } {
            unsafe {
                let _ = EnableWindow(btn, !selected.is_empty());
            }
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.fill_list(window);
        set_control_text(window, ID_SUMMARY, &summary_text(&self.scan));
        // 何も選ばずに開く。開いた時点で「1 件目以外」が選ばれていると、確認ダイアログを
        // 1 回押しただけで大量に消える動線になる。
        self.refresh_selection(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            ID_SELECT_EXTRAS => {
                self.set_selection(window, &extras_to_select(&self.rows));
                self.refresh_selection(window);
            }
            ID_CLEAR_SELECTION => {
                self.set_selection(window, &[]);
                self.refresh_selection(window);
            }
            ID_DELETE => {
                let targets = delete_targets(&self.selected_rows(window));
                if targets.is_empty() {
                    return LRESULT(0);
                }
                // 確認は呼び出し側の削除経路（`handle_delete_paths_with_fs`）が出す。ここで
                // 二重に確認すると、同じ操作に確認が 2 回並ぶ。
                self.result = Some(targets);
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

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        _wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        // マウス・キーボードどちらの選択変更もここへ来る。`on_command` は WM_COMMAND しか
        // 見ないので、ListView の選択は WM_NOTIFY で拾うしかない。
        if message == WM_NOTIFY {
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.idFrom == ID_LISTVIEW as usize && header.code == LVN_ITEMCHANGED {
                self.refresh_selection(window);
            }
            // 基準行を選択状態にする変更を拒否する（TRUE を返すと変更が取り消される）。
            // 窓プロシージャの戻り値がそのまま ListView へ返る。なお `on_command` の中から
            // `LVM_SETITEMSTATE` で選ぶ経路は状態を借用中でここへ届かないが、そちらは
            // `extras_to_select` が基準を含めないので問題ない。
            if header.idFrom == ID_LISTVIEW as usize && header.code == LVN_ITEMCHANGING {
                let nm = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                let selected = |flags: u32| flags & LVIS_SELECTED.0 != 0;
                if blocks_selection(
                    &self.rows,
                    nm.iItem,
                    selected(nm.uOldState),
                    selected(nm.uNewState),
                ) {
                    return Some(LRESULT(1));
                }
            }
        }
        None
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct DuplicateDialog {
    parent: HWND,
}

impl DuplicateDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 走査結果を表示し、削除が選ばれたら対象の `(パス, 表示名)` を返す。閉じただけなら `None`。
    pub fn show(
        &self,
        scan: DuplicateScan,
        root: &str,
        h_font: HFONT,
    ) -> anyhow::Result<Option<Vec<DeleteTarget>>> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let rows = duplicate_rows(&scan);
        let state = Rc::new(RefCell::new(DialogState {
            rows,
            scan,
            root: root.to_string(),
            result: None,
            h_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerDuplicateDialog"),
            title: &crate::fl!("duplicate-title"),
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
    use crate::application::duplicate_finder::{DuplicateCandidate, DuplicateGroup};

    fn candidate(dir: &str, name: &str) -> DuplicateCandidate {
        DuplicateCandidate {
            path: PathBuf::from(format!(r"C:\work\{dir}\{name}")),
            name: name.to_string(),
            size: 100,
            modified: None,
            location: dir.to_string(),
            source: 0,
            is_reference: false,
        }
    }

    fn reference(dir: &str, name: &str) -> DuplicateCandidate {
        DuplicateCandidate {
            is_reference: true,
            ..candidate(dir, name)
        }
    }

    /// 基準 2 件 + 非基準 2 件の 1 群（基準は先頭に並ぶ）。
    fn reference_scan() -> DuplicateScan {
        DuplicateScan {
            groups: vec![DuplicateGroup {
                files: vec![
                    reference("a", "x.bin"),
                    reference("a", "y.bin"),
                    candidate("o", "x.bin"),
                    candidate("p", "x.bin"),
                ],
                size: 100,
                hex: "cc".into(),
            }],
            ..Default::default()
        }
    }

    /// 基準行は削除対象に入らない（選択を拒否する門番をすり抜けても削除へ渡らない）。
    #[test]
    fn reference_rows_are_not_delete_targets() {
        crate::tests::i18n::init_i18n();
        let rows = duplicate_rows(&reference_scan());
        let all: Vec<&DuplicateRow> = rows.iter().collect();
        let targets = delete_targets(&all);
        assert_eq!(
            targets.iter().map(|t| t.0.clone()).collect::<Vec<_>>(),
            vec![
                PathBuf::from(r"C:\work\o\x.bin"),
                PathBuf::from(r"C:\work\p\x.bin")
            ]
        );
        // 選択件数にも数えない。
        assert!(selection_text(&all).contains('2'));
        assert_eq!(selection_text(&all[..2]), selection_text(&[]));
        // 基準行は選択状態にされない。解除や非基準行は通す。
        assert!(blocks_selection(&rows, 0, false, true));
        assert!(!blocks_selection(&rows, 0, true, false));
        assert!(!blocks_selection(&rows, 2, false, true));
        assert!(!blocks_selection(&rows, -1, false, true));
    }

    /// 基準を含む走査では「基準以外」をすべて選ぶ（2 件目の基準を選ばない）。全重複は従来どおり。
    #[test]
    fn select_extras_skips_references() {
        let rows = duplicate_rows(&reference_scan());
        assert!(has_reference(&rows));
        assert_eq!(extras_to_select(&rows), vec![2, 3]);
        let plain = duplicate_rows(&scan());
        assert!(!has_reference(&plain));
        assert_eq!(extras_to_select(&plain), vec![1, 3, 4]);
    }

    /// 基準行は場所列の先頭に目印が付き、非基準行には付かない。
    #[test]
    fn reference_marker_prefixes_the_location() {
        crate::tests::i18n::init_i18n();
        let rows = duplicate_rows(&reference_scan());
        let marker = crate::fl!("duplicate-reference-marker");
        assert!(rows[0].columns()[2].starts_with(&marker));
        assert_eq!(rows[2].columns()[2], "o");
    }

    fn scan() -> DuplicateScan {
        DuplicateScan {
            groups: vec![
                DuplicateGroup {
                    files: vec![candidate("a", "photo.jpg"), candidate("b", "photo.jpg")],
                    size: 100,
                    hex: "aa".into(),
                },
                DuplicateGroup {
                    files: vec![
                        candidate("a", "notes.txt"),
                        candidate("b", "notes.txt"),
                        candidate("c", "copy.txt"),
                    ],
                    size: 100,
                    hex: "bb".into(),
                },
            ],
            ..Default::default()
        }
    }

    /// 行はグループ番号つきで、走査順のまま並ぶ。
    #[test]
    fn rows_carry_group_numbers_in_scan_order() {
        let rows = duplicate_rows(&scan());
        assert_eq!(
            rows.iter().map(|r| r.group).collect::<Vec<_>>(),
            vec![1, 1, 2, 2, 2]
        );
        assert_eq!(
            rows.iter().map(|r| r.index_in_group).collect::<Vec<_>>(),
            vec![0, 1, 0, 1, 2]
        );
    }

    /// 場所は**走査が組み立てた値をそのまま**出す。パスから導き直すと、ID ベースのクラウド FS
    /// （`gdrive://{id}`）で全行が同じ文字列になり、同名ファイルを見分ける列の役目が消える。
    #[test]
    fn location_column_carries_the_scanned_location() {
        let rows = duplicate_rows(&scan());
        assert_eq!(rows[0].location, "a");
        assert_eq!(rows[1].location, "b");
        assert_eq!(rows[0].name, "photo.jpg");
        assert_eq!(rows[1].name, "photo.jpg", "名前だけでは区別できない");
    }

    /// パスの見た目に依らない。実パスが ID でも、走査が持たせた場所がそのまま出る。
    #[test]
    fn location_is_not_derived_from_the_path() {
        let scan = DuplicateScan {
            groups: vec![DuplicateGroup {
                files: vec![DuplicateCandidate {
                    path: PathBuf::from("gdrive://0BxAbC123"),
                    name: "photo.jpg".into(),
                    size: 100,
                    modified: None,
                    location: "写真/2026".into(),
                    source: 0,
                    is_reference: false,
                }],
                size: 100,
                hex: "aa".into(),
            }],
            ..Default::default()
        };
        assert_eq!(duplicate_rows(&scan)[0].location, "写真/2026");
    }

    /// 一覧の 4 列と削除対象のパスは同じ行から出る（画面と操作対象がずれない）。
    #[test]
    fn columns_and_delete_target_come_from_the_same_row() {
        crate::tests::i18n::init_i18n();
        let rows = duplicate_rows(&scan());
        let cols = rows[1].columns();
        assert_eq!(cols[0], "1");
        assert_eq!(cols[1], "photo.jpg");
        assert_eq!(cols[2], "b");
        assert_eq!(rows[1].path, PathBuf::from(r"C:\work\b\photo.jpg"));
    }

    /// 「1 つ目以外」は各グループの先頭を必ず残す。**全部消える選び方は作れない。**
    #[test]
    fn extra_selection_always_keeps_one_per_group() {
        let rows = duplicate_rows(&scan());
        let extras = extra_row_indices(&rows);
        assert_eq!(extras, vec![1, 3, 4]);
        for group in 1..=2 {
            let kept = rows
                .iter()
                .enumerate()
                .filter(|(i, r)| r.group == group && !extras.contains(i))
                .count();
            assert_eq!(kept, 1, "グループ {group} に残るのは 1 件であるべき");
        }
    }

    /// サマリには組数・件数と、1 件ずつ残したときに空く量が出る。
    #[test]
    fn summary_reports_groups_files_and_reclaimable_size() {
        crate::tests::i18n::init_i18n();
        let text = summary_text(&scan());
        // 2 組 5 ファイル。1 件ずつ残すと 100 × 1 + 100 × 2 = 300 バイト空く。
        assert!(text.contains('2'), "組数が出ていない: {text}");
        assert!(text.contains('5'), "ファイル数が出ていない: {text}");
        assert!(
            text.contains(&format_size(300)),
            "空く量が出ていない: {text}"
        );
    }

    /// 基準を含む走査のサマリは「基準を残す」文言で、空く量は基準をすべて残した値
    /// （PR#2566 レビュー P3）。基準 2 件＋複製 1 件（各 1000 バイト）なら 1000 バイト。
    #[test]
    fn summary_in_reference_mode_keeps_every_reference() {
        crate::tests::i18n::init_i18n();
        let file = |name: &str, is_reference: bool| DuplicateCandidate {
            is_reference,
            size: 1000,
            ..candidate("", name)
        };
        let scan = DuplicateScan {
            groups: vec![DuplicateGroup {
                files: vec![file("r1", true), file("r2", true), file("copy", false)],
                size: 1000,
                hex: "x".into(),
            }],
            ..Default::default()
        };
        let text = summary_text(&scan);
        assert_eq!(
            text,
            crate::fl!(
                "duplicate-summary-reference",
                groups = 1,
                files = 3,
                size = format_size(1000)
            )
        );
    }

    /// 読めなかったもの・対象外にしたものは伏せない。伏せると「配下の重複は全部出ている」と
    /// 受け取られる。
    #[test]
    fn summary_never_hides_unreadable_or_skipped() {
        crate::tests::i18n::init_i18n();
        let scan = DuplicateScan {
            unreadable_files: 3,
            unreadable_dirs: 2,
            skipped_links: 7,
            ..scan()
        };
        let text = summary_text(&scan);
        for needle in ["3", "2", "7"] {
            assert!(text.contains(needle), "{needle} が出ていない: {text}");
        }
    }

    /// 選択状況には件数だけでなく**空く量**を出す（この機能を使う動機に答えるため）。
    #[test]
    fn selection_text_reports_count_and_size() {
        crate::tests::i18n::init_i18n();
        let rows = duplicate_rows(&scan());
        let selected: Vec<&DuplicateRow> = vec![&rows[1], &rows[3]];
        let text = selection_text(&selected);
        assert!(text.contains('2'), "件数が出ていない: {text}");
        assert!(
            text.contains(&format_size(200)),
            "選択分の合計が出ていない: {text}"
        );

        let empty = selection_text(&[]);
        assert_ne!(empty, text);
    }
}
