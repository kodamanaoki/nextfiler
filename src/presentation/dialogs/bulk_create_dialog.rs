//! ファイル一括作成（#2678）のダイアログ。
//!
//! 種類（空ファイルか ShellNew テンプレート）・連番の書式（前置き・開始値・桁数・後置き）・
//! 拡張子・作成数を尋ね、入力のたびにプレビュー（名前と状態）を作り直す。作成そのものは
//! 行わない（`CreateFilesFromTemplateJob` が裏で行う）。
//!
//! **プレビューが 1 行でも「作成」以外なら OK を押せない**（[`is_executable`]）。作れる分だけ
//! 作る形にすると、利用者が見たプレビューと結果が食い違い、番号の抜けた連番が黙って残る。
//! 既にある名前は呼び出し側が渡す集合（[`BulkCreateRequest::existing`]）で判定し、ここでは
//! I/O をしない（`application::bulk_create` のモジュール doc）。
//!
//! 選んだ設定は保存せず、毎回既定から始まる（チェックサム作成 #1391 と同じ判断）。
//!
//! [`is_executable`]: crate::application::bulk_create::is_executable

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_INSERTCOLUMNW, LVM_INSERTITEMW,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_NOSORTHEADER, LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    EN_CHANGE, ES_AUTOHSCROLL, ES_NUMBER, GetDlgItem, GetWindowTextLengthW, GetWindowTextW,
    SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETREDRAW, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::application::batch_rename::MAX_ZERO_PAD_WIDTH;
use crate::application::bulk_create::{
    BulkCreateSpec, BulkCreateSpecError, BulkNamePlanEntry, BulkNameStatus, ExistingNames,
    MAX_BULK_CREATE_COUNT, is_executable, normalize_extension, plan,
};
use crate::domain::shell_new::{ShellNewContent, ShellNewTemplate};
use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;
use std::cell::RefCell;
use std::rc::Rc;

/// 種類の選択肢 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BulkCreateKind {
    /// コンボに出す名前。
    pub label: String,
    /// 前置きの既定に使う基底名（`新しいテキスト ドキュメント` 等）。
    pub stem: String,
    /// 作る中身。`None` は空ファイル（拡張子は利用者が入力する）。
    pub template: Option<ShellNewTemplate>,
}

/// ダイアログへ渡す材料（押した時点で確定したもの）。
#[derive(Clone, Debug)]
pub struct BulkCreateRequest {
    /// 種類の選択肢。先頭は空ファイル。
    pub kinds: Vec<BulkCreateKind>,
    /// 作成先に既にある名前（ペインが持つフィルター前の全項目）。
    pub existing: ExistingNames,
}

/// OK で確定した内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BulkCreateChoice {
    /// 作る中身（空ファイルは利用者の拡張子を持つ `NullFile` のテンプレート）。
    pub template: ShellNewTemplate,
    /// 作る名前（番号順）。
    pub names: Vec<String>,
}

/// 画面の入力（文字列のまま）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkCreateInputs {
    pub prefix: String,
    pub suffix: String,
    pub extension: String,
    pub start: String,
    pub width: String,
    pub count: String,
}

/// 入力を書式として受け付けられない理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BulkInputError {
    /// 開始値が数でない（空を含む）。
    Start,
    /// 桁数が数でないか上限を超える。
    Width,
    /// 作成数が数でないか 1〜上限の外。
    Count,
    /// 開始値から作成数ぶん進めると番号が溢れる。
    StartTooLarge,
}

/// 入力から書式を組む純関数部分。
pub fn parse_spec(inputs: &BulkCreateInputs) -> Result<BulkCreateSpec, BulkInputError> {
    let start = inputs
        .start
        .trim()
        .parse::<u64>()
        .map_err(|_| BulkInputError::Start)?;
    let width = match inputs.width.trim() {
        "" => 0,
        w => w.parse::<usize>().map_err(|_| BulkInputError::Width)?,
    };
    if width > MAX_ZERO_PAD_WIDTH {
        return Err(BulkInputError::Width);
    }
    let count = inputs
        .count
        .trim()
        .parse::<usize>()
        .map_err(|_| BulkInputError::Count)?;
    if count == 0 || count > MAX_BULK_CREATE_COUNT {
        return Err(BulkInputError::Count);
    }
    // 最後の番号が溢れる開始値（`BulkCreateSpec::names` の `NumberOverflow`）。理由を名指しする
    // ため、プレビューを作る前にここで断る。
    if start.checked_add(count as u64 - 1).is_none() {
        return Err(BulkInputError::StartTooLarge);
    }
    Ok(BulkCreateSpec {
        prefix: inputs.prefix.clone(),
        suffix: inputs.suffix.clone(),
        extension: normalize_extension(&inputs.extension),
        start,
        width,
        count,
    })
}

