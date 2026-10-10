//! ネットワークドライブ（OS のネットワーク接続）の割り当てと切断（#1378）。
//!
//! `subst` のマウント（[`DriveMountController`]）と並ぶ「ドライブ文字の操作」だが、対象は
//! OS のネットワーク接続（`net use`）。アプリ内の保存接続（`smb.json`、#1329 の接続管理）とは
//! 別物で、こちらは保存接続に触れない。
//!
//! 入口は 1 点ずつに合流する。
//!
//! - 割り当て: コマンド → [`NetworkDriveController::map_from_current`] →
//!   `ModalDialogKind::MapNetworkDrive` → [`NetworkDriveController::open_map_dialog`]
//!   （OS 標準のダイアログ。文字の選択・再接続・別の資格情報は OS が受け持つ）。
//! - 切断: コマンド → [`NetworkDriveController::disconnect_current_drive`] →
//!   `AppMessage::DisconnectNetworkDriveRequested` → [`NetworkDriveController::disconnect`]。
//!
//! # 切断の流れ
//!
//! 1. 接続を控える（`drive_connection`）。ネットワークドライブでなければ警告で終わる。
//! 2. 取り外し（#1495）と同じ「取り外し中」の印をその文字に立て、全窓の監視を張り直す。
//!    `WatchState::allows` がその文字の配下を除くので、ツリー・一覧・他窓の監視がすべて放される
//!    （放さないと NextFiler 自身のハンドルで `ERROR_OPEN_FILES` になり、強制切断の確認へ誘導する）。
//! 3. 背景スレッドで少し待ってから切断する（監視スレッドの `Drop` は終了を待たない。
//!    `EjectController` と同じ理由）。切断は使用中のファイルで待たされうるので UI スレッドで呼ばない。
//! 4. 結果を `NetworkDriveDisconnectFinished` で戻す。成功なら、その文字を開いていたタブを全窓で
//!    UNC 側の同じ場所へ据え直す（印は文字が消えた再同期で外れる）。失敗なら印を外して監視を戻す。
//!    開いているファイルによる拒否は強制切断の確認へ進み、承諾されれば `force = true` で要求し直す。

use super::drive_mount_controller::{Level, Outcome};
use super::{DriveMountController, EjectController, LayoutController, WindowState};
use crate::application::removable_drives;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::network_drive::{self, DisconnectError, DriveConnection};
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::error_notification::ErrorPresenter;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_registry;
use std::path::PathBuf;
use std::time::Duration;
use windows::Win32::Foundation::HWND;

/// 監視ハンドルが閉じるのを待つ間隔（`EjectController` の `SETTLE` と同じ理由）。
const SETTLE: Duration = Duration::from_millis(300);

pub struct NetworkDriveController;

