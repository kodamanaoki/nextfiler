//! #1391 チェックサムファイルで検証の結果ダイアログ。
//!
//! 行・文言の組み立ては純関数にしてユニットテストで押さえる（`file_verify_dialog` と同じ形）。
//! Win32 の部分（[`ChecksumVerifyDialog`]）は閉じるだけのモーダルで、計算はここでは行わない
//! （`VerifyChecksumJob` が済ませている）。
//!
//! **ファイルの検証（#643）のダイアログは流用しない。** あちらは「1 ファイル × 複数項目」の
//! 表と期待値の貼り付け欄を持つ画面で、こちらは「チェックサムに書かれた行 × 結論」の表。
//! 列も操作も重ならない。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_GETCOLUMNWIDTH, LVM_GETSTRINGWIDTHW, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetDlgItem, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::checksum_file::{
    ChecksumSourceProblem, ChecksumVerdict, ChecksumVerifyOutcome,
};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_GAP, DialogHelper, MARGIN_RIGHT, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::itemviews::clipboard::set_clipboard_text;

/// 状態の重い順の並び位置（小さいほど先頭）。
fn severity(verdict: &ChecksumVerdict) -> u8 {
    match verdict {
        ChecksumVerdict::Mismatch => 0,
        ChecksumVerdict::Missing => 1,
        ChecksumVerdict::Unreadable(_) => 2,
        ChecksumVerdict::Unresolvable | ChecksumVerdict::Ambiguous => 3,
        ChecksumVerdict::Match => 4,
    }
}

fn verdict_text(verdict: &ChecksumVerdict) -> String {
    match verdict {
        ChecksumVerdict::Match => crate::fl!("checksum-verify-status-match"),
        ChecksumVerdict::Mismatch => crate::fl!("checksum-verify-status-mismatch"),
        ChecksumVerdict::Missing => crate::fl!("checksum-verify-status-missing"),
        ChecksumVerdict::Unreadable(message) if message.is_empty() => {
            crate::fl!("checksum-verify-status-unreadable-plain")
        }
        ChecksumVerdict::Unreadable(message) => {
            crate::fl!(
                "checksum-verify-status-unreadable",
                message = message.as_str()
            )
        }
        ChecksumVerdict::Unresolvable => crate::fl!("checksum-verify-status-unresolvable"),
        ChecksumVerdict::Ambiguous => crate::fl!("checksum-verify-status-ambiguous"),
    }
}

fn problem_text(problem: &ChecksumSourceProblem) -> String {
    match problem {
        ChecksumSourceProblem::ReadFailed(message) => {
            crate::fl!(
                "checksum-verify-source-read-failed",
                message = message.as_str()
            )
        }
        ChecksumSourceProblem::TooLarge => crate::fl!("checksum-verify-source-too-large"),
        ChecksumSourceProblem::NoEntries => crate::fl!("checksum-verify-source-no-entries"),
    }
}

/// 一覧とコピー文の列。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Column {
    Status,
    /// 行の由来のチェックサムファイル（#2629）。2 つ以上を検証したときだけ出す。
    Source,
    File,
    Algorithm,
}

/// 検証したチェックサムファイルが 2 つ以上なら「チェックサム」列を足す（#2629）。ファイルごとに
/// 作った `*.sha256` をまとめて検証すると、同じ名前の行が複数のファイルに現れ、どれが不一致か
/// 見分けられない。1 つのときは由来が自明なので 3 列のまま。問題のあったファイルも数に入れる
/// （その行も由来の列で名前を示す）。
fn columns(outcome: &ChecksumVerifyOutcome) -> Vec<Column> {
    if outcome.sources.len() >= 2 {
        vec![
            Column::Status,
            Column::Source,
            Column::File,
            Column::Algorithm,
        ]
    } else {
        vec![Column::Status, Column::File, Column::Algorithm]
    }
}

fn column_header(column: Column) -> String {
    match column {
        Column::Status => crate::fl!("checksum-verify-col-status"),
        Column::Source => crate::fl!("checksum-verify-col-source"),
        Column::File => crate::fl!("checksum-verify-col-file"),
        Column::Algorithm => crate::fl!("checksum-verify-col-algorithm"),
    }
}

