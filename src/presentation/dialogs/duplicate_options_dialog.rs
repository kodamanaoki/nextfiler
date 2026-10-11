//! 重複ファイル検索の走査前オプションダイアログ（#1466）。
//!
//! 走査を始める前に、探し方（すべての重複 / 選んだファイルの複製）と名前・属性での絞り込みを
//! 尋ねる。起点の表示は呼び出し側が用意した文字列をそのまま出すだけで、走査の組み立ては
//! 持たない。判定のうち純粋に決まる部分（絞り込み文字列の検証・基準モードが選べるか）は
//! 関数に切り出してあり、ウィンドウなしでテストできる。
//!
//! 検証エラーの出し方は [`sftp_connect_dialog`](super::sftp_connect_dialog) の前例どおり
//! （エラーのメッセージボックスを出してダイアログは閉じず、該当の入力欄へフォーカスを戻す）。

use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTORADIOBUTTON, ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW,
    GetWindowTextW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::application::duplicate_finder::DuplicateMode;
use crate::application::item_condition::ItemCondition;
use crate::domain::name_matcher::{NameMatcher, NamePatternError};
use crate::domain::virtual_path::SearchQuery;
use crate::presentation::constants::id as const_id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

/// ダイアログへ渡す要求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateOptionsRequest {
    /// 全重複モードの起点（表示用）。
    pub root_labels: Vec<String>,
    /// 基準候補の名前。空なら基準モードは選べない。
    pub reference_names: Vec<String>,
    /// 基準モードの探す場所（逆ペインの表示用パス）。`None` なら基準モードは選べない。
    pub reference_search_root: Option<String>,
    pub initial_mode: DuplicateMode,
    pub initial_filter: String,
}

/// OK で確定した選択。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateOptions {
    pub mode: DuplicateMode,
    /// 絞り込み文字列（trim 済み。空なら絞らない）。
    pub filter_text: String,
}

/// 絞り込み文字列が使えない理由。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterError {
    /// 重複検索では評価できないトークン（`content:` / `in:` 等）が含まれる。
    DroppedTokens(Vec<&'static str>),
    /// 名前パターンが読めない（不正な正規表現など）。中身は利用者に見せる文言。
    InvalidName(String),
    /// 値を読めない条件（`size:big` / `after:tomorrow` / `type:` 等）が含まれる。読めない値は
    /// 条件として残らず `dropped` にも載らないので、先に見ないと絞り込みが黙って外れて
    /// 走査が意図より広がる。
    UnreadableTokens(Vec<String>),
}

/// 絞り込み文字列を検証する。空・空白のみは「絞らない」として Ok。
///
/// 落とされるトークンや読めない正規表現を黙って受け入れると、走査が意図より広がる
/// （＝削除候補が増える）ので、確定の前にここで弾く。
pub fn validate_filter(text: &str) -> Result<(), FilterError> {
    if text.trim().is_empty() {
        return Ok(());
    }
    let unreadable = SearchQuery::unreadable_condition_tokens(text);
    if !unreadable.is_empty() {
        return Err(FilterError::UnreadableTokens(unreadable));
    }
    let parsed = ItemCondition::parse(text);
    if !parsed.dropped.is_empty() {
        return Err(FilterError::DroppedTokens(parsed.dropped));
    }
    NameMatcher::try_parse(&parsed.query.term).map_err(|e| {
        // 文言は検索・マークのトーストと同じ（読み方は `NameMatcher` 1 か所で、言い方も揃える）。
        FilterError::InvalidName(match e {
            NamePatternError::UnterminatedRegex => {
                crate::fl!("toast-name-pattern-unterminated-regex")
            }
            NamePatternError::EmptyRegex => crate::fl!("toast-name-pattern-empty-regex"),
            NamePatternError::InvalidRegex(reason) => {
                crate::fl!("toast-name-pattern-invalid-regex", reason = reason)
            }
        })
    })?;
    Ok(())
}

