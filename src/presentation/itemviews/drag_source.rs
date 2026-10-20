//! NextFiler → 外部（Explorer 等）／別ペインへのドラッグ（#589, #590）。
//!
//! ドラッグ元（アクティブペインの現在ディレクトリ）の `IShellFolder` から選択ファイルの
//! **シェル製 `IDataObject`** を取得し（`GetUIObjectOf`）、`SHDoDragDrop` で起動する。シェル製の
//! データオブジェクトは Explorer と同一の挙動（`CF_HDROP` / `Shell IDList Array` / ドラッグ画像
//! プロトコル）を満たすため、`IDropTargetHelper` による OS 標準ドラッグ画像（アイコン＋ファイル名の
//! 半透明ゴースト）がドロップ先ビュー切り替え（別ペイン・ビュー外再入）を跨いでも正しく描画される。
//!
//! 継続判定・フィードバックは [`FileDropSource`]（`IDropSource`）で OS 既定へ委譲する。`SHDoDragDrop`
//! の戻り `DROPEFFECT` と最適化 move 通知（`CFSTR_PERFORMEDDROPEFFECT`）から、move 完了時に元
//! ファイルを削除すべきか（`true`）を返す。
//!
//! 本モジュール（シェル製 `IDataObject` / `CF_HDROP`）はローカル FS 限定（呼び出し側
//! `drag_source_local_paths` で保証）。クラウド／アーカイブ等の非ローカルは遅延レンダリングの
//! 独自 `IDataObject`（[`super::virtual_data_object`], #597）で外部・内部ドロップを処理する。
//!
//! 内部（NextFiler 自身のビュー）へのドロップは Phase 2（#588）の登録済み `IDropTarget` が処理し、
//! move でも `DROPEFFECT_COPY` を返すため、本モジュールの元削除（move 判定）とは二重にならない。

use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, S_OK,
};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropSource,
    IDropSource_Impl, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::SHDoDragDrop;
use windows::core::{BOOL, HRESULT, implement, w};

/// 継続判定とフィードバックを OS 既定へ委譲する `IDropSource`。`release_mask` は「離されたらドロップ
/// 確定」とするボタン（左ドラッグ＝`MK_LBUTTON` / 右ドラッグ＝`MK_RBUTTON`, #590）。
#[implement(IDropSource)]
struct FileDropSource {
    release_mask: u32,
}

impl IDropSource_Impl for FileDropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if grfkeystate.0 & self.release_mask == 0 {
            // 起動ボタン（左 or 右）が離されたらドロップ確定。
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        // カーソル（コピー／移動／禁止）とドラッグ画像は OS／シェルヘルパーに任せる。
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// 起動ボタン（左 or 右）の解放でドロップ確定する [`FileDropSource`] を `IDropSource` として作る。
/// 仮想ファイルドラッグ（#597, [`super::virtual_data_object`]）も同じ継続判定を共有する。
pub(crate) fn make_drop_source(right: bool) -> IDropSource {
    let release_mask = if right { MK_RBUTTON.0 } else { MK_LBUTTON.0 };
    FileDropSource { release_mask }.into()
}

/// 選択ローカルパス群（同一フォルダー内前提）から、その親フォルダーの `IShellFolder` 経由で
/// シェル製 `IDataObject` を作る。失敗時 `None`。親フォルダーへのバインドと子 PIDL の取得は
/// シェルコンテキストメニュー（#797）と共通の [`super::shell_binding::shell_ui_object_of`] を使う。
fn create_shell_data_object(paths: &[PathBuf]) -> Option<IDataObject> {
    unsafe { super::shell_binding::shell_ui_object_of::<IDataObject>(paths) }
}

/// ドロップ先が `SetData` で通知した実効果（`CFSTR_PERFORMEDDROPEFFECT`）を読み取る。最適化 move の
/// ときは `DROPEFFECT_NONE`（ターゲットが元削除済み）。取得できなければ `None`。
fn read_performed_effect(data: &IDataObject) -> Option<DROPEFFECT> {
    let cf = unsafe { RegisterClipboardFormatW(w!("Performed DropEffect")) } as u16;
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let mut medium = data.GetData(&fmt).ok()?;
        let p = GlobalLock(medium.u.hGlobal) as *const u32;
        let val = if p.is_null() {
            None
        } else {
            let v = Some(DROPEFFECT(*p));
            let _ = GlobalUnlock(medium.u.hGlobal);
            v
        };
        ReleaseStgMedium(&mut medium);
        val
    }
}

