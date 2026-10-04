//! フォルダーのドライブ文字へのマウントと解除（`subst` 相当、#1414）。
//!
//! 入口はすべて 1 点ずつに合流する。
//!
//! - マウント: コマンド → [`DriveMountController::mount_current_folder`] → 空き文字のポップアップ
//!   → `AppMessage::MountFolderRequested` → [`DriveMountController::mount`]。
//! - 解除: コマンド → [`DriveMountController::unmount_current_drive`] →
//!   `AppMessage::UnmountDriveRequested` → [`DriveMountController::unmount`]。
//!
//! `DefineDosDeviceW` / `QueryDosDeviceW`（`infrastructure::dos_device`）は即座に戻るので UI
//! スレッドから呼んでよい。マウントは NextFiler の終了後も残す（終了時の後始末はしない）。
//!
//! # ドライブ表示の再同期
//!
//! 張る/外すと OS が非同期に `WM_DEVICECHANGE` を流すが、連続操作ではまとめられて届かない
//! ことがある。そこで操作の後は**自前で全窓のドライブ表示を再同期する**
//! （[`DriveMountController::drives_changed_everywhere`]）。成功・失敗を問わず行う——失敗でも
//! 「空き」の見え方が変わっていることがある（直前に別のプロセスが張った等）。
//!
//! # 借用
//!
//! ポップアップはモーダルループなので、`WindowState` を握ったまま開けない
//! （[`popup_host`] 冒頭）。コマンドの経路は対象のフォルダーを確定して投函するだけで、
//! 開くのは投函の先（[`DriveMountController::open_letter_popup`]）。

use super::popup_host::{self, PopupRequest};
use super::{FileOperationController, WindowState};
use crate::application::removable_drives;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::dos_device::{self, MountError, UnmountError};
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use crate::presentation::windows::main_window::lifecycle::refresh_drive_views;
use crate::presentation::windows::window_registry;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

pub struct DriveMountController;

