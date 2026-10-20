//! ドラッグ中のカーソル脇に出る説明文（`CFSTR_DROPDESCRIPTION`、#1431）。
//!
//! エクスプローラーがフォルダーの上で出す「dstA へ移動」と同じ仕組み。ドロップ先が
//! ドラッグ中の `IDataObject` へ `DROPDESCRIPTION` を `SetData` すると、ドラッグ画像を描く
//! シェル（`IDropTargetHelper`）がカーソルの横に文言を出す。
//!
//! いま使うのはフォルダーバー（[`DropSurface::FolderBar`]）だけ。背の低いバーのボタンは
//! シェルのドラッグ画像に覆われて、指しているボタンの強調が見えないため（実機で確認）。
//! 他の面（一覧・ツリー・タブバー）への展開は別 Issue。
//!
//! [`DropSurface::FolderBar`]: super::external_drop_target

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::GlobalFree;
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

use crate::presentation::components::specs::DropEffectKind;

/// 効果ごとの画像の種類と文言（`%1` に宛先の名前が入る）。
pub(crate) fn description_for(kind: DropEffectKind) -> (DROPIMAGETYPE, String) {
    match kind {
        DropEffectKind::Move => (DROPIMAGE_MOVE, crate::fl!("drop-desc-move")),
        DropEffectKind::Link => (DROPIMAGE_LINK, crate::fl!("drop-desc-link")),
        DropEffectKind::Copy | DropEffectKind::Default => {
            (DROPIMAGE_COPY, crate::fl!("drop-desc-copy"))
        }
    }
}

/// `kind` のドロップを `insert`（宛先の名前）へ行う、という説明を載せる。
pub(crate) fn set(data: &IDataObject, kind: DropEffectKind, insert: &str) -> bool {
    let (image, message) = description_for(kind);
    write(data, image, &message, insert)
}

/// 説明を外す（シェル既定の表示へ戻す）。ボタンから外れた・ドラッグが離れた／終わったとき。
pub(crate) fn clear(data: &IDataObject) -> bool {
    write(data, DROPIMAGE_INVALID, "", "")
}

/// UTF-16 で `dst`（終端 NUL 込みで収まる長さ）へ詰める。溢れる分は切る。
fn copy_wide(dst: &mut [u16; 260], text: &str) {
    let wide: Vec<u16> = text.encode_utf16().take(dst.len() - 1).collect();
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
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_effect_has_its_own_image_and_names_the_destination() {
        for (kind, image) in [
            (DropEffectKind::Move, DROPIMAGE_MOVE),
            (DropEffectKind::Copy, DROPIMAGE_COPY),
            (DropEffectKind::Link, DROPIMAGE_LINK),
        ] {
            let (got, message) = description_for(kind);
            assert_eq!(got, image, "{kind:?}");
            assert!(
                message.contains("%1"),
                "{kind:?}: 宛先の差し込み口が無い: {message}"
            );
        }
    }

    #[test]
    fn long_text_is_truncated_with_a_terminator() {
        let mut buf = [0xFFFFu16; 260];
        copy_wide(&mut buf, &"あ".repeat(400));
        assert_eq!(buf[259], 0, "終端 NUL が収まる");
        assert_eq!(buf[258], "あ".encode_utf16().next().unwrap());
    }
}