impl NetworkDriveController {
    /// 割り当てダイアログを開く要求を投函する（コマンドの入口）。
    ///
    /// アクティブペインのカレントが UNC なら、その共有を入力欄の初期値にする。ダイアログは
    /// モーダルループなので、ここ（`&mut WindowState` を握っている）では開かず投函する。
    pub fn map_from_current(state: &mut WindowState, window: HWND) {
        let prefill = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| match pane.get_current_path() {
                VirtualPath::Physical(p) => network_drive::share_root_of(p),
                _ => None,
            });
        crate::presentation::command_handler::network::NetworkHandler::post_modal(
            window,
            ModalDialogKind::MapNetworkDrive { prefill },
        );
    }

    /// OS 標準の割り当てダイアログを開き、結果を知らせる（`ModalDialogKind::MapNetworkDrive`
    /// の配送先）。
    ///
    /// 借用は 3 区間（`open_smb_connect` と同じ形）: 開く前（窓が生きているかの確認だけ）→
    /// モーダル中（借用ゼロ）→ 閉じた後（取り直してトーストと再同期）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_map_dialog(window: HWND, prefill: Option<&str>) {
        use super::popup_host;

        // 区間 1。
        if unsafe { popup_host::state_of(window) }.is_none() {
            return;
        }
        // 区間 2。
        let result = network_drive::map_with_dialog(window, prefill);
        // 区間 3。
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        match result {
            Ok(Some(letter)) => {
                let label = format!("{}:", letter.to_ascii_uppercase());
                // 割り当て先は OS から引き直す。引けなければ（ダイアログに入れた初期値か）空。
                let remote = match network_drive::drive_connection(letter) {
                    DriveConnection::Connected(name) | DriveConnection::Unavailable(name) => name,
                    DriveConnection::NotNetwork => prefill.unwrap_or_default().to_string(),
                };
                log::info!("network drive mapped: {label} -> {remote}");
                // 共有名が引けなければ、空の共有名を差し込まずに文字だけの文面にする。
                let message = if remote.is_empty() {
                    crate::fl!(
                        "toast-map-network-drive-done-letter",
                        drive = label.as_str()
                    )
                } else {
                    crate::fl!(
                        "toast-map-network-drive-done",
                        drive = label.as_str(),
                        path = remote.as_str()
                    )
                };
                Self::toast(state, ToastOptions::success(message));
                DriveMountController::drives_changed_everywhere(state, window);
            }
            // キャンセル。フォーカスをダイアログを開く前の場所へ戻す。
            Ok(None) => LayoutController::restore_active_pane_focus(state),
            Err(error) => {
                log::warn!("network drive mapping failed: {error}");
                Self::toast(
                    state,
                    ToastOptions::error(crate::fl!(
                        "toast-map-network-drive-failed",
                        reason = ErrorPresenter::localize(&error)
                    )),
                );
                // 失敗でも見え方が変わっていることがある（部分的に張れた等）。
                DriveMountController::drives_changed_everywhere(state, window);
            }
        }
    }

    /// アクティブペインのカレントがあるドライブの切断を要求する（コマンドの入口）。
    ///
    /// ドライブ文字が取れなければ警告トースト。取れれば `DisconnectNetworkDriveRequested` を
    /// **投函する**——ドライブバー・ツリーの右クリックも同じメッセージで合流する。
    pub fn disconnect_current_drive(state: &mut WindowState, hwnd: HWND) {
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
                post_app_message(
                    hwnd,
                    AppMessage::DisconnectNetworkDriveRequested {
                        letter,
                        force: false,
                        expected: None,
                    },
                );
            }
            None => Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-disconnect-no-drive")),
            ),
        }
    }

    /// `letter:` のネットワーク接続を切る。**切断の唯一の合流点**。
    ///
    /// ネットワークドライブでなければ警告で終わる。同じ文字の切断が進行中なら知らせて終わる。
    /// 切断前に全窓の監視をその文字から放す（モジュール冒頭の 2）。実行中のジョブは止めない——その
    /// ジョブがこれから `letter:` のパスで開く項目は失敗し、ジョブの失敗として報告される。
    ///
    /// `expected` は利用者が確認した接続先（強制切断の確認を経たときだけ `Some`）。今の接続先が
    /// それと違えば切らない。どの入口でも、背景で切る直前にここで控えた接続先と照合し直す
    /// （[`network_drive::disconnect`]）——待ちの間に割り当て直されても別の共有を切らない。
    pub fn disconnect(
        state: &mut WindowState,
        hwnd: HWND,
        letter: char,
        force: bool,
        expected: Option<&str>,
    ) {
        let letter = letter.to_ascii_uppercase();
        let label = format!("{letter}:");
        let remote = match network_drive::drive_connection(letter) {
            DriveConnection::Connected(remote) | DriveConnection::Unavailable(remote) => remote,
            DriveConnection::NotNetwork => {
                Self::toast(
                    state,
                    ToastOptions::warning(crate::fl!(
                        "toast-disconnect-not-network",
                        drive = label.as_str()
                    )),
                );
                return;
            }
        };
        if let Some(expected) = expected
            && !network_drive::same_remote(expected, &remote)
        {
            log::warn!("disconnect of {label} skipped: remote changed ({expected} -> {remote})");
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!(
                    "toast-disconnect-network-drive-changed",
                    drive = label.as_str()
                )),
            );
            return;
        }

        // 取り外しと同じ「監視を張らない文字」の印を立てる（二重要求も弾く）。ネットワーク
        // ドライブは取り外し可能と判定されないので、印が付くのはこの 1 文字だけ。
        let Some(letters) = removable_drives::begin_ejecting(letter) else {
            Self::toast(
                state,
                ToastOptions::info(crate::fl!(
                    "toast-disconnect-network-drive-busy",
                    drive = label.as_str()
                )),
            );
            return;
        };

        log::info!("disconnect of {label} ({remote}) requested (force: {force})");

        // 全窓の監視を張り直して、NextFiler 自身のハンドルをこの文字から放す。タブの据え直しは
        // 待たない——ツリーの監視はドライブの増減が無いと張り直されず、一覧の監視は据え直し先の
        // 列挙が終わるまで残るので、据え直しでは切断の時点でハンドルが閉じている保証が無い。
        EjectController::reapply_everywhere(state, hwnd, false);

        // HWND は `Send` でないので整数で運ぶ（`EjectController::start` と同じ）。用途は完了時の
        // 宛先の引き直し（`alive_or_primary`）と `PostMessage` だけ。
        let origin = hwnd.0 as isize;
        let finished_remote = remote.clone();
        let spawned = std::thread::Builder::new()
            .name("nf-net-disconnect".to_string())
            .spawn(move || {
                // 監視スレッドの `Drop` は終了を待たないため、ハンドルが遅れて閉じる。
                std::thread::sleep(SETTLE);
                let result = network_drive::disconnect(letter, force, &finished_remote);
                let preferred = HWND(origin as *mut _);
                if let Some(target) = window_registry::alive_or_primary(preferred) {
                    post_app_message(
                        target,
                        AppMessage::NetworkDriveDisconnectFinished {
                            letter,
                            remote: finished_remote,
                            force,
                            result,
                        },
                    );
                }
            })
            .is_ok();
        if !spawned {
            removable_drives::end_ejecting(&letters);
            EjectController::reapply_everywhere(state, hwnd, true);
            Self::toast(
                state,
                ToastOptions::error(crate::fl!(
                    "toast-disconnect-network-drive-failed",
                    drive = label.as_str(),
                    code = "-"
                )),
            );
            DriveMountController::drives_changed_everywhere(state, hwnd);
        }
    }

    /// 切断の結果を受けて、利用者へ知らせる（`AppMessage::NetworkDriveDisconnectFinished`）。
    ///
    /// 成功なら、その文字を開いていたタブを全窓で UNC 側の同じ場所へ据え直す（ドライブ表示の
    /// 再同期も兼ねる。「取り外し中」の印は文字が消えた再同期で外れる）。失敗なら印を外して
    /// 全窓の監視を戻し、ドライブ表示を再同期する。開いているファイルによる拒否（`force` で
    /// ないとき）は、トーストでなく強制切断の確認へ進む。
    pub fn on_disconnect_finished(
        state: &mut WindowState,
        hwnd: HWND,
        letter: char,
        remote: String,
        force: bool,
        result: Result<(), DisconnectError>,
    ) {
        let label = format!("{letter}:");
        match &result {
            Ok(()) => {
                log::info!("disconnected {label} ({remote})");
                // 切断の後で据え直す（失敗したときにタブを動かさない）。
                let target = PathBuf::from(&remote);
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
                DriveMountController::on_unmounted(state, hwnd, letter, target);
            }
            Err(error) => {
                log::warn!("disconnect of {label} ({remote}) failed: {error:?}");
                // 監視を外していた間の変更は届いていないので、張り直しと併せて取り込み直す。
                removable_drives::end_ejecting(&[letter]);
                EjectController::reapply_everywhere(state, hwnd, true);
                DriveMountController::drives_changed_everywhere(state, hwnd);
            }
        }
        match disconnect_step(&result, force) {
            DisconnectStep::Toast(outcome) => {
                let code = match &result {
                    Err(DisconnectError::Other(code)) => code.to_string(),
                    Err(DisconnectError::OpenFiles) => "2401".to_string(),
                    Err(DisconnectError::InUse) => "2404".to_string(),
                    Err(DisconnectError::NotConnected) => "2250".to_string(),
                    Err(DisconnectError::RemoteChanged) => String::new(),
                    Ok(()) => String::new(),
                };
                let message = disconnect_message(outcome.message_key(), &label, &remote, &code);
                Self::toast(state, outcome.level.options(message));
            }
            DisconnectStep::ConfirmForce => {
                // 確認は投函して開く（ここは `&mut WindowState` を握っている）。
                post_app_message(
                    hwnd,
                    AppMessage::ShowModalDialog(ModalDialogKind::ConfirmForceDisconnect {
                        letter,
                        remote,
                    }),
                );
            }
        }
    }

    /// 強制切断の確認を出し、承諾なら `force = true` で切断を要求し直す
    /// （`ModalDialogKind::ConfirmForceDisconnect` の配送先）。
    ///
    /// 借用は 3 区間。確認の前後で `WindowState` を要るのは確認ダイアログの取得だけで、答えは
    /// 投函で続きへつなぐ（再要求は他の入口と同じ `DisconnectNetworkDriveRequested`）。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn confirm_force_disconnect(window: HWND, letter: char, remote: &str) {
        use super::popup_host;

        // 区間 1。
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // 区間 2: 借用ゼロ。
        let label = format!("{letter}:");
        let confirmed = dialog_service.show_confirm_dialog(
            Some(window),
            &crate::fl!("confirm-force-disconnect-title"),
            &crate::fl!(
                "confirm-force-disconnect-body",
                drive = label.as_str(),
                path = remote
            ),
        );
        // 区間 3。
        if confirmed {
            post_app_message(
                window,
                AppMessage::DisconnectNetworkDriveRequested {
                    letter,
                    force: true,
                    // 確認した共有に結び付ける。確認中に割り当て直されたら切らない。
                    expected: Some(remote.to_string()),
                },
            );
        }
    }

    fn toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}

