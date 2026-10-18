//! 一覧の CSV/TSV エクスポート（#1366）のオプションダイアログと保存先の選択。
//!
//! `export-list` の配送先（`ListExportController::open`）が、この順に開く:
//!
//! 1. [`ExportListDialog`] — 形式（CSV / TSV）・BOM・列・サブフォルダーを選ぶ。
//! 2. [`choose_export_path`] — 書き出し先を `IFileSaveDialog` で選ぶ（上書き確認は OS が出す）。
//!
//! どちらも `DialogService` 越しに呼ばれる（テストではモックが答える）。書き出し自体は
//! ここでは行わない——ジョブ（`ExportListJob`）が裏で走査して書く。

use windows::Win32::Foundation::{HWND, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, GetDlgItem, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::list_export::{ExportColumn, ExportFormat, ExportOptions};
use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

/// ダイアログへ渡す、対象の素性（押した時点で確定したもの）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportDialogRequest {
    /// 書き出す（トップレベルの）行数。
    pub item_count: usize,
    /// チェックした行か（`false` は表示中の全行）。
    pub from_checked: bool,
    /// 対象にフォルダーが含まれるか。含まれなければ「サブフォルダーも含める」は意味が無いので
    /// 無効にする。
    pub has_dirs: bool,
    /// 「サブフォルダーも含める」を選べるか。選べないなら理由。
    pub recursion: Recursion,
}

/// 「サブフォルダーも含める」を選べるか（フォルダーがある前提で）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recursion {
    Available,
    /// 降りる先の FS を 1 行でも解決できなかった（横断集約一覧・セクション見出しの一覧）。
    /// 解決できた分だけ降りると、一部のフォルダーだけが黙って中身抜きになる。
    Unresolvable,
    /// 検索結果の一覧。行はもともと配下を再帰走査して当たったものの集まりで、フォルダーの
    /// 配下にも当たった行が並んでいる——降りると同じ項目が 2 回出る（PR レビュー指摘）。
    SearchResults,
}

const ID_TARGET: i32 = 101;
const ID_FORMAT_LABEL: i32 = 102;
const ID_CSV: i32 = 103;
const ID_TSV: i32 = 104;
const ID_BOM: i32 = 105;
const ID_COLUMNS_LABEL: i32 = 106;
const ID_RECURSIVE: i32 = 107;
const ID_RECURSIVE_NOTE: i32 = 108;
/// 列のチェックボックスは [`ExportColumn::ALL`] の順にこの id から振る。
const ID_COLUMN_FIRST: i32 = 120;

/// BS_DEFPUSHBUTTON: Enter で発火する既定ボタン。
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);
const BST_CHECKED: usize = 1;

// レイアウト定数（96 DPI 基準）。
const DIALOG_WIDTH: i32 = 440;
const MARGIN_X: i32 = 16;
const CONTENT_W: i32 = DIALOG_WIDTH - MARGIN_X * 2;
const ROW_H: i32 = 22;
const ROW_STEP: i32 = 26;
const TARGET_Y: i32 = 14;
const FORMAT_Y: i32 = TARGET_Y + ROW_STEP + 6;
const FORMAT_LABEL_W: i32 = 80;
const RADIO_W: i32 = 90;
const BOM_Y: i32 = FORMAT_Y + ROW_STEP;
const COLUMNS_LABEL_Y: i32 = BOM_Y + ROW_STEP + 8;
const COLUMNS_Y: i32 = COLUMNS_LABEL_Y + ROW_STEP;
/// 列のチェックボックスは 2 列に並べる。
const COLUMN_W: i32 = CONTENT_W / 2;
const COLUMN_ROWS: i32 = (ExportColumn::ALL.len() as i32 + 1) / 2;
const RECURSIVE_Y: i32 = COLUMNS_Y + COLUMN_ROWS * ROW_STEP + 8;
const RECURSIVE_NOTE_Y: i32 = RECURSIVE_Y + ROW_STEP;
/// 注記は ja で 2 行に折り返しうるので 2 行ぶん確保する（STATIC は既定で折り返す。#967）。
const RECURSIVE_NOTE_H: i32 = ROW_H * 2;
const BUTTON_AREA_TOP: i32 = RECURSIVE_NOTE_Y + RECURSIVE_NOTE_H + 4;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

/// 列 `index`（[`ExportColumn::ALL`] の位置）のチェックボックスの id。
fn column_id(index: usize) -> i32 {
    ID_COLUMN_FIRST + index as i32
}