/// 列見出し。一覧とコピー文で同じものを使う。
pub fn column_headers(outcome: &ChecksumVerifyOutcome) -> Vec<String> {
    columns(outcome).into_iter().map(column_header).collect()
}

/// 一覧の行（列は [`column_headers`] の並び）。チェックサムファイル自体の問題を先頭に、
/// 続いて行を状態の重い順（同じ状態内は元の順）に並べる。
///
/// 問題のあったファイルの行は、由来の列があればそこに名前を入れてファイル列を空にする
/// （同じ名前を 2 列に出さない）。無ければファイル列に入れる。全部が問題の行でもファイル列は
/// 残す（列の構成はチェックサムファイルの数だけで決め、コピー文の列数を中身で変えない）。
pub fn verify_rows(outcome: &ChecksumVerifyOutcome) -> Vec<Vec<String>> {
    let columns = columns(outcome);
    let has_source = columns.contains(&Column::Source);
    let cells = |status: String, source: &str, file: String, algorithm: String| -> Vec<String> {
        columns
            .iter()
            .map(|column| match column {
                Column::Status => status.clone(),
                Column::Source => source.to_string(),
                Column::File => file.clone(),
                Column::Algorithm => algorithm.clone(),
            })
            .collect()
    };
    let mut rows: Vec<Vec<String>> = outcome
        .sources
        .iter()
        .filter_map(|source| {
            source.problem.as_ref().map(|problem| {
                cells(
                    problem_text(problem),
                    &source.source_name,
                    if has_source {
                        String::new()
                    } else {
                        source.source_name.clone()
                    },
                    crate::fl!("file-verify-no-algorithm"),
                )
            })
        })
        .collect();
    let mut sorted: Vec<_> = outcome.rows.iter().collect();
    sorted.sort_by_key(|row| severity(&row.verdict));
    rows.extend(sorted.into_iter().map(|row| {
        cells(
            verdict_text(&row.verdict),
            &row.source_name,
            row.raw_path.clone(),
            row.algorithm.label().to_string(),
        )
    }));
    rows
}

/// 状態ごとの件数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VerifyCounts {
    pub matched: usize,
    pub mismatched: usize,
    pub missing: usize,
    pub unreadable: usize,
    pub unresolvable: usize,
    /// チェックサムファイル内の読めなかった行（全 source の合計）。
    pub unreadable_lines: usize,
}

pub fn verify_counts(outcome: &ChecksumVerifyOutcome) -> VerifyCounts {
    let mut counts = VerifyCounts::default();
    for row in &outcome.rows {
        match row.verdict {
            ChecksumVerdict::Match => counts.matched += 1,
            ChecksumVerdict::Mismatch => counts.mismatched += 1,
            ChecksumVerdict::Missing => counts.missing += 1,
            ChecksumVerdict::Unreadable(_) => counts.unreadable += 1,
            // 同名で決められない行も「場所を解決できません」の件数に入れる（行の文言は別）。
            ChecksumVerdict::Unresolvable | ChecksumVerdict::Ambiguous => counts.unresolvable += 1,
        }
    }
    counts.unreadable_lines = outcome.sources.iter().map(|s| s.unreadable_lines).sum();
    counts
}

/// 要約 1 行。0 件のときは付加文言を出さない。
pub fn summary_text(outcome: &ChecksumVerifyOutcome) -> String {
    let counts = verify_counts(outcome);
    let mut text = crate::fl!(
        "checksum-verify-summary",
        matched = counts.matched,
        mismatch = counts.mismatched,
        missing = counts.missing,
        unreadable = counts.unreadable
    );
    if counts.unresolvable > 0 {
        text.push_str(&crate::fl!(
            "checksum-verify-summary-unresolvable",
            count = counts.unresolvable
        ));
    }
    if counts.unreadable_lines > 0 {
        text.push_str(&crate::fl!(
            "checksum-verify-summary-unreadable-lines",
            count = counts.unreadable_lines
        ));
    }
    text
}

/// クリップボード用。列見出し、行（タブ区切り・CRLF）、空行、要約の順。
pub fn copy_text(outcome: &ChecksumVerifyOutcome) -> String {
    let mut text = column_headers(outcome).join("\t");
    text.push_str("\r\n");
    for row in verify_rows(outcome) {
        text.push_str(&row.join("\t"));
        text.push_str("\r\n");
    }
    text.push_str("\r\n");
    text.push_str(&summary_text(outcome));
    text
}

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_COPY: i32 = 102;

