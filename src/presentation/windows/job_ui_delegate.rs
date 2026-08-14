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
