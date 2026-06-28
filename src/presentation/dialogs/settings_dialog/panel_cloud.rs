use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::layout::scale_to_dpi as s;

pub const ID_CLOUD_DESC_LABEL: i32 = 900;
pub const ID_CHECK_SHAREPOINT: i32 = 901;
pub const ID_CHECK_ONEDRIVE: i32 = 902;
pub const ID_CHECK_GOOGLE_DRIVE: i32 = 903;
pub const ID_CHECK_DROPBOX: i32 = 904;
pub const ID_CHECK_BOX: i32 = 905;

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// 各クラウドサービスのチェックボックス HWND をまとめて返す。
pub struct CloudChecks {
    pub sharepoint: HWND,
    pub onedrive: HWND,
    pub google_drive: HWND,
    pub dropbox: HWND,
    pub box_storage: HWND,
}

impl CloudChecks {
    /// 全ハンドルが null の初期値（コントロール生成前のプレースホルダ）。
    pub const fn null() -> Self {
        Self {
            sharepoint: HWND(std::ptr::null_mut()),
            onedrive: HWND(std::ptr::null_mut()),
            google_drive: HWND(std::ptr::null_mut()),
            dropbox: HWND(std::ptr::null_mut()),
            box_storage: HWND(std::ptr::null_mut()),
        }
    }
}

/// 説明ラベルの矩形（96 DPI 基準）。2 行の説明が見切れないよう高さを確保する。
const DESC_RECT: (i32, i32, i32, i32) = (16, 12, 460, 56);

/// 各チェックボックスの y 座標（96 DPI 基準）。表示順に対応。説明ラベル下から開始する。
const ROW_Y: [i32; 5] = [76, 108, 140, 172, 204];

/// クラウドパネルのコントロールを生成する。
/// 5 サービスの有効/無効チェックボックス HWND を返す。
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<CloudChecks> {
    // 説明（無効化したサービスは左ペインから隠れる旨）
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-cloud-description"))
        .rect(DESC_RECT.0, DESC_RECT.1, DESC_RECT.2, DESC_RECT.3)
        .id(ID_CLOUD_DESC_LABEL)
        .build()?;

    // ラベルは fl! がリテラル必須のためサービスごとに直書きする。ツリー表示名を流用。
    let sharepoint = make_check(
        parent,
        dpi,
        &crate::fl!("tree-sharepoint"),
        ID_CHECK_SHAREPOINT,
        ROW_Y[0],
        config.sharepoint_enabled(),
    )?;
    let onedrive = make_check(
        parent,
        dpi,
        &crate::fl!("tree-onedrive"),
        ID_CHECK_ONEDRIVE,
        ROW_Y[1],
        config.onedrive_enabled(),
    )?;
    let google_drive = make_check(
        parent,
        dpi,
        &crate::fl!("tree-google-drive"),
        ID_CHECK_GOOGLE_DRIVE,
        ROW_Y[2],
        config.google_drive_enabled(),
    )?;
    let dropbox = make_check(
        parent,
        dpi,
        &crate::fl!("tree-dropbox"),
        ID_CHECK_DROPBOX,
        ROW_Y[3],
        config.dropbox_enabled(),
    )?;
    let box_storage = make_check(
        parent,
        dpi,
        &crate::fl!("tree-box"),
        ID_CHECK_BOX,
        ROW_Y[4],
        config.box_enabled(),
    )?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(CloudChecks {
        sharepoint,
        onedrive,
        google_drive,
        dropbox,
        box_storage,
    })
}

/// チェックボックスを 1 つ生成し、初期チェック状態を設定する。
fn make_check(
    parent: HWND,
    dpi: u32,
    label: &str,
    id: i32,
    y: i32,
    enabled: bool,
) -> anyhow::Result<HWND> {
    let check_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX);
    let hwnd = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(label)
        .style(check_style)
        .rect(16, y, 300, 24)
        .id(id)
        .build()?;
    unsafe {
        let check = if enabled { BST_CHECKED } else { BST_UNCHECKED };
        SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
    }
    Ok(hwnd)
}

pub const ALL_IDS: [i32; 6] = [
    ID_CLOUD_DESC_LABEL,
    ID_CHECK_SHAREPOINT,
    ID_CHECK_ONEDRIVE,
    ID_CHECK_GOOGLE_DRIVE,
    ID_CHECK_DROPBOX,
    ID_CHECK_BOX,
];

/// DPI 変更時にコントロールを再配置する。
pub fn reposition(panel: HWND, dpi: u32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    };
    let place = |id: i32, x: i32, y: i32, w: i32, h: i32| unsafe {
        if let Ok(ctrl) = GetDlgItem(Some(panel), id) {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(x, dpi),
                s(y, dpi),
                s(w, dpi),
                s(h, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    };
    place(
        ID_CLOUD_DESC_LABEL,
        DESC_RECT.0,
        DESC_RECT.1,
        DESC_RECT.2,
        DESC_RECT.3,
    );
    let ids = [
        ID_CHECK_SHAREPOINT,
        ID_CHECK_ONEDRIVE,
        ID_CHECK_GOOGLE_DRIVE,
        ID_CHECK_DROPBOX,
        ID_CHECK_BOX,
    ];
    for (id, y) in ids.iter().zip(ROW_Y.iter()) {
        place(*id, 16, *y, 300, 24);
    }
}

/// チェックボックスの状態を読み取り、各サービスの有効/無効を返す。
/// 戻り値: (sharepoint, onedrive, google_drive, dropbox, box)
pub fn read_values(checks: &CloudChecks) -> (bool, bool, bool, bool, bool) {
    let is_checked = |hwnd: HWND| -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    };
    (
        is_checked(checks.sharepoint),
        is_checked(checks.onedrive),
        is_checked(checks.google_drive),
        is_checked(checks.dropbox),
        is_checked(checks.box_storage),
    )
}
