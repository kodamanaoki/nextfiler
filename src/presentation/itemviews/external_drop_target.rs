//! OLE 経由で届くドロップの受け口（#588 / #1730）。
//!
//! `RegisterDragDrop` で登録する `IDropTarget` 実装。**受ける面（[`DropSurface`]）が違うだけで
//! 中身は 1 つ**で、アイテムビュー（リストペイン／ツリー）とタブバーの両方に登録される。
//! `CF_HDROP` で渡されるローカルパス群、または自インスタンス由来の仮想ドラッグ（#597）の選択を、
//! 面から解決した宛先へコピー／移動する。可否判定・転送投入は
//! [`FileOperationController`](crate::presentation::windows::window_state::FileOperationController)
//! に委譲し、内部 D&D（#587）と同じ門番（`evaluate_drop`）・合流（`submit_transfer`）に乗せる。
//!
//! 面を 2 つに増やしても分岐が 2 か所（宛先の解決とハイライトの通知）で済むのは、宛先の指し方を
//! [`DropDestination`] が吸収しているため。右ドラッグメニュー（#590）・仮想ドラッグ（#597）・
//! move でもソースへ `COPY` を返す二重削除の抑止といった規約は、面によらず 1 つの実装が持つ。
//!
//! ハイライト表示は内部 D&D と同じ私的メッセージ（ビューは `ILVM_DRAG_OVER` / `ILVM_DRAG_LEAVE`、
//! 帯は `NFTB_DRAG_OVER` / `NFTB_DRAG_LEAVE`）を送って駆動する。ドラッグ中のカーソルは OLE 既定
//! （返した `DROPEFFECT` に追従してコピー／移動／禁止が自動表示される）に委ねるため、自前の
//! カーソル制御は行わない。**右ドラッグメニュー表示中も同じ**——OLE が効果カーソルを元へ戻すのは
//! `DoDragDrop` が復帰するとき（＝`Drop` の中で開いたメニューを閉じた後）だが、その間を矢印へ
//! 直すのはここではなくメニュー側の仕事（#1741。`components::menu_builder::show_popup` が開く
//! 直前に `SetCursor` する）。「メニューは開く直前のカーソル形を引き継ぐ」はドラッグ固有の話では
//! ないので、面ごとにもドロップ経路にも書かない。

use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::components::specs::{
    DropDestination, DropEffectKind, DropMenuItems, PendingDrop,
};
use crate::presentation::components::tab_control;
use crate::presentation::itemviews::item_list_view::{
    send_external_drag_leave, send_external_drag_over,
};
use crate::presentation::windows::window_state::{FileOperationController, WindowState};
use std::cell::RefCell;
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDataObject};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget,
    IDropTarget_Impl,
};
use windows::Win32::System::SystemServices::{
    MK_CONTROL, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS,
};
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, IDropTargetHelper};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetParent, GetWindowLongPtrW};
use windows::core::{Ref, implement};

/// ドロップを受ける面（#1730）。COM 側と門番の間で「宛先をどう指すか」の違いを吸収する。
#[derive(Clone, Copy)]
pub enum DropSurface {
    /// アイテムビュー（リストペイン／ツリー, #588）。宛先はビュー上の点。
    View(HWND),
    /// タブバー（#1730）。宛先は帯が当たり判定したタブで、**矩形も並び順も帯だけが知っている**。
    TabBar(HWND),
}

impl DropSurface {
    /// `RegisterDragDrop` の登録先＝座標変換とドラッグ画像の基準になる窓。
    fn hwnd(self) -> HWND {
        match self {
            Self::View(h) | Self::TabBar(h) => h,
        }
    }

    /// クライアント座標 `client` の宛先。`armed` はこのドラッグがファイルのドラッグか。
    ///
    /// **帯は武装していなければ問い合わせない。** 帯への問い合わせは滞留の計測も進める
    /// （#1498）ので、ブラウザーからのテキストドラッグで訊くとタブが勝手に切り替わる。
    /// ビュー側は座標がそのまま宛先なので `armed` を見ない——見ると、可否に依らず続けるべき
    /// 端の自動スクロール（#590）まで止まる。
    fn resolve_target(self, client: POINT, armed: bool) -> Option<DropDestination> {
        match self {
            Self::View(view) => Some(DropDestination::View {
                view,
                x: client.x,
                y: client.y,
            }),
            Self::TabBar(bar) => armed
                .then(|| tab_control::drop_destination_at(bar, client))
                .flatten(),
        }
    }

