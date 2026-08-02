use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use crate::infrastructure::local_filesystem::win32_error_codes;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::{
    Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{
            IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
            SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
        },
    },
    core::{HRESULT, PCWSTR, Ref, Result, implement},
};

struct SinkState {
    total_items: usize,
    processed_items: usize,
    current_item_name: String,
}

/// ネイティブ copy/move で実宛先を捕捉する設定（#560）。
///
/// `captured` は成功した PostCopy/PostMove ごとに `(src, 実宛先)` を貯める共有バッファ。
/// トップレベルの絞り込みと src 照合（短縮名↔長形のロングパス正規化を含む）は transfer 側が行う。
pub struct TransferCapture {
    pub captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>>,
}

#[implement(IFileOperationProgressSink)]
pub struct ProgressSink {
    cancellation_token: Option<*const AtomicBool>,
    progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
    state: RefCell<SinkState>,
    capture: Option<TransferCapture>,
    /// 転送対象の実バイト総量（分かっている場合のみ, #904）。
    job_total_bytes: Option<u64>,
}

impl ProgressSink {
    pub fn new(
        cancellation_token: Option<*const AtomicBool>,
        progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> Self {
        Self::with_capture(cancellation_token, progress_callback, None, None)
    }

    pub fn with_capture(
        cancellation_token: Option<*const AtomicBool>,
        progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
        capture: Option<TransferCapture>,
        job_total_bytes: Option<u64>,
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
            job_total_bytes,
        }
    }

    /// PostCopyItem/PostMoveItem 共通: 成功イベントの `(src, 実宛先)` を捕捉する。
    /// トップレベル絞り込みは transfer 側が src 照合で行う（ここでは全件貯める）。
    fn capture_event(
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
        let dest_path = Self::get_item_name(new_item);
        if src_path.is_empty() || dest_path.is_empty() {
            return;
        }
        cap.captured
            .borrow_mut()
            .push((PathBuf::from(src_path), PathBuf::from(dest_path)));
    }

    /// PostDeleteItem 用: 成功削除の `(元パス, ごみ箱内パス)` を捕捉する（#563）。
    /// 元パスは `SIGDN_FILESYSPATH`、ごみ箱内アイテムは `restore_items` が再パースして
    /// undelete verb を実行できる `SIGDN_DESKTOPABSOLUTEPARSING`（ごみ箱内の正規パース名）で取得する。
    /// トップレベル絞り込みは crud 側が元パスの照合で行う（ここでは全件貯める）。
    fn capture_delete(
        &self,
        src_item: windows::core::Result<&IShellItem>,
        trash_item: windows::core::Result<&IShellItem>,
        hr: HRESULT,
    ) {
        let Some(cap) = &self.capture else { return };
        if hr.is_err() {
            return;
        }
        let src_path = Self::get_item_name(src_item);
        let trash_path = Self::get_display_name_of(trash_item, SIGDN_DESKTOPABSOLUTEPARSING);
        if src_path.is_empty() || trash_path.is_empty() {
            return;
        }
        cap.captured
            .borrow_mut()
            .push((PathBuf::from(src_path), PathBuf::from(trash_path)));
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

    /// 進捗を 1 件分マージして通知する。
    ///
    /// `work_total` / `work_done` は `UpdateProgress` の作業単位（`None` は「今回は
    /// 更新しない」＝Pre\*Item のようにファイル名だけが分かる通知）。`item_name` も同様。
    fn notify_progress(
        &self,
        work_total: Option<usize>,
        work_done: Option<usize>,
        item_name: Option<String>,
    ) {
        let (total, processed, name) = {
            let mut state = self.state.borrow_mut();
            if let Some(t) = work_total.filter(|t| *t > 0) {
                state.total_items = t;
            }
            if let Some(d) = work_done {
                state.processed_items = d;
            }
            if let Some(n) = item_name.filter(|n| !n.is_empty()) {
                state.current_item_name = n;
            }
            (
                state.total_items,
                state.processed_items,
                state.current_item_name.clone(),
            )
        };

        if let Some(cb_ptr) = self.progress_callback {
            let cb = unsafe { &*cb_ptr };
            let (total_bytes, processed_bytes, byte_scope) = self.bytes_for(total, processed);
            cb(ProgressInfo {
                total_items: total,
                processed_items: processed,
                total_bytes,
                processed_bytes,
                current_item_name: name,
                byte_scope,
            });
        }
    }

    /// 作業単位の進み具合を実バイト量へ写す（#904）。
    ///
    /// `IFileOperation` はバイト数を教えてくれないが、`UpdateProgress` の作業単位は
    /// **バイトに比例する**（実測: 1 単位 = 32 KiB ＋ ファイルあたり 2 単位の固定費）。
    /// そこで単位そのものではなく **比率**を実バイト総量へ掛け戻す。比率を使うので
    /// 32 KiB という粒度に依存せず、固定費のぶんだけ途中経過が僅かに先行するだけで済む。
    ///
    /// 総バイト量が分からない転送（フォルダーを含む場合。再帰走査が要る）は `0` を返し、
    /// 従来どおりバイト進捗なしとして扱う。
    fn bytes_for(&self, work_total: usize, work_done: usize) -> (u64, u64, ByteProgressScope) {
        match self.job_total_bytes {
            Some(total_bytes) if work_total > 0 => {
                let done = (total_bytes as u128 * work_done.min(work_total) as u128
                    / work_total as u128) as u64;
                (total_bytes, done, ByteProgressScope::Job)
            }
            _ => (0, 0, ByteProgressScope::Item),
        }
    }

    // ファイルシステムパス（`SIGDN_FILESYSPATH`）を取得するヘルパー
    fn get_item_name(item: windows::core::Result<&IShellItem>) -> String {
        Self::get_display_name_of(item, SIGDN_FILESYSPATH)
    }

    /// 指定した `SIGDN` 形式でアイテムの表示名を取得する。ごみ箱内アイテムは
    /// `SIGDN_FILESYSPATH` が空を返すことがあるため、復元用には parsing 名を使う（#563）。
    fn get_display_name_of(
        item: windows::core::Result<&IShellItem>,
        kind: windows::Win32::UI::Shell::SIGDN,
    ) -> String {
        if let Ok(item) = item
            && let Ok(name_pwstr) = unsafe { item.GetDisplayName(kind) }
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
        self.notify_progress(None, None, Some(ProgressSink::get_item_name(psiitem.ok())));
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
        self.capture_event(psiitem.ok(), psinewlycreated.ok(), hrmove);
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
        self.notify_progress(None, None, Some(ProgressSink::get_item_name(psiitem.ok())));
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
        self.capture_event(psiitem.ok(), psinewlycreated.ok(), hrcopy);
        self.check_cancel()
    }

    fn PreDeleteItem(&self, _dwflags: u32, psiitem: Ref<'_, IShellItem>) -> Result<()> {
        self.check_cancel()?;
        self.notify_progress(None, None, Some(ProgressSink::get_item_name(psiitem.ok())));
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        hrdelete: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        // ごみ箱送りで作られた新パス（`psinewlycreated`）を捕捉する（Delete の Undo, #563）。
        self.capture_delete(psiitem.ok(), psinewlycreated.ok(), hrdelete);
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
        self.notify_progress(Some(iworktotal as usize), Some(iworksofar as usize), None);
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
