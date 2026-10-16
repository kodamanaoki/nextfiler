//! チェックサムファイルの作成（#1391）のオプションダイアログ。
//!
//! 形式（SHA-256 / SHA-1 / MD5 / SFV）・作り方（1 つにまとめる / ファイルごと）・まとめるときの
//! ファイル名を尋ねる。計算と書き出しはここでは行わない（`CreateChecksumJob` が裏で行う）。
//! 選んだ設定は保存せず、毎回既定（SHA-256・まとめる）から始まる——一覧のエクスポート（#1366）と
//! 同じ判断で、配布物ごとに形式を選び直す操作だから。
//!
//! 名前欄の既定は [`default_output_name`]（1 件ならその名前、複数ならフォルダー名）。形式を
//! 切り替えると、名前が旧形式の拡張子で終わっているときだけ差し替える（[`swap_extension`]。
//! 利用者が自分で付けた名前は壊さない）。

use windows::Win32::Foundation::{HWND, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTORADIOBUTTON, EN_CHANGE, ES_AUTOHSCROLL, GetDlgItem,
    GetWindowTextLengthW, GetWindowTextW, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU,
    WS_VISIBLE,
};
use windows::core::w;

use crate::application::checksum_file::{
    ChecksumCreateMode, ChecksumFormat, default_output_name, swap_extension,
};
use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;
use std::cell::RefCell;
use std::rc::Rc;

/// ダイアログへ渡す、対象の素性（押した時点で確定したもの）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChecksumCreateRequest {
    /// 対象のファイル数。
    pub file_count: usize,
    /// 対象が 1 件のときのその名前（既定のファイル名に使う）。
    pub single_name: Option<String>,
    /// 出力先フォルダーの表示名（複数件のときの既定のファイル名に使う）。
    pub folder_name: Option<String>,
}

impl ChecksumCreateRequest {
    /// `format` のときの既定のファイル名。
    pub fn default_name(&self, format: ChecksumFormat) -> String {
        let single: Vec<&str> = self.single_name.as_deref().into_iter().collect();
        default_output_name(format, &single, self.folder_name.as_deref())
    }
}

/// OK で確定した設定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChecksumCreateChoice {
    pub format: ChecksumFormat,
    pub mode: ChecksumCreateMode,
}

const ID_TARGET: i32 = 101;
const ID_FORMAT_LABEL: i32 = 102;
/// 形式のラジオは [`ChecksumFormat::ALL`] の順にこの id から振る。
const ID_FORMAT_FIRST: i32 = 110;
const ID_MODE_LABEL: i32 = 120;
const ID_MODE_COMBINED: i32 = 121;
const ID_MODE_PER_FILE: i32 = 122;
const ID_NAME_LABEL: i32 = 123;
const ID_NAME_EDIT: i32 = 124;

/// BS_DEFPUSHBUTTON: Enter で発火する既定ボタン。
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);
const BST_CHECKED: usize = 1;

// レイアウト（96 DPI 基準）。
const DIALOG_WIDTH: i32 = 460;
const MARGIN_X: i32 = 16;
const CONTENT_W: i32 = DIALOG_WIDTH - MARGIN_X * 2;
const ROW_H: i32 = 22;
const ROW_STEP: i32 = 28;
const LABEL_W: i32 = 96;
const TARGET_Y: i32 = 14;
const FORMAT_Y: i32 = TARGET_Y + ROW_STEP + 4;
/// 形式のラジオの幅（[`ChecksumFormat::ALL`] の順）。**均等割りにしない**——84 の均等割りでは
/// 150% の実機で `SFV (CRC32)` が右端で切れた（文字 107px ＋丸と隙間で約 139px 要るのに 126px）。
/// 合計は [`CONTENT_W`] から見出しの [`LABEL_W`] を引いた 332 ちょうど。
const FORMAT_RADIO_WIDTHS: [i32; 4] = [84, 72, 64, 112];
const MODE_Y: i32 = FORMAT_Y + ROW_STEP + 4;
const MODE_ROW2_Y: i32 = MODE_Y + ROW_STEP - 4;
const NAME_Y: i32 = MODE_ROW2_Y + ROW_STEP + 8;
const NAME_EDIT_H: i32 = 24;
const BUTTON_AREA_TOP: i32 = NAME_Y + NAME_EDIT_H + 8;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

fn format_id(index: usize) -> i32 {
    ID_FORMAT_FIRST + index as i32
}

