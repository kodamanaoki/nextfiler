//! ファイルドラッグ中のタブ自動切替（#1498）を受けるタブバーの `IDropTarget`。
//!
//! 帯そのものは**ドロップ先ではない**（常に `DROPEFFECT_NONE` を返す）。ここが受け持つのは
//! 「ドラッグが帯のどこを通っているか」を帯へ伝えることだけで、当たり判定・滞留の計測・切替の
//! 通知は [`event_handler`](super::event_handler) が持つ。一覧の外部ドロップ（#588）が
//! `ILVM_DRAG_OVER` で対象ビューを駆動しているのと同じ分け方で、
//!
//! - 内部ドラッグ（#589 / #597）も Explorer からのドラッグ（#588）も **OLE 経由なので同じ 1 経路**
//!   に乗る
//! - 帯側の入口が私的メッセージなので、**OLE ドラッグを合成できない実機検証でも外から駆動できる**
//!
//! という 2 つが同時に成り立つ。
//!
//! 武装するのは**ファイルのドラッグ**（`CF_HDROP` か自インスタンス由来の仮想ドラッグ #597）の
//! ときだけ。ブラウザーからのテキストドラッグのような無関係なドラッグでタブが飛ぶのを防ぐ。

use super::{NFTB_DRAG_LEAVE, NFTB_DRAG_OVER};
use std::cell::Cell;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, POINTL, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDataObject};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, IDropTargetHelper};
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
use windows::core::{Ref, implement};

/// タブバー 1 本に対応する `IDropTarget`。`RegisterDragDrop` が AddRef で保持し、
/// `RevokeDragDrop` で解放される。
#[implement(IDropTarget)]
pub(super) struct TabDropTarget {
    /// 登録先のタブバーの HWND。
    bar: HWND,
    /// OS 標準ドラッグ画像（半透明サムネイル）を描くシェルヘルパー（#590）。生成失敗時は `None`。
    ///
    /// 帯はドロップを受けないが、**委譲しないと帯の上を通っている間だけゴーストが取り残される**
    /// （一覧の上では描かれているのに帯へ入った瞬間止まる）。
    helper: Option<IDropTargetHelper>,
    /// このドラッグがファイルのドラッグか。`DragEnter` で 1 度だけ判定し、`DragLeave` / `Drop`
    /// で戻す。ファイルでなければ帯へ何も送らない＝タブは切り替わらない。
    armed: Cell<bool>,
}

impl TabDropTarget {
    pub(super) fn new(bar: HWND) -> Self {
        // OleInitialize 済みの UI スレッドで生成する。失敗しても自動切替そのものは機能する。
        let helper =
            unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok() };
        Self {
            bar,
            helper,
            armed: Cell::new(false),
        }
    }

    /// スクリーン座標の `POINTL` を帯のクライアント座標へ変換する。
    fn to_client(&self, pt: &POINTL) -> POINT {
        let mut p = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(self.bar, &mut p);
        }
        p
    }

    /// 帯へ滞留位置を伝える（武装しているときだけ）。
    fn notify_over(&self, pt: &POINTL) {
        if !self.armed.get() {
            return;
        }
        let c = self.to_client(pt);
        let packed = (((c.y as u16 as u32) << 16) | (c.x as u16 as u32)) as i32 as isize;
        unsafe {
            SendMessageW(
                self.bar,
                NFTB_DRAG_OVER,
                Some(WPARAM(0)),
                Some(LPARAM(packed)),
            );
        }
    }

    /// 帯の滞留と hover を畳む。武装を解いてから送るので、離脱・ドロップのどちらでも 1 回で済む。
    fn notify_leave(&self) {
        if !self.armed.replace(false) {
            return;
        }
        unsafe {
            SendMessageW(self.bar, NFTB_DRAG_LEAVE, None, None);
        }
    }

    /// `*pdweffect` へ効果を書き込む。`IDropTarget` のトレイトメソッドは `unsafe` にできないため、
    /// raw ポインタの参照外しはここに閉じ込める。
    fn write_effect(&self, pdweffect: *mut DROPEFFECT, effect: DROPEFFECT) {
        unsafe {
            *pdweffect = effect;
        }
    }
}

/// このドラッグがファイルのドラッグか。`CF_HDROP`（ローカル・外部）と、自インスタンス由来の
/// 仮想ドラッグ（クラウド／アーカイブ, #597）のどちらかであれば真。
fn is_file_drag(data: Option<&IDataObject>) -> bool {
    let Some(data) = data else {
        return false;
    };
    if crate::presentation::itemviews::virtual_data_object::is_own_virtual_source(data) {
        return true;
    }
    !unsafe { crate::presentation::itemviews::shell_binding::hdrop_paths(data) }.is_empty()
}

impl IDropTarget_Impl for TabDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let data: Option<&IDataObject> = pdataobj.ok().ok();
        self.armed.set(is_file_drag(data));
        self.write_effect(pdweffect, DROPEFFECT_NONE);
        self.notify_over(pt);
        if let (Some(helper), Some(data)) = (&self.helper, data) {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = helper.DragEnter(self.bar, data, &p, DROPEFFECT_NONE);
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.write_effect(pdweffect, DROPEFFECT_NONE);
        self.notify_over(pt);
        if let Some(helper) = &self.helper {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = helper.DragOver(&p, DROPEFFECT_NONE);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.notify_leave();
        if let Some(helper) = &self.helper {
            unsafe {
                let _ = helper.DragLeave();
            }
        }
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        // 帯の上で離しても何も転送しない（宛先は切り替えた先の一覧）。効果を `NONE` で返すことで
        // ソース側にも「運ばれなかった」と伝わる＝ move の元削除が起きない。
        self.write_effect(pdweffect, DROPEFFECT_NONE);
        self.notify_leave();
        if let (Some(helper), Some(data)) = (&self.helper, pdataobj.ok().ok()) {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = helper.Drop(data, &p, DROPEFFECT_NONE);
            }
        }
        Ok(())
    }
}
