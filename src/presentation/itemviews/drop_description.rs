//! ドラッグ中のカーソル脇に出る説明文（`CFSTR_DROPDESCRIPTION`、#1431）。
//!
//! エクスプローラーがフォルダーの上で出す「dstA へ移動」と同じ仕組み。ドロップ先が
//! ドラッグ中の `IDataObject` へ `DROPDESCRIPTION` を `SetData` すると、ドラッグ画像を描く
//! シェル（`IDropTargetHelper`）がカーソルの横に文言を出す。
//!
//! 最初はフォルダーバーだけに出した（背の低いバーのボタンはシェルのドラッグ画像に覆われて、
//! 指しているボタンの強調が見えないため。実機で確認）。#2745 でタブバー・一覧・ツリーへ広げた。
//! どの面も同じ受け口（[`ExternalDropTarget`]）を通り、宛先名と文言の種類は
//! [`DropLabel`]（`FileOperationController::drop_label_at`）が決める。
//!
//! # 出るための条件（実機で確認）
//!
//! - 説明を出している間は `DragOver` のたびにドラッグ画像の窓へ描き直しを知らせる
//!   （[`post_update`]）。書き込むだけ・書き換えた直後に 1 回知らせるだけでは出ない。
//! - ドラッグ元が説明文を許している（`DSH_ALLOWDROPDESCRIPTIONTEXT`）。エクスプローラーは
//!   立てている。NextFiler 自身のドラッグは `drag_source::run_file_drag` が立てる——その結果、
//!   NextFiler から**外部**（エクスプローラー・デスクトップ）へドラッグしたときも、相手が書く
//!   説明（「移動先: …」など）が出るようになった（エクスプローラー同士のドラッグと同じ見た目）。
//! - **クラウド・書庫が元の仮想ドラッグ（#597、`run_virtual_file_drag`）では出ない。**
//!   ドラッグ画像そのものを作らず（`DoDragDrop` を画像なしで呼ぶ）、自前のデータオブジェクトは
//!   `SetData` を受けて捨てる。説明はドラッグ画像の窓が描くので、画像の無いドラッグには出せない。
//!
//! [`ExternalDropTarget`]: super::external_drop_target::ExternalDropTarget

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::{GlobalFree, HWND};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Shell::{
    DROPDESCRIPTION, DROPIMAGE_COPY, DROPIMAGE_INVALID, DROPIMAGE_LINK, DROPIMAGE_MOVE,
    DROPIMAGETYPE,
};
use windows::core::w;

use crate::presentation::components::specs::{DropEffectKind, DropLabel};

/// 宛先 `label` へ効果 `kind` で落とすときの画像の種類・文言・差し込み（`%1` に入る名前）。
///
/// 転送（[`DropLabel::Into`]）は効果ごとに「移動 / コピー / ショートカットを作成」。
/// タグの付与（#1770）と並べ替え（#1899）は転送ではないので、効果の文言を使わない——
/// 並べ替えのカーソルは移動だが「〜へ移動」と書くと、ピンの参照先を動かすように読める。
pub(crate) fn description_for(
    label: &DropLabel,
    kind: DropEffectKind,
) -> (DROPIMAGETYPE, String, String) {
    match label {
        DropLabel::Into(name) => {
            let (image, message) = match kind {
                DropEffectKind::Move => (DROPIMAGE_MOVE, crate::fl!("drop-desc-move")),
                DropEffectKind::Link => (DROPIMAGE_LINK, crate::fl!("drop-desc-link")),
                DropEffectKind::Copy | DropEffectKind::Default => {
                    (DROPIMAGE_COPY, crate::fl!("drop-desc-copy"))
                }
            };
            (image, message, name.clone())
        }
        DropLabel::AssignTag(name) => (DROPIMAGE_LINK, crate::fl!("drop-desc-tag"), name.clone()),
        DropLabel::Reorder => (
            DROPIMAGE_MOVE,
            crate::fl!("drop-desc-reorder"),
            String::new(),
        ),
    }
}

/// 宛先 `label` へ効果 `kind` で落とす、という説明を載せる。
pub(crate) fn set(data: &IDataObject, label: &DropLabel, kind: DropEffectKind) -> bool {
    let (image, message, insert) = description_for(label, kind);
    write(data, image, &message, &insert)
}

/// 説明を外す（シェル既定の表示へ戻す）。ボタンから外れた・ドラッグが離れた／終わったとき。
pub(crate) fn clear(data: &IDataObject) -> bool {
    write(data, DROPIMAGE_INVALID, "", "")
}

