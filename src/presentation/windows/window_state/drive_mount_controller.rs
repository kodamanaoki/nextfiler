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
use super::{FileOperationController, FsInvalidation, FsInvalidationController, WindowState};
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
                    let letter = chosen_mount_letter(cmd, &letters);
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
        let result = dos_device::mount(letter, &folder);
        match &result {
            Ok(()) => log::info!("mounted {} as {label}", folder.display()),
            Err(error) => log::warn!("mount of {} as {label} failed: {error}", folder.display()),
        }
        let outcome = mount_outcome(&result);
        let message = toast_message(outcome.message_key(), &label, &folder.display().to_string());
        Self::toast(state, outcome.level.options(message));
        Self::drives_changed_everywhere(state, hwnd);
    }

    /// `letter:` のマウントを解除する。**解除の唯一の合流点**。誰が張った `subst` でも外せる。
    ///
    /// 外したドライブを開いていたタブは、全窓で**実体のフォルダー側の同じ場所**へ据え直す
    /// （[`on_unmounted`](Self::on_unmounted)）。`subst` の解除は使用中でも必ず成功し、監視は
    /// 実体のフォルダーを掴んだままなので変更通知も来ない——放っておくと消えたパスの一覧が
    /// 残り、次の操作で初めて失敗する。そのため実体のパスは**外す前に**読んでおく。
    ///
    /// 実行中のジョブは止めない。開いたハンドルは実体を指すので書き込み中のファイルは続くが、
    /// そのジョブがこれから `letter:` のパスで開く項目は失敗し、ジョブの失敗として報告される。
    pub fn unmount(state: &mut WindowState, hwnd: HWND, letter: char) {
        let label = format!("{}:", letter.to_ascii_uppercase());
        let target = dos_device::subst_target(letter);
        let result = dos_device::unmount(letter);
        match &result {
            Ok(()) => log::info!("unmounted {label} (was {target:?})"),
            Err(error) => log::warn!("unmount of {label} failed: {error}"),
        }
        let outcome = unmount_outcome(&result);
        let message = toast_message(outcome.message_key(), &label, "");
        Self::toast(state, outcome.level.options(message));
        match (result, target) {
            (Ok(()), Some(target)) => {
                let letter = letter.to_ascii_uppercase();
                for other in window_registry::all() {
                    if other != hwnd {
                        post_app_message(
                            other,
                            AppMessage::DriveUnmounted {
                                letter,
                                target: target.clone(),
                            },
                        );
                    }
                }
                Self::on_unmounted(state, hwnd, letter, target);
            }
            _ => Self::drives_changed_everywhere(state, hwnd),
        }
    }

    /// `letter:` が外れた後始末（この窓ぶん）。ドライブ表示を再同期し、そのドライブを開いて
    /// いたタブを `target` 側の同じ場所へ据え直す（[`AppMessage::DriveUnmounted`] の受け側も
    /// ここ）。
    pub fn on_unmounted(state: &mut WindowState, hwnd: HWND, letter: char, target: PathBuf) {
        refresh_drive_views(state, hwnd);
        FsInvalidationController::invalidate(
            state,
            hwnd,
            &FsInvalidation::UnmountedDrive { letter, target },
        );
    }

    /// アクティブペインのカレントがあるドライブの解除を要求する（コマンドの入口）。
    ///
    /// ドライブ文字が取れなければ（クラウド・UNC・疑似ルートなど）警告トースト。取れれば
    /// `UnmountDriveRequested` を**投函する**——ドライブバーとツリーの右クリックが同じ
    /// メッセージで合流するので、入口がどれでも `unmount` の前に同じ 1 段（メッセージ）を通る。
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
                ToastOptions::warning(crate::fl!("toast-unmount-no-drive")),
            ),
        }
    }

    /// ドライブの増減を全窓へ再同期する。自窓は直ちに、他の窓は `DrivesChanged` を投函して
    /// （`EjectController::reapply_everywhere` と同型）。
    pub(crate) fn drives_changed_everywhere(state: &mut WindowState, hwnd: HWND) {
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

/// トーストの重さ。結果 → 文言キーの対応を純関数で持つための写し。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Level {
    Success,
    Info,
    Warning,
    Error,
}

impl Level {
    pub(super) fn options(self, message: String) -> ToastOptions {
        match self {
            Self::Success => ToastOptions::success(message),
            Self::Info => ToastOptions::info(message),
            Self::Warning => ToastOptions::warning(message),
            Self::Error => ToastOptions::error(message),
        }
    }
}

/// 結果を知らせるトーストの文言キーと重さ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Outcome {
    pub(super) key: &'static str,
    pub(super) level: Level,
}

impl Outcome {
    pub(super) const fn new(key: &'static str, level: Level) -> Self {
        Self { key, level }
    }

