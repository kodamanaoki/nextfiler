//! 選択ローカルファイルの Windows クリップボード連携（#872）。
//!
//! [`shell_binding::shell_data_object_of`](super::shell_binding::shell_data_object_of)（絶対 PIDL 経路。
//! D&D #589 と違い親フォルダーが揃っていなくてもよい）でシェル製 `IDataObject` を作り、
//! `OleSetClipboard` でクリップボードへ載せる。カットは
//! `CFSTR_PREFERREDDROPEFFECT` に `DROPEFFECT_MOVE` を積み、貼り付け側（Explorer 等）へ移動を
//! 指示する（Explorer 準拠）。ローカル FS 限定（呼び出し側が
//! [`drag_source_local_paths`](crate::presentation::windows::window_state::file_operation_controller::FileOperationController::drag_source_local_paths)
//! で保証）。
//!
//! カット表示（薄表示）の寿命は [`ClipboardCutState`] が持つ。切り取った項目の絶対パス集合を
//! 保持し、各リストモデルへ差した [`CutDecorator`] がその集合に含まれる行を薄表示にする。
//! クリップボード内容が別アプリ／自前のコピー等で変わったら `WM_CLIPBOARDUPDATE` を機に
//! [`ClipboardCutState::is_superseded`] で確認し、差し替わっていれば解除する。

use std::collections::HashSet;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{GetClipboardSequenceNumber, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_MOVE, OleSetClipboard};
use windows::core::w;

use crate::application::item_model::{ItemRoles, RowDecorator};
use crate::domain::FileItem;

/// 選択ローカルパス群をシェル製 `IDataObject` にしてクリップボードへ載せる。`cut` のとき
/// `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_MOVE` を付与する。成功で `true`、失敗で `false`。
///
/// # Safety 前提
///
/// COM/OLE 初期化済みの UI スレッドから呼ぶこと（本アプリのメインウィンドウは `OleInitialize`
/// 済み）。`shell_ui_object_of` / `OleSetClipboard` は STA COM を要求する。
pub fn set_clipboard_paths(paths: &[PathBuf], cut: bool) -> bool {
    if paths.is_empty() {
        return false;
    }
    // 親フォルダーが揃っていなくてもよい絶対 PIDL 経路を使う。`pinned://` 一覧のピンは別々の親に
    // あり得るため、単一親前提の `shell_ui_object_of`（ドラッグ元と共通）では作れない選択がある。
    let Some(data) = (unsafe { super::shell_binding::shell_data_object_of(paths) }) else {
        return false;
    };
    if cut && !set_preferred_drop_effect(&data, DROPEFFECT_MOVE) {
        // カット指示を積めなければ、移動のつもりが単なるコピーとして貼られる誤動作を避けるため
        // クリップボード投入自体を中止する。
        return false;
    }
    // OleSetClipboard はデータオブジェクトへの参照を内部保持するため、投入後にこの `data` を
    // 手放してもクリップボード内容は生き続ける（カット表示の追跡はシーケンス番号で行う）。
    unsafe { OleSetClipboard(&data) }.is_ok()
}

/// `data` に `CFSTR_PREFERREDDROPEFFECT`（=`effect`）を `SetData` する。成功で `true`。
///
/// 4 バイトの `HGLOBAL`（`DWORD` = `DROPEFFECT`）を作り、`fRelease = TRUE` で所有権をデータ
/// オブジェクトへ渡す。`SetData` が失敗したときは所有権が移らないため `HGLOBAL` を解放する。
fn set_preferred_drop_effect(data: &IDataObject, effect: DROPEFFECT) -> bool {
    let cf = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) } as u16;
    if cf == 0 {
        return false;
    }
    let Some(hglobal) = alloc_dword(effect.0) else {
        return false;
    };
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: hglobal },
        pUnkForRelease: ManuallyDrop::new(None),
    };
    // fRelease = TRUE: 成功時はデータオブジェクトが hGlobal の解放責任を持つ。
    let ok = unsafe { data.SetData(&fmt, &medium, true) }.is_ok();
    if !ok {
        // 所有権が移っていないので自分で解放する（リーク防止）。
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
    }
    ok
}

/// `DWORD` 1 個ぶんの移動可能・ゼロ初期化 `HGLOBAL` を確保し、`value` を書き込む。失敗時 `None`。
fn alloc_dword(value: u32) -> Option<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GHND, 4).ok()?;
        let p = GlobalLock(h) as *mut u32;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return None;
        }
        *p = value;
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

/// アプリ全体で 1 つの「クリップボードへ切り取り中」の表示状態（#872）。
///
/// `paths` はモデルへ差す [`CutDecorator`] と `Arc` 共有し、renderer が薄表示に使う。`cut_seq` は
/// カット投入直後のクリップボードシーケンス番号で、`WM_CLIPBOARDUPDATE` 受信時に現在値と比べて
/// 「自分のカット以降にクリップボードが差し替わったか」を判定する（別アプリのコピーや自前の
/// コピー投入で番号が進んだら解除する）。`OleIsCurrentClipboard` は windows-rs では S_OK/S_FALSE を
/// `Result` に潰してしまい両者を区別できないため、シーケンス番号方式を採る。
#[derive(Default)]
pub struct ClipboardCutState {
    /// 切り取り中のローカル絶対パス集合。空＝カット表示なし。
    paths: Arc<Mutex<HashSet<PathBuf>>>,
    /// カット投入直後のクリップボードシーケンス番号。`None` はカット表示なし。
    cut_seq: Option<u32>,
}