/// 切断の結果の次の一手。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisconnectStep {
    /// トーストで知らせて終わる。
    Toast(Outcome),
    /// 強制切断の確認へ進む。
    ConfirmForce,
}

/// 切断の結果 → 次の一手の対応（純関数）。
///
/// 確認へ進むのは「開いているファイルがあって、まだ強制していない」ときだけ。強制しても
/// 拒否されたなら確認を繰り返さず失敗として知らせる。
fn disconnect_step(result: &Result<(), DisconnectError>, force: bool) -> DisconnectStep {
    match result {
        Ok(()) => DisconnectStep::Toast(Outcome::new(
            "toast-disconnect-network-drive-done",
            Level::Success,
        )),
        Err(DisconnectError::NotConnected) => DisconnectStep::Toast(Outcome::new(
            "toast-disconnect-network-drive-not-connected",
            Level::Info,
        )),
        Err(DisconnectError::OpenFiles) if !force => DisconnectStep::ConfirmForce,
        Err(DisconnectError::RemoteChanged) => DisconnectStep::Toast(Outcome::new(
            "toast-disconnect-network-drive-changed",
            Level::Warning,
        )),
        Err(DisconnectError::InUse) => DisconnectStep::Toast(Outcome::new(
            "toast-disconnect-network-drive-in-use",
            Level::Warning,
        )),
        Err(DisconnectError::OpenFiles | DisconnectError::Other(_)) => DisconnectStep::Toast(
            Outcome::new("toast-disconnect-network-drive-failed", Level::Error),
        ),
    }
}