fn column_label(column: ExportColumn) -> String {
    column.header_label()
}

/// 96 DPI 基準の配置（id と x, y, w, h）。ボタンは右寄せなので別扱い。
fn placements() -> Vec<(i32, (i32, i32, i32, i32))> {
    let mut places = vec![
        (ID_TARGET, (MARGIN_X, TARGET_Y, CONTENT_W, ROW_H)),
        (
            ID_FORMAT_LABEL,
            (MARGIN_X, FORMAT_Y + 3, FORMAT_LABEL_W, ROW_H),
        ),
        (
            ID_CSV,
            (MARGIN_X + FORMAT_LABEL_W, FORMAT_Y, RADIO_W, ROW_H),
        ),
        (
            ID_TSV,
            (
                MARGIN_X + FORMAT_LABEL_W + RADIO_W,
                FORMAT_Y,
                RADIO_W,
                ROW_H,
            ),
        ),
        (ID_BOM, (MARGIN_X, BOM_Y, CONTENT_W, ROW_H)),
        (
            ID_COLUMNS_LABEL,
            (MARGIN_X, COLUMNS_LABEL_Y, CONTENT_W, ROW_H),
        ),
    ];
    for index in 0..ExportColumn::ALL.len() {
        let row = (index / 2) as i32;
        let col = (index % 2) as i32;
        places.push((
            column_id(index),
            (
                MARGIN_X + col * COLUMN_W,
                COLUMNS_Y + row * ROW_STEP,
                COLUMN_W,
                ROW_H,
            ),
        ));
    }
    places.push((ID_RECURSIVE, (MARGIN_X, RECURSIVE_Y, CONTENT_W, ROW_H)));
    places.push((
        ID_RECURSIVE_NOTE,
        (
            MARGIN_X + 18,
            RECURSIVE_NOTE_Y,
            CONTENT_W - 18,
            RECURSIVE_NOTE_H,
        ),
    ));
    places
}

fn all_control_ids() -> Vec<i32> {
    let mut ids: Vec<i32> = placements().into_iter().map(|(id, _)| id).collect();
    ids.extend([ID_OK, ID_CANCEL]);
    ids
}

/// チェックボックス / ラジオの実状態を読む（オートチェックは通知の時点で反転済み）。
fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    unsafe {
        GetDlgItem(Some(window), ctrl_id)
            .map(|c| SendMessageW(c, BM_GETCHECK, None, None).0 as usize == BST_CHECKED)
            .unwrap_or(false)
    }
}

fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
    unsafe {
        if let Ok(c) = GetDlgItem(Some(window), ctrl_id) {
            SendMessageW(
                c,
                BM_SETCHECK,
                Some(WPARAM(if checked { BST_CHECKED } else { 0 })),
                None,
            );
        }
    }
}

fn set_enabled(window: HWND, ctrl_id: i32, enabled: bool) {
    unsafe {
        if let Ok(c) = GetDlgItem(Some(window), ctrl_id) {
            let _ = EnableWindow(c, enabled);
        }
    }
}

/// 「サブフォルダーも含める」を無効にする理由。有効なら `None`。
///
/// フォルダーが無いときは理由を出さない（選べないのは自明で、注記が雑音になる）。
fn recursion_note(request: &ExportDialogRequest) -> Option<String> {
    if !request.has_dirs {
        return None;
    }
    match request.recursion {
        Recursion::Available => None,
        Recursion::Unresolvable => Some(crate::fl!("export-list-recursive-unavailable")),
        Recursion::SearchResults => Some(crate::fl!("export-list-recursive-search")),
    }
}

/// 「サブフォルダーも含める」を選べるか。
fn can_recurse(request: &ExportDialogRequest) -> bool {
    request.has_dirs && request.recursion == Recursion::Available
}

struct DialogState {
    request: ExportDialogRequest,
    initial: ExportOptions,
    /// OK で確定した設定。キャンセル・閉じるでは `None` のまま。
    result: Option<ExportOptions>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    /// 画面の状態から設定を読み出す。列は [`ExportColumn::ALL`] の順。
    fn read_options(window: HWND) -> ExportOptions {
        let columns = ExportColumn::ALL
            .iter()
            .enumerate()
            .filter(|(index, _)| is_checked(window, column_id(*index)))
            .map(|(_, column)| *column)
            .collect();
        ExportOptions {
            format: if is_checked(window, ID_TSV) {
                ExportFormat::Tsv
            } else {
                ExportFormat::Csv
            },
            bom: is_checked(window, ID_BOM),
            columns,
            recursive: is_checked(window, ID_RECURSIVE),
        }
    }