// レイアウト（96 DPI 基準）。幅は file_verify_dialog と同じ理由で広げない（150% の実機で
// 親ウィンドウ中央に寄せた結果が画面外へ出る）。
const DIALOG_CLIENT_WIDTH: i32 = 680;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 300;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 6;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 12;
const BUTTON_W: i32 = 120;
const BUTTON_H: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;

/// 列の初期幅（96 DPI 基準）。ファイル列以外は行を入れたあと内容ちょうどへ詰め直し、
/// 残りをファイル列へ回す（[`DialogState::fit_columns`]）。合計が [`CONTENT_W`] になるよう、
/// 由来の列があるときはファイル列の分から取る。
fn initial_width(column: Column, has_source: bool) -> i32 {
    match column {
        Column::Status => 160,
        Column::Source => 140,
        Column::File if has_source => 260,
        Column::File => 400,
        Column::Algorithm => 88,
    }
}

/// `LVSCW_AUTOSIZE`（`windows` クレートが定数を公開していない）。
const LVSCW_AUTOSIZE: isize = -1;

/// 詰め直した列に足す余白（96 DPI 基準）。比例フォントで行ごとに実幅が違うのを吸収する
/// （file_verify_dialog の実機で、ちょうどの幅では 1 行だけ省略記号になった）。
const COLUMN_SLACK: i32 = 12;

/// ファイル列をこれ以上は縮めない幅（96 DPI 基準）。
const FILE_COLUMN_MIN_W: i32 = 160;