/// 文言キーを本文へ（`fl!` はリテラルのキーしか取らないため、キーごとに書き分ける）。
/// `code` を使うのは失敗だけ。
fn disconnect_message(key: &str, drive: &str, path: &str, code: &str) -> String {
    match key {
        "toast-disconnect-network-drive-done" => {
            crate::fl!(
                "toast-disconnect-network-drive-done",
                drive = drive,
                path = path
            )
        }
        "toast-disconnect-network-drive-not-connected" => {
            crate::fl!("toast-disconnect-network-drive-not-connected")
        }
        "toast-disconnect-network-drive-in-use" => {
            crate::fl!("toast-disconnect-network-drive-in-use")
        }
        "toast-disconnect-network-drive-changed" => {
            crate::fl!("toast-disconnect-network-drive-changed", drive = drive)
        }
        _ => crate::fl!(
            "toast-disconnect-network-drive-failed",
            drive = drive,
            code = code
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 切断に失敗したら「取り外し中」の印を外して監視を戻す。外し忘れると、その文字は以後ずっと
    /// 自動更新されない。二重要求は印で弾かれる（同じ文字へ切断が二重に走らない）。
    ///
    /// プロセス全体の状態を使うので、他のテスト（取り外しは R/S/T/U、監視は Q）と重ならない V を使う。
    #[test]
    fn failed_disconnect_releases_the_watch_exclusion() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use std::path::Path;
        let mut state = create_test_state();
        let hwnd = HWND(std::ptr::null_mut());

        assert_eq!(removable_drives::begin_ejecting('V'), Some(vec!['V']));
        let refused = removable_drives::begin_ejecting('V').is_none();
        NetworkDriveController::on_disconnect_finished(
            &mut state,
            hwnd,
            'V',
            r"\\srv\share".to_string(),
            true,
            Err(DisconnectError::OpenFiles),
        );
        let released = !removable_drives::is_ejecting_path(Path::new(r"V:\a"));
        removable_drives::end_ejecting(&['V']);

        assert!(refused, "切断中の文字への二重要求は弾く");
        assert!(released, "失敗したら監視の除外を外す");
    }

    fn toast_of(step: DisconnectStep) -> Outcome {
        match step {
            DisconnectStep::Toast(outcome) => outcome,
            DisconnectStep::ConfirmForce => panic!("トーストのはずが確認へ進んだ"),
        }
    }

    /// 開いているファイルによる拒否は、まだ強制していないときだけ確認へ進む。強制しても拒否
    /// されたなら確認を繰り返さず失敗として知らせる（無限に確認が出ない）。
    #[test]
    fn open_files_goes_to_confirmation_only_before_forcing() {
        assert_eq!(
            disconnect_step(&Err(DisconnectError::OpenFiles), false),
            DisconnectStep::ConfirmForce
        );
        let forced = toast_of(disconnect_step(&Err(DisconnectError::OpenFiles), true));
        assert_eq!(
            forced.message_key(),
            "toast-disconnect-network-drive-failed"
        );
        assert_eq!(forced.level, Level::Error);
    }

    /// 結果ごとの文言と重さ。「接続が無い」は既に望みの状態なので info、使用中は利用者が
    /// 直せるので warning。
    #[test]
    fn outcomes_map_to_their_toasts() {
        let check = |result: Result<(), DisconnectError>, key: &str, level: Level| {
            let outcome = toast_of(disconnect_step(&result, false));
            assert_eq!(outcome.message_key(), key);
            assert_eq!(outcome.level, level, "{key}");
        };
        check(
            Ok(()),
            "toast-disconnect-network-drive-done",
            Level::Success,
        );
        check(
            Err(DisconnectError::NotConnected),
            "toast-disconnect-network-drive-not-connected",
            Level::Info,
        );
        check(
            Err(DisconnectError::InUse),
            "toast-disconnect-network-drive-in-use",
            Level::Warning,
        );
        check(
            Err(DisconnectError::Other(5)),
            "toast-disconnect-network-drive-failed",
            Level::Error,
        );
        // 割り当て直されていて切らなかった。強制していても確認へは戻さない（PR#2557 P2）。
        check(
            Err(DisconnectError::RemoteChanged),
            "toast-disconnect-network-drive-changed",
            Level::Warning,
        );
        assert!(matches!(
            disconnect_step(&Err(DisconnectError::RemoteChanged), true),
            DisconnectStep::Toast(_)
        ));
    }
}
