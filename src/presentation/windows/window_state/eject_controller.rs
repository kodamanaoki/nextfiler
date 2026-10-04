//! ドライブの安全な取り外し（#1495）。
//!
//! 取り外しの入口（コマンド、ドライブバー、ツリー）はすべて [`EjectController::start`] 1 点に
//! 合流する。デバイスの列挙・取り外し要求（`infrastructure::device_eject`）はブロックしうる
//! I/O なので**背景スレッドでしか呼ばない**。UI スレッドが読むのは、背景が書いた判定結果の
//! キャッシュ（`application::removable_drives`）だけ。
//!
//! # 取り外しの流れ
//!
//! 1. `begin_ejecting` で「取り外し中」を立てる（二重要求を弾く）。
//! 2. 全窓の監視を張り直す。`WatchState::allows` が取り外し中のドライブ配下を除くので、
//!    NextFiler 自身が握る監視ハンドルが放される（握ったままだと自分が「使用中」で拒否させる）。
//! 3. 背景スレッドで少し待ち（監視スレッドの `Drop` は終了を待たないのでハンドルが遅れて閉じる）、
//!    取り外しを要求する。使用中の拒否は短い間隔で数回だけ再試行する。
//! 4. 結果を [`AppMessage::DriveEjectFinished`] で戻し、トーストで知らせる。
//!    成功時は「取り外し中」を残す（ドライブが消えた `WM_DEVICECHANGE` で外れる）。
//!    失敗時は外して監視を張り直す。

use super::{DirWatcherController, WindowState};
use crate::application::removable_drives;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::device_eject::{self, EjectError, EjectFailure};
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use crate::presentation::windows::window_registry;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::HWND;

/// 監視ハンドルが閉じるのを待つ間隔と、使用中の拒否を再試行する間隔。
const SETTLE: Duration = Duration::from_millis(300);
/// 使用中（`InUse`）で拒否されたときの再試行回数の上限（初回を除く）。
const MAX_RETRIES: u32 = 5;

/// 判定スレッドが走行中か。
static PROBE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
/// 走行中に再要求が来たか。終了後にもう 1 回走らせる。
static PROBE_RERUN: AtomicBool = AtomicBool::new(false);

pub struct EjectController;

impl EjectController {
    /// 取り外し可能なドライブの判定を背景で更新する。
    ///
    /// 走行中の再要求は 1 本にまとめる（走行中に来たら終了後にもう 1 回だけ走る）。
    pub fn refresh_ejectable_async() {
        if PROBE_IN_FLIGHT.swap(true, Ordering::SeqCst) {
            PROBE_RERUN.store(true, Ordering::SeqCst);
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("nf-eject-probe".to_string())
            .spawn(|| {
                loop {
                    PROBE_RERUN.store(false, Ordering::SeqCst);
                    probe_ejectable_drives();
                    if PROBE_RERUN.swap(false, Ordering::SeqCst) {
                        continue;
                    }
                    PROBE_IN_FLIGHT.store(false, Ordering::SeqCst);
                    // 印を下ろす直前に来た再要求は、走行中と見えて RERUN だけ立てて戻っている。
                    if PROBE_RERUN.swap(false, Ordering::SeqCst)
                        && !PROBE_IN_FLIGHT.swap(true, Ordering::SeqCst)
                    {
                        continue;
                    }
                    break;
                }
            })
            .is_ok();
        if !spawned {
            PROBE_IN_FLIGHT.store(false, Ordering::SeqCst);
        }
    }

    /// アクティブペインのカレントフォルダーのあるドライブの取り外しを始める（コマンドの入口）。
    /// ローカルのドライブ文字パスでなければ警告トーストで返す。
    pub fn eject_current_drive(state: &mut WindowState, hwnd: HWND) {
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
            Some(letter) => Self::start(state, hwnd, PathBuf::from(format!("{letter}:\\"))),
            None => Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-eject-no-drive")),
            ),
        }
    }

    /// `drive_root`（`E:\`）のドライブの取り外しを始める。取り外しの唯一の入口。
    pub fn start(state: &mut WindowState, hwnd: HWND, drive_root: PathBuf) {
        let Some(letter) = device_eject::drive_letter_of(&drive_root) else {
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-eject-no-drive")),
            );
            return;
        };
        let label = format!("{letter}:");
        if !removable_drives::begin_ejecting(letter) {
            Self::toast(
                state,
                ToastOptions::info(crate::fl!("toast-eject-busy", drive = label.as_str())),
            );
            return;
        }

        // NextFiler 自身の監視ハンドルを放す。先に張り直さないと自分が「使用中」で拒否させる。
        Self::reapply_everywhere(state, hwnd);

        let origin = hwnd.0 as isize;
        let root = drive_root.clone();
        let spawned = std::thread::Builder::new()
            .name("nf-eject".to_string())
            .spawn(move || {
                // 監視スレッドの `Drop` は終了を待たないため、ハンドルが遅れて閉じる。
                std::thread::sleep(SETTLE);
                let result = eject_with_retry(&root);
                let preferred = HWND(origin as *mut _);
                // 要求元の窓が閉じていれば生存窓へ戻す（結果の通知先を完了時に引き直す）。
                if let Some(target) = window_registry::alive_or_primary(preferred) {
                    post_app_message(
                        target,
                        AppMessage::DriveEjectFinished {
                            drive: root,
                            result,
                        },
                    );
                }
            })
            .is_ok();
        if !spawned {
            removable_drives::end_ejecting(letter);
            Self::reapply_everywhere(state, hwnd);
            Self::toast(
                state,
                ToastOptions::error(crate::fl!("toast-eject-failed", drive = label.as_str())),
            );
        }
    }

    /// 取り外し要求の結果を受けて、利用者へ知らせる（[`AppMessage::DriveEjectFinished`]）。
    pub fn on_finished(
        state: &mut WindowState,
        hwnd: HWND,
        drive: PathBuf,
        result: Result<(), EjectError>,
    ) {
        let letter = device_eject::drive_letter_of(&drive);
        let label = letter.map_or_else(|| drive.display().to_string(), |c| format!("{c}:"));
        let key = eject_toast_key(&result);
        match &result {
            // 成功時は「取り外し中」を残す。ドライブが消えた `WM_DEVICECHANGE` で外れる。
            Ok(()) => {}
            Err(error) => {
                if let Some(letter) = letter {
                    removable_drives::end_ejecting(letter);
                }
                Self::reapply_everywhere(state, hwnd);
                log::warn!(
                    "eject of {label} failed: {:?} (veto: {:?}, detail: {})",
                    error.failure,
                    error.veto_name,
                    error.detail
                );
            }
        }
        let name = result
            .as_ref()
            .err()
            .and_then(|e| e.veto_name.as_deref())
            .unwrap_or_default();
        let message = eject_message(key, &label, name);
        let options = if result.is_ok() {
            ToastOptions::success(message)
        } else {
            ToastOptions::error(message)
        };
        Self::toast(state, options);
    }

    /// 自窓と他窓の監視を今の方針へ張り直す。
    fn reapply_everywhere(state: &mut WindowState, hwnd: HWND) {
        DirWatcherController::reapply_watch_policy(state, hwnd);
        for other in window_registry::all() {
            if other != hwnd {
                post_app_message(other, AppMessage::ReapplyWatchPolicy);
            }
        }
    }

    fn toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}