    /// 文言キー（ローダーを引かない。本文は [`toast_message`] が作る）。
    pub(super) fn message_key(&self) -> &'static str {
        self.key
    }
}

/// マウントの結果を知らせる文言キーと重さ。
fn mount_outcome(result: &Result<(), MountError>) -> Outcome {
    match result {
        Ok(()) => Outcome::new("toast-mount-done", Level::Success),
        Err(MountError::LetterInUse(_)) => Outcome::new("toast-mount-in-use", Level::Warning),
        Err(MountError::InvalidLetter(_) | MountError::Os(_)) => {
            Outcome::new("toast-mount-failed", Level::Error)
        }
    }
}

/// 解除の結果を知らせる文言キーと重さ。
fn unmount_outcome(result: &Result<(), UnmountError>) -> Outcome {
    match result {
        Ok(()) => Outcome::new("toast-unmount-done", Level::Success),
        Err(UnmountError::NotMounted) => Outcome::new("toast-unmount-not-mounted", Level::Info),
        Err(UnmountError::NotSubst) => Outcome::new("toast-unmount-not-subst", Level::Warning),
        Err(UnmountError::InvalidLetter(_) | UnmountError::Os(_)) => {
            Outcome::new("toast-unmount-failed", Level::Error)
        }
    }
}

/// 文言キーを本文へ（`fl!` はリテラルのキーしか取らないため、`eject_message` と同じく
/// キーごとに書き分ける）。`path` を使うのはマウント完了だけ。
fn toast_message(key: &str, drive: &str, path: &str) -> String {
    match key {
        "toast-mount-done" => crate::fl!("toast-mount-done", drive = drive, path = path),
        "toast-mount-in-use" => crate::fl!("toast-mount-in-use", drive = drive),
        "toast-mount-failed" => crate::fl!("toast-mount-failed", drive = drive),
        "toast-unmount-done" => crate::fl!("toast-unmount-done", drive = drive),
        "toast-unmount-not-mounted" => crate::fl!("toast-unmount-not-mounted", drive = drive),
        "toast-unmount-not-subst" => crate::fl!("toast-unmount-not-subst", drive = drive),
        _ => crate::fl!("toast-unmount-failed", drive = drive),
    }
}

/// 文字帯のメニューで選ばれた id を、マウントする文字へ解決する（ポップアップと一覧の
/// 右クリックで共有）。
///
/// id は文字そのものを写すので、開いたときの一覧とずれても別の文字へ化けない。それでも
/// **並べた一覧に無い文字は選ばれなかったことにする**（帯の外・無効項目の 0・帯の内でも
/// 並べていない文字）——並べていない文字を張る経路を残さない。
pub(crate) fn chosen_mount_letter(cmd: usize, letters: &[char]) -> Option<char> {
    menu::mount_letter_of_cmd(cmd).filter(|c| letters.contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chosen_mount_letter_only_resolves_listed_letters() {
        let listed = ['M', 'Z'];
        let id = |c| menu::mount_letter_cmd_id(c).unwrap();
        assert_eq!(chosen_mount_letter(id('M'), &listed), Some('M'));
        assert_eq!(chosen_mount_letter(id('Z'), &listed), Some('Z'));
        assert_eq!(
            chosen_mount_letter(id('N'), &listed),
            None,
            "並べていない文字"
        );
        assert_eq!(
            chosen_mount_letter(0, &listed),
            None,
            "無効項目・キャンセル"
        );
        assert_eq!(chosen_mount_letter(menu::IDM_MOUNT_AS_DRIVE, &listed), None);
    }

    /// 結果ごとの文言と重さ。「使用中」を失敗（error）にすると、利用者の操作で直せる状況を
    /// 異常として見せてしまう。「マウントされていない」は既に望みの状態なので info。
    #[test]
    fn outcomes_map_to_their_toasts() {
        let check = |outcome: Outcome, key: &str, level: Level| {
            assert_eq!(outcome.message_key(), key);
            assert_eq!(outcome.level, level, "{key}");
        };
        check(mount_outcome(&Ok(())), "toast-mount-done", Level::Success);
        check(
            mount_outcome(&Err(MountError::LetterInUse('M'))),
            "toast-mount-in-use",
            Level::Warning,
        );
        check(
            mount_outcome(&Err(MountError::InvalidLetter('1'))),
            "toast-mount-failed",
            Level::Error,
        );
        check(
            unmount_outcome(&Ok(())),
            "toast-unmount-done",
            Level::Success,
        );
        check(
            unmount_outcome(&Err(UnmountError::NotMounted)),
            "toast-unmount-not-mounted",
            Level::Info,
        );
        check(
            unmount_outcome(&Err(UnmountError::NotSubst)),
            "toast-unmount-not-subst",
            Level::Warning,
        );
        check(
            unmount_outcome(&Err(UnmountError::InvalidLetter('1'))),
            "toast-unmount-failed",
            Level::Error,
        );
    }
}