/// [`FilterError`] を利用者向けの文言にする。
pub fn filter_error_text(e: &FilterError) -> String {
    match e {
        FilterError::DroppedTokens(tokens) => crate::fl!(
            "duplicate-options-error-dropped-tokens",
            tokens = tokens
                .iter()
                .map(|k| format!("{k}:"))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        FilterError::InvalidName(reason) => reason.clone(),
        FilterError::UnreadableTokens(tokens) => crate::fl!(
            "duplicate-options-error-unreadable-tokens",
            tokens = tokens.join(" / ")
        ),
    }
}

/// 基準モードを選べるか（基準候補があり、探す場所が決まっているとき）。
pub fn reference_mode_available(req: &DuplicateOptionsRequest) -> bool {
    !req.reference_names.is_empty() && req.reference_search_root.is_some()
}

/// 初期モード。選べないモードが渡されたら全重複に倒す。
pub fn effective_initial_mode(req: &DuplicateOptionsRequest) -> DuplicateMode {
    if req.initial_mode == DuplicateMode::Reference && !reference_mode_available(req) {
        DuplicateMode::All
    } else {
        req.initial_mode
    }
}

/// モードに応じた上部 2 行の表示文字列（2 行目は全重複モードでは空）。
fn header_lines(req: &DuplicateOptionsRequest, mode: DuplicateMode) -> (String, String) {
    match mode {
        DuplicateMode::All => (
            crate::fl!(
                "duplicate-options-roots",
                places = req.root_labels.join("; ")
            ),
            String::new(),
        ),
        DuplicateMode::Reference => (
            crate::fl!(
                "duplicate-options-reference",
                names = req.reference_names.join(", "),
                count = req.reference_names.len()
            ),
            crate::fl!(
                "duplicate-options-search-in",
                path = req.reference_search_root.clone().unwrap_or_default()
            ),
        ),
    }
}

// レイアウト定数（96 DPI 基準）
const DIALOG_CLIENT_WIDTH: i32 = 460;
const MARGIN_LEFT: i32 = 20;
const MARGIN_RIGHT: i32 = 12; // ボタン右端マージン（dialog_helper と同値）
const CONTENT_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_LEFT - MARGIN_RIGHT;
const LINE_HEIGHT: i32 = 20;
const LINE1_Y: i32 = 16;
const LINE2_Y: i32 = LINE1_Y + LINE_HEIGHT + 2;
const RADIO_HEIGHT: i32 = 22;
const RADIO_ALL_Y: i32 = LINE2_Y + LINE_HEIGHT + 14;
const RADIO_REF_Y: i32 = RADIO_ALL_Y + RADIO_HEIGHT + 4;
const FILTER_LABEL_Y: i32 = RADIO_REF_Y + RADIO_HEIGHT + 14;
const EDIT_Y: i32 = FILTER_LABEL_Y + LINE_HEIGHT + 2;
const EDIT_HEIGHT: i32 = 24;
const HINT_Y: i32 = EDIT_Y + EDIT_HEIGHT + 4;
/// 書式の例は折り返すので 2 行ぶん取る。
const HINT_HEIGHT: i32 = LINE_HEIGHT * 2;
const BUTTON_AREA_TOP: i32 = HINT_Y + HINT_HEIGHT + 12;
const BUTTON_AREA_TOP_MARGIN: i32 = 12;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const BUTTON_WIDTH: i32 = 96;
const BUTTON_HEIGHT: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

const ID_LINE1: i32 = 100;
const ID_LINE2: i32 = 101;
const ID_MODE_ALL: i32 = 102;
const ID_MODE_REFERENCE: i32 = 103;
const ID_FILTER_LABEL: i32 = 104;
const ID_FILTER_EDIT: i32 = 105;
const ID_FILTER_HINT: i32 = 106;

/// (id, y, 高さ)。DPI 変更時の再配置で使う（生成時の座標と同じ定数から作る）。
const PLACEMENTS: [(i32, i32, i32); 7] = [
    (ID_LINE1, LINE1_Y, LINE_HEIGHT),
    (ID_LINE2, LINE2_Y, LINE_HEIGHT),
    (ID_MODE_ALL, RADIO_ALL_Y, RADIO_HEIGHT),
    (ID_MODE_REFERENCE, RADIO_REF_Y, RADIO_HEIGHT),
    (ID_FILTER_LABEL, FILTER_LABEL_Y, LINE_HEIGHT),
    (ID_FILTER_EDIT, EDIT_Y, EDIT_HEIGHT),
    (ID_FILTER_HINT, HINT_Y, HINT_HEIGHT),
];
const FONT_IDS: [i32; 7] = [
    ID_LINE1,
    ID_LINE2,
    ID_MODE_ALL,
    ID_MODE_REFERENCE,
    ID_FILTER_LABEL,
    ID_FILTER_EDIT,
    ID_FILTER_HINT,
];

/// `SS_PATHELLIPSIS`。長い起点・名前の列を途中で省略する STATIC スタイル。
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

fn set_text(window: HWND, ctrl_id: i32, text: &str) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SetWindowTextW(ctrl, PCWSTR(wide.as_ptr()));
        }
    }
}

fn get_text(window: HWND, ctrl_id: i32) -> String {
    unsafe {
        let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
            return String::new();
        };
        let len = GetWindowTextLengthW(ctrl);
        if len == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    unsafe {
        GetDlgItem(Some(window), ctrl_id)
            .map(|c| SendMessageW(c, BM_GETCHECK, None, None).0 != 0)
            .unwrap_or(false)
    }
}

fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
    unsafe {
        if let Ok(c) = GetDlgItem(Some(window), ctrl_id) {
            SendMessageW(
                c,
                BM_SETCHECK,
                Some(WPARAM(checked as usize)),
                Some(LPARAM(0)),
            );
        }
    }
}

struct DialogState {
    request: DuplicateOptionsRequest,
    result: Option<DuplicateOptions>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        let line_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS);
        let (line1, line2) = header_lines(&self.request, effective_initial_mode(&self.request));
        for (id, y, text) in [(ID_LINE1, LINE1_Y, line1), (ID_LINE2, LINE2_Y, line2)] {
            ControlBuilder::new(window, dpi)
                .text(&text)
                .style(line_style)
                .rect(MARGIN_LEFT, y, CONTENT_WIDTH, LINE_HEIGHT)
                .id(id)
                .build()?;
        }

        // ラジオ群。Tab で止まるのは群の先頭だけ、中は矢印キーで移る。
        let radio_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("duplicate-options-mode-all"))
            .style(radio_style)
            .rect(MARGIN_LEFT, RADIO_ALL_Y, CONTENT_WIDTH, RADIO_HEIGHT)
            .id(ID_MODE_ALL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("duplicate-options-mode-reference"))
            .style(radio_style)
            .group_member(GroupMember::Radio)
            .rect(MARGIN_LEFT, RADIO_REF_Y, CONTENT_WIDTH, RADIO_HEIGHT)
            .id(ID_MODE_REFERENCE)
            .build()?;

        // 群の直後の STATIC で閉じる（ControlBuilder の既定）。
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("duplicate-options-filter-label"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_LEFT, FILTER_LABEL_Y, CONTENT_WIDTH, LINE_HEIGHT)
            .id(ID_FILTER_LABEL)
            .build()?;
        // ES_AUTOHSCROLL が無いと単一行 EDIT は表示幅の右端でキー入力を捨てる。
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
            .rect(MARGIN_LEFT, EDIT_Y, CONTENT_WIDTH, EDIT_HEIGHT)
            .id(ID_FILTER_EDIT)
            .build()?;
        // 書式の例は省略させずに折り返す（既定の SS_LEFT）。`SS_PATHELLIPSIS` だと途中が
        // `…` に置き換わって例そのものが読めなくなる（144 DPI の日本語で `after:` が欠けた）。
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("duplicate-options-filter-hint"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_LEFT, HINT_Y, CONTENT_WIDTH, HINT_HEIGHT)
            .id(ID_FILTER_HINT)
            .build()?;

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        DialogHelper::create_ok_cancel_buttons(
            window,
            btn_xs[0],
            s(BUTTON_Y, dpi),
            btn_xs[1],
            s(BUTTON_Y, dpi),
            self.h_font,
            dpi,
        )?;
        DialogHelper::apply_font_to_controls(window, &FONT_IDS, self.h_font);
        Ok(())
    }

    fn selected_mode(window: HWND) -> DuplicateMode {
        if is_checked(window, ID_MODE_REFERENCE) {
            DuplicateMode::Reference
        } else {
            DuplicateMode::All
        }
    }

    /// OK 押下。検証に通れば結果を積んで閉じる。通らなければ閉じずに入力欄へ戻す。
    fn confirm(&mut self, window: HWND) {
        let filter = get_text(window, ID_FILTER_EDIT);
        if let Err(e) = validate_filter(&filter) {
            DialogHelper::show_error_message(
                window,
                &crate::fl!("duplicate-options-title"),
                &filter_error_text(&e),
            );
            unsafe {
                if let Ok(edit) = GetDlgItem(Some(window), ID_FILTER_EDIT) {
                    let _ = SetFocus(Some(edit));
                }
            }
            return;
        }
        self.result = Some(DuplicateOptions {
            mode: Self::selected_mode(window),
            filter_text: filter.trim().to_string(),
        });
        DialogHelper::restore_parent_and_close(window);
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{}", e);
            return LRESULT(-1);
        }
        let mode = effective_initial_mode(&self.request);
        set_checked(window, ID_MODE_ALL, mode == DuplicateMode::All);
        set_checked(window, ID_MODE_REFERENCE, mode == DuplicateMode::Reference);
        unsafe {
            if let Ok(radio) = GetDlgItem(Some(window), ID_MODE_REFERENCE) {
                let _ = EnableWindow(radio, reference_mode_available(&self.request));
            }
        }
        set_text(window, ID_FILTER_EDIT, &self.request.initial_filter);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_MODE_ALL | ID_MODE_REFERENCE => {
                let (l1, l2) = header_lines(&self.request, Self::selected_mode(window));
                set_text(window, ID_LINE1, &l1);
                set_text(window, ID_LINE2, &l2);
            }
            const_id::ID_OK => self.confirm(window),
            const_id::ID_CANCEL => {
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

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            let mut ids = FONT_IDS.to_vec();
            ids.push(const_id::ID_OK);
            ids.push(const_id::ID_CANCEL);
            DialogHelper::apply_font_to_controls(window, &ids, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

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
            for (ctrl_id, y, h) in PLACEMENTS {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(MARGIN_LEFT, dpi),
                        s(y, dpi),
                        s(CONTENT_WIDTH, dpi),
                        s(h, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let btn_xs =
                DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
            for (btn_id, x) in [
                (const_id::ID_OK, btn_xs[0]),
                (const_id::ID_CANCEL, btn_xs[1]),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(window), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, dpi),
                        s(BUTTON_WIDTH, dpi),
                        s(BUTTON_HEIGHT, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }
}

pub struct DuplicateOptionsDialog {
    parent: HWND,
}

impl DuplicateOptionsDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 走査前オプションを尋ねる。OK なら選択、キャンセルなら `None`。
    pub fn show(
        &self,
        request: DuplicateOptionsRequest,
        h_font: HFONT,
    ) -> anyhow::Result<Option<DuplicateOptions>> {
        let class_name = w!("NextFilerDuplicateOptionsDialog");
        let title_str = crate::fl!("duplicate-options-title");

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            request,
            result: None,
            h_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title_str,
                width: s(DIALOG_CLIENT_WIDTH, dpi),
                height: s(DIALOG_CLIENT_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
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

    fn req(names: &[&str], root: Option<&str>, mode: DuplicateMode) -> DuplicateOptionsRequest {
        DuplicateOptionsRequest {
            root_labels: vec!["C:\\a".into()],
            reference_names: names.iter().map(|s| s.to_string()).collect(),
            reference_search_root: root.map(String::from),
            initial_mode: mode,
            initial_filter: String::new(),
        }
    }

    #[test]
    fn validate_filter_rejects_dropped_tokens() {
        assert!(matches!(
            validate_filter("content:foo"),
            Err(FilterError::DroppedTokens(t)) if t == vec!["content"]
        ));
        assert!(matches!(
            validate_filter("in:C:\\x"),
            Err(FilterError::DroppedTokens(t)) if t == vec!["in"]
        ));
        assert!(!filter_error_text(&validate_filter("content:foo").unwrap_err()).is_empty());
    }

    /// 値を読めない条件は、条件として残らず `dropped` にも載らないので、専用に弾く。
    /// 落ちる条件: `unreadable_condition_tokens` の検査を外す（`size:big` が Ok で素通りし、
    /// 絞り込みが黙って外れて走査が広がる）。
    #[test]
    fn validate_filter_rejects_unreadable_values() {
        assert!(matches!(
            validate_filter("size:big"),
            Err(FilterError::UnreadableTokens(t)) if t == vec!["size:big"]
        ));
        assert!(matches!(
            validate_filter("*.log after:tomorrow"),
            Err(FilterError::UnreadableTokens(t)) if t == vec!["after:tomorrow"]
        ));
        assert!(!filter_error_text(&validate_filter("size:big").unwrap_err()).is_empty());
    }

    #[test]
    fn validate_filter_rejects_invalid_regex() {
        let e = validate_filter("m/[/").unwrap_err();
        assert!(
            matches!(e, FilterError::InvalidName(ref r) if !r.is_empty()),
            "{e:?}"
        );
        assert!(!filter_error_text(&e).is_empty());
    }

    #[test]
    fn empty_filter_means_no_filter() {
        assert_eq!(validate_filter(""), Ok(()));
        assert_eq!(validate_filter("  "), Ok(()));
        assert_eq!(validate_filter("*.txt size:>1KB"), Ok(()));
    }

    #[test]
    fn reference_mode_unavailable_without_names_or_search_root() {
        assert!(reference_mode_available(&req(
            &["a"],
            Some("D:\\"),
            DuplicateMode::All
        )));
        assert!(!reference_mode_available(&req(
            &[],
            Some("D:\\"),
            DuplicateMode::All
        )));
        assert!(!reference_mode_available(&req(
            &["a"],
            None,
            DuplicateMode::All
        )));
    }

    #[test]
    fn effective_initial_mode_falls_back_to_all() {
        assert_eq!(
            effective_initial_mode(&req(&[], Some("D:\\"), DuplicateMode::Reference)),
            DuplicateMode::All
        );
        assert_eq!(
            effective_initial_mode(&req(&["a"], None, DuplicateMode::Reference)),
            DuplicateMode::All
        );
        assert_eq!(
            effective_initial_mode(&req(&["a"], Some("D:\\"), DuplicateMode::Reference)),
            DuplicateMode::Reference
        );
        assert_eq!(
            effective_initial_mode(&req(&[], None, DuplicateMode::All)),
            DuplicateMode::All
        );
    }
}
