use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice};
use crate::presentation::dialogs::service::DialogService;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

/// `JobUiDelegate` の Win32 実装。ワーカースレッドから上書き競合ダイアログを表示する。
///
/// ダイアログ表示は `DialogService` に委譲し、Win32 依存（親 HWND）をここへ隔離する。
/// 親ウィンドウは生成時に確定する（メインウィンドウのハンドルはアプリ生存中不変）ため、
/// `isize` で保持する。
///
/// # ここは「ワーカースレッドでモーダルループを回す」意図的な例外（#1958）
///
/// [`ask_overwrite`] / [`ask_archive_password`] は `DialogHelper::run_modal_loop` へ届くが、
/// **借用の規約（#1940 / #1942 / #1957）から外れているのではなく、そもそも対象外**——
/// `GetMessageW` は呼んだスレッドのキューしか回さないので UI スレッドの `wnd_proc` は再入せず、
/// `WindowState` は `Send` でないため借用がスレッドを越えない。`tests/common/fn_scan.rs` の
/// `without_spawned_threads` がこの境界を構造で切っている（`modal_dialog_borrow_test` の
/// `the_scanner_stops_at_thread_boundaries` が固定しているのは**切り方のほう**で、この型の経路を
/// 名指しした検査は無い。アンカーは下記のもう 1 本＝`auth_orchestrator::run_login`）。
///
/// UI スレッド以外からモーダルループを回す経路は**もう 1 本ある**——
/// `command_handler/auth_orchestrator.rs` の `run_login` が `std::thread::spawn` の中で
/// `AuthWaitDialog` を開く（親は同じくメインウィンドウ）。同じ族だが、下の 4 点は
/// **こちらでしか測っていない**。
///
/// **別スレッドが所有する親を持つダイアログ**としての振る舞いは #1958 で実機計測した
/// （書庫→ローカルの跨ぎコピーで `NextFilerOverwriteConfirmDialog` を出し、外部プロセスから
/// 観測）。UI スレッドが開くモーダル（対照は `NextFilerAboutDialog`）と**差は出ない**:
///
/// - `EnableWindow(parent, FALSE)` はスレッドを越えて効く（表示中の `IsWindowEnabled(main)` は
///   `FALSE`、閉じると `TRUE` に戻る）
/// - 入力キューは結合する。親（オーナー）が別スレッドの窓でも、UI スレッドとワーカーの
///   `GetGUIThreadInfo` は同じ `hwndActive` / `hwndFocus` を返す。z オーダーもダイアログが
///   親の手前で、閉じた後は `restore_parent_and_close` の `SetFocus(parent)` が効いて
///   フォーカスが主窓へ戻る。`AttachThreadInput` を自前で張る必要は無い
/// - 親が先に壊れる経路はある。`WM_CLOSE` は実行中ジョブを見ずに `DestroyWindow` するので
///   （`main_window/lifecycle.rs`）、順序は 2 通りに割れる:
///   **(a) 閉じてから尋ねる** — 跨ぎ転送中の進捗ダイアログはモードレスで主窓を無効化しないため、
///   ジョブ実行中に普通に閉じられる（実測: `WM_CLOSE` から 1 秒以内にプロセス終了、
///   401 件中 115 件で打ち切り、ハングなし）。ここへ届いても `CreateWindowExW` が失敗して
///   `OverwriteChoice::Cancel` / `None` に落ちるだけで、モーダルループには入らない。
///   **(b) 開いてから閉じられる** — 無効化が拒むのは利用者入力だけで投函された `WM_CLOSE` は
///   届くので、こちらも到達しうる（未計測）。結末は `run_modal_loop` の `!IsWindow(handle)` で
///   抜けて既定の `Cancel` / `None`。この型は `Arc<dyn DialogService>` と `isize` しか持たず
///   `WindowState` を触らないので、解放済みを掴むことは無い
/// - **ジョブ由来のモーダルが 2 枚同時に出ることは無い。** `JobContext::ui` を叩くのは
///   `CopyJob` / `MoveJob` / `ExtractJob` / `SyncApplyJob` の 4 つだけで、どれも `lane()` を
///   実装しない＝既定の `JobLane::Exclusive`（単一ワーカーの直列実行）だから
///
/// 一方 **UI スレッドが開くモーダルとは重なりうる**。ワーカーのモーダルが出ている間、UI スレッドは
/// 通常のメインループを回したままで、`EnableWindow(FALSE)` が拒むのは利用者入力だけ——投函済みの
/// `AppMessage` は変わらず `wnd_proc` へ配送され、そこからもう 1 枚が開く。
/// 重なった状態で内側が閉じると主窓が再有効化されて
/// しまう欠陥があったが、これは**ワーカースレッド固有ではなかった**——同じことを UI スレッド
/// 1 本で入れ子にしても起きた（#1958 で対照を実測）。原因は `run_modal_loop` の
/// `EnableWindow` が入れ子を数えないことで、#1973 で
/// [`modal_parent`](crate::presentation::dialogs::modal_parent) が親ごとに「押さえている
/// ダイアログの集合」を持つ形へ直した。ここが数えないもの（OS のモーダル）はそちらの
/// module doc にある。
///
/// [`ask_overwrite`]: JobUiDelegate::ask_overwrite
/// [`ask_archive_password`]: JobUiDelegate::ask_archive_password
pub struct Win32JobUiDelegate {
    dialog_service: Arc<dyn DialogService>,
    hwnd: isize,
}

