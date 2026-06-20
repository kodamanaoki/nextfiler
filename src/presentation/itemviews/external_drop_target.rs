//! 外部（Explorer 等）→ Nextfiler ドロップ（#588）。
//!
//! 各アイテムビュー（リストペイン／ツリー）の HWND に `RegisterDragDrop` で登録する
//! `IDropTarget` 実装。`CF_HDROP` で渡されるローカルパス群を、宛先ビュー上の座標から解決した
//! ディレクトリへコピー／移動する。可否判定・転送投入は
//! [`FileOperationController`](crate::presentation::windows::window_state::FileOperationController)
//! に委譲し、内部 D&D（#587）と同じ門番（`evaluate_drop`）・合流（`submit_transfer`）に乗せる。
//!
//! ハイライト表示は内部 D&D と同じ私的メッセージ（`ILVM_DRAG_OVER` / `ILVM_DRAG_LEAVE`）を
//! 対象ビューへ送って駆動する。ドラッグ中のカーソルは OLE 既定（返した `DROPEFFECT` に追従して
//! コピー／移動／禁止が自動表示される）に委ねるため、自前のカーソル制御は行わない。

use crate::presentation::components::specs::{DropEffectKind, PendingDrop};
use crate::presentation::itemviews::item_list_view::{
    send_external_drag_leave, send_external_drag_over,
};
use crate::presentation::windows::window_state::{FileOperationController, WindowState};
use std::cell::RefCell;
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    IDropTarget, IDropTarget_Impl, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::{
    MK_CONTROL, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS,
};
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, DragQueryFileW, HDROP, IDropTargetHelper};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetParent, GetWindowLongPtrW};
use windows::core::{Ref, implement};

/// アイテムビュー 1 つに対応する `IDropTarget`。`RegisterDragDrop` が AddRef で保持し、
/// `RevokeDragDrop` で解放される。`paths` は `DragEnter` で抽出した `CF_HDROP` のキャッシュ
/// （`DragOver` 毎の再抽出を避ける）。
#[implement(IDropTarget)]
pub struct ExternalDropTarget {
    /// 登録先（ドロップを受ける）ビューの HWND。
    view: HWND,
    /// ドラッグ中のソースパス群（`CF_HDROP` 由来。非ファイルドラッグ時は空）。
    paths: RefCell<Vec<PathBuf>>,
    /// OS 標準ドラッグ画像（半透明サムネイル）の描画を担うシェルヘルパー（#590）。生成失敗時は
    /// `None`（画像なしで動作する）。ソース側（Explorer や Nextfiler の `IDragSourceHelper`）が
    /// `IDataObject` に仕込んだ画像ビットを、`DragEnter`/`Over`/`Leave`/`Drop` の委譲で OS に
    /// 描かせる。
    helper: Option<IDropTargetHelper>,
    /// このドラッグが右ボタンドラッグか（#590）。`DragEnter`/`DragOver` の `grfKeyState` に
    /// `MK_RBUTTON` を見たら立てる。`Drop` でこれが立っていればコピー/移動/ショートカットのメニューを
    /// 出す。`DragLeave`/`Drop` 完了で false へ戻す。
    right_drag: std::cell::Cell<bool>,
    /// このドラッグが「Nextfiler 自身が起こした仮想ファイルドラッグ」（クラウド/アーカイブ→外部,
    /// #597）か。`CF_HDROP` が無く実体パスを持たないため、内部ペインへのドロップ時はソースを
    /// アクティブペインの選択として `handle_internal_drop`（クロス FS 転送）へ合流させる。
    virtual_drag: std::cell::Cell<bool>,
}