/// 「move 完了につき元ファイルを削除すべきか」を判定する。
///
/// `performed` は `CFSTR_PERFORMEDDROPEFFECT`（ターゲットが `SetData` で実結果を source へ伝える
/// 権威ある経路）。あればこれを最優先し、無いときだけ `returned`（`SHDoDragDrop` の返却
/// `DROPEFFECT`）へフォールバックする。`MOVE`（通常 move＝ターゲットがコピー済みで source 削除が
/// 必要）のときだけ `true`。`NONE`（最適化 move＝ターゲットが元削除済み・またはキャンセル）／
/// `COPY` は削除しない（誤削除＝データ損失を防ぐ）。内部（NextFiler）へのドロップは `IDropTarget`
/// が `COPY` を返すため `false`。
///
/// **`ok_effects` に MOVE が無いドラッグでは何が届いても消さない**（#2447）。移動を許さずに
/// 始めたのに、規約を守らないドロップ先の MOVE の誤報で出所を消すと、門番（同期ルートは動かせない
/// 等）を出所側で破ることになる。
fn should_delete_source(
    ok_effects: DROPEFFECT,
    returned: DROPEFFECT,
    performed: Option<DROPEFFECT>,
) -> bool {
    ok_effects.0 & DROPEFFECT_MOVE.0 != 0 && performed.unwrap_or(returned) == DROPEFFECT_MOVE
}

/// ドラッグが「何かを運んだ」か（#2463）。マークの控え（#1394）を残すか取り消すかの判定。
///
/// `performed`（`CFSTR_PERFORMEDDROPEFFECT`）が届いたなら、値が `NONE` でも転送ありに数える
/// （最適化 move ではドロップ先が元を消し済みで `NONE` を通知する）。返却が `NONE` で `performed`
/// も無いのは、Esc・ドロップ先なし・ドロップ先が受理しなかった（自前ドロップ先の右メニューの
/// キャンセルを含む）ときで、何も運んでいない。ローカル（[`run_file_drag`]）と仮想ドラッグ
/// （[`super::virtual_data_object`]）の両経路がここを通る。
///
/// **`performed = NONE` は取り消しでも届きうる**（[`should_delete_source`] の doc のとおり）。
/// 最適化 move と区別できないので、そのときは残す側（#2463 以前と同じ）へ倒している——取り違えて
/// 取り消す側へ倒すと、実際に運んだ操作の控えを消すことになる。
pub(crate) fn drag_transferred(returned: DROPEFFECT, performed: Option<DROPEFFECT>) -> bool {
    returned != DROPEFFECT_NONE || performed.is_some()
}

/// [`run_file_drag`] の結果。
#[derive(Debug, PartialEq)]
pub struct FileDragOutcome {
    /// move 完了につき元ファイルを削除すべきか（判定は [`should_delete_source`]）。
    pub delete_source: bool,
    /// ドラッグが何かを運んだか（判定は [`drag_transferred`]）。
    pub transferred: bool,
}

/// ファイルのドラッグの `dwOKEffects`（#2447）。ローカル（`CF_HDROP`）と仮想ドラッグ（#597）で共有。`allow_move` が偽（同期フォルダーのルート
/// など動かせない出所）ならコピーとリンクだけを許す。ドロップ先（Explorer も自前の
/// `ExternalDropTarget` も）はこの許可で効果を絞るので、既定がコピーになり Shift の移動は不可になる。
///
/// **link は常に含める**（タグノードへのドロップは `DROPEFFECT_LINK` で答える, #1770）。
/// move を含めるのは、OLE がターゲット効果を `dwOKEffects` でマスクするため（無いと内部 move が NONE）。
pub fn file_drag_ok_effects(allow_move: bool) -> DROPEFFECT {
    if allow_move {
        DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK
    } else {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    }
}