    /// 列が 1 つも選ばれていなければ OK を押せなくする（見出しだけの空のファイルになる）。
    fn update_ok(window: HWND) {
        let any = (0..ExportColumn::ALL.len()).any(|index| is_checked(window, column_id(index)));
        set_enabled(window, ID_OK, any);
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        let dpi = self.dpi;
        let places = placements();
        let rect_of = |id: i32| {
            places
                .iter()
                .find(|(pid, _)| *pid == id)
                .map(|(_, r)| *r)
                .unwrap_or_default()
        };
        let checkbox = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32);

        let target_text = if self.request.from_checked {
            crate::fl!(
                "export-list-target-checked",
                count = self.request.item_count
            )
        } else {
            crate::fl!("export-list-target-all", count = self.request.item_count)
        };
        let statics = [
            (ID_TARGET, target_text),
            (ID_FORMAT_LABEL, crate::fl!("export-list-format-label")),
            (ID_COLUMNS_LABEL, crate::fl!("export-list-columns-label")),
            (
                ID_RECURSIVE_NOTE,
                recursion_note(&self.request).unwrap_or_default(),
            ),
        ];
        for (id, text) in statics {
            let (x, y, w, h) = rect_of(id);
            let _ = ControlBuilder::new(window, dpi)
                .text(&text)
                .rect(x, y, w, h)
                .id(id)
                .build();
        }

