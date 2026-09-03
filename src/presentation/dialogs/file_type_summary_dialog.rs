//! ファイルタイプサマリーの一覧（#1467、メニューバー「ツール > ファイルタイプサマリー」／
//! コマンドパレット）。
//!
//! 集計そのものは [`file_type_summary`](crate::application::file_type_summary) が済ませており、
//! ここは**受け取った結果を並べるだけ**の読むだけの画面である（`notification_history_dialog` /
//! `transfer_report_dialog` と同じ形）。行の組み立ては [`display_rows`] / [`summary_line`] という
//! 純粋関数に落としてあるので、Win32 のコントロールを作らずに書式と並びをテストできる。
//!
//! # 対象の切替（「選択項目のみ」）
//!
//! **全件と選択の集計は、開く前に両方できあがっている。** チェックの切替で集計し直さないのは、
//! モーダルループの間もナビゲーション・自動更新は配送されており（`popup_host` のモジュール
//! コメント）、閉じた後や切替時に一覧を引き直すと**別の場所を数える**ためである。開いた時点の
//! 写しを 2 つ持って表示を差し替えるだけなら、その食い違いが構造的に起こらない。
//!
//! ここでの「選択項目」は**チェック集合**（`Space` / `Ctrl`・`Shift` クリックで入るもの）で、
//! 他のコマンドが対象にするものと同じである。ハイライトは一覧を差し替えるたび先頭行へ、矢印で
//! カーソル行へ移る**実質カーソル**なので、そちらを数えると「選択項目のみ」が既定でカーソル
//! 1 行だけの表になり、`Space` で選んだ項目は 1 件も入らない。
//!
//! チェックが無いときはチェックボックスを無効にする。`Pane::get_selected_file_items` の
//! 「チェックが空ならフォーカス行 1 件」というフォールバックも持ち込まない——操作の対象を
//! 1 つに決めるための規則であって、集計の対象ではない。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW,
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

use crate::application::file_type_summary::{FileTypeSummary, SummaryKey};
use crate::application::item_model::format_with_commas;
use crate::domain::file_type_group::FileTypeGroup;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::utils::format_size;

/// `SS_PATHELLIPSIS`。長い文言を途中で省略して末尾を残す STATIC スタイル。
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

/// 数えていない値のセル（フォルダー行のサイズ・割合）。
///
/// `0 B` / `0.0%` と書くと「フォルダーはすべて空」に読める。配下を数えるのはフォルダーサイズ
/// 計算（#39）の役目なので、ここは**数えていないことを示す**。
const NOT_COUNTED: &str = "—";

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_CHK_SELECTION_ONLY: i32 = 102;
/// 閉じるボタン。`Esc` は `IsDialogMessageW` が `IDCANCEL` として届けるので、この id で受ける
/// （`notification_history_dialog` と同じ扱い。`Enter` は `IDOK` で届きうるため両方閉じる）。
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

// レイアウト（96 DPI 基準）。幅は `notification_history_dialog` / `transfer_report_dialog` /
// `file_verify_dialog` に揃える——**広げて解決しない**（#643 が 880 まで広げて 150% の実機で
// 画面外へはみ出した）。
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 300;
const CHECK_Y: i32 = LIST_Y + LIST_H + 10;
const CHECK_W: i32 = 300;
const SUMMARY_Y: i32 = CHECK_Y + ROW_H + 6;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 10;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
/// ボタンの幅。**位置を決める [`DialogHelper::calc_right_aligned_buttons`] と同じ値でなければ
/// ならない**（独自の値を置いた `transfer_report_dialog` は 144 DPI の実機で 3px はみ出していた）。
const BUTTON_W: i32 = crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH;
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// 「種類 / グループ / 件数 / サイズ / 割合」の初期幅。
///
/// 種類は `.jpeg` 程度、グループは 1 語、件数・サイズ・割合は右寄せの数字なので、余りは
/// 読みたい左 2 列へ回す。合計を [`CONTENT_W`] より小さくしてあるのは縦スクロールバーのぶん。
const COL_WIDTHS: [i32; 5] = [170, 150, 110, 150, 110];