impl Win32JobUiDelegate {
    pub fn new(dialog_service: Arc<dyn DialogService>, hwnd: HWND) -> Self {
        Self {
            dialog_service,
            hwnd: hwnd.0 as isize,
        }
    }
}

impl JobUiDelegate for Win32JobUiDelegate {
    fn ask_overwrite(&self, conflict: &ConflictInfo, multiple: bool) -> OverwriteChoice {
        if self.hwnd == 0 {
            // ウィンドウ未確定（ヘッドレス相当）なら確認できないため上書きする
            return OverwriteChoice::Overwrite;
        }
        let parent = HWND(self.hwnd as *mut _);
        // h_font に null を渡すとダイアログ側で既定フォント（Body 14px）を生成する
        self.dialog_service.show_overwrite_confirm_dialog(
            parent,
            conflict,
            HFONT(std::ptr::null_mut()),
            multiple,
        )
    }

    fn ask_archive_password(&self, archive_name: &str, retry: bool) -> Option<String> {
        if self.hwnd == 0 {
            // ウィンドウ未確定（ヘッドレス相当）なら尋ねる相手がいない。**推測しない**
            // ——上書きの既定（`Overwrite`）と違い、鍵に「無難な既定」は無い。
            return None;
        }
        let parent = HWND(self.hwnd as *mut _);
        self.dialog_service.show_archive_password_dialog(
            parent,
            archive_name,
            retry,
            HFONT(std::ptr::null_mut()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::job_ui::{ConflictInfo, ConflictSide};
    use crate::tests::mocks::MockDialogService;

    fn side(size: u64) -> ConflictSide {
        ConflictSide {
            size: Some(size),
            modified: None,
            is_dir: false,
        }
    }

    #[test]
    fn the_conflict_reaches_the_dialog_unchanged() {
        // 比較材料（#801）はワーカースレッド側で集めてダイアログまで運ぶ。ここで名前だけに
        // 落ちると、ダイアログはサイズ・更新日時の行を出せなくなる。
        let service = std::sync::Arc::new(MockDialogService::new());
        service.push_overwrite_result(OverwriteChoice::KeepBoth);
        // 中身は触らないダミーの HWND。0 でなければ「ウィンドウ確定済み」として扱われる。
        let delegate = Win32JobUiDelegate::new(service.clone(), HWND(std::ptr::dangling_mut()));

        let conflict = ConflictInfo::new("a.txt", side(10), side(20));
        assert_eq!(
            delegate.ask_overwrite(&conflict, true),
            OverwriteChoice::KeepBoth
        );

        let seen = service.overwrite_conflicts.lock().unwrap();
        assert_eq!(seen.as_slice(), &[conflict]);
    }

    /// パスワードを尋ねる要求はダイアログへそのまま届く（#1397）。
    #[test]
    fn the_archive_name_and_retry_flag_reach_the_dialog() {
        let service = std::sync::Arc::new(MockDialogService::new());
        service.push_archive_password_result(Some("hunter2".to_string()));
        let delegate = Win32JobUiDelegate::new(service.clone(), HWND(std::ptr::dangling_mut()));

        assert_eq!(
            delegate.ask_archive_password("secret.zip", true),
            Some("hunter2".to_string())
        );
        assert_eq!(
            service.archive_password_calls.lock().unwrap().as_slice(),
            &[("secret.zip".to_string(), true)]
        );
    }

    /// **ウィンドウが無ければ尋ねずに中断する**（#1397）。
    ///
    /// 上書きの既定（`Overwrite`）と違い、鍵に「無難な既定」は無い。空文字を返して先へ
    /// 進めると、暗号化書庫を鍵なしで開こうとして失敗する経路が余計に 1 往復増える。
    #[test]
    fn a_missing_window_never_asks_for_a_password() {
        let service = std::sync::Arc::new(MockDialogService::new());
        service.push_archive_password_result(Some("never used".to_string()));
        let delegate = Win32JobUiDelegate::new(service.clone(), HWND(std::ptr::null_mut()));

        assert_eq!(delegate.ask_archive_password("secret.zip", false), None);
        assert!(service.archive_password_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_missing_window_overwrites_without_asking() {
        // HWND 未確定（ヘッドレス相当）では尋ねる相手がいないので、ダイアログは開かない。
        let service = std::sync::Arc::new(MockDialogService::new());
        let delegate = Win32JobUiDelegate::new(service.clone(), HWND(std::ptr::null_mut()));

        assert_eq!(
            delegate.ask_overwrite(&ConflictInfo::named("a.txt"), true),
            OverwriteChoice::Overwrite
        );
        assert!(service.overwrite_conflicts.lock().unwrap().is_empty());
    }
}