        let radio = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32);
        for (index, (id, text)) in [(ID_CSV, "CSV"), (ID_TSV, "TSV")].into_iter().enumerate() {
            let (x, y, w, h) = rect_of(id);
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(radio)
                .rect(x, y, w, h)
                .id(id);
            let _ = if index == 0 {
                builder.build()
            } else {
                builder.group_member(GroupMember::Radio).build()
            };
        }

        let (x, y, w, h) = rect_of(ID_BOM);
        let _ = ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("export-list-bom"))
            .style(checkbox)
            .rect(x, y, w, h)
            .id(ID_BOM)
            .build();

        for (index, column) in ExportColumn::ALL.iter().enumerate() {
            let (x, y, w, h) = rect_of(column_id(index));
            let _ = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&column_label(*column))
                .style(checkbox)
                .rect(x, y, w, h)
                .id(column_id(index))
                .build();
        }

        let (x, y, w, h) = rect_of(ID_RECURSIVE);
        let _ = ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("export-list-recursive"))
            .style(checkbox)
            .rect(x, y, w, h)
            .id(ID_RECURSIVE)
            .build();

        let buttons = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        for (index, (id, text, style)) in [
            (
                ID_OK,
                crate::fl!("common-ok"),
                WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON,
            ),
            (
                ID_CANCEL,
                crate::fl!("common-cancel"),
                WS_CHILD | WS_VISIBLE,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&text)
                .style(style)
                .rect_raw(
                    buttons[index],
                    s(BUTTON_Y, dpi),
                    s(BUTTON_WIDTH, dpi),
                    s(BUTTON_HEIGHT, dpi),
                )
                .id(id);
            let _ = if index == 0 {
                builder.build()
            } else {
                builder.group_member(GroupMember::Button).build()
            };
        }

        DialogHelper::apply_font_to_controls(window, &all_control_ids(), self.h_font);

        // 初期状態。`BM_SETCHECK` はラジオを排他にしないので、2 つとも明示的に置く。
        let initial = self.initial.clone();
        set_checked(window, ID_CSV, initial.format == ExportFormat::Csv);
        set_checked(window, ID_TSV, initial.format == ExportFormat::Tsv);
        set_checked(window, ID_BOM, initial.bom);
        for (index, column) in ExportColumn::ALL.iter().enumerate() {
            set_checked(window, column_id(index), initial.columns.contains(column));
        }
        let can_recurse = can_recurse(&self.request);
        set_checked(window, ID_RECURSIVE, can_recurse && initial.recursive);
        set_enabled(window, ID_RECURSIVE, can_recurse);
        DialogState::update_ok(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        // id を見てから閉じる（#2240 で id を見ずに閉じる既存ダイアログが露見した反省）。
        match id {
            ID_OK => {
                let mut options = Self::read_options(window);
                // 無効にしたチェックが残っていても降りない（初期値で立てない作りだが念のため）。
                options.recursive &= can_recurse(&self.request);
                if options.columns.is_empty() {
                    return LRESULT(0);
                }
                self.result = Some(options);
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ if (ID_COLUMN_FIRST..column_id(ExportColumn::ALL.len())).contains(&id) => {
                Self::update_ok(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        // DPI 変更で作ったフォントの後始末（`show` が消すのは最初のフォントだけ）。
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &all_control_ids(), new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
            self.h_font = new_font;
        }

        let scale = |v: i32| s(v, new_dpi);
        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            for (id, (x, y, w, h)) in placements() {
                if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        scale(x),
                        scale(y),
                        scale(w),
                        scale(h),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let buttons = DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, new_dpi);
            for (index, id) in [ID_OK, ID_CANCEL].into_iter().enumerate() {
                if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        buttons[index],
                        scale(BUTTON_Y),
                        scale(BUTTON_WIDTH),
                        scale(BUTTON_HEIGHT),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }
}

pub struct ExportListDialog {
    parent: HWND,
}

impl ExportListDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 書き出しの設定を尋ねる。`None` は中断（キャンセル・閉じる）。
    ///
    /// `initial` を初期状態にする（呼び出し側は既定値を渡す——設定は保存しない）。
    pub fn show(
        &self,
        request: &ExportDialogRequest,
        initial: &ExportOptions,
        h_font: HFONT,
    ) -> Option<ExportOptions> {
        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };

        let initial_font = if h_font.0.is_null() {
            DialogHelper::create_dialog_font(dpi)
        } else {
            None
        };
        let effective_font: HFONT = initial_font.unwrap_or(h_font);

        let state = Rc::new(RefCell::new(DialogState {
            request: request.clone(),
            initial: initial.clone(),
            result: None,
            h_font: effective_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = crate::fl!("export-list-title");
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerExportListDialog"),
            title: &title,
            width: s(DIALOG_WIDTH, dpi),
            height: s(DIALOG_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        });

        let handle = match handle {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                if let Some(f) = initial_font {
                    unsafe {
                        let _ = DeleteObject(f.into());
                    }
                }
                return None;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        if let Some(f) = initial_font {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }

        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result.clone()
    }
}

/// 形式ごとの拡張子（先頭のドットなし）。
pub fn extension_for(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::Csv => "csv",
        ExportFormat::Tsv => "tsv",
    }
}

/// 保存ダイアログの既定のファイル名。日付入りの ASCII 固定（世代を並べたときに順序が見え、
/// 翻訳して分岐させる価値が無い——設定の書き出し `nextfiler-settings-YYYYMMDD.zip` と同じ判断）。
pub fn default_file_name(format: ExportFormat, now: chrono::DateTime<chrono::Local>) -> String {
    format!(
        "filelist-{}.{}",
        now.format("%Y%m%d-%H%M%S"),
        extension_for(format)
    )
}

/// 書き出し先を `IFileSaveDialog` で選ばせる。キャンセルは `None`。
///
/// 既存ファイルを選んだときの上書き確認は OS が出す（`FileSaveDialog` の既定
/// `FOS_OVERWRITEPROMPT`）。ファイルシステム上のパスしか返さない（`SIGDN_FILESYSPATH`）——
/// 書き出しはローカルの `std::fs` で行うため。
pub fn choose_export_path(parent: HWND, format: ExportFormat) -> Option<PathBuf> {
    let (label, spec) = match format {
        ExportFormat::Csv => (crate::fl!("export-list-filter-csv"), "*.csv"),
        ExportFormat::Tsv => (crate::fl!("export-list-filter-tsv"), "*.tsv"),
    };
    choose_save_path(
        parent,
        &SaveFileSpec {
            title: &crate::fl!("export-list-save-title"),
            filter_label: &label,
            filter_spec: spec,
            extension: extension_for(format),
            default_name: &default_file_name(format, chrono::Local::now()),
        },
    )
}

/// [`choose_save_path`] に渡す保存ダイアログの中身。
pub struct SaveFileSpec<'a> {
    pub title: &'a str,
    /// ファイルの種類の表示名（「CSV ファイル」など）。
    pub filter_label: &'a str,
    /// ファイルの種類のパターン（`*.csv`）。
    pub filter_spec: &'a str,
    /// 拡張子を省いて入力されたときに補う拡張子（ドット無し）。
    pub extension: &'a str,
    pub default_name: &'a str,
}

/// 保存先を `IFileSaveDialog` で選ばせる。キャンセルは `None`。
///
/// 一覧エクスポート（#1366）と操作ログのエクスポート（#1449）が共有する。上書き確認と
/// 実パスへの制限は [`choose_export_path`] の doc のとおり。
pub fn choose_save_path(parent: HWND, spec: &SaveFileSpec<'_>) -> Option<PathBuf> {
    use crate::infrastructure::com_scope::ComScope;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FileSaveDialog, IFileSaveDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    // `SetFileTypes` / `SetTitle` / `SetFileName` は文字列を借用するだけなので、`Show` を
    // 抜けるまで生存させる。
    let label = wide(spec.filter_label);
    let pattern = wide(spec.filter_spec);
    let extension = wide(spec.extension);
    let title = wide(spec.title);
    let default_name = wide(spec.default_name);

    unsafe {
        let filters = [COMDLG_FILTERSPEC {
            pszName: PCWSTR(label.as_ptr()),
            pszSpec: PCWSTR(pattern.as_ptr()),
        }];
        let _com = ComScope::new();
        (|| -> Option<PathBuf> {
            let dialog: IFileSaveDialog =
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            // 実パスの無い場所（ライブラリ・ネットワークの仮想フォルダー等）は選ばせない。
            // 選べてしまうと `SIGDN_FILESYSPATH` が失敗し、黙ってキャンセル扱いになる。
            if let Ok(options) = dialog.GetOptions() {
                let _ = dialog.SetOptions(options | FOS_FORCEFILESYSTEM);
            }
            let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
            let _ = dialog.SetFileTypes(&filters);
            // 拡張子を省いて入力されたときに補う。
            let _ = dialog.SetDefaultExtension(PCWSTR(extension.as_ptr()));
            let _ = dialog.SetFileName(PCWSTR(default_name.as_ptr()));
            dialog.Show(Some(parent)).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = pwstr.to_string().ok();
            CoTaskMemFree(Some(pwstr.0 as *const _));
            path.map(PathBuf::from)
        })()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(has_dirs: bool, recursion: Recursion) -> ExportDialogRequest {
        ExportDialogRequest {
            item_count: 3,
            from_checked: false,
            has_dirs,
            recursion,
        }
    }

    /// 注記は「フォルダーがあるのに降りられない」ときだけ出て、理由ごとに文言が違う。
    /// フォルダーが無いときに出すと、選べない理由を取り違える（降りる先が無いのであって
    /// 手段が無いのではない）。
    #[test]
    fn recursion_note_only_when_dirs_exist_but_cannot_descend() {
        let unresolvable = recursion_note(&request(true, Recursion::Unresolvable));
        let search = recursion_note(&request(true, Recursion::SearchResults));
        assert!(unresolvable.is_some());
        assert!(search.is_some());
        assert_ne!(unresolvable, search, "理由ごとに文言を分けるべき");
        assert!(recursion_note(&request(true, Recursion::Available)).is_none());
        assert!(recursion_note(&request(false, Recursion::Unresolvable)).is_none());
    }

    /// 再帰を選べるのはフォルダーがあり、かつ降りられるときだけ。
    #[test]
    fn recursion_is_selectable_only_when_available_with_folders() {
        assert!(can_recurse(&request(true, Recursion::Available)));
        assert!(!can_recurse(&request(false, Recursion::Available)));
        assert!(!can_recurse(&request(true, Recursion::Unresolvable)));
        assert!(!can_recurse(&request(true, Recursion::SearchResults)));
    }

    /// 列のチェックボックスは id が重ならず、他の部品の id とも衝突しない。
    #[test]
    fn control_ids_are_unique() {
        let ids = all_control_ids();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "id が重複している: {ids:?}");
    }

    /// 既定のファイル名は形式どおりの拡張子で終わる（保存ダイアログのフィルターと揃う）。
    #[test]
    fn default_file_name_uses_format_extension() {
        use chrono::TimeZone;
        let now = chrono::Local
            .with_ymd_and_hms(2026, 9, 25, 13, 4, 5)
            .single()
            .expect("曖昧でない時刻");
        assert_eq!(
            default_file_name(ExportFormat::Csv, now),
            "filelist-20260925-130405.csv"
        );
        assert_eq!(
            default_file_name(ExportFormat::Tsv, now),
            "filelist-20260925-130405.tsv"
        );
    }
}