/// 数字の列は右寄せにする（桁が揃わないと大小が読めない）。ListView の**先頭列は右寄せに
/// できない**（`LVCFMT_RIGHT` を指定しても無視される）ので、先頭は必ず左寄せ。
const COL_RIGHT_ALIGNED: [bool; 5] = [false, false, true, true, true];

/// 表示 1 行ぶんのセル。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryDisplayRow {
    pub kind: String,
    pub group: String,
    pub count: String,
    pub size: String,
    pub share: String,
}

impl SummaryDisplayRow {
    fn cells(&self) -> [&str; 5] {
        [
            &self.kind,
            &self.group,
            &self.count,
            &self.size,
            &self.share,
        ]
    }
}

/// 集計結果を表示行へ落とす（純粋）。並びは [`FileTypeSummary::rows`] のまま変えない。
///
/// 文言は**呼ぶたびに**現在のロケールで解決する（`fl!` はローダー未初期化時に message-id を
/// そのまま返すため、テストからも並びと書式だけは検証できる）。
pub fn display_rows(summary: &FileTypeSummary) -> Vec<SummaryDisplayRow> {
    summary
        .rows
        .iter()
        .map(|row| {
            // フォルダー行はサイズを数えていないので、割合も出さない（分子が無い）。
            let counted = row.key != SummaryKey::Folder;
            SummaryDisplayRow {
                kind: kind_label(&row.key),
                group: group_label(row.group),
                count: format_with_commas(row.count as u64),
                size: if counted {
                    format_size(row.size)
                } else {
                    NOT_COUNTED.to_string()
                },
                share: if counted {
                    format!("{:.1}%", summary.size_ratio(row.size) * 100.0)
                } else {
                    NOT_COUNTED.to_string()
                },
            }
        })
        .collect()
}

/// 一覧の下に出す 1 行（純粋）。
///
/// フォルダーが 1 件でもあれば「配下は数えていない」と必ず添える。但し書き無しで合計を出すと、
/// フォルダーの中身ごと数えた値に見える（#39 の「一部読み取れず」と同じ理由）。
/// 数えるものが 1 件も無い一覧は**そもそもここへ来ない**（`FileOpsHandler` が開かずに
/// トーストで返す）ので、空の場合の専用文言は持たない。
pub fn summary_line(summary: &FileTypeSummary) -> String {
    let count = format_with_commas(summary.total_count as u64);
    let size = format_size(summary.total_size);
    if summary.folder_count > 0 {
        crate::fl!(
            "file-type-summary-total-with-folders",
            count = count,
            size = size,
            folders = format_with_commas(summary.folder_count as u64)
        )
    } else {
        crate::fl!("file-type-summary-total", count = count, size = size)
    }
}

fn kind_label(key: &SummaryKey) -> String {
    match key {
        SummaryKey::Folder => crate::fl!("file-type-summary-kind-folder"),
        SummaryKey::NoExtension => crate::fl!("file-type-summary-kind-no-extension"),
        // 拡張子はドット付きで出す（`jpg` 単体だと列の見出しが無い状態で何の値か読めない）。
        SummaryKey::Extension(ext) => format!(".{ext}"),
    }
}

/// グループの表示名。表に無い拡張子（`group` が `None`）は空欄にする——「その他」と書くと
/// 分類したように見えるが、実際は表に載っていないだけである。
///
/// ワイルドカードで受けないのは、[`FileTypeGroup`] にグループを 1 行足したときにここが
/// コンパイルエラーになるようにするため（表と表示が割れると片方だけ更新して素通りする）。
fn group_label(group: Option<FileTypeGroup>) -> String {
    let Some(group) = group else {
        return String::new();
    };
    match group {
        FileTypeGroup::Executable => crate::fl!("file-type-group-executable"),
        FileTypeGroup::Image => crate::fl!("file-type-group-image"),
        FileTypeGroup::Audio => crate::fl!("file-type-group-audio"),
        FileTypeGroup::Video => crate::fl!("file-type-group-video"),
        FileTypeGroup::Document => crate::fl!("file-type-group-document"),
        FileTypeGroup::Archive => crate::fl!("file-type-group-archive"),
        FileTypeGroup::Folder => crate::fl!("file-type-group-folder"),
        // 検索専用の擬似グループ（`type=file`）。集計行の見出しにはならない。
        FileTypeGroup::File => String::new(),
    }
}