/// 選んだ種類で作る中身。空ファイルは入力の拡張子を持つ `NullFile` のテンプレートを合成する。
pub fn template_for(kind: &BulkCreateKind, extension: &str) -> ShellNewTemplate {
    match &kind.template {
        Some(t) => t.clone(),
        None => ShellNewTemplate {
            extension: normalize_extension(extension),
            display_name: kind.label.clone(),
            item_name: None,
            content: ShellNewContent::NullFile,
        },
    }
}

/// 前置きの既定（基底名と番号の間に空白を 1 つ置く。Explorer の `新しいフォルダー (2)` に近い見た目）。
pub fn default_prefix(stem: &str) -> String {
    format!("{stem} ")
}

/// プレビューの下に出す 1 行。
pub fn summary_text(result: &Result<Vec<BulkNamePlanEntry>, BulkInputError>) -> String {
    match result {
        Err(BulkInputError::Start) => crate::fl!("bulk-create-error-start"),
        Err(BulkInputError::StartTooLarge) => crate::fl!("bulk-create-error-start-too-large"),
        Err(BulkInputError::Width) => {
            crate::fl!("bulk-create-error-width", max = MAX_ZERO_PAD_WIDTH)
        }
        Err(BulkInputError::Count) => {
            crate::fl!("bulk-create-error-count", max = MAX_BULK_CREATE_COUNT)
        }
        Ok(rows) => {
            let exists = rows
                .iter()
                .filter(|r| r.status == BulkNameStatus::Exists)
                .count();
            let invalid = rows
                .iter()
                .filter(|r| r.status == BulkNameStatus::Invalid)
                .count();
            if exists == 0 && invalid == 0 {
                crate::fl!("bulk-create-summary-ok", count = rows.len())
            } else {
                crate::fl!(
                    "bulk-create-summary-blocked",
                    exists = exists,
                    invalid = invalid
                )
            }
        }
    }
}

fn status_text(status: BulkNameStatus) -> String {
    match status {
        BulkNameStatus::Create => crate::fl!("bulk-create-status-create"),
        BulkNameStatus::Exists => crate::fl!("bulk-create-status-exists"),
        BulkNameStatus::Invalid => crate::fl!("bulk-create-status-invalid"),
    }
}

const ID_KIND_LABEL: i32 = 101;
const ID_KIND_COMBO: i32 = 102;
const ID_PREFIX_LABEL: i32 = 103;
const ID_PREFIX_EDIT: i32 = 104;
const ID_SUFFIX_LABEL: i32 = 105;
const ID_SUFFIX_EDIT: i32 = 106;
const ID_START_LABEL: i32 = 107;
const ID_START_EDIT: i32 = 108;
const ID_WIDTH_LABEL: i32 = 109;
const ID_WIDTH_EDIT: i32 = 110;
const ID_COUNT_LABEL: i32 = 111;
const ID_COUNT_EDIT: i32 = 112;
const ID_EXT_LABEL: i32 = 113;
const ID_EXT_EDIT: i32 = 114;
const ID_PREVIEW: i32 = 115;
const ID_SUMMARY: i32 = 116;

/// BS_DEFPUSHBUTTON: Enter で発火する既定ボタン。
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);
const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;
const CBN_SELCHANGE: u32 = 1;