impl ClipboardCutState {
    pub fn new() -> Self {
        Self::default()
    }

    /// モデル構築（`build_list_model`）時に [`CutDecorator`] へ差す共有ハンドルを返す。
    pub fn decorator(&self) -> CutDecorator {
        CutDecorator {
            paths: self.paths.clone(),
        }
    }

    /// カット表示中の項目があるか。
    pub fn is_active(&self) -> bool {
        self.cut_seq.is_some()
    }

    /// 切り取り集合を `paths` に設定し、そのときのクリップボードシーケンス番号を記録する。
    /// `OleSetClipboard` 成功の**直後**に呼ぶこと（記録する番号が自分のカット投入後の値になる）。
    pub fn mark_cut(&mut self, paths: &[PathBuf]) {
        {
            let mut set = self.paths.lock().unwrap();
            set.clear();
            set.extend(paths.iter().cloned());
        }
        self.cut_seq = Some(unsafe { GetClipboardSequenceNumber() });
    }

    /// カット表示を解除する（集合を空にしシーケンス番号を忘れる）。表示状態が変わったら `true`。
    pub fn clear(&mut self) -> bool {
        let had_seq = self.cut_seq.take().is_some();
        let mut set = self.paths.lock().unwrap();
        let was_nonempty = !set.is_empty();
        set.clear();
        had_seq || was_nonempty
    }

    /// 自分のカット投入以降にクリップボードが差し替わったか。カット中でなければ `false`。
    ///
    /// `WM_CLIPBOARDUPDATE` は自前の `OleSetClipboard` でも飛ぶが、そのときは記録済み番号と現在値が
    /// 一致するため `false`（解除しない）。別アプリのコピーや自前のコピー投入で番号が進むと `true`。
    pub fn is_superseded(&self) -> bool {
        match self.cut_seq {
            Some(seq) => (unsafe { GetClipboardSequenceNumber() }) != seq,
            None => false,
        }
    }
}

/// 切り取り中パス集合を参照して該当行を薄表示にする [`RowDecorator`]（#872）。
///
/// [`ClipboardCutState`] と `Arc` 共有した集合を読むだけの軽量な装飾で、`data()`（可視行ごと・
/// 再描画ごと）から呼ばれても問題ない。集合が空なら常に無装飾＝現行描画と一致する。
#[derive(Clone)]
pub struct CutDecorator {
    paths: Arc<Mutex<HashSet<PathBuf>>>,
}

impl CutDecorator {
    /// この行のパスが切り取り中か。
    fn is_cut(&self, path: &Path) -> bool {
        let set = self.paths.lock().unwrap();
        !set.is_empty() && set.contains(path)
    }
}

impl RowDecorator for CutDecorator {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
        if self.is_cut(&item.path) {
            roles.dimmed = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;

    fn file(path: &str) -> FileItem {
        FileItem::new(
            path.rsplit(['\\', '/']).next().unwrap_or(path).to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn dimmed(dec: &CutDecorator, path: &str) -> bool {
        let mut roles = ItemRoles::default();
        dec.decorate(&file(path), &mut roles);
        roles.dimmed
    }

    #[test]
    fn default_state_is_inactive_and_never_dims() {
        let state = ClipboardCutState::new();
        assert!(!state.is_active());
        // 集合が空なら、どのパスも薄表示にしない（＝現行描画と一致）。
        assert!(!dimmed(&state.decorator(), "C:\\a.txt"));
    }

    #[test]
    fn mark_cut_dims_only_cut_paths() {
        let mut state = ClipboardCutState::new();
        state.mark_cut(&[
            PathBuf::from("C:\\dir\\a.txt"),
            PathBuf::from("C:\\dir\\b.txt"),
        ]);
        assert!(state.is_active());
        let dec = state.decorator();
        // 切り取り集合に含まれるパスだけ薄表示。
        assert!(dimmed(&dec, "C:\\dir\\a.txt"));
        assert!(dimmed(&dec, "C:\\dir\\b.txt"));
        // 含まれないパスは無装飾。
        assert!(!dimmed(&dec, "C:\\dir\\c.txt"));
    }

    #[test]
    fn clear_removes_dim_and_deactivates() {
        let mut state = ClipboardCutState::new();
        state.mark_cut(&[PathBuf::from("C:\\dir\\a.txt")]);
        // 既存モデルへ差した装飾ハンドルは、clear 後に同じ集合を見て薄表示をやめる（Arc 共有）。
        let dec = state.decorator();
        assert!(dimmed(&dec, "C:\\dir\\a.txt"));

        let changed = state.clear();
        assert!(changed, "カット中からの clear は表示状態を変える");
        assert!(!state.is_active());
        assert!(!dimmed(&dec, "C:\\dir\\a.txt"));

        // 既に無装飾なら clear は何も変えない。
        assert!(!state.clear());
    }

    #[test]
    fn re_marking_replaces_previous_cut_set() {
        let mut state = ClipboardCutState::new();
        state.mark_cut(&[PathBuf::from("C:\\dir\\a.txt")]);
        state.mark_cut(&[PathBuf::from("C:\\dir\\b.txt")]);
        let dec = state.decorator();
        // 旧集合は置き換わる。
        assert!(!dimmed(&dec, "C:\\dir\\a.txt"));
        assert!(dimmed(&dec, "C:\\dir\\b.txt"));
    }
}
