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
use windows::Win32::Graphics::Gdi::{
    DRAW_TEXT_FORMAT, DT_CALCRECT, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DrawTextW, HDC,
};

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

/// `hdc` に選択中のフォントで `text` を単一行で描くのに要する幅（px）。空文字列は 0。
///
/// `GetTextExtentPoint32W` ではなく `DrawTextW` の `DT_CALCRECT` で測る。**測る側と描く側が
/// 同じ関数**でないと、丸めが 1px ずれただけで描画時に `DT_END_ELLIPSIS` が働き、幅ぴったりに
/// 組み立てた文字列の末尾が「…」に食われる（名前列の中間省略 #1470 では、残したはずの
/// 拡張子がここで消える）。
///
/// # Safety
/// `hdc` は有効な DC で、描画用フォントが選択済みであること。
pub unsafe fn measure_width(hdc: HDC, text: &str) -> i32 {
    // `DT_CALCRECT` + `DT_SINGLELINE` は入力矩形の幅を無視して必要な幅を書き戻すため、
    // 呼び出し側があらかじめ広い矩形を用意する必要はない。
    let mut rect = RECT::default();
    unsafe {
        draw_text(
            hdc,
            text,
            &mut rect,
            DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
        );
    }
    rect.right - rect.left
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC};

    fn calc_format() -> DRAW_TEXT_FORMAT {
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX
    }

    /// 空文字列は `DrawTextW` を呼ばずに 0 を返し、矩形も触らない（#1073 の再発防止）。
    /// 旧実装はここで空 `Vec<u16>` のダングリングポインタを Win32 へ渡していた。
    #[test]
    fn empty_text_is_not_drawn() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 100,
                bottom: 0,
            };
            assert_eq!(draw_text(hdc, "", &mut rect, calc_format()), 0);
            assert_eq!(
                (rect.left, rect.top, rect.right, rect.bottom),
                (0, 0, 100, 0),
                "空文字列では矩形を書き換えない"
            );
            let _ = DeleteDC(hdc);
        }
    }

    /// 空でなければ従来どおり `DrawTextW` へ委譲する（`DT_CALCRECT` で高さが入る）。
    #[test]
    fn non_empty_text_is_delegated() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 1000,
                bottom: 0,
            };
            assert!(draw_text(hdc, "NextFiler", &mut rect, calc_format()) > 0);
            assert!(rect.bottom > rect.top, "DT_CALCRECT が高さを返す");
            let _ = DeleteDC(hdc);
        }
    }

    /// バッファ版も同じく空スライスを弾く。
    #[test]
    fn empty_wide_buffer_is_not_drawn() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 100,
                bottom: 0,
            };
            let mut empty: Vec<u16> = Vec::new();
            assert_eq!(draw_text_wide(hdc, &mut empty, &mut rect, calc_format()), 0);
            assert_eq!(rect.bottom, 0);
            let _ = DeleteDC(hdc);
        }
    }

    /// 幅の実測が「入力矩形の広さ」に左右されないこと（#1470）。
    ///
    /// `DT_CALCRECT` が入力幅で頭打ちになる実装だと、`RECT::default()`（幅 0）から測った値が
    /// 常に 0 になり、中間省略の二分探索が「何を入れても収まらない」側へ倒れる。
    #[test]
    fn measure_width_does_not_depend_on_the_input_rect() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let one = measure_width(hdc, "M");
            let many = measure_width(hdc, "MMMMMMMMMM");
            assert!(one > 0, "幅 0 の矩形から測れていない");
            assert!(many > one, "文字数に応じて広がっていない: {one} / {many}");
            assert_eq!(measure_width(hdc, ""), 0, "空文字列は 0");
            let _ = DeleteDC(hdc);
        }
    }
}