/// ラジオに出す形式名。固有名詞なので翻訳しない（`HashAlgorithm::label` と同じ判断）。
fn format_label(format: ChecksumFormat) -> &'static str {
    match format {
        ChecksumFormat::Sha256 => "SHA-256",
        ChecksumFormat::Sha1 => "SHA-1",
        ChecksumFormat::Md5 => "MD5",
        ChecksumFormat::Sfv => "SFV (CRC32)",
    }
}

fn all_control_ids() -> Vec<i32> {
    let mut ids = vec![
        ID_TARGET,
        ID_FORMAT_LABEL,
        ID_MODE_LABEL,
        ID_MODE_COMBINED,
        ID_MODE_PER_FILE,
        ID_NAME_LABEL,
        ID_NAME_EDIT,
        ID_OK,
        ID_CANCEL,
    ];
    ids.extend((0..ChecksumFormat::ALL.len()).map(format_id));
    ids
}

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

/// 画面の入力から確定値を組む純関数部分。まとめるのに名前が空（空白だけ）なら `None`。
///
/// 名前の前後の空白は落とす。名前として正しいか（区切り・`:`・`..` を含まないか）はここでは
/// 見ない——閉じた後の入口（`ChecksumController::open_create` の `unplaceable_output`）が理由付きの
/// トーストで断る（ダイアログを閉じずに理由を出す場所がこの画面には無い）。ジョブの
/// `is_plain_child_name` は最後の砦で、こちらは「無効なファイル名です」としか言えない（#2664）。
pub fn build_choice(
    format: ChecksumFormat,
    per_file: bool,
    name: &str,
) -> Option<ChecksumCreateChoice> {
    let mode = if per_file {
        ChecksumCreateMode::PerFile
    } else {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        ChecksumCreateMode::Combined {
            name: name.to_string(),
        }
    };
    Some(ChecksumCreateChoice { format, mode })
}

struct DialogState {
    request: ChecksumCreateRequest,
    /// 直前に選ばれていた形式（拡張子の差し替え元）。
    format: ChecksumFormat,
    result: Option<ChecksumCreateChoice>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn selected_format(window: HWND) -> ChecksumFormat {
        ChecksumFormat::ALL
            .iter()
            .enumerate()
            .find(|(index, _)| is_checked(window, format_id(*index)))
            .map(|(_, f)| *f)
            .unwrap_or(ChecksumFormat::Sha256)
    }