    /// ドラッグ位置を面へ通知する（ハイライト・端の自動スクロール）。
    ///
    /// 帯側が no-op なのは、[`Self::resolve_target`] の問い合わせが同じ通知を兼ねているため
    /// （帯の hover は可否ではなく「いまどのタブを指しているか」で決まるので、`droppable` を
    /// 渡す必要も無い）。
    fn notify_drag_over(self, client: POINT, droppable: bool) {
        match self {
            Self::View(view) => send_external_drag_over(view, client.x, client.y, droppable),
            Self::TabBar(_) => {}
        }
    }

    /// ドラッグが離れた / 終わったことを面へ通知する。
    fn notify_drag_leave(self) {
        match self {
            Self::View(view) => send_external_drag_leave(view),
            Self::TabBar(bar) => tab_control::send_drag_leave(bar),
        }
    }

    /// モーダル（右ドラッグメニュー #590）へ入る前に、面が持つ**タイマー**を畳む。
    ///
    /// 帯の 700ms 自動切替（#1498）はメニューのメッセージ配布で発火するので、畳まないと
    /// 押している最中にタブが切り替わる（宛先は解決済みなので転送先は変わらないが、表示が
    /// 動くのは驚きが大きい）。`NFTB_DRAG_LEAVE` は冪等なので、ドロップ終端でもう一度
    /// 送られても構わない。
    ///
    /// **ビュー側は何もしない。** あちらで畳めるのはドロップ先ハイライトで、これはメニューが
    /// 出ている間こそ「どこへ落ちるか」を見せるもの。消すのは従来どおりドロップの最後。
    fn cancel_dwell_before_modal(self) {
        match self {
            Self::View(_) => {}
            Self::TabBar(bar) => tab_control::send_drag_leave(bar),
        }
    }
}

/// 面 1 つに対応する `IDropTarget`。`RegisterDragDrop` が AddRef で保持し、
/// `RevokeDragDrop` で解放される。`paths` は `DragEnter` で抽出した `CF_HDROP` のキャッシュ
/// （`DragOver` 毎の再抽出を避ける）。
#[implement(IDropTarget)]
pub struct ExternalDropTarget {
    /// ドロップを受ける面。
    surface: DropSurface,
    /// ドラッグ中のソースパス群（`CF_HDROP` 由来。非ファイルドラッグ時は空）。
    paths: RefCell<Vec<PathBuf>>,
    /// OS 標準ドラッグ画像（半透明サムネイル）の描画を担うシェルヘルパー（#590）。生成失敗時は
    /// `None`（画像なしで動作する）。ソース側（Explorer や NextFiler の `IDragSourceHelper`）が
    /// `IDataObject` に仕込んだ画像ビットを、`DragEnter`/`Over`/`Leave`/`Drop` の委譲で OS に
    /// 描かせる。
    helper: Option<IDropTargetHelper>,
    /// このドラッグが右ボタンドラッグか（#590）。`DragEnter`/`DragOver` の `grfKeyState` に
    /// `MK_RBUTTON` を見たら立てる。`Drop` でこれが立っていればコピー/移動/ショートカットのメニューを
    /// 出す。`DragLeave`/`Drop` 完了で false へ戻す。
    right_drag: std::cell::Cell<bool>,
    /// このドラッグが「NextFiler 自身が起こした仮想ファイルドラッグ」（クラウド/アーカイブ→外部,
    /// #597）か。`CF_HDROP` が無く実体パスを持たないため、内部ペインへのドロップ時はソースを
    /// アクティブペインの選択として `handle_internal_drop`（クロス FS 転送）へ合流させる。
    virtual_drag: std::cell::Cell<bool>,
}

impl ExternalDropTarget {
    /// アイテムビュー（リストペイン／ツリー, #588）に登録する受け口。
    pub fn new(view: HWND) -> Self {
        Self::for_surface(DropSurface::View(view))
    }

    /// タブバー（#1730）に登録する受け口。
    pub fn for_tab_bar(bar: HWND) -> Self {
        Self::for_surface(DropSurface::TabBar(bar))
    }