// レイアウト（96 DPI 基準）。
const DIALOG_WIDTH: i32 = 520;
const MARGIN_X: i32 = 16;
const CONTENT_W: i32 = DIALOG_WIDTH - MARGIN_X * 2;
const ROW_H: i32 = 22;
const EDIT_H: i32 = 24;
const ROW_STEP: i32 = 32;
/// 見出しの幅。左の列（種類・前置き・開始値・拡張子）。
const LABEL_W: i32 = 80;
/// 右の列の見出しの幅（後置き・桁数）。
const LABEL2_W: i32 = 64;
/// 2 列に並べる行の、1 列の幅（見出しを含む）。
const HALF_W: i32 = CONTENT_W / 2;
/// 3 列に並べる行（開始値・桁数・作成数）の 1 列の幅（見出しを含む）。
const THIRD_W: i32 = CONTENT_W / 3;
const KIND_Y: i32 = 14;
/// コンボの高さはドロップダウンぶんを含める（`CBS_DROPDOWNLIST` の慣例）。
const KIND_COMBO_H: i32 = 240;
const NAME_Y: i32 = KIND_Y + ROW_STEP;
const NUMBER_Y: i32 = NAME_Y + ROW_STEP;
const EXT_Y: i32 = NUMBER_Y + ROW_STEP;
const PREVIEW_Y: i32 = EXT_Y + ROW_STEP + 4;
const PREVIEW_H: i32 = 220;
const SUMMARY_Y: i32 = PREVIEW_Y + PREVIEW_H + 6;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 4;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;
/// プレビューの列幅（名前・状態）。合計は内容幅からスクロールバーぶんを引いた値。
const PREVIEW_COL_WIDTHS: [i32; 2] = [330, 130];

fn all_control_ids() -> [i32; 18] {
    [
        ID_KIND_LABEL,
        ID_KIND_COMBO,
        ID_PREFIX_LABEL,
        ID_PREFIX_EDIT,
        ID_SUFFIX_LABEL,
        ID_SUFFIX_EDIT,
        ID_START_LABEL,
        ID_START_EDIT,
        ID_WIDTH_LABEL,
        ID_WIDTH_EDIT,
        ID_COUNT_LABEL,
        ID_COUNT_EDIT,
        ID_EXT_LABEL,
        ID_EXT_EDIT,
        ID_PREVIEW,
        ID_SUMMARY,
        ID_OK,
        ID_CANCEL,
    ]
}

fn set_enabled(window: HWND, ctrl_id: i32, enabled: bool) {
    unsafe {
        if let Ok(c) = GetDlgItem(Some(window), ctrl_id) {
            let _ = EnableWindow(c, enabled);
        }
    }
}