/// 全ドライブの取り外し可否を調べてキャッシュを丸ごと置き換える（背景スレッド専用）。
fn probe_ejectable_drives() {
    let drives = match crate::infrastructure::local_filesystem::query::list_drives() {
        Ok(drives) => drives,
        Err(e) => {
            log::warn!("eject probe: list_drives failed: {e:?}");
            return;
        }
    };
    let ejectable: Vec<char> = drives
        .iter()
        .filter_map(|root| {
            let root = std::path::Path::new(root);
            let letter = device_eject::drive_letter_of(root)?;
            device_eject::is_ejectable(root).then_some(letter)
        })
        .collect();
    removable_drives::set_ejectable(ejectable);
}

/// 取り外しを要求する。使用中の拒否は短い間隔で再試行する（背景スレッド専用）。
///
/// アプリ側のハンドルが遅れて閉じる、あるいは一時的な利用（サムネイル生成など）が終わる
/// のを待てば通ることがあるため。他の分類は待っても変わらないので即返す。
fn eject_with_retry(root: &std::path::Path) -> Result<(), EjectError> {
    let mut retries = 0;
    loop {
        match device_eject::request_eject(root) {
            Err(e) if e.failure == EjectFailure::InUse && retries < MAX_RETRIES => {
                retries += 1;
                std::thread::sleep(SETTLE);
            }
            other => return other,
        }
    }
}

/// 結果に対応する i18n キー（純粋関数）。
fn eject_toast_key(result: &Result<(), EjectError>) -> &'static str {
    match result {
        Ok(()) => "toast-eject-done",
        Err(e) => match e.failure {
            EjectFailure::InUse if e.veto_name.is_some() => "toast-eject-in-use-by",
            EjectFailure::InUse => "toast-eject-in-use",
            EjectFailure::NotRemovable => "toast-eject-not-removable",
            EjectFailure::Rejected => "toast-eject-rejected",
            EjectFailure::Other => "toast-eject-failed",
        },
    }
}

/// [`eject_toast_key`] のキーから文言を作る。`fl!` はキーがリテラルでないと使えないので、
/// キーごとに展開する。
fn eject_message(key: &str, drive: &str, name: &str) -> String {
    match key {
        "toast-eject-done" => crate::fl!("toast-eject-done", drive = drive),
        "toast-eject-in-use-by" => {
            crate::fl!("toast-eject-in-use-by", drive = drive, name = name)
        }
        "toast-eject-in-use" => crate::fl!("toast-eject-in-use", drive = drive),
        "toast-eject-not-removable" => crate::fl!("toast-eject-not-removable", drive = drive),
        "toast-eject-rejected" => crate::fl!("toast-eject-rejected", drive = drive),
        _ => crate::fl!("toast-eject-failed", drive = drive),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(failure: EjectFailure, veto_name: Option<&str>) -> Result<(), EjectError> {
        Err(EjectError {
            failure,
            veto_name: veto_name.map(str::to_string),
            detail: String::new(),
        })
    }

    /// 結果ごとに出す文言が分かれる。使用中は拒否した相手が分かるときだけ名前入りを選ぶ。
    #[test]
    fn toast_key_follows_the_failure() {
        let cases = [
            (Ok(()), "toast-eject-done"),
            (
                err(EjectFailure::InUse, Some("app.exe")),
                "toast-eject-in-use-by",
            ),
            (err(EjectFailure::InUse, None), "toast-eject-in-use"),
            (
                err(EjectFailure::NotRemovable, None),
                "toast-eject-not-removable",
            ),
            (err(EjectFailure::Rejected, None), "toast-eject-rejected"),
            (err(EjectFailure::Other, None), "toast-eject-failed"),
        ];
        for (result, key) in cases {
            assert_eq!(eject_toast_key(&result), key, "{result:?}");
        }
    }
}