    fn for_surface(surface: DropSurface) -> Self {
        // OleInitialize 済みの UI スレッドで生成する。失敗しても D&D 自体は機能する。
        let helper =
            unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok() };
        Self {
            surface,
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
            let parent = GetParent(self.surface.hwnd()).ok()?;
            let state = (GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut WindowState).as_mut()?;
            Some(f(parent, state))
        }
    }

    /// このドラッグがファイルのドラッグか（#1498）。`CF_HDROP` を持つか、自インスタンス由来の
    /// 仮想ドラッグ（#597）ならば真。**保持せず毎回導出する**——`DragEnter` で立てて `Drop` で
    /// 畳む状態を別に持つと、`paths` を取り出したあとの判定が食い違う。
    fn armed(&self) -> bool {
        self.virtual_drag.get() || !self.paths.borrow().is_empty()
    }

    /// `*pdweffect` へ効果を書き込む。`IDropTarget` のトレイトメソッドは `unsafe` にできない
    /// ため、raw ポインタの参照外しはこの private ヘルパーに閉じ込める。
    fn write_effect(&self, pdweffect: *mut DROPEFFECT, effect: DROPEFFECT) {
        unsafe {
            *pdweffect = effect;
        }
    }

    /// `*pdweffect` の入力側＝ドラッグ元が許す効果（`dwOKEffects`, #2447）を読む。null は OLE 規約上
    /// 来ないので `DROPEFFECT_NONE`（何も許さない）扱い。参照外しは `write_effect` 同様ここに閉じ込める。
    fn read_effect(&self, pdweffect: *const DROPEFFECT) -> DROPEFFECT {
        if pdweffect.is_null() {
            return DROPEFFECT_NONE;
        }
        unsafe { *pdweffect }
    }

    /// 自インスタンス由来の仮想ドラッグ（#597）の内部ドロップを確定する。ソース＝アクティブペインの
    /// 選択、宛先＝`target`。効果は左ドラッグなら修飾キー、右ドラッグならドロップ時メニューで決め、
    /// `handle_internal_drop`（クロス FS 転送）へ合流する。投入したら `true`。
    fn submit_virtual_internal_drop(
        &self,
        target: DropDestination,
        pt: &POINTL,
        right: bool,
        ctrl: bool,
        shift: bool,
        allowed: DROPEFFECT,
    ) -> bool {
        // 右ドラッグでもタグノード（#1770）ではメニューを出さない。コピー / 移動 /
        // ショートカットのどれを選んでも付与になるメニューを見せるより、左ドラッグと同じ
        // 判定へそのまま倒す。
        let right = right && !self.drop_assigns_tag(target);
        let effect: Option<DropEffectKind> = if right {
            let (link_eligible, style) = self
                .with_state(|_p, state| {
                    (
                        FileOperationController::drop_effect_at(state, target, true, true)
                            .is_some(),
                        MenuPopupStyle::from_theme(&state.ui.theme_state.theme),
                    )
                })
                .map_or((false, None), |(allow, style)| (allow, Some(style)));
            let items = DropMenuItems::new(allowed, link_eligible);
            unsafe { GetParent(self.surface.hwnd()) }
                .ok()
                .and_then(|p| FileOperationController::show_drop_menu(p, pt.x, pt.y, items, style))
        } else {
            // 修飾キーから内部 D&D と同じ判定（可否・既定 move/copy を含む）で効果を求め、
            // ドラッグ元の許可効果で絞る（#2447）。
            constrain_effect(allowed, ctrl, shift, |c, s| {
                self.with_state(|_p, state| {
                    FileOperationController::drop_effect_at(state, target, c, s)
                })
                .flatten()
            })
        };
        let Some(effect) = effect else {
            return false;
        };
        self.with_state(|parent, state| {
            let drop = PendingDrop { target, effect };
            FileOperationController::handle_internal_drop(state, parent, drop);
        })
        .is_some()
    }

    /// その宛先へのドロップがタグの付与か（#1770）。`WindowState` が既に無ければ偽
    /// （破棄途中のドロップ。従来どおりメニューへ流れ、下の門番が拒否する）。
    fn drop_assigns_tag(&self, target: DropDestination) -> bool {
        self.with_state(|_p, state| FileOperationController::drop_assigns_tag(state, target))
            .unwrap_or(false)
    }

    /// スクリーン座標の `POINTL` を、登録先の窓のクライアント座標へ変換する。
    fn to_client(&self, pt: &POINTL) -> POINT {
        let mut p = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(self.surface.hwnd(), &mut p);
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
        // ドラッグ元の許可効果。`write_effect` で上書きする前に読む（#2447）。
        let allowed = self.read_effect(pdweffect);
        let client = self.to_client(pt);
        let virtual_drag = self.virtual_drag.get();
        let target = self.surface.resolve_target(client, self.armed());
        let paths = self.paths.borrow();

        // 自インスタンス由来の仮想ドラッグ（#597）はソースがアクティブペインの選択。物理パスが無いため
        // `drop_effect_at`（内部 D&D と同じ active-pane ソース判定）を使う。それ以外は `CF_HDROP` の
        // ローカルパスをソースとする外部ドロップ判定。
        let effect = target.and_then(|target| {
            constrain_effect(allowed, ctrl, shift, |c, s| {
                self.with_state(|_parent, state| {
                    if virtual_drag {
                        FileOperationController::drop_effect_at(state, target, c, s)
                    } else {
                        FileOperationController::external_drop_effect_at(
                            state, target, c, s, &paths,
                        )
                    }
                })
                .flatten()
            })
        });

        // 可否に依らず毎回ドラッグ位置を対象へ通知する（不可でも端の自動スクロールを継続させるため,
        // #590）。ハイライトは可否フラグで出し分け。離脱・ドロップ時のハイライト消去は OLE の
        // `DragLeave`/`Drop` が `notify_drag_leave` で行う。
        let (dweffect, droppable) = match effect {
            Some(kind) => (effect_to_dropeffect(kind), true),
            None => (DROPEFFECT_NONE, false),
        };
        self.surface.notify_drag_over(client, droppable);
        self.write_effect(pdweffect, dweffect);
        dweffect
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

/// ドラッグ元が許す効果 `allowed`（OLE の `dwOKEffects`）で、ターゲットの効果を絞る（#2447）。
///
/// OLE はターゲットが返す効果を `dwOKEffects` でマスクする規約で、許されない効果を返すと
/// ドラッグ元が受け付けない。`effect_for(ctrl, shift)` は修飾キーから可否・既定（同一ボリュームなら
/// 移動）を含めて効果を決める既存の判定（内部 D&D と同じ門番）で、ここはその結果を許可で絞るだけ。
/// タグ付与（Link）やピン並べ替え（Move）も同じ判定を通るので同じマスクに掛かる。
///
/// - 修飾キーあり（`ctrl || shift`）＝利用者の明示: その効果が許されていればそれ、許されなければ
///   `None`。**別の効果へすり替えない**（Shift で移動を頼んだのにコピーされるのは驚きが大きい）。
/// - 修飾なし＝既定: `effect_for(false, false)` が `None`（宛先・ソースとして不可）なら `None`。
///   `Some` で許されていればそれ。許されなければ（コピーしか許さないドラッグ元への既定の移動など）
///   コピー → 移動 → ショートカットの順に、`Some` で許された最初の効果へ倒す。ショートカットまで
///   倒すのは、リンクしか許さないドラッグ元（Explorer は既定でショートカットを作る）で禁止に
///   ならないため。コピーか移動が許されている限りそちらが先に採られる。
fn constrain_effect(
    allowed: DROPEFFECT,
    ctrl: bool,
    shift: bool,
    mut effect_for: impl FnMut(bool, bool) -> Option<DropEffectKind>,
) -> Option<DropEffectKind> {
    let permits = |kind: DropEffectKind| effect_to_dropeffect(kind).0 & allowed.0 != 0;
    if ctrl || shift {
        return effect_for(ctrl, shift).filter(|&k| permits(k));
    }
    let default = effect_for(false, false)?;
    if permits(default) {
        return Some(default);
    }
    [(true, false), (false, true), (true, true)]
        .into_iter()
        .find_map(|(c, s)| effect_for(c, s).filter(|&k| permits(k)))
}

/// `Drop` がドラッグ元へ返す効果（#2447）。
///
/// 受理したら、move でも `COPY` を返してドラッグ元に出所を消させない（本ジョブが copy+delete を
/// 非同期に行うため、#588）。ただしドラッグ元が `COPY` を許していなければ、許可のうち出所を
/// 消させない `LINK` を返し、それも無ければ `NONE`——**許されない効果は返さない**
/// （[`constrain_effect`] と同じ規約）。`MOVE` を返すとドラッグ元が出所を消すので、MOVE しか
/// 許さないドラッグ元にも返さない。受理しなかったら `NONE`。
fn accepted_effect(submitted: bool, allowed: DROPEFFECT) -> DROPEFFECT {
    if !submitted {
        return DROPEFFECT_NONE;
    }
    [DROPEFFECT_COPY, DROPEFFECT_LINK]
        .into_iter()
        .find(|e| allowed.0 & e.0 != 0)
        .unwrap_or(DROPEFFECT_NONE)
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
            .map(crate::presentation::itemviews::virtual_data_object::is_own_virtual_source)
            .unwrap_or(false);
        self.virtual_drag.set(is_virtual);
        let paths = if is_virtual {
            Vec::new()
        } else {
            data.map(|d| unsafe { super::shell_binding::hdrop_paths(d) })
                .unwrap_or_default()
        };
        *self.paths.borrow_mut() = paths;
        let effect = self.update_effect(grfkeystate, pt, pdweffect);
        if let (Some(helper), Some(data)) = (&self.helper, data) {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = helper.DragEnter(self.surface.hwnd(), data, &p, effect);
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
        self.surface.notify_drag_leave();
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
        // ドラッグ元の許可効果。`write_effect` で上書きする前に読む（#2447）。
        let allowed = self.read_effect(pdweffect);
        let client = self.to_client(pt);
        let right = self.right_drag.replace(false);
        // **宛先は武装を解く前に解決する。** `paths` を取り出したり `virtual_drag` を畳んだ後だと
        // `armed()` が偽になり、帯への問い合わせ（＝当たり判定）が通らなくなる。
        let target = self.surface.resolve_target(client, self.armed());
        let virtual_drag = self.virtual_drag.replace(false);
        // 宛先が決まったら、モーダルへ入る前に面のタイマーを畳む（右ドラッグメニューは下）。
        self.surface.cancel_dwell_before_modal();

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
            let submitted = target.is_some_and(|target| {
                self.submit_virtual_internal_drop(target, pt, right, ctrl, shift, allowed)
            });
            let effect = accepted_effect(submitted, allowed);
            self.write_effect(pdweffect, effect);
            self.surface.notify_drag_leave();
            return Ok(());
        }

        // 効果の決定: 右ドラッグはドロップ時メニュー、左ドラッグは修飾キー。メニューが返した効果を
        // handle_external_drop へ修飾キー相当（ctrl/shift）に翻訳して渡す。
        //
        // **宛先が無いなら右ドラッグでもメニューを出さない。** 帯では `tab_at` が + ボタン・
        // シェブロン・タブの無い余白で `None` を返す（ビューは常に `Some`）。ここを素通しすると
        // 禁止カーソルの場所で離してもメニューが開き、選んでも下の門番が転送を拒否する＝
        // 押せるのに何も起きない項目を見せることになる（PR#1739 レビュー P2）。
        let modifiers: Option<(bool, bool)> = target.and_then(|target| {
            // タグノード（#1770）では右ドラッグでもメニューを出さない（理由は
            // `submit_virtual_internal_drop` と同じ）。修飾キーはどのみち付与では見ない。
            if !right || self.drop_assigns_tag(target) {
                // 効果を許可で絞り、`handle_external_drop` が解釈する修飾キー相当へ翻訳して渡す
                // （#2447）。借用は `paths` の読みだけで、このブロックを抜けると閉じる。
                let paths = self.paths.borrow();
                return constrain_effect(
                    allowed,
                    grfkeystate.0 & MK_CONTROL.0 != 0,
                    grfkeystate.0 & MK_SHIFT.0 != 0,
                    |c, s| {
                        self.with_state(|_p, state| {
                            FileOperationController::external_drop_effect_at(
                                state, target, c, s, &paths,
                            )
                        })
                        .flatten()
                    },
                )
                .map(modifiers_for);
            }
            let (link_eligible, style) = self
                .with_state(|_p, state| {
                    let paths = self.paths.borrow();
                    (
                        FileOperationController::external_drop_effect_at(
                            state, target, true, true, &paths,
                        )
                        .is_some(),
                        MenuPopupStyle::from_theme(&state.ui.theme_state.theme),
                    )
                })
                .map_or((false, None), |(allow, style)| (allow, Some(style)));
            let items = DropMenuItems::new(allowed, link_eligible);
            unsafe { GetParent(self.surface.hwnd()) }
                .ok()
                .and_then(|p| FileOperationController::show_drop_menu(p, pt.x, pt.y, items, style))
                .map(modifiers_for)
        });

        // move でも本ジョブが copy+delete を行うため、ソースへは COPY を返してソースアプリ側の
        // 削除を抑止する（非同期転送と source 削除の競合・二重削除を防ぐ）。
        let paths = std::mem::take(&mut *self.paths.borrow_mut());
        // **`with_state` の外で呼ぶ**（#1957）。操作前の確認（#1484）が要るとき、この経路だけは
        // 投函せず同期で訊く——戻り値がそのままドラッグ元へ返す `DROPEFFECT` になるので、
        // 答えを待たずに戻ると「受理しなかった」と伝えた操作を後から実行することになる。
        // 借用の区間割りは `handle_external_drop` が自分で持つ（`show_drop_menu` を borrow の
        // 外で呼んでいるのと同じ形）。
        let submitted = match (modifiers, target) {
            (Some((ctrl, shift)), Some(target)) if !paths.is_empty() => {
                match unsafe { GetParent(self.surface.hwnd()) } {
                    Ok(parent) => unsafe {
                        FileOperationController::handle_external_drop(
                            parent, paths, target, ctrl, shift,
                        )
                    },
                    Err(_) => false,
                }
            }
            _ => false,
        };

        let effect = accepted_effect(submitted, allowed);
        self.write_effect(pdweffect, effect);
        self.surface.notify_drag_leave();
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

    /// 受理を伝える効果はドラッグ元の許可に収める（#2447）。**落ちる条件**: 許されない COPY を
    /// 返す・MOVE を返してドラッグ元に出所を消させる・全許可のときに COPY でなくなる。
    #[test]
    fn accepted_effect_stays_within_allowed_effects() {
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        assert_eq!(accepted_effect(true, all), DROPEFFECT_COPY);
        assert_eq!(
            accepted_effect(true, DROPEFFECT_COPY | DROPEFFECT_LINK),
            DROPEFFECT_COPY
        );
        assert_eq!(accepted_effect(true, DROPEFFECT_LINK), DROPEFFECT_LINK);
        assert_eq!(accepted_effect(true, DROPEFFECT_MOVE), DROPEFFECT_NONE);
        assert_eq!(accepted_effect(false, all), DROPEFFECT_NONE);
    }

    /// effect_for のフェイク: 既定=Move・Ctrl=Copy・Shift=Move・Ctrl+Shift=Link。
    fn fake_effect(ctrl: bool, shift: bool) -> Option<DropEffectKind> {
        Some(match (ctrl, shift) {
            (false, false) | (false, true) => DropEffectKind::Move,
            (true, false) => DropEffectKind::Copy,
            (true, true) => DropEffectKind::Link,
        })
    }

    /// ドラッグ元の許可効果で絞る規則を守る。COPY|LINK のドラッグで既定・Shift が Move のまま
    /// になる、明示の Ctrl/Shift が別効果へすり替わる、全許可の結果が従来から変わる、
    /// 既定が不可（None）なのに他の効果へ倒れる、のどれでも落ちる。
    #[test]
    fn constrain_effect_masks_by_allowed_effects() {
        use DropEffectKind::{Copy, Link, Move};
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        let copy_link = DROPEFFECT_COPY | DROPEFFECT_LINK;
        // (許可, 既定, Ctrl, Shift, Ctrl+Shift)
        let table = [
            (all, Some(Move), Some(Copy), Some(Move), Some(Link)),
            (copy_link, Some(Copy), Some(Copy), None, Some(Link)),
            (DROPEFFECT_LINK, Some(Link), None, None, Some(Link)),
            (DROPEFFECT_NONE, None, None, None, None),
        ];
        for (allowed, d, c, s, cs) in table {
            let got = [(false, false), (true, false), (false, true), (true, true)]
                .map(|(ctrl, shift)| constrain_effect(allowed, ctrl, shift, fake_effect));
            assert_eq!(got, [d, c, s, cs], "allowed = {}", allowed.0);
        }

        // 既定が Copy のフェイク（別ボリューム）でも MOVE のみ許すなら Move へ倒す。
        let copy_default = |c: bool, s: bool| match (c, s) {
            (false, false) | (true, false) => Some(Copy),
            (false, true) => Some(Move),
            (true, true) => Some(Link),
        };
        assert_eq!(
            constrain_effect(DROPEFFECT_MOVE, false, false, copy_default),
            Some(Move)
        );

        // 既定が None（宛先・ソースとして不可）なら、Ctrl が Some を返す形でも倒さない。
        let default_refused = |c: bool, s: bool| (c || s).then_some(Copy);
        assert_eq!(constrain_effect(all, false, false, default_refused), None);
    }
}