impl DriveMountController {
    /// アクティブペインのカレントフォルダーのマウントを始める（コマンドの入口）。
    ///
    /// カレントがローカルの実体フォルダーでなければ警告トーストで返す。判定はコマンドの有効条件
    /// （`CommandContext::local_dest`）と同じ 1 か所（`local_physical_dest_ok`）を共有する。
    /// 満たせば空き文字のポップアップを**投函して**開く（ここは `&mut WindowState` を握っている）。
    pub fn mount_current_folder(state: &mut WindowState, window: HWND) {
        let index = state.ui.pane_manager.active_pane_index();
        let folder = if FileOperationController::local_physical_dest_ok(state, index) {
            state
                .ui
                .pane_manager
                .panes
                .get(index)
                .map(|pane| pane.get_current_path().fs_boundary_path())
        } else {
            None
        };
        match folder {
            Some(folder) => {
                post_app_message(window, AppMessage::ShowMountLetterMenu { folder });
            }
            None => Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-mount-not-local")),
            ),
        }
    }

    /// 空き文字のポップアップを開く。選ばれた文字は `MountFolderRequested` として投函する
    /// （その場で `DefineDosDeviceW` を呼ばない。全入口を `AppMessage` 経由に揃える）。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウで、`GWLP_USERDATA` に有効な
    /// `WindowState`（または null）が載っていること。
    pub unsafe fn open_letter_popup(window: HWND, folder: PathBuf) {
        unsafe {
            popup_host::with_state(
                window,
                move |state| {
                    let anchor = popup_host::active_list_anchor(state, window);
                    // 空きは開いた瞬間のスナップショット。選んだ後の `mount` が直前に再確認する。
                    let letters = dos_device::free_drive_letters();
                    let Some(builder) = Self::letter_menu(state, &letters) else {
                        log::warn!("マウント先の文字のポップアップを作れなかった");
                        return None;
                    };
                    Some(PopupRequest::new(builder, window, anchor).with_data((folder, letters)))
                },
                move |_state, cmd, (folder, letters): (PathBuf, Vec<char>)| {
                    // id は文字そのものを写すので、開いたときの一覧とずれても取り違えない。
                    // 一覧に無い文字（帯の外・無効項目の 0）は何もしない。
                    let letter = menu::mount_letter_of_cmd(cmd).filter(|c| letters.contains(c));
                    move || {
                        if let Some(letter) = letter {
                            post_app_message(
                                window,
                                AppMessage::MountFolderRequested { folder, letter },
                            );
                        }
                    }
                },
            );
        }
    }

    /// 空き文字を `M:` のラベルで積んだメニュー。`mount_letter_cmd_id` の id を使う。
    /// 0 件なら無効な 1 行（id 0 ＝「何も選ばれなかった」と同じ）。
    ///
    /// 開く側のポップアップと、一覧の右クリックのサブメニュー（`add_submenu` へ渡す）の両方で
    /// 共有する。
    pub fn letter_menu(state: &WindowState, letters: &[char]) -> Option<MenuBuilder> {
        let theme = &state.ui.theme_state.theme;
        let builder = MenuBuilder::new_popup()
            .ok()?
            .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
            .with_style(MenuPopupStyle::from_theme(theme));
        Some(Self::add_letter_items(builder, letters))
    }

    /// 右クリックメニューのサブメニュー用。`add_submenu` へ渡す（スタイルは親から引き継ぐ）。
    pub fn letter_submenu(
        icon_style: Option<MenuIconStyle>,
        letters: &[char],
    ) -> Option<MenuBuilder> {
        let builder = MenuBuilder::new_popup().ok()?.with_icon_style(icon_style);
        Some(Self::add_letter_items(builder, letters))
    }

    /// 空き文字の項目（`M:`）を積む。0 件なら無効な 1 行。ポップアップとサブメニューの共通部。
    fn add_letter_items(mut builder: MenuBuilder, letters: &[char]) -> MenuBuilder {
        let mut any = false;
        for &letter in letters {
            if let Some(id) = menu::mount_letter_cmd_id(letter) {
                builder = builder.add_item(id, &format!("{}:", letter.to_ascii_uppercase()));
                any = true;
            }
        }
        if !any {
            builder = builder.add_disabled_item(0, &crate::fl!("mount-letter-menu-empty"));
        }
        builder
    }

    /// `folder` を `letter:` へマウントする。**マウントの唯一の合流点**。
    pub fn mount(state: &mut WindowState, hwnd: HWND, folder: PathBuf, letter: char) {
        let label = format!("{}:", letter.to_ascii_uppercase());
        let options = match dos_device::mount(letter, &folder) {
            Ok(()) => {
                log::info!("mounted {} as {label}", folder.display());
                ToastOptions::success(crate::fl!(
                    "toast-mount-done",
                    drive = label.as_str(),
                    path = folder.display().to_string()
                ))
            }
            Err(MountError::LetterInUse(_)) => {
                log::warn!("mount of {} as {label}: letter in use", folder.display());
                ToastOptions::warning(crate::fl!("toast-mount-in-use", drive = label.as_str()))
            }
            Err(error) => {
                log::error!("mount of {} as {label} failed: {error}", folder.display());
                ToastOptions::error(crate::fl!("toast-mount-failed", drive = label.as_str()))
            }
        };
        Self::toast(state, options);
        Self::drives_changed_everywhere(state, hwnd);
    }

    /// `letter:` のマウントを解除する。**解除の唯一の合流点**。誰が張った `subst` でも外せる。
    pub fn unmount(state: &mut WindowState, hwnd: HWND, letter: char) {
        let label = format!("{}:", letter.to_ascii_uppercase());
        let options = match dos_device::unmount(letter) {
            Ok(()) => {
                log::info!("unmounted {label}");
                ToastOptions::success(crate::fl!("toast-unmount-done", drive = label.as_str()))
            }
            Err(UnmountError::NotMounted) => {
                log::info!("unmount of {label}: not mounted");
                ToastOptions::info(crate::fl!(
                    "toast-unmount-not-mounted",
                    drive = label.as_str()
                ))
            }
            Err(UnmountError::NotSubst) => {
                log::warn!("unmount of {label}: not a subst mapping");
                ToastOptions::warning(crate::fl!(
                    "toast-unmount-not-subst",
                    drive = label.as_str()
                ))
            }
            Err(error) => {
                log::error!("unmount of {label} failed: {error}");
                ToastOptions::error(crate::fl!("toast-unmount-failed", drive = label.as_str()))
            }
        };
        Self::toast(state, options);
        Self::drives_changed_everywhere(state, hwnd);
    }

    /// アクティブペインのカレントがあるドライブの解除を要求する（コマンドの入口）。
    ///
    /// ドライブ文字が取れなければ（クラウド・UNC・疑似ルートなど）警告トースト。取れれば
    /// `UnmountDriveRequested` を**投函する**——ドライブバーとツリー（M3）が同じメッセージで
    /// 合流するので、入口がどれでも `unmount` の前に同じ 1 段（メッセージ）を通る。
    pub fn unmount_current_drive(state: &mut WindowState, hwnd: HWND) {
        let letter = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| match pane.get_current_path() {
                VirtualPath::Physical(p) => removable_drives::drive_letter_of_path(p),
                _ => None,
            });
        match letter {
            Some(letter) => {
                post_app_message(hwnd, AppMessage::UnmountDriveRequested { letter });
            }
            None => Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-eject-no-drive")),
            ),
        }
    }

    /// ドライブの増減を全窓へ再同期する。自窓は直ちに、他の窓は `DrivesChanged` を投函して
    /// （`EjectController::reapply_everywhere` と同型）。
    fn drives_changed_everywhere(state: &mut WindowState, hwnd: HWND) {
        refresh_drive_views(state, hwnd);
        for other in window_registry::all() {
            if other != hwnd {
                post_app_message(other, AppMessage::DrivesChanged);
            }
        }
    }

    fn toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}