/// ドロップ先が書くドロップ説明（カーソル脇の「dstA へ移動」, #1431）をドラッグ画像に出せるようにする。
///
/// 説明文はドラッグ元が `IDragSourceHelper2::SetFlags(DSH_ALLOWDROPDESCRIPTIONTEXT)` を立てて
/// ドラッグ画像を初期化したときだけ描かれる（エクスプローラーはそうしている）。`SHDoDragDrop` に
/// 画像の準備を任せるとこのフラグが立たないので、`SHDoDragDrop` が内部でするのと同じ
/// `InitializeFromWindow`（同じ窓・同じデータ）をフラグ付きで先に済ませる。データに画像が
/// 載っていれば `SHDoDragDrop` は作り直さない。失敗しても従来どおり `SHDoDragDrop` が画像を作る
/// （説明文が出ないだけ）ので、結果は捨てる。
///
/// **外部へのドラッグの見た目も変わる。** このフラグはどのドロップ先にも効くので、NextFiler から
/// エクスプローラーやデスクトップへドラッグしたときも、相手が書く説明（「移動先: …」など）が
/// 画像の下に出る（エクスプローラー同士のドラッグと同じ）。仮想ドラッグ（#597）はここを通らない。
fn allow_drop_description(hwnd: HWND, data: &IDataObject) {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{
        CLSID_DragDropHelper, DSH_ALLOWDROPDESCRIPTIONTEXT, IDragSourceHelper2,
    };
    unsafe {
        let Ok(helper) = CoCreateInstance::<_, IDragSourceHelper2>(
            &CLSID_DragDropHelper,
            None,
            CLSCTX_INPROC_SERVER,
        ) else {
            return;
        };
        if helper
            .SetFlags(DSH_ALLOWDROPDESCRIPTIONTEXT.0 as u32)
            .is_ok()
        {
            let _ = helper.InitializeFromWindow(Some(hwnd), None, data);
        }
    }
}