impl ExternalDropTarget {
    pub fn new(view: HWND) -> Self {
        // OleInitialize 済みの UI スレッドで生成する。失敗しても D&D 自体は機能する。
        let helper =
            unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok() };
        Self {
            view,
            paths: RefCell::new(Vec::new()),
            helper,
            right_drag: std::cell::Cell::new(false),
            virtual_drag: std::cell::Cell::new(false),
        }
    }

    /// 親（メインウィンドウ）の `WindowState` を `GWLP_USERDATA` 経由で取り出し、親 HWND と
    /// 共にクロージャへ渡す。内部 D&D の `drop_effect_for` と同じアクセス経路。親 HWND は
    /// 転送完了メッセージの送信先（`submit_transfer` の `window`）として使う。
    fn with_state<R>(&self, f: impl FnOnce(HWND, &mut WindowState) -> R) -> Option<R> {
        unsafe {
            let parent = GetParent(self.view).ok()?;
            let state = (GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut WindowState).as_mut()?;
            Some(f(parent, state))
        }
    }

    /// `*pdweffect` へ効果を書き込む。`IDropTarget` のトレイトメソッドは `unsafe` にできない
    /// ため、raw ポインタの参照外しはこの private ヘルパーに閉じ込める。
    fn write_effect(&self, pdweffect: *mut DROPEFFECT, effect: DROPEFFECT) {
        unsafe {
            *pdweffect = effect;
        }
    }

    /// 自インスタンス由来の仮想ドラッグ（#597）の内部ドロップを確定する。ソース＝アクティブペインの
    /// 選択、宛先＝ドロップ座標のターゲット。効果は左ドラッグなら修飾キー、右ドラッグならドロップ時
    /// メニューで決め、`handle_internal_drop`（クロス FS 転送）へ合流する。投入したら `true`。
    fn submit_virtual_internal_drop(
        &self,
        client: POINT,
        pt: &POINTL,
        right: bool,
        ctrl: bool,
        shift: bool,
    ) -> bool {
        let effect: Option<DropEffectKind> = if right {
            let allow_link = self
                .with_state(|_p, state| {
                    FileOperationController::drop_effect_at(
                        state, self.view, client.x, client.y, true, true,
                    )
                    .is_some()
                })
                .unwrap_or(false);
            unsafe { GetParent(self.view) }
                .ok()
                .and_then(|p| FileOperationController::show_drop_menu(p, pt.x, pt.y, allow_link))
        } else {
            // 修飾キーから内部 D&D と同じ判定（可否・既定 move/copy を含む）で効果を求める。
            self.with_state(|_p, state| {
                FileOperationController::drop_effect_at(
                    state, self.view, client.x, client.y, ctrl, shift,
                )
            })
            .flatten()
        };
        let Some(effect) = effect else {
            return false;
        };
        self.with_state(|parent, state| {
            let drop = PendingDrop {
                target: self.view,
                x: client.x,
                y: client.y,
                effect,
            };
            FileOperationController::handle_internal_drop(state, parent, drop);
        })
        .is_some()
    }

    /// スクリーン座標の `POINTL` を、登録先ビューのクライアント座標へ変換する。
    fn to_client(&self, pt: &POINTL) -> POINT {
        let mut p = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(self.view, &mut p);
        }
        p
    }

    /// 現在のキャッシュ済みパスと座標・修飾キーから実ドロップ効果を求め、`*pdweffect` と
    /// ハイライトを更新する。`DragEnter` / `DragOver` 共通。書き込んだ効果を返す
    /// （`IDropTargetHelper` へ渡す）。
    fn update_effect(
        &self,
        key_state: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> DROPEFFECT {
        let ctrl = key_state.0 & MK_CONTROL.0 != 0;
        let shift = key_state.0 & MK_SHIFT.0 != 0;
        // 右ボタンドラッグはドラッグ中ずっと MK_RBUTTON が立つ。一度見たら Drop まで保持する。
        if key_state.0 & MK_RBUTTON.0 != 0 {
            self.right_drag.set(true);
        }
        let client = self.to_client(pt);
        let virtual_drag = self.virtual_drag.get();
        let paths = self.paths.borrow();

        // 自インスタンス由来の仮想ドラッグ（#597）はソースがアクティブペインの選択。物理パスが無いため
        // `drop_effect_at`（内部 D&D と同じ active-pane ソース判定）を使う。それ以外は `CF_HDROP` の
        // ローカルパスをソースとする外部ドロップ判定。
        let effect = self.with_state(|_parent, state| {
            if virtual_drag {
                FileOperationController::drop_effect_at(
                    state, self.view, client.x, client.y, ctrl, shift,
                )
            } else {
                FileOperationController::external_drop_effect_at(
                    state, self.view, client.x, client.y, ctrl, shift, &paths,
                )
            }
        });

        // 可否に依らず毎回ドラッグ位置を対象へ通知する（不可でも端の自動スクロールを継続させるため,
        // #590）。ハイライトは可否フラグで出し分け。離脱・ドロップ時のハイライト消去は OLE の
        // `DragLeave`/`Drop` が `send_external_drag_leave` で行う。
        let (dweffect, droppable) = match effect.flatten() {
            Some(kind) => (effect_to_dropeffect(kind), true),
            None => (DROPEFFECT_NONE, false),
        };
        send_external_drag_over(self.view, client.x, client.y, droppable);
        self.write_effect(pdweffect, dweffect);
        dweffect
    }
}

/// `IDataObject` から `CF_HDROP` のローカルパス群を取り出す。非ファイルドラッグや取得失敗は空。
fn extract_hdrop_paths(data: &IDataObject) -> Vec<PathBuf> {
    let fmt = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut medium) = data.GetData(&fmt) else {
            return Vec::new();
        };
        let hdrop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let written = DragQueryFileW(hdrop, i, Some(&mut buf));
            paths.push(PathBuf::from(String::from_utf16_lossy(
                &buf[..written as usize],
            )));
        }
        ReleaseStgMedium(&mut medium);
        paths
    }
}

/// `DropEffectKind` を OLE の `DROPEFFECT` ビットへ変換する。`Default` は呼び出し側で具体化済み
/// （ここには来ない）だが、保守的に Copy を返す。
fn effect_to_dropeffect(kind: DropEffectKind) -> DROPEFFECT {
    match kind {
        DropEffectKind::Move => DROPEFFECT_MOVE,
        DropEffectKind::Link => DROPEFFECT_LINK,
        DropEffectKind::Copy | DropEffectKind::Default => DROPEFFECT_COPY,
    }
}