struct DialogState {
    outcome: ChecksumVerifyOutcome,
    columns: Vec<Column>,
    rows: Vec<Vec<String>>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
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
                let has_source = self.columns.contains(&Column::Source);
                for (index, column) in self.columns.iter().enumerate() {
                    let mut wide: Vec<u16> = column_header(*column)
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH,
                        cx: s(initial_width(*column, has_source), dpi),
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

        // 要約は省略させない（件数が切れると肝心の「不一致 n」が読めない）。2 行目へ折り返す
        // 余地は無いが、文言は短く、幅 648 で ja / en とも収まる。
        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        // 「結果をコピー(C)」は標準幅（`BUTTON_WIDTH` = 96）に収まらないので [`BUTTON_W`] で並べる。
        // `calc_right_aligned_buttons` は標準幅を前提に位置を返すため使えない——渡すと幅の差の分だけ
        // 右へはみ出し、［閉じる］が窓の右端に接した（150% の実機で確認）。
        let button_w = s(BUTTON_W, dpi);
        let close_x = s(DIALOG_CLIENT_WIDTH, dpi) - s(MARGIN_RIGHT, dpi) - button_w;
        let btn_xs = [close_x - s(BUTTON_GAP, dpi) - button_w, close_x];
        let btn_y = s(BUTTON_Y, dpi);
        for (index, (ctrl_id, text)) in [
            (ID_COPY, crate::fl!("checksum-verify-copy")),
            (id::ID_CANCEL, crate::fl!("common-close")),
        ]
        .iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(btn_xs[index], btn_y, s(BUTTON_W, dpi), s(BUTTON_H, dpi))
                .id(*ctrl_id);
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_LISTVIEW, ID_SUMMARY, ID_COPY, id::ID_CANCEL],
            self.h_font,
        );
        Ok(())
    }

    fn fill_list(&self, window: HWND) {
        let Ok(lv) = (unsafe { GetDlgItem(Some(window), ID_LISTVIEW) }) else {
            return;
        };
        for (row, cols) in self.rows.iter().enumerate() {
            for (col_index, text) in cols.iter().enumerate() {
                let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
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
                unsafe {
                    SendMessageW(
                        lv,
                        msg,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
        }
        self.fit_columns(lv);
    }

    /// ファイル列以外を内容ちょうど（＋余白）へ詰め直し、残りをファイル列へ回す。
    ///
    /// 列幅を文言の長さから決め打てない（比例フォント＋DPI、#643 の知見）。**行を入れたあとで
    /// なければ効かない**（`LVSCW_AUTOSIZE` が見るのは入っているセル）。ファイル列が下限を
    /// 割るときは横スクロールバーに任せる——結論の列を削って省略記号にするよりよい。
    fn fit_columns(&self, lv: HWND) {
        if self.rows.is_empty() {
            return;
        }
        let dpi = self.dpi;
        unsafe {
            // `LVSCW_AUTOSIZE` は見出しを見ない。中身が短い列（`a.md5` だけの「チェックサム」、
            // MD5 だけの「Algorithm」）で見出しが省略記号になるので、見出しの文字幅も下限にする。
            // `LVSCW_AUTOSIZE_USEHEADER` は使えない——最後の列（方式）では窓の残り幅まで伸ばし、
            // ファイル列へ回す分を奪う（150% の実機で方式列が 350px になった）。
            let fit = |index: usize| -> isize {
                SendMessageW(
                    lv,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(index)),
                    Some(LPARAM(LVSCW_AUTOSIZE)),
                );
                let content =
                    SendMessageW(lv, LVM_GETCOLUMNWIDTH, Some(WPARAM(index)), Some(LPARAM(0))).0;
                let header: Vec<u16> = column_header(self.columns[index])
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let header_w = SendMessageW(
                    lv,
                    LVM_GETSTRINGWIDTHW,
                    Some(WPARAM(0)),
                    Some(LPARAM(header.as_ptr() as isize)),
                )
                .0;
                let width = content.max(header_w) + s(COLUMN_SLACK, dpi) as isize;
                SendMessageW(
                    lv,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(index)),
                    Some(LPARAM(width)),
                );
                width
            };
            let mut fitted_total: isize = 0;
            let mut file_index = None;
            for (index, column) in self.columns.iter().enumerate() {
                if *column == Column::File {
                    file_index = Some(index);
                } else {
                    fitted_total += fit(index);
                }
            }
            let mut client = RECT::default();
            if let Some(file_index) = file_index
                && GetClientRect(lv, &mut client).is_ok()
            {
                let available = (client.right - client.left) as isize;
                let file_w = (available - fitted_total).max(s(FILE_COLUMN_MIN_W, dpi) as isize);
                SendMessageW(
                    lv,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(file_index)),
                    Some(LPARAM(file_w)),
                );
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
        if let Ok(summary) = unsafe { GetDlgItem(Some(window), ID_SUMMARY) } {
            let wide: Vec<u16> = summary_text(&self.outcome)
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let _ = SetWindowTextW(summary, windows::core::PCWSTR(wide.as_ptr()));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            // モーダル中は toast を出せないので、失敗はログへ残す（file_verify_dialog と同じ）。
            ID_COPY => {
                if !set_clipboard_text(window, &copy_text(&self.outcome)) {
                    log::warn!("チェックサムの検証結果をクリップボードへコピーできませんでした");
                }
            }
            id::ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct ChecksumVerifyDialog {
    parent: HWND,
}

impl ChecksumVerifyDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 検証結果を表示する。閉じるだけなので戻り値は持たない。
    pub fn show(&self, outcome: ChecksumVerifyOutcome, h_font: HFONT) -> anyhow::Result<()> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let columns = columns(&outcome);
        let rows = verify_rows(&outcome);
        let state = Rc::new(RefCell::new(DialogState {
            outcome,
            columns,
            rows,
            h_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerChecksumVerifyDialog"),
            title: &crate::fl!("checksum-verify-title"),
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
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::checksum_file::{ChecksumSourceReport, ChecksumVerifyRow};
    use crate::application::file_hash::HashAlgorithm;

    fn row(path: &str, verdict: ChecksumVerdict) -> ChecksumVerifyRow {
        ChecksumVerifyRow {
            source_name: "a.sha256".to_string(),
            line_no: 1,
            raw_path: path.to_string(),
            algorithm: HashAlgorithm::Sha256,
            verdict,
        }
    }

    fn source(
        name: &str,
        unreadable_lines: usize,
        problem: Option<ChecksumSourceProblem>,
    ) -> ChecksumSourceReport {
        ChecksumSourceReport {
            source_name: name.to_string(),
            entries: 1,
            unreadable_lines,
            problem,
        }
    }

    fn outcome(
        rows: Vec<ChecksumVerifyRow>,
        sources: Vec<ChecksumSourceReport>,
    ) -> ChecksumVerifyOutcome {
        ChecksumVerifyOutcome { rows, sources }
    }

    #[test]
    fn verify_rows_sorts_problems_first_stably() {
        let o = outcome(
            vec![
                row("ok", ChecksumVerdict::Match),
                row("a", ChecksumVerdict::Mismatch),
                row("gone", ChecksumVerdict::Missing),
                row("b", ChecksumVerdict::Mismatch),
            ],
            vec![],
        );
        let files: Vec<String> = verify_rows(&o).into_iter().map(|r| r[1].clone()).collect();
        assert_eq!(files, ["a", "b", "gone", "ok"]);
    }

    #[test]
    fn verify_rows_orders_every_status_by_severity() {
        let o = outcome(
            vec![
                row("m", ChecksumVerdict::Match),
                row("x", ChecksumVerdict::Unresolvable),
                row("u", ChecksumVerdict::Unreadable(String::new())),
                row("s", ChecksumVerdict::Missing),
                row("d", ChecksumVerdict::Mismatch),
            ],
            vec![],
        );
        let files: Vec<String> = verify_rows(&o).into_iter().map(|r| r[1].clone()).collect();
        assert_eq!(files, ["d", "s", "u", "x", "m"]);
    }

    #[test]
    fn source_problems_come_first() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![row("bad", ChecksumVerdict::Mismatch)],
            vec![
                source("ok.sha256", 0, None),
                source("big.sha256", 0, Some(ChecksumSourceProblem::TooLarge)),
                source("e.sha1", 0, Some(ChecksumSourceProblem::NoEntries)),
                source(
                    "r.md5",
                    0,
                    Some(ChecksumSourceProblem::ReadFailed("denied".into())),
                ),
            ],
        );
        let rows = verify_rows(&o);
        let dash = crate::fl!("file-verify-no-algorithm");
        assert_eq!(rows.len(), 4);
        // 4 つを検証したので由来の列がある。問題の行は名前を由来の列に入れ、ファイル列は空。
        assert_eq!(
            rows[0],
            [
                crate::fl!("checksum-verify-source-too-large"),
                "big.sha256".to_string(),
                String::new(),
                dash.clone()
            ]
        );
        assert_eq!(
            rows[1],
            [
                crate::fl!("checksum-verify-source-no-entries"),
                "e.sha1".to_string(),
                String::new(),
                dash.clone()
            ]
        );
        assert_eq!(
            rows[2],
            [
                crate::fl!("checksum-verify-source-read-failed", message = "denied"),
                "r.md5".to_string(),
                String::new(),
                dash
            ]
        );
        assert_eq!(rows[3][1], "a.sha256");
        assert_eq!(rows[3][2], "bad");
        assert_eq!(rows[3][3], HashAlgorithm::Sha256.label());
    }

    /// 1 つだけなら列は 3 つのまま、問題の行も名前をファイル列に出す。
    #[test]
    fn one_source_keeps_three_columns() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![row("f", ChecksumVerdict::Mismatch)],
            vec![source("a.sha256", 0, None)],
        );
        assert_eq!(
            column_headers(&o),
            [
                crate::fl!("checksum-verify-col-status"),
                crate::fl!("checksum-verify-col-file"),
                crate::fl!("checksum-verify-col-algorithm"),
            ]
        );
        assert!(verify_rows(&o).iter().all(|r| r.len() == 3));

        let o = outcome(
            vec![],
            vec![source(
                "big.sha256",
                0,
                Some(ChecksumSourceProblem::TooLarge),
            )],
        );
        assert_eq!(
            verify_rows(&o),
            [[
                crate::fl!("checksum-verify-source-too-large"),
                "big.sha256".to_string(),
                crate::fl!("file-verify-no-algorithm"),
            ]]
        );
    }

    /// 2 つ以上なら由来の列が足され、同じ名前の行をどのファイルから来たかで見分けられる。
    #[test]
    fn two_sources_add_the_source_column() {
        crate::tests::i18n::init_i18n();
        let from = |name: &str, verdict| ChecksumVerifyRow {
            source_name: name.to_string(),
            ..row("x.txt", verdict)
        };
        let o = outcome(
            vec![
                from("a.sha256", ChecksumVerdict::Match),
                from("b.sha256", ChecksumVerdict::Mismatch),
            ],
            vec![source("a.sha256", 0, None), source("b.sha256", 0, None)],
        );
        assert_eq!(
            column_headers(&o),
            [
                crate::fl!("checksum-verify-col-status"),
                crate::fl!("checksum-verify-col-source"),
                crate::fl!("checksum-verify-col-file"),
                crate::fl!("checksum-verify-col-algorithm"),
            ]
        );
        let rows = verify_rows(&o);
        // 不一致が先頭へ並ぶ。どちらも同じ x.txt だが、由来の列で区別できる。
        assert_eq!(
            rows[0],
            [
                crate::fl!("checksum-verify-status-mismatch"),
                "b.sha256".to_string(),
                "x.txt".to_string(),
                HashAlgorithm::Sha256.label().to_string(),
            ]
        );
        assert_eq!(
            rows[1][..3],
            [
                crate::fl!("checksum-verify-status-match"),
                "a.sha256".to_string(),
                "x.txt".to_string(),
            ]
        );
    }

    /// コピー文の見出しと各行は一覧と同じ列数・並び。
    #[test]
    fn copy_text_header_matches_the_columns() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![row("f", ChecksumVerdict::Mismatch)],
            vec![source("a.sha256", 0, None), source("b.sha256", 0, None)],
        );
        let text = copy_text(&o);
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(lines[0], column_headers(&o).join("\t"));
        assert_eq!(lines[0].split('\t').count(), 4);
        assert_eq!(lines[1], verify_rows(&o)[0].join("\t"));
        assert_eq!(lines[1].split('\t').count(), 4);
    }

    #[test]
    fn unreadable_message_is_shown_when_present() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![
                row("p", ChecksumVerdict::Unreadable(String::new())),
                row("q", ChecksumVerdict::Unreadable("locked".into())),
            ],
            vec![],
        );
        let rows = verify_rows(&o);
        assert_eq!(
            rows[0][0],
            crate::fl!("checksum-verify-status-unreadable-plain")
        );
        assert_eq!(
            rows[1][0],
            crate::fl!("checksum-verify-status-unreadable", message = "locked")
        );
    }

    #[test]
    fn summary_counts_each_status() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![
                row("1", ChecksumVerdict::Match),
                row("2", ChecksumVerdict::Match),
                row("3", ChecksumVerdict::Mismatch),
                row("4", ChecksumVerdict::Missing),
                row("5", ChecksumVerdict::Unreadable(String::new())),
            ],
            vec![source("a", 0, None)],
        );
        assert_eq!(
            verify_counts(&o),
            VerifyCounts {
                matched: 2,
                mismatched: 1,
                missing: 1,
                unreadable: 1,
                unresolvable: 0,
                unreadable_lines: 0
            }
        );
        // 0 件のときは付加文言が出ない（要約は基本文だけ）。
        assert_eq!(
            summary_text(&o),
            crate::fl!(
                "checksum-verify-summary",
                matched = 2,
                mismatch = 1,
                missing = 1,
                unreadable = 1
            )
        );

        let o = outcome(
            vec![row("x", ChecksumVerdict::Unresolvable)],
            vec![source("a", 2, None), source("b", 3, None)],
        );
        let counts = verify_counts(&o);
        assert_eq!((counts.unresolvable, counts.unreadable_lines), (1, 5));
        let text = summary_text(&o);
        assert!(text.ends_with(&crate::fl!(
            "checksum-verify-summary-unreadable-lines",
            count = 5
        )));
        assert!(text.contains(&crate::fl!(
            "checksum-verify-summary-unresolvable",
            count = 1
        )));
    }

    #[test]
    fn copy_text_has_header_rows_and_summary() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![
                row("f", ChecksumVerdict::Mismatch),
                row("g", ChecksumVerdict::Match),
            ],
            vec![],
        );
        let text = copy_text(&o);
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(
            lines[0],
            format!(
                "{}\t{}\t{}",
                crate::fl!("checksum-verify-col-status"),
                crate::fl!("checksum-verify-col-file"),
                crate::fl!("checksum-verify-col-algorithm")
            )
        );
        assert_eq!(lines[1], verify_rows(&o)[0].join("\t"));
        assert_eq!(lines[2], verify_rows(&o)[1].join("\t"));
        assert_eq!(lines[3], "");
        assert_eq!(lines[4], summary_text(&o));
        assert_eq!(lines.len(), 5);
    }
}
