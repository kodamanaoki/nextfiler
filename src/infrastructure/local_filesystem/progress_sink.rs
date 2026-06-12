use crate::domain::file_system::ProgressInfo;
use crate::infrastructure::local_filesystem::win32_error_codes;
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::{
    Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{
            IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
            SIGDN_FILESYSPATH,
        },
    },
    core::{HRESULT, PCWSTR, Ref, Result, implement},
};

struct SinkState {
    total_items: usize,
    processed_items: usize,
    current_item_name: String,
}

/// ネイティブ copy/move でトップレベル項目の実宛先を捕捉する設定（#560）。
///
/// `top_level` は監視対象トップレベル src パスの小文字化文字列集合（Windows パスは
/// 大文字小文字を区別しないため小文字化して照合する）。`captured` は捕捉した
/// `(src, 実宛先)` を貯める共有バッファで、操作完了後に transfer 側が読み出す。
pub struct TransferCapture {
    pub top_level: HashSet<String>,
    pub captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>>,
}

#[implement(IFileOperationProgressSink)]
pub struct ProgressSink {
    cancellation_token: Option<*const AtomicBool>,
    progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
    state: RefCell<SinkState>,
    capture: Option<TransferCapture>,
}

impl ProgressSink {
    pub fn new(
        cancellation_token: Option<*const AtomicBool>,
        progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> Self {
        Self::with_capture(cancellation_token, progress_callback, None)
    }

    pub fn with_capture(
        cancellation_token: Option<*const AtomicBool>,
        progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
        capture: Option<TransferCapture>,
    ) -> Self {
        Self {
            cancellation_token,
            progress_callback,
            state: RefCell::new(SinkState {
                total_items: 0,
                processed_items: 0,
                current_item_name: String::new(),
            }),
            capture,
        }
    }

    /// PostCopyItem/PostMoveItem 共通: source がトップレベル監視対象なら実宛先を捕捉する。
    fn capture_top_level(
        &self,
        src_item: windows::core::Result<&IShellItem>,
        new_item: windows::core::Result<&IShellItem>,
        hr: HRESULT,
    ) {
        let Some(cap) = &self.capture else { return };
        if hr.is_err() {
            return;
        }
        let src_path = Self::get_item_name(src_item);
        if src_path.is_empty() || !cap.top_level.contains(&src_path.to_lowercase()) {
            return;
        }
        let dest_path = Self::get_item_name(new_item);
        if dest_path.is_empty() {
            return;
        }
        cap.captured
            .borrow_mut()
            .push((PathBuf::from(src_path), PathBuf::from(dest_path)));
    }

    fn check_cancel(&self) -> Result<()> {
        if let Some(token_ptr) = self.cancellation_token {
            let token = unsafe { &*token_ptr };
            if token.load(Ordering::Relaxed) {
                return Err(windows::core::Error::from(HRESULT(
                    win32_error_codes::HRESULT_USER_CANCELLED as i32,
                )));
            }
        }
        Ok(())
    }

    fn notify_progress(&self, info: ProgressInfo) {
        let (total, processed, name) = {
            let mut state = self.state.borrow_mut();
            if info.total_items > 0 {
                state.total_items = info.total_items;
            }
            if info.processed_items > 0 || (info.total_items > 0 && info.processed_items == 0) {
                state.processed_items = info.processed_items;
            }
            if !info.current_item_name.is_empty() {
                state.current_item_name = info.current_item_name;
            }
            (
                state.total_items,
                state.processed_items,
                state.current_item_name.clone(),
            )
        };

        if let Some(cb_ptr) = self.progress_callback {
            let cb = unsafe { &*cb_ptr };
            cb(ProgressInfo {
                total_items: total,
                processed_items: processed,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: name,
            });
        }
    }

    // アイテム名を取得するヘルパー
    fn get_item_name(item: windows::core::Result<&IShellItem>) -> String {
        if let Ok(item) = item
            && let Ok(name_pwstr) = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
        {
            let name = unsafe { name_pwstr.to_string().unwrap_or_default() };
            unsafe { CoTaskMemFree(Some(name_pwstr.as_ptr() as *const _)) };
            return name;
        }
        String::new()
    }
}

impl IFileOperationProgressSink_Impl for ProgressSink_Impl {
    fn StartOperations(&self) -> Result<()> {
        self.check_cancel()
    }

    fn FinishOperations(&self, _hrresult: HRESULT) -> Result<()> {
        Ok(())
    }

    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()
    }

    fn PostRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        _hrrename: HRESULT,
        _psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.check_cancel()
    }

    fn PreMoveItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()?;
        self.notify_progress(ProgressInfo {
            total_items: 0,
            processed_items: 0,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: ProgressSink::get_item_name(psiitem.ok()),
        });
        Ok(())
    }

    fn PostMoveItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        hrmove: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.capture_top_level(psiitem.ok(), psinewlycreated.ok(), hrmove);
        self.check_cancel()
    }

    fn PreCopyItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()?;
        let name = ProgressSink::get_item_name(psiitem.ok());
        self.notify_progress(ProgressInfo {
            total_items: 0,
            processed_items: 0,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: name,
        });
        Ok(())
    }

    fn PostCopyItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        hrcopy: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.capture_top_level(psiitem.ok(), psinewlycreated.ok(), hrcopy);
        self.check_cancel()
    }

    fn PreDeleteItem(&self, _dwflags: u32, psiitem: Ref<'_, IShellItem>) -> Result<()> {
        self.check_cancel()?;
        self.notify_progress(ProgressInfo {
            total_items: 0,
            processed_items: 0,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: ProgressSink::get_item_name(psiitem.ok()),
        });
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _hrdelete: HRESULT,
        _psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.check_cancel()
    }

    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()
    }

    fn PostNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        _psztemplatename: &PCWSTR,
        _dwfileattributes: u32,
        _hrnew: HRESULT,
        _psinewitem: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.check_cancel()
    }

    fn UpdateProgress(&self, iworktotal: u32, iworksofar: u32) -> Result<()> {
        self.check_cancel()?;
        // IFileOperation は PerformOperations() 開始直後に UpdateProgress(0,0) を発火する。
        // この通知は「スキャン完了前」を表す初期化コールであり、実際の進捗情報を持たない。
        // ここで PostMessage すると 100ms スロットルが更新され、直後の UpdateProgress(N,0) が
        // スロットルで破棄されてしまうため、(0,0) の場合はスキップする。
        if iworktotal == 0 && iworksofar == 0 {
            return Ok(());
        }
        self.notify_progress(ProgressInfo {
            total_items: iworktotal as usize,
            processed_items: iworksofar as usize,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: String::new(),
        });
        Ok(())
    }

    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }

    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }

    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}
