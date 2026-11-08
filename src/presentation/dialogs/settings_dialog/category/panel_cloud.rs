use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

pub const ID_CLOUD_DESC_LABEL: i32 = 900;
pub const ID_CHECK_SHAREPOINT: i32 = 901;
pub const ID_CHECK_ONEDRIVE: i32 = 902;
pub const ID_CHECK_GOOGLE_DRIVE: i32 = 903;
pub const ID_CHECK_DROPBOX: i32 = 904;
pub const ID_CHECK_BOX: i32 = 905;
pub const ID_CHECK_PCLOUD: i32 = 906;

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The panel of the "Network › Services" category. It holds the enable / disable check boxes of
/// each service.
///
/// The section that `enabled` is written to is the same as the section that the Google Drive / Box
/// panels write `client_id` to, so `write_to_config` does clone-modify-write (it does not depend
/// on the scan order; the convention of [`SettingsPanel::write_to_config`]).
pub struct CloudPanel {
    container: HWND,
    sharepoint: HWND,
    onedrive: HWND,
    google_drive: HWND,
    dropbox: HWND,
    box_storage: HWND,
    pcloud: HWND,
}

/// The rectangle of the description label (96 DPI-based). The height is reserved so that the
/// 2-line description is not cut off.
const DESC_RECT: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 56);

/// The width of a check box (96 DPI-based).
const CHECK_W: i32 = 300;

/// The y coordinate of each check box (96 DPI-based). It corresponds to the display order and
/// starts below the description label.
const ROW_Y: [i32; 6] = [76, 108, 140, 172, 204, 236];

const ALL_IDS: [i32; 7] = [
    ID_CLOUD_DESC_LABEL,
    ID_CHECK_SHAREPOINT,
    ID_CHECK_ONEDRIVE,
    ID_CHECK_GOOGLE_DRIVE,
    ID_CHECK_DROPBOX,
    ID_CHECK_BOX,
    ID_CHECK_PCLOUD,
];

/// Creates the controls of the cloud panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    // The description (that a disabled service is hidden from the left pane)
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-cloud-description"))
        .rect(DESC_RECT.0, DESC_RECT.1, DESC_RECT.2, DESC_RECT.3)
        .id(ID_CLOUD_DESC_LABEL)
        .build()?;

    // fl! requires a literal, so the label is written out directly for each service. The tree
    // display name is reused.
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
    let pcloud = make_check(
        parent,
        dpi,
        &crate::fl!("tree-pcloud"),
        ID_CHECK_PCLOUD,
        ROW_Y[5],
        config.pcloud_enabled(),
    )?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(CloudPanel {
        container: parent,
        sharepoint,
        onedrive,
        google_drive,
        dropbox,
        box_storage,
        pcloud,
    }))
}

/// Creates one check box and sets its initial check state.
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
        .rect(CONTENT_X, y, CHECK_W, 24)
        .id(id)
        .build()?;
    unsafe {
        let check = if enabled { BST_CHECKED } else { BST_UNCHECKED };
        SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
    }
    Ok(hwnd)
}

impl CloudPanel {
    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for CloudPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // Reflect it in the `enabled` of each *Config (#639).
        // For a service whose config struct has not been created yet, create it with
        // unwrap_or_default and then set it.
        let mut sp = config.sharepoint.clone().unwrap_or_default();
        sp.enabled = Some(Self::is_checked(self.sharepoint));
        config.sharepoint = Some(sp);

        let mut od = config.onedrive.clone().unwrap_or_default();
        od.enabled = Some(Self::is_checked(self.onedrive));
        config.onedrive = Some(od);

        let mut gd = config.google_drive.clone().unwrap_or_default();
        gd.enabled = Some(Self::is_checked(self.google_drive));
        config.google_drive = Some(gd);

        let mut db = config.dropbox.clone().unwrap_or_default();
        db.enabled = Some(Self::is_checked(self.dropbox));
        config.dropbox = Some(db);

        let mut bx = config.box_storage.clone().unwrap_or_default();
        bx.enabled = Some(Self::is_checked(self.box_storage));
        config.box_storage = Some(bx);

        let mut pc = config.pcloud.clone().unwrap_or_default();
        pc.enabled = Some(Self::is_checked(self.pcloud));
        config.pcloud = Some(pc);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let place = |id: i32, x: i32, y: i32, w: i32, h: i32| unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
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
            ID_CHECK_PCLOUD,
        ];
        for (id, y) in ids.iter().zip(ROW_Y.iter()) {
            place(*id, CONTENT_X, *y, CHECK_W, 24);
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_label_fits_in_every_catalog(
            "settings-cloud-description",
            DESC_RECT.2,
            DESC_RECT.3,
        );
        lc::assert_check_fits_in_every_catalog("tree-sharepoint", CHECK_W);
        lc::assert_check_fits_in_every_catalog("tree-onedrive", CHECK_W);
        lc::assert_check_fits_in_every_catalog("tree-google-drive", CHECK_W);
        lc::assert_check_fits_in_every_catalog("tree-dropbox", CHECK_W);
        lc::assert_check_fits_in_every_catalog("tree-box", CHECK_W);
        lc::assert_check_fits_in_every_catalog("tree-pcloud", CHECK_W);
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC_RECT,
            (CONTENT_X, ROW_Y[0], CHECK_W, 24),
            (CONTENT_X, ROW_Y[1], CHECK_W, 24),
            (CONTENT_X, ROW_Y[2], CHECK_W, 24),
            (CONTENT_X, ROW_Y[3], CHECK_W, 24),
            (CONTENT_X, ROW_Y[4], CHECK_W, 24),
            (CONTENT_X, ROW_Y[5], CHECK_W, 24),
        ]);
    }
}