impl IDropTarget_Impl for ExternalDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let data: Option<&IDataObject> = pdataobj.ok().ok();
        // 自インスタンス由来の仮想ドラッグ（#597）はソースをアクティブペインの選択に切り替える。
        let is_virtual = data
            .map(crate::presentation::itemviews::virtual_data_object::is_own_virtual_drag)
            .unwrap_or(false);
        self.virtual_drag.set(is_virtual);
        let paths = if is_virtual {
            Vec::new()
        } else {
            data.map(extract_hdrop_paths).unwrap_or_default()
        };
        *self.paths.borrow_mut() = paths;
        let effect = self.update_effect(grfkeystate, pt, pdweffect);
        if let (Some(helper), Some(data)) = (&self.helper, data) {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = helper.DragEnter(self.view, data, &p, effect);
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let effect = self.update_effect(grfkeystate, pt, pdweffect);
        if let Some(helper) = &self.helper {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = helper.DragOver(&p, effect);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.paths.borrow_mut().clear();
        self.right_drag.set(false);
        self.virtual_drag.set(false);
        send_external_drag_leave(self.view);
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
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let client = self.to_client(pt);
        let right = self.right_drag.replace(false);
        let virtual_drag = self.virtual_drag.replace(false);

        // ドラッグ画像の描画を先に終了させる（右ドラッグのメニュー表示前にゴーストを消す）。
        if let (Some(helper), Some(data)) = (&self.helper, pdataobj.ok().ok()) {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = helper.Drop(data, &p, DROPEFFECT_COPY);
            }
        }

        // 自インスタンス由来の仮想ドラッグ（#597）の内部ドロップ: 物理パスが無いため遅延レンダリング
        // ではなく、ソース＝アクティブペインの選択として既存のクロス FS 転送（`handle_internal_drop`）
        // へ合流させる。
        if virtual_drag {
            let ctrl = grfkeystate.0 & MK_CONTROL.0 != 0;
            let shift = grfkeystate.0 & MK_SHIFT.0 != 0;
            let submitted = self.submit_virtual_internal_drop(client, pt, right, ctrl, shift);
            let effect = if submitted {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
            self.write_effect(pdweffect, effect);
            send_external_drag_leave(self.view);
            return Ok(());
        }

        // 効果の決定: 右ドラッグはドロップ時メニュー、左ドラッグは修飾キー。メニューが返した効果を
        // handle_external_drop へ修飾キー相当（ctrl/shift）に翻訳して渡す。
        let modifiers: Option<(bool, bool)> = if right {
            let allow_link = self
                .with_state(|_p, state| {
                    let paths = self.paths.borrow();
                    FileOperationController::external_drop_effect_at(
                        state, self.view, client.x, client.y, true, true, &paths,
                    )
                    .is_some()
                })
                .unwrap_or(false);
            unsafe { GetParent(self.view) }
                .ok()
                .and_then(|p| FileOperationController::show_drop_menu(p, pt.x, pt.y, allow_link))
                .map(modifiers_for)
        } else {
            Some((
                grfkeystate.0 & MK_CONTROL.0 != 0,
                grfkeystate.0 & MK_SHIFT.0 != 0,
            ))
        };

        // move でも本ジョブが copy+delete を行うため、ソースへは COPY を返してソースアプリ側の
        // 削除を抑止する（非同期転送と source 削除の競合・二重削除を防ぐ）。
        let paths = std::mem::take(&mut *self.paths.borrow_mut());
        let submitted = match modifiers {
            Some((ctrl, shift)) if !paths.is_empty() => self
                .with_state(|parent, state| {
                    FileOperationController::handle_external_drop(
                        state, parent, paths, self.view, client.x, client.y, ctrl, shift,
                    )
                })
                .unwrap_or(false),
            _ => false,
        };

        let effect = if submitted {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        };
        self.write_effect(pdweffect, effect);
        send_external_drag_leave(self.view);
        Ok(())
    }
}

/// 右ドラッグメニューで選んだ効果を、`handle_external_drop` が解釈する修飾キー相当 `(ctrl, shift)`
/// へ翻訳する（コピー=Ctrl / 移動=Shift / ショートカット=Ctrl+Shift）。
fn modifiers_for(kind: DropEffectKind) -> (bool, bool) {
    match kind {
        DropEffectKind::Copy => (true, false),
        DropEffectKind::Move => (false, true),
        DropEffectKind::Link => (true, true),
        DropEffectKind::Default => (false, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_kind_maps_to_dropeffect_bits() {
        assert_eq!(effect_to_dropeffect(DropEffectKind::Move), DROPEFFECT_MOVE);
        assert_eq!(effect_to_dropeffect(DropEffectKind::Copy), DROPEFFECT_COPY);
        // Default は呼び出し側で具体化済みだが保守的に Copy。
        assert_eq!(
            effect_to_dropeffect(DropEffectKind::Default),
            DROPEFFECT_COPY
        );
    }
}