/// 選択ローカルパス群で `SHDoDragDrop` を起動する（モーダル）。`ok_effects` はドラッグ元として許す
/// 効果（[`file_drag_ok_effects`]）。
///
/// 戻り値は、ドラッグを始められなかったら `None`（空の選択・シェル製 `IDataObject` を作れない
/// ＝親フォルダーの違う項目の混在など。呼び出し側は手動の内部 D&D へフォールバックする）、
/// 始めたら `Some(`[`FileDragOutcome`]`)`。
pub fn run_file_drag(
    hwnd: HWND,
    paths: &[impl AsRef<Path>],
    right: bool,
    ok_effects: DROPEFFECT,
) -> Option<FileDragOutcome> {
    if paths.is_empty() {
        return None;
    }
    let pathbufs: Vec<PathBuf> = paths.iter().map(|p| p.as_ref().to_path_buf()).collect();
    let data = create_shell_data_object(&pathbufs)?;
    // 右ボタンドラッグなら右ボタン解放でドロップ確定。ドロップ先がメニュー（コピー/移動/ショートカット）
    // を出す（外部は Explorer、NextFiler は ExternalDropTarget が表示, #590）。
    let source = make_drop_source(right);
    allow_drop_description(hwnd, &data);

    // `SHDoDragDrop` の失敗は、ドラッグループの前か後か（＝利用者がもうドロップを終えたか）を
    // 区別できない。後なら手動の内部 D&D を始めると同じジェスチャーで 2 度ドラッグになるので、
    // フォールバックさせず「始めたが消さない」で返す（キャンセルは成功 HRESULT で `Ok` 側）。
    // 転送の有無も判別できない（ドロップ後かもしれない）ので「運んだ」側に倒し、マークの控えを
    // 取り消さず残す（#2463）。
    let Ok(effect) = (unsafe { SHDoDragDrop(Some(hwnd), &data, &source, ok_effects) }) else {
        return Some(FileDragOutcome {
            delete_source: false,
            transferred: true,
        });
    };

    let performed = read_performed_effect(&data);
    Some(FileDragOutcome {
        delete_source: should_delete_source(ok_effects, effect, performed),
        transferred: drag_transferred(effect, performed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_selection_does_not_start_a_drag() {
        // 選択なしでドラッグ開始要求が来ても `SHDoDragDrop`（モーダル）へ入らずに抜ける。
        // ここを通すと空のデータオブジェクトで OS のドラッグループが始まってしまう。
        let ok = file_drag_ok_effects(true);
        assert_eq!(
            run_file_drag(HWND::default(), &[] as &[PathBuf], false, ok),
            None
        );
        assert_eq!(
            run_file_drag(HWND::default(), &[] as &[PathBuf], true, ok),
            None
        );
    }

    /// 受理されたドラッグだけが転送ありになる（#2463）。**落ちる条件**: キャンセル（NONE・performed
    /// 無し）を転送ありと数える、受理（COPY/MOVE/LINK）を取り消しと数える。
    #[test]
    fn transfer_is_reported_only_when_the_drop_target_accepted() {
        assert!(!drag_transferred(DROPEFFECT_NONE, None));
        for e in [DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_LINK] {
            assert!(drag_transferred(e, None), "{e:?}");
        }
    }

    /// 最適化 move は performed が NONE でも転送あり（#2463）。**落ちる条件**: performed を見ない
    /// （最適化移動のあとで前の世代へ戻ってしまう）。
    #[test]
    fn optimized_move_counts_as_a_transfer() {
        assert!(drag_transferred(DROPEFFECT_NONE, Some(DROPEFFECT_NONE)));
        assert!(drag_transferred(DROPEFFECT_NONE, Some(DROPEFFECT_MOVE)));
    }

    /// 全許可のドラッグ。既存の削除判定のテストはこの前提で書かれている。
    const ALL: DROPEFFECT = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0);

    /// 動かせない出所（#2447）のドラッグは COPY|LINK だけを許す。**落ちる条件**: MOVE が混ざる
    /// （ドロップ先が既定の移動を選べてしまう）、LINK が落ちる（タグノードで禁止カーソルになる）、
    /// 通常のドラッグから MOVE が落ちる（OLE が内部 move を NONE へマスクする）。
    #[test]
    fn immovable_drag_offers_copy_and_link_only() {
        assert_eq!(
            file_drag_ok_effects(false),
            DROPEFFECT_COPY | DROPEFFECT_LINK
        );
        assert_eq!(file_drag_ok_effects(true), ALL);
    }

    /// 移動を許さずに始めたドラッグは、ドロップ先が MOVE と答えても（返却・performed のどちらでも）
    /// 出所を消さない（#2447）。**落ちる条件**: 規約を守らないドロップ先の誤報で同期ルートが消える。
    #[test]
    fn source_is_never_deleted_without_move_permission() {
        let copy_link = file_drag_ok_effects(false);
        assert!(!should_delete_source(copy_link, DROPEFFECT_MOVE, None));
        assert!(!should_delete_source(
            copy_link,
            DROPEFFECT_MOVE,
            Some(DROPEFFECT_MOVE)
        ));
        assert!(!should_delete_source(
            copy_link,
            DROPEFFECT_COPY,
            Some(DROPEFFECT_MOVE)
        ));
    }

    #[test]
    fn performed_move_deletes_source() {
        // 通常 move: ターゲットはコピーしただけなので source 側が消す。
        assert!(should_delete_source(
            ALL,
            DROPEFFECT_MOVE,
            Some(DROPEFFECT_MOVE)
        ));
    }

    #[test]
    fn optimized_move_does_not_delete_source() {
        // 最適化 move（#589）: ターゲットが元を消し済みで `NONE` を通知する。返却効果が MOVE でも
        // performed を優先しないと二重削除になる。ここが誤ると「消したはずのファイルをもう一度
        // 消す」＝別物を巻き込むデータ損失になる。
        assert!(!should_delete_source(
            ALL,
            DROPEFFECT_MOVE,
            Some(DROPEFFECT_NONE)
        ));
    }

    #[test]
    fn performed_copy_overrides_returned_move() {
        // performed は返却効果より権威がある。COPY と通知されたら消さない。
        assert!(!should_delete_source(
            ALL,
            DROPEFFECT_MOVE,
            Some(DROPEFFECT_COPY)
        ));
    }

    #[test]
    fn returned_effect_is_used_without_performed() {
        // `CFSTR_PERFORMEDDROPEFFECT` を返さないターゲット（Explorer 以外に多い）向けの
        // フォールバック。
        assert!(should_delete_source(ALL, DROPEFFECT_MOVE, None));
        assert!(!should_delete_source(ALL, DROPEFFECT_COPY, None));
        assert!(!should_delete_source(ALL, DROPEFFECT_LINK, None));
        assert!(!should_delete_source(ALL, DROPEFFECT_NONE, None));
    }

    #[test]
    fn performed_none_wins_over_returned_copy() {
        // キャンセル相当。どちらの経路でも削除しない。
        assert!(!should_delete_source(
            ALL,
            DROPEFFECT_COPY,
            Some(DROPEFFECT_NONE)
        ));
    }

    /// `QueryContinueDrag` を呼ぶ。`buttons` は押下中のボタン（`MK_*`）。
    fn query_continue(source: &IDropSource, escape: bool, buttons: u32) -> HRESULT {
        unsafe { source.QueryContinueDrag(escape, MODIFIERKEYS_FLAGS(buttons)) }
    }

    #[test]
    fn escape_cancels_the_drag() {
        // ボタンが押されたままでも Esc が最優先。
        for right in [false, true] {
            let source = make_drop_source(right);
            let held = if right { MK_RBUTTON.0 } else { MK_LBUTTON.0 };
            assert_eq!(
                query_continue(&source, true, held),
                DRAGDROP_S_CANCEL,
                "right={right}"
            );
        }
    }

    #[test]
    fn left_drag_continues_while_left_button_is_held() {
        let source = make_drop_source(false);
        assert_eq!(query_continue(&source, false, MK_LBUTTON.0), S_OK);
    }

    #[test]
    fn left_drag_drops_when_left_button_is_released() {
        let source = make_drop_source(false);
        assert_eq!(query_continue(&source, false, 0), DRAGDROP_S_DROP);
        // 起動ボタン以外（右）が押されていても、左が離れていればドロップ確定。
        assert_eq!(
            query_continue(&source, false, MK_RBUTTON.0),
            DRAGDROP_S_DROP
        );
    }

    #[test]
    fn right_drag_watches_the_right_button() {
        // 右ドラッグ（#590）は右ボタンの解放で確定する。左が押されていても継続しない。
        let source = make_drop_source(true);
        assert_eq!(query_continue(&source, false, MK_RBUTTON.0), S_OK);
        assert_eq!(query_continue(&source, false, 0), DRAGDROP_S_DROP);
        assert_eq!(
            query_continue(&source, false, MK_LBUTTON.0),
            DRAGDROP_S_DROP
        );
    }

    #[test]
    fn feedback_is_delegated_to_the_os() {
        // カーソルとドラッグ画像は OS／シェルヘルパー任せ（自前描画すると #590 のゴーストと二重になる）。
        let source = make_drop_source(false);
        for effect in [
            DROPEFFECT_NONE,
            DROPEFFECT_COPY,
            DROPEFFECT_MOVE,
            DROPEFFECT_LINK,
        ] {
            assert_eq!(
                unsafe { source.GiveFeedback(effect) },
                DRAGDROP_S_USEDEFAULTCURSORS
            );
        }
    }
}