fn get_text(window: HWND, ctrl_id: i32) -> String {
    let Ok(ctrl) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
        return String::new();
    };
    unsafe {
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

fn set_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

struct DialogState {
    request: BulkCreateRequest,
    /// 直前に選ばれていた種類（前置きの差し替え元）。
    kind: usize,
    /// `on_create` で初期値を入れ終えたか。初期値の `SetWindowTextW` が起こす `EN_CHANGE` で
    /// 作りかけのプレビューを描かないための旗。
    ready: bool,
    result: Option<BulkCreateChoice>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn selected_kind(window: HWND) -> usize {
        unsafe {
            GetDlgItem(Some(window), ID_KIND_COMBO)
                .map(|c| SendMessageW(c, CB_GETCURSEL, None, None).0)
                .ok()
                .filter(|&i| i >= 0)
                .map(|i| i as usize)
                .unwrap_or(0)
        }
    }

    fn inputs(window: HWND) -> BulkCreateInputs {
        BulkCreateInputs {
            prefix: get_text(window, ID_PREFIX_EDIT),
            suffix: get_text(window, ID_SUFFIX_EDIT),
            extension: get_text(window, ID_EXT_EDIT),
            start: get_text(window, ID_START_EDIT),
            width: get_text(window, ID_WIDTH_EDIT),
            count: get_text(window, ID_COUNT_EDIT),
        }
    }

    fn current_plan(
        &self,
        window: HWND,
    ) -> Result<(BulkCreateSpec, Vec<BulkNamePlanEntry>), BulkInputError> {
        let spec = parse_spec(&Self::inputs(window))?;
        // 件数・番号の溢れは `parse_spec` が確かめ済みなので `plan` は失敗しないが、規則が
        // 片方だけ変わっても理由を取り違えないよう対応づけておく。
        let rows = plan(&spec, &self.request.existing).map_err(|e| match e {
            BulkCreateSpecError::CountOutOfRange => BulkInputError::Count,
            BulkCreateSpecError::NumberOverflow => BulkInputError::StartTooLarge,
        })?;
        Ok((spec, rows))
    }

    /// プレビュー・要約・OK の可否を今の入力で作り直す。
    fn refresh(&self, window: HWND) {
        if !self.ready {
            return;
        }
        let result = self.current_plan(window).map(|(_, rows)| rows);
        let rows: &[BulkNamePlanEntry] = result.as_deref().unwrap_or(&[]);
        // SAFETY: `window` の子として作った ListView を入れ替える。
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_PREVIEW) {
                // 打鍵のたびに最大 1000 行を作り直すので、入れ替えの間は描画を止める（ちらつきと
                // 1 行ごとの再描画による入力の遅れを避ける）。
                SendMessageW(lv, WM_SETREDRAW, Some(WPARAM(0)), None);
                SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
                for (row_index, row) in rows.iter().enumerate() {
                    for (col_index, text) in [row.name.clone(), status_text(row.status)]
                        .iter()
                        .enumerate()
                    {
                        let mut wide: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        let mut item = LVITEMW {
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
                            Some(LPARAM(&mut item as *mut _ as isize)),
                        );
                    }
                }
                SendMessageW(lv, WM_SETREDRAW, Some(WPARAM(1)), None);
                let _ = InvalidateRect(Some(lv), None, true);
            }
        }
        set_text(window, ID_SUMMARY, &summary_text(&result));
        set_enabled(window, ID_OK, is_executable(rows));
    }

    /// 種類を切り替えたときの欄の更新。拡張子はテンプレートなら固定（淡色）、空ファイルなら
    /// 入力できる。前置きは**前の種類の既定のままなら**新しい種類の既定へ差し替える（利用者が
    /// 自分で打った前置きは壊さない。チェックサム作成の `swap_extension` と同じ判断）。
    fn apply_kind(&mut self, window: HWND, kind: usize) {
        let Some(new_kind) = self.request.kinds.get(kind) else {
            return;
        };
        let old_default = self
            .request
            .kinds
            .get(self.kind)
            .map(|k| default_prefix(&k.stem));
        let prefix = get_text(window, ID_PREFIX_EDIT);
        if old_default.as_deref() == Some(prefix.as_str()) || !self.ready {
            set_text(window, ID_PREFIX_EDIT, &default_prefix(&new_kind.stem));
        }
        match &new_kind.template {
            Some(t) => {
                set_text(window, ID_EXT_EDIT, &t.extension);
                set_enabled(window, ID_EXT_EDIT, false);
            }
            None => {
                // 空ファイルへ切り替えたら拡張子は空から（直前のテンプレートの拡張子を残すと、
                // 中身の無い `.docx` のような壊れたファイルを作りやすい）。
                if self.ready {
                    set_text(window, ID_EXT_EDIT, "");
                }
                set_enabled(window, ID_EXT_EDIT, true);
            }
        }
        self.kind = kind;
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
        let label = |id: i32, text: &str, x: i32, y: i32, w: i32| {
            ControlBuilder::new(window, dpi)
                .text(text)
                .rect(x, y + 4, w, ROW_H)
                .id(id)
                .build()
        };
        // `ES_AUTOHSCROLL`: これが無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（#985）。
        let edit = |id: i32, x: i32, y: i32, w: i32, number: bool| {
            let mut style = WS_CHILD.0 | WS_VISIBLE.0 | ES_AUTOHSCROLL as u32;
            if number {
                style |= ES_NUMBER as u32;
            }
            ControlBuilder::new(window, dpi)
                .class(w!("EDIT"))
                .style(WINDOW_STYLE(style))
                .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                .rect(x, y, w, EDIT_H)
                .id(id)
                .build()
        };

        label(
            ID_KIND_LABEL,
            &crate::fl!("bulk-create-kind-label"),
            MARGIN_X,
            KIND_Y,
            LABEL_W,
        )?;
        let combo = ControlBuilder::new(window, dpi)
            .class(w!("COMBOBOX"))
            .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST))
            .rect(
                MARGIN_X + LABEL_W,
                KIND_Y,
                CONTENT_W - LABEL_W,
                KIND_COMBO_H,
            )
            .id(ID_KIND_COMBO)
            .build()?;
        for kind in &self.request.kinds {
            let wide: Vec<u16> = kind
                .label
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: 直前に作ったコンボへ、呼び出しの間だけ生きる null 終端の文字列を渡す。
            unsafe {
                SendMessageW(
                    combo,
                    CB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
        }

        // 前置き | 後置き
        label(
            ID_PREFIX_LABEL,
            &crate::fl!("bulk-create-prefix-label"),
            MARGIN_X,
            NAME_Y,
            LABEL_W,
        )?;
        edit(
            ID_PREFIX_EDIT,
            MARGIN_X + LABEL_W,
            NAME_Y,
            HALF_W - LABEL_W - 8,
            false,
        )?;
        label(
            ID_SUFFIX_LABEL,
            &crate::fl!("bulk-create-suffix-label"),
            MARGIN_X + HALF_W,
            NAME_Y,
            LABEL2_W,
        )?;
        edit(
            ID_SUFFIX_EDIT,
            MARGIN_X + HALF_W + LABEL2_W,
            NAME_Y,
            HALF_W - LABEL2_W,
            false,
        )?;

        // 開始値 | 桁数 | 作成数
        let number_edit_w = THIRD_W - LABEL2_W - 8;
        for (column, (label_id, edit_id, text)) in [
            (
                ID_START_LABEL,
                ID_START_EDIT,
                crate::fl!("bulk-create-start-label"),
            ),
            (
                ID_WIDTH_LABEL,
                ID_WIDTH_EDIT,
                crate::fl!("bulk-create-width-label"),
            ),
            (
                ID_COUNT_LABEL,
                ID_COUNT_EDIT,
                crate::fl!("bulk-create-count-label"),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let x = MARGIN_X + THIRD_W * column as i32;
            label(label_id, &text, x, NUMBER_Y, LABEL2_W)?;
            edit(edit_id, x + LABEL2_W, NUMBER_Y, number_edit_w, true)?;
        }

        label(
            ID_EXT_LABEL,
            &crate::fl!("bulk-create-ext-label"),
            MARGIN_X,
            EXT_Y,
            LABEL_W,
        )?;
        edit(ID_EXT_EDIT, MARGIN_X + LABEL_W, EXT_Y, 120, false)?;

        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | LVS_REPORT
                    | LVS_SHOWSELALWAYS
                    | LVS_NOSORTHEADER,
            ))
            .rect(MARGIN_X, PREVIEW_Y, CONTENT_W, PREVIEW_H)
            .id(ID_PREVIEW)
            .build()?;
        // SAFETY: 直前に作った ListView へ初期化のメッセージを送る。
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_PREVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("bulk-create-col-name"),
                    crate::fl!("bulk-create-col-status"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH,
                        cx: s(PREVIEW_COL_WIDTHS[index], dpi),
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
            .rect(MARGIN_X, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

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
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(window, &all_control_ids(), self.h_font);
        Ok(())
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        // 先頭（空ファイル）から始める。どの PC にもある選択肢なので、テンプレートの並びが
        // レジストリで変わっても既定の見た目が揺れない。
        let initial = 0;
        // SAFETY: 作成済みのコンボの選択を置く。
        unsafe {
            if let Ok(c) = GetDlgItem(Some(window), ID_KIND_COMBO) {
                SendMessageW(c, CB_SETCURSEL, Some(WPARAM(initial)), None);
            }
        }
        self.apply_kind(window, initial);
        set_text(window, ID_SUFFIX_EDIT, "");
        set_text(window, ID_START_EDIT, "1");
        set_text(window, ID_WIDTH_EDIT, "2");
        set_text(window, ID_COUNT_EDIT, "10");
        self.ready = true;
        self.refresh(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        match id {
            ID_OK => {
                let Ok((spec, rows)) = self.current_plan(window) else {
                    return LRESULT(0);
                };
                // OK は淡色で止めているが、Enter（既定ボタン）は淡色を通らないことがあるので
                // ここでも確かめる。
                if !is_executable(&rows) {
                    return LRESULT(0);
                }
                let Some(kind) = self.request.kinds.get(Self::selected_kind(window)) else {
                    return LRESULT(0);
                };
                self.result = Some(BulkCreateChoice {
                    template: template_for(kind, &spec.extension),
                    names: rows.into_iter().map(|r| r.name).collect(),
                });
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            ID_KIND_COMBO if code == CBN_SELCHANGE => {
                let kind = Self::selected_kind(window);
                self.apply_kind(window, kind);
                self.refresh(window);
            }
            ID_PREFIX_EDIT | ID_SUFFIX_EDIT | ID_START_EDIT | ID_WIDTH_EDIT | ID_COUNT_EDIT
            | ID_EXT_EDIT
                if code == EN_CHANGE =>
            {
                self.refresh(window)
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct BulkCreateDialog {
    parent: HWND,
}

impl BulkCreateDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 一括作成の内容を尋ねる。`None` は中断（キャンセル・閉じる）。
    pub fn show(&self, request: &BulkCreateRequest, h_font: HFONT) -> Option<BulkCreateChoice> {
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
            kind: 0,
            ready: false,
            result: None,
            h_font: effective_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = crate::fl!("bulk-create-title");
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerBulkCreateDialog"),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(start: &str, width: &str, count: &str) -> BulkCreateInputs {
        BulkCreateInputs {
            prefix: "memo_".into(),
            suffix: String::new(),
            extension: "txt".into(),
            start: start.into(),
            width: width.into(),
            count: count.into(),
        }
    }

    #[test]
    fn parse_spec_reads_numbers_and_normalizes_the_extension() {
        let spec = parse_spec(&inputs(" 7 ", "3", "5")).unwrap();
        assert_eq!(
            (spec.start, spec.width, spec.count, spec.extension.as_str()),
            (7, 3, 5, ".txt")
        );
        // 桁数は空なら 0（ゼロ埋めしない）。
        assert_eq!(parse_spec(&inputs("1", "", "1")).unwrap().width, 0);
    }

    #[test]
    fn parse_spec_rejects_each_field_by_name() {
        assert_eq!(
            parse_spec(&inputs("", "2", "1")),
            Err(BulkInputError::Start)
        );
        assert_eq!(
            parse_spec(&inputs("1", &(MAX_ZERO_PAD_WIDTH + 1).to_string(), "1")),
            Err(BulkInputError::Width)
        );
        assert_eq!(
            parse_spec(&inputs("1", "2", "0")),
            Err(BulkInputError::Count)
        );
        // 最後の番号が溢れる開始値は、数としては読めても理由を名指しして断る。
        assert_eq!(
            parse_spec(&inputs(&(u64::MAX - 1).to_string(), "2", "3")),
            Err(BulkInputError::StartTooLarge)
        );
        assert!(parse_spec(&inputs(&(u64::MAX - 1).to_string(), "2", "2")).is_ok());
        assert_eq!(
            parse_spec(&inputs("1", "2", &(MAX_BULK_CREATE_COUNT + 1).to_string())),
            Err(BulkInputError::Count)
        );
    }

    /// 空ファイルは入力の拡張子を持つ `NullFile` を合成し、テンプレートはそのまま使う
    /// （入力の拡張子は見ない——淡色の欄の値で中身と拡張子を食い違わせない）。
    #[test]
    fn template_for_synthesizes_only_the_empty_file() {
        let empty = BulkCreateKind {
            label: "Empty".into(),
            stem: "New File".into(),
            template: None,
        };
        let t = template_for(&empty, "md");
        assert_eq!(t.extension, ".md");
        assert_eq!(t.content, ShellNewContent::NullFile);

        let zip = ShellNewTemplate {
            extension: ".zip".into(),
            display_name: "Zip".into(),
            item_name: None,
            content: ShellNewContent::Data(vec![0x50, 0x4b]),
        };
        let kind = BulkCreateKind {
            label: "Zip".into(),
            stem: "New Zip".into(),
            template: Some(zip.clone()),
        };
        assert_eq!(template_for(&kind, ".txt"), zip);
    }

    /// プレビューの列は内容幅の内側に収まる（はみ出すと横スクロールが出て状態の列が隠れる）。
    #[test]
    fn preview_columns_fit_inside_the_list() {
        assert!(PREVIEW_COL_WIDTHS.iter().sum::<i32>() < CONTENT_W - 20);
    }
}