/// UTF-16 で `dst`（終端 NUL 込みで収まる長さ）へ詰める。溢れる分は切る。サロゲートペアの
/// 途中では切らない（末尾に上位サロゲートだけが残ると不正な文字が出る）。
fn copy_wide(dst: &mut [u16; 260], text: &str) {
    let mut wide: Vec<u16> = text.encode_utf16().take(dst.len() - 1).collect();
    if text.encode_utf16().count() > wide.len()
        && wide.last().is_some_and(|&u| (0xD800..0xDC00).contains(&u))
    {
        wide.pop();
    }
    dst[..wide.len()].copy_from_slice(&wide);
    dst[wide.len()] = 0;
}

fn write(data: &IDataObject, image: DROPIMAGETYPE, message: &str, insert: &str) -> bool {
    let cf = unsafe { RegisterClipboardFormatW(w!("DropDescription")) } as u16;
    if cf == 0 {
        return false;
    }
    // `DROPDESCRIPTION` は packed（1 バイト境界）なので、フィールドへの参照を作らず値で組む。
    let mut sz_message = [0u16; 260];
    let mut sz_insert = [0u16; 260];
    copy_wide(&mut sz_message, message);
    copy_wide(&mut sz_insert, insert);
    let desc = DROPDESCRIPTION {
        r#type: image,
        szMessage: sz_message,
        szInsert: sz_insert,
    };

    let size = std::mem::size_of::<DROPDESCRIPTION>();
    let Ok(hglobal) = (unsafe { GlobalAlloc(GHND, size) }) else {
        return false;
    };
    unsafe {
        let p = GlobalLock(hglobal) as *mut DROPDESCRIPTION;
        if p.is_null() {
            let _ = GlobalFree(Some(hglobal));
            return false;
        }
        p.write(desc);
        let _ = GlobalUnlock(hglobal);
    }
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
    // fRelease = TRUE: 成功時はデータオブジェクトが hGlobal を解放する（clipboard.rs と同じ作法）。
    let ok = unsafe { data.SetData(&fmt, &medium, true) }.is_ok();
    if !ok {
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
        return false;
    }
    true
}

/// ドラッグ画像を描いている窓（シェルがデータの `DragWindow` 形式に `DWORD` で置く）。
/// 画像の無いドラッグでは `None`。データがプロセス越しのプロキシのこともあるので、呼び出し側は
/// ドラッグごとに 1 回だけ引いて控える。
pub(crate) fn drag_window(data: &IDataObject) -> Option<HWND> {
    use windows::Win32::System::Ole::ReleaseStgMedium;

    let cf = unsafe { RegisterClipboardFormatW(w!("DragWindow")) } as u16;
    if cf == 0 {
        return None;
    }
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let mut medium = data.GetData(&fmt).ok()?;
        let hglobal = medium.u.hGlobal;
        let p = GlobalLock(hglobal) as *const u32;
        let hwnd = if p.is_null() {
            None
        } else {
            let v = p.read_unaligned();
            let _ = GlobalUnlock(hglobal);
            Some(HWND(v as usize as *mut _))
        };
        ReleaseStgMedium(&mut medium);
        hwnd.filter(|h| !h.is_invalid())
    }
}