    /// 「ファイルごと」のときは名前欄を淡色にし、まとめるのに名前が空なら OK を押せなくする。
    fn update_enabled(window: HWND) {
        let per_file = is_checked(window, ID_MODE_PER_FILE);
        set_enabled(window, ID_NAME_LABEL, !per_file);
        set_enabled(window, ID_NAME_EDIT, !per_file);
        let ok = per_file || !get_text(window, ID_NAME_EDIT).trim().is_empty();
        set_enabled(window, ID_OK, ok);
    }

    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        let label = |id: i32, text: &str, x: i32, y: i32, w: i32| {
            ControlBuilder::new(window, dpi)
                .text(text)
                .rect(x, y, w, ROW_H)
                .id(id)
                .build()
        };
        label(
            ID_TARGET,
            &crate::fl!("checksum-create-targets", count = self.request.file_count),
            MARGIN_X,
            TARGET_Y,
            CONTENT_W,
        )?;
        label(
            ID_FORMAT_LABEL,
            &crate::fl!("checksum-create-format-label"),
            MARGIN_X,
            FORMAT_Y + 3,
            LABEL_W,
        )?;
        let radio = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32);
        let mut radio_x = MARGIN_X + LABEL_W;
        for (index, format) in ChecksumFormat::ALL.iter().enumerate() {
            let width = FORMAT_RADIO_WIDTHS[index];
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(format_label(*format))
                .style(radio)
                .rect(radio_x, FORMAT_Y, width, ROW_H)
                .id(format_id(index));
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Radio).build()?
            };
            radio_x += width;
        }

        label(
            ID_MODE_LABEL,
            &crate::fl!("checksum-create-mode-label"),
            MARGIN_X,
            MODE_Y + 3,
            LABEL_W,
        )?;
        let mode_w = CONTENT_W - LABEL_W;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("checksum-create-mode-combined"))
            .style(radio)
            .rect(MARGIN_X + LABEL_W, MODE_Y, mode_w, ROW_H)
            .id(ID_MODE_COMBINED)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("checksum-create-mode-per-file"))
            .style(radio)
            .rect(MARGIN_X + LABEL_W, MODE_ROW2_Y, mode_w, ROW_H)
            .id(ID_MODE_PER_FILE)
            .group_member(GroupMember::Radio)
            .build()?;

        label(
            ID_NAME_LABEL,
            &crate::fl!("checksum-create-name-label"),
            MARGIN_X,
            NAME_Y + 4,
            LABEL_W,
        )?;
        // `ES_AUTOHSCROLL`: これが無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（#985）。
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .rect(MARGIN_X + LABEL_W, NAME_Y, CONTENT_W - LABEL_W, NAME_EDIT_H)
            .id(ID_NAME_EDIT)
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
        // `BM_SETCHECK` はラジオを排他にしないので、全部を明示的に置く。
        for (index, format) in ChecksumFormat::ALL.iter().enumerate() {
            set_checked(window, format_id(index), *format == self.format);
        }
        set_checked(window, ID_MODE_COMBINED, true);
        set_checked(window, ID_MODE_PER_FILE, false);
        set_text(
            window,
            ID_NAME_EDIT,
            &self.request.default_name(self.format),
        );
        Self::update_enabled(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        match id {
            ID_OK => {
                let format = Self::selected_format(window);
                let per_file = is_checked(window, ID_MODE_PER_FILE);
                let Some(choice) = build_choice(format, per_file, &get_text(window, ID_NAME_EDIT))
                else {
                    return LRESULT(0);
                };
                self.result = Some(choice);
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            ID_MODE_COMBINED | ID_MODE_PER_FILE => Self::update_enabled(window),
            ID_NAME_EDIT if code == EN_CHANGE => Self::update_enabled(window),
            _ if (ID_FORMAT_FIRST..format_id(ChecksumFormat::ALL.len())).contains(&id) => {
                let format = Self::selected_format(window);
                if format != self.format {
                    let name = get_text(window, ID_NAME_EDIT);
                    set_text(
                        window,
                        ID_NAME_EDIT,
                        &swap_extension(&name, self.format, format),
                    );
                    self.format = format;
                }
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct ChecksumCreateDialog {
    parent: HWND,
}

impl ChecksumCreateDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 作成の設定を尋ねる。`None` は中断（キャンセル・閉じる）。
    pub fn show(
        &self,
        request: &ChecksumCreateRequest,
        h_font: HFONT,
    ) -> Option<ChecksumCreateChoice> {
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
            format: ChecksumFormat::Sha256,
            result: None,
            h_font: effective_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = crate::fl!("checksum-create-title");
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerChecksumCreateDialog"),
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

    fn request(single: Option<&str>, folder: Option<&str>) -> ChecksumCreateRequest {
        ChecksumCreateRequest {
            file_count: if single.is_some() { 1 } else { 3 },
            single_name: single.map(str::to_string),
            folder_name: folder.map(str::to_string),
        }
    }

    /// 1 件ならその名前、複数ならフォルダー名、フォルダー名が無ければ `checksums`。
    #[test]
    fn default_name_follows_the_selection() {
        assert_eq!(
            request(Some("setup.exe"), Some("dist")).default_name(ChecksumFormat::Sha256),
            "setup.exe.sha256"
        );
        assert_eq!(
            request(None, Some("dist")).default_name(ChecksumFormat::Sfv),
            "dist.sfv"
        );
        assert_eq!(
            request(None, None).default_name(ChecksumFormat::Md5),
            "checksums.md5"
        );
    }

    /// まとめるのに名前が空なら確定しない。ファイルごとなら名前欄は見ない。
    /// 形式のラジオは見出しの右から内容幅ちょうどに収まる（はみ出すと右端の SFV が切れる）。
    #[test]
    fn format_radios_fill_the_content_width_exactly() {
        assert_eq!(FORMAT_RADIO_WIDTHS.len(), ChecksumFormat::ALL.len());
        assert_eq!(FORMAT_RADIO_WIDTHS.iter().sum::<i32>(), CONTENT_W - LABEL_W);
    }

    #[test]
    fn build_choice_needs_a_name_only_when_combined() {
        assert_eq!(build_choice(ChecksumFormat::Sha256, false, "  "), None);
        assert_eq!(
            build_choice(ChecksumFormat::Sha256, false, " out.sha256 "),
            Some(ChecksumCreateChoice {
                format: ChecksumFormat::Sha256,
                mode: ChecksumCreateMode::Combined {
                    name: "out.sha256".to_string()
                },
            })
        );
        assert_eq!(
            build_choice(ChecksumFormat::Md5, true, ""),
            Some(ChecksumCreateChoice {
                format: ChecksumFormat::Md5,
                mode: ChecksumCreateMode::PerFile,
            })
        );
    }
}
