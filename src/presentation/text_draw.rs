//! `DrawTextW` の共通ラッパー（#1073）。
//!
//! windows-rs の `DrawTextW` はスライスの先頭ポインタと長さをそのまま Win32 へ渡す。空の
//! `Vec<u16>` / `&mut [u16]` は確保を伴わないダングリングポインタ（`align_of::<u16>()` = 2）を
//! 先頭ポインタに持つため、長さ 0 でも USER32 内でアクセス違反になる。例外はウィンドウ
//! プロシージャから抜けて `0xC000041D`（FATAL_USER_CALLBACK_EXCEPTION）となり、パニック
//! メッセージも残さずプロセスごと落ちる。
//!
//! 空文字列の描画は本来 no-op なので、ここで呼び出し自体を省いて事故を断つ。各描画箇所が
//! 個別に `is_empty()` を書くとガード漏れが再発するため、`DrawTextW` を直接呼ぶのはこの
//! モジュールだけにする（グリフ 1 文字を配列リテラルで渡す箇所は空になり得ないため対象外）。

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{DRAW_TEXT_FORMAT, DrawTextW, HDC};

/// `text` を `rect` へ `format`（`DT_*`）で描く。空文字列なら何もせず `rect` も変更しない。
///
/// 戻り値は `DrawTextW` と同じ（`DT_CALCRECT` 時の高さ等）。描かなかった場合は 0。
///
/// # Safety
/// `hdc` は有効な DC で、描画用フォントが選択済みであること。
pub unsafe fn draw_text(hdc: HDC, text: &str, rect: &mut RECT, format: DRAW_TEXT_FORMAT) -> i32 {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    unsafe { draw_text_wide(hdc, &mut wide, rect, format) }
}

/// UTF-16 バッファ版の [`draw_text`]。既に UTF-16 を持っている呼び出し側が再変換を避けて使う。
/// 空スライスなら何もせず `rect` も変更しない。
///
/// # Safety
/// `hdc` は有効な DC で、描画用フォントが選択済みであること。
pub unsafe fn draw_text_wide(
    hdc: HDC,
    text: &mut [u16],
    rect: &mut RECT,
    format: DRAW_TEXT_FORMAT,
) -> i32 {
    if text.is_empty() {
        return 0;
    }
    unsafe { DrawTextW(hdc, text, rect, format) }
}