/// ドラッグ画像の窓 `window` に描き直しを知らせる（`DDWM_UPDATEWINDOW` = `WM_USER + 3`。
/// shlobj の未公開定数で、DragDropLib 等と同じ値）。
///
/// **説明を出している間は `DragOver` のたびに送る**（実機で確認）。書き換えた直後に 1 回送る
/// だけでは、シェルがそのあとの `IDropTargetHelper::DragOver` で表示を作り直して説明を落とし、
/// 次に書き換えるまで出ないままになる。外した後も同じで、呼び出し側はそのドラッグで一度でも
/// 書いたなら送り続ける（#2745）。投函 1 回なので毎回でも軽い（重い `SetData` は説明が
/// 変わったときだけ）。
pub(crate) fn post_update(window: HWND) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_USER};
    const DDWM_UPDATEWINDOW: u32 = WM_USER + 3;
    unsafe {
        let _ = PostMessageW(Some(window), DDWM_UPDATEWINDOW, WPARAM(0), LPARAM(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_effect_has_its_own_image_and_names_the_destination() {
        crate::tests::i18n::init_i18n();
        let into = DropLabel::Into("dstA".into());
        for (kind, image) in [
            (DropEffectKind::Move, DROPIMAGE_MOVE),
            (DropEffectKind::Copy, DROPIMAGE_COPY),
            (DropEffectKind::Link, DROPIMAGE_LINK),
        ] {
            let (got, message, insert) = description_for(&into, kind);
            assert_eq!(got, image, "{kind:?}");
            assert!(
                message.contains("%1"),
                "{kind:?}: 宛先の差し込み口が無い: {message}"
            );
            assert_eq!(insert, "dstA");
        }
    }

    /// タグの付与（#1770）と並べ替え（#1899）は転送ではない。効果（付与は Link、並べ替えは
    /// Move）の文言を流用せず、それぞれ専用の文言になる。
    ///
    /// **落ちる条件**: 並べ替えに「〜へ移動」、タグノードに「〜にショートカットを作成」を出す実装。
    #[test]
    fn tag_assignment_and_reorder_do_not_read_as_transfers() {
        crate::tests::i18n::init_i18n();
        let (image, message, insert) =
            description_for(&DropLabel::AssignTag("仕事".into()), DropEffectKind::Link);
        assert_eq!(image, DROPIMAGE_LINK);
        assert_eq!(message, crate::fl!("drop-desc-tag"));
        assert!(
            message.contains("%1"),
            "タグ名の差し込み口が無い: {message}"
        );
        assert_eq!(insert, "仕事");

        let (image, message, insert) = description_for(&DropLabel::Reorder, DropEffectKind::Move);
        assert_eq!(image, DROPIMAGE_MOVE);
        assert_eq!(message, crate::fl!("drop-desc-reorder"));
        assert_ne!(message, crate::fl!("drop-desc-move"));
        assert_eq!(insert, "");
    }

    #[test]
    fn long_text_is_truncated_with_a_terminator() {
        let mut buf = [0xFFFFu16; 260];
        copy_wide(&mut buf, &"あ".repeat(400));
        assert_eq!(buf[259], 0, "終端 NUL が収まる");
        assert_eq!(buf[258], "あ".encode_utf16().next().unwrap());
    }

    #[test]
    fn truncation_does_not_split_a_surrogate_pair() {
        // 258 単位の「あ」の後ろに絵文字（2 単位）。259 単位で切ると上位サロゲートだけが残る。
        let text = format!("{}😀", "あ".repeat(258));
        let mut buf = [0xFFFFu16; 260];
        copy_wide(&mut buf, &text);
        assert_eq!(buf[258], 0, "絵文字は丸ごと落とし、ペアの片割れを残さない");
        assert_eq!(buf[257], "あ".encode_utf16().next().unwrap());
    }

    /// シェル製のデータオブジェクトへ書いて読み戻す。packed な `DROPDESCRIPTION` の詰め方
    /// （種類・文言・差し込み）と、`clear` が `DROPIMAGE_INVALID` を書くことを確かめる。
    /// ドラッグ画像の窓（`DragWindow`）が無いデータでも書き込みは成功する（描き直しは何もしない）。
    #[test]
    fn written_description_reads_back() {
        crate::tests::i18n::init_i18n();
        use windows::Win32::System::Ole::ReleaseStgMedium;
        use windows::Win32::UI::Shell::SHCreateDataObject;

        let _com = crate::infrastructure::com_scope::ComScope::new();
        let data: IDataObject = unsafe { SHCreateDataObject(None, None, None::<&IDataObject>) }
            .expect("データオブジェクト");
        let read = |data: &IDataObject| -> (DROPIMAGETYPE, String, String) {
            let cf = unsafe { RegisterClipboardFormatW(w!("DropDescription")) } as u16;
            let fmt = FORMATETC {
                cfFormat: cf,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            unsafe {
                let mut medium = data.GetData(&fmt).expect("書いた形式が読める");
                let p = GlobalLock(medium.u.hGlobal) as *const DROPDESCRIPTION;
                let d = p.read_unaligned();
                let _ = GlobalUnlock(medium.u.hGlobal);
                ReleaseStgMedium(&mut medium);
                let text = |w: [u16; 260]| {
                    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
                    String::from_utf16_lossy(&w[..end])
                };
                let (ty, msg, ins) = (d.r#type, d.szMessage, d.szInsert);
                (ty, text(msg), text(ins))
            }
        };

        let label = DropLabel::Into("宛先B".into());
        assert!(set(&data, &label, DropEffectKind::Move));
        let (ty, message, insert) = read(&data);
        assert_eq!(ty, DROPIMAGE_MOVE);
        assert_eq!(message, description_for(&label, DropEffectKind::Move).1);
        assert_eq!(insert, "宛先B");

        assert!(clear(&data));
        let (ty, message, insert) = read(&data);
        assert_eq!(ty, DROPIMAGE_INVALID, "clear はシェル既定の表示へ戻す");
        assert_eq!((message.as_str(), insert.as_str()), ("", ""));
    }
}