struct DialogState {
    /// 一覧に出ている全項目の集計（フィルター適用後＝画面に見えているもの）。
    all: FileTypeSummary,
    /// チェックした項目だけの集計。チェックが無ければ `None`（チェックボックスは無効になる）。
    selected: Option<FileTypeSummary>,
    /// 今どちらを出しているか。
    showing_selected: bool,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    /// 今出すべき集計。
    fn current(&self) -> &FileTypeSummary {
        match (self.showing_selected, self.selected.as_ref()) {
            (true, Some(selected)) => selected,
            _ => &self.all,
        }
    }

    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        // SAFETY: コモンコントロールの初期化。多重呼び出しは無害。
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        // 行のチェックボックス（`LVS_EX_CHECKBOXES`）は付けない——行を選んで起こせる操作は
        // 無く、読むだけの一覧なので（下の「選択項目のみ」は対象の切替であって行の選択ではない）。
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS,
            ))
            .rect(MARGIN_H, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        // SAFETY: 直前に作った ListView へ初期化のメッセージを送る。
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
                    crate::fl!("file-type-summary-col-kind"),
                    crate::fl!("file-type-summary-col-group"),
                    crate::fl!("file-type-summary-col-count"),
                    crate::fl!("file-type-summary-col-size"),
                    crate::fl!("file-type-summary-col-share"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                        fmt: if COL_RIGHT_ALIGNED[index] {
                            LVCFMT_RIGHT
                        } else {
                            LVCFMT_LEFT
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
            .class(w!("BUTTON"))
            .text(&crate::fl!("file-type-summary-selection-only"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32))
            .rect(MARGIN_H, CHECK_Y, CHECK_W, ROW_H)
            .id(ID_CHK_SELECTION_ONLY)
            .build()?;

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 1, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(
                btn_xs[0],
                s(BUTTON_Y, dpi),
                s(BUTTON_W, dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_LISTVIEW, ID_CHK_SELECTION_ONLY, ID_SUMMARY, ID_BTN_CLOSE],
            self.h_font,
        );
        Ok(())
    }

    /// 一覧とサマリー行を、今の対象（[`Self::current`]）で作り直す。
    fn refresh(&self, window: HWND) {
        let rows = display_rows(self.current());
        // SAFETY: `window` の子として作った ListView を入れ替える。
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
                for (row_index, row) in rows.iter().enumerate() {
                    for (col_index, text) in row.cells().iter().enumerate() {
                        let mut wide: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        let mut lvitem = LVITEMW {
                            mask: LVIF_TEXT,
                            iItem: row_index as i32,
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
                            Some(LPARAM(&mut lvitem as *mut _ as isize)),
                        );
                    }
                }
            }
        }

        let mut wide: Vec<u16> = summary_line(self.current())
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` は null 終端。呼び出しの間だけ渡す。
        unsafe {
            if let Ok(label) = GetDlgItem(Some(window), ID_SUMMARY) {
                let _ = SetWindowTextW(label, windows::core::PCWSTR(wide.as_mut_ptr()));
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
        // SAFETY: 直前に作ったチェックボックスへ初期状態を送る。
        unsafe {
            if let Ok(chk) = GetDlgItem(Some(window), ID_CHK_SELECTION_ONLY) {
                let has_selection = self.selected.is_some();
                let _ = EnableWindow(chk, has_selection);
                SendMessageW(
                    chk,
                    BM_SETCHECK,
                    Some(WPARAM(usize::from(self.showing_selected))),
                    Some(LPARAM(0)),
                );
            }
        }
        self.refresh(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        if ctrl_id == ID_CHK_SELECTION_ONLY {
            // `BS_AUTOCHECKBOX` は通知を送る**前に**自分のチェック状態を反転させるので、
            // 通知コードで場合分けせず実物を読めばよい（`BS_NOTIFY` を付けていないため、
            // ここへ来るのは `BN_CLICKED` / `BN_DBLCLK` だけ）。コメントの想定ではなく
            // 実際の状態を読むのは #1946 の教訓。
            // SAFETY: 自分の子コントロールへ問い合わせる。
            let checked = unsafe {
                GetDlgItem(Some(window), ID_CHK_SELECTION_ONLY)
                    .is_ok_and(|chk| SendMessageW(chk, BM_GETCHECK, None, None).0 != 0)
            };
            // チェックが無ければ `selected` は `None` で、`current()` は全件へ落ちる。
            self.showing_selected = checked;
            self.refresh(window);
            return LRESULT(0);
        }
        // `Esc` は `IDCANCEL`、`Enter` は `IDOK`（[`ID_BTN_CLOSE`] の doc を参照）。
        // 読むだけの画面なのでどちらも閉じるだけ。
        if ctrl_id == ID_BTN_CLOSE || ctrl_id == id::ID_OK {
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// ファイルタイプサマリーを開く（モーダル）。
///
/// `all` は一覧に出ている全項目、`selected` はチェックした項目だけの集計（チェックが無ければ
/// `None`）。**どちらも開く前に確定した写し**である（モジュールドキュメント参照）。
/// チェックがあるときは選択側から出す——チェックは明示の操作なので、それについて尋ねていると
/// みなしてよい（ハイライトを既定にできないのはモジュールドキュメントのとおり）。
pub fn show(parent: HWND, all: FileTypeSummary, selected: Option<FileTypeSummary>, h_font: HFONT) {
    // SAFETY: `parent` は有効なウィンドウ。0 は取得失敗（既定の 96 へ倒す）。
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let showing_selected = selected.is_some();
    let state = Rc::new(RefCell::new(DialogState {
        all,
        selected,
        showing_selected,
        h_font,
        dpi,
    }));
    let state_ptr = Rc::into_raw(state);

    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerFileTypeSummaryDialog"),
        title: &crate::fl!("file-type-summary-title"),
        width: s(DIALOG_CLIENT_WIDTH, dpi),
        height: s(DIALOG_CLIENT_HEIGHT, dpi),
        style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
        ex_style: WINDOW_EX_STYLE::default(),
        wnd_proc: dialog_wnd_proc::<DialogState>,
        state_ptr: state_ptr as *mut _,
        dpi,
    });
    let handle = match handle {
        Ok(handle) => handle,
        Err(e) => {
            log::error!("ファイルタイプサマリーを作成できませんでした: {e}");
            // SAFETY: `register_and_create_window` が失敗した場合、所有権は移っていない。
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
            return;
        }
    };

    DialogHelper::run_modal_loop(parent, handle);
    // SAFETY: モーダルループを抜けた時点でウィンドウは破棄済み。ここで所有権を回収する。
    unsafe {
        let _ = Rc::from_raw(state_ptr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::file_type_summary::summarize;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use std::path::PathBuf;

    fn item(name: &str, file_type: FileType, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("gdrive://{}", name.len())),
            file_type,
            size,
            None,
            0,
        )
    }

    fn file(name: &str, size: u64) -> FileItem {
        item(name, FileType::File, size)
    }

    #[test]
    fn rows_keep_the_summary_order_and_format_the_cells() {
        let items = [file("a.zip", 750), file("b.txt", 250)];
        let rows = display_rows(&summarize(items.iter()));

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, ".zip");
        assert_eq!(rows[0].count, "1");
        assert_eq!(rows[0].size, format_size(750));
        assert_eq!(rows[0].share, "75.0%");
        assert_eq!(rows[1].kind, ".txt");
        assert_eq!(rows[1].share, "25.0%");
    }

    #[test]
    fn the_folder_row_says_it_is_not_counted() {
        // `0 B` / `0.0%` と書くと「フォルダーはすべて空」に読める。
        let items = [item("src", FileType::Directory, 4096), file("a.txt", 10)];
        let rows = display_rows(&summarize(items.iter()));

        assert_eq!(rows[0].count, "1");
        assert_eq!(rows[0].size, NOT_COUNTED);
        assert_eq!(rows[0].share, NOT_COUNTED);
        assert_eq!(rows[1].size, format_size(10));
    }

    #[test]
    fn counts_are_grouped_with_commas() {
        let items: Vec<FileItem> = (0..1234).map(|i| file(&format!("f{i}.txt"), 1)).collect();
        let rows = display_rows(&summarize(items.iter()));

        assert_eq!(rows[0].count, "1,234");
    }

    #[test]
    fn shares_stay_finite_for_an_all_zero_listing() {
        // 合計 0 バイトでも `NaN%` にならない（割るのは `size_ratio` の 1 か所）。
        let items = [file("a.txt", 0), file("b.zip", 0)];
        let rows = display_rows(&summarize(items.iter()));

        for row in &rows {
            assert_eq!(row.share, "0.0%", "{:?} の割合が壊れている", row.kind);
        }
    }

    #[test]
    fn an_unknown_extension_has_no_group_label() {
        let items = [file("a.unknownext", 1)];
        let rows = display_rows(&summarize(items.iter()));

        assert_eq!(
            rows[0].group, "",
            "表に無い拡張子へ分類名を書くと、分類したように見える"
        );
    }

    /// **ボタンがクライアント領域からはみ出さないこと。** 位置は
    /// [`DialogHelper::calc_right_aligned_buttons`] が、描画の幅は [`BUTTON_W`] が決めるので、
    /// 両者が同じ値を見ていないと静かにずれる（`transfer_report_dialog` の 3px はみ出し）。
    #[test]
    fn the_close_button_fits_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let width = s(BUTTON_W, dpi);
            let xs = DialogHelper::calc_right_aligned_buttons(client, 1, dpi);
            assert_eq!(xs.len(), 1);
            assert!(
                xs[0] >= 0,
                "{dpi} DPI: ボタンがクライアント左端より外に出ている（x={}）",
                xs[0]
            );
            assert!(
                xs[0] + width <= client,
                "{dpi} DPI: ボタンがクライアント右端 {client} を {} はみ出している",
                xs[0] + width - client
            );
        }
    }

    /// 列の合計幅がリストの幅を超えないこと。超えると初期表示で横スクロールバーが出て、
    /// いちばん右の「割合」が隠れる。
    #[test]
    fn the_columns_fit_inside_the_list() {
        let total: i32 = COL_WIDTHS.iter().sum();
        assert!(
            total <= CONTENT_W,
            "列の合計 {total}px がリストの幅 {CONTENT_W}px を超えている"
        );
    }

    /// ListView の先頭列は右寄せにできない（指定しても無視される）ので、右寄せの指定が
    /// 先頭に入っていないこと。
    #[test]
    fn the_first_column_is_left_aligned() {
        assert!(!COL_RIGHT_ALIGNED[0]);
        assert_eq!(COL_RIGHT_ALIGNED.len(), COL_WIDTHS.len());
    }

    /// 縦に積む要素が上から順に重ならず、ボタン帯までクライアント内に収まること。
    ///
    /// **DPI ごとにスケール後の値で見る。** 96 基準の定数だけを比べると式が定数畳み込みで
    /// 潰れて何も測らない一方、実機で効くのは `scale_to_dpi` を通した後の値である。
    #[test]
    fn the_rows_stack_downward_inside_the_client_area() {
        for dpi in [96u32, 120, 144, 150, 192] {
            assert!(
                s(LIST_Y, dpi) + s(LIST_H, dpi) <= s(CHECK_Y, dpi),
                "{dpi} DPI: 一覧がチェックボックスへ食い込んでいる"
            );
            assert!(
                s(CHECK_Y, dpi) + s(ROW_H, dpi) <= s(SUMMARY_Y, dpi),
                "{dpi} DPI: チェックボックスがサマリー行へ食い込んでいる"
            );
            assert!(
                s(SUMMARY_Y, dpi) + s(ROW_H, dpi) <= s(BUTTON_AREA_TOP, dpi),
                "{dpi} DPI: サマリー行がボタン帯へ食い込んでいる"
            );
            assert!(
                s(BUTTON_AREA_TOP, dpi) <= s(BUTTON_Y, dpi),
                "{dpi} DPI: ボタンが帯の上辺より上に出ている"
            );
            assert!(
                s(BUTTON_Y, dpi) + s(BUTTON_H, dpi) <= s(DIALOG_CLIENT_HEIGHT, dpi),
                "{dpi} DPI: ボタンがクライアント下端をはみ出している"
            );
        }
    }
}
