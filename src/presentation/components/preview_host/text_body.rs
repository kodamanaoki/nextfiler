//! プレビュー本文を載せる読み取り専用の EDIT 子ウィンドウ（#1362）。
//!
//! #795 から #1361 までの本文表示は `DrawTextW(DT_WORDBREAK)` の一発描画で、**ペインに収まら
//! ない部分は単に見えなかった**（スクロールバーも無い）。本文内検索・範囲選択・コピーを足すに
//! あたって自前の行レイアウトを起こすこともできるが、行分割・ヒットテスト・キャレット・選択
//! 範囲・クリップボード・キーボード移動・IME を全部書き起こすことになる。ここでは代わりに
//! **読み取り専用の EDIT を 1 枚敷く**——選択・`Ctrl+C`・スクロール・`PageUp`/`Home` などが
//! Win32 の実装でそのまま入り、検索の候補ジャンプも `EM_SETSEL` + `EM_SCROLLCARET` で足りる。
//!
//! 配色は親（[`super::PreviewHost`]）が `WM_CTLCOLOREDIT` で返すブラシと文字色で与える。
//! EDIT へ `DarkMode_CFD` を掛けると `WM_CTLCOLOREDIT` が飛ばなくなる（#833 実測）ので、
//! ここで当てるのはスクロールバーのための `DarkMode_Explorer` だけにする。

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    EM_GETSEL, EM_SCROLLCARET, EM_SETLIMITTEXT, EM_SETSEL, SetWindowTheme,
};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, ES_AUTOVSCROLL, ES_MULTILINE, ES_NOHIDESEL, ES_READONLY, HMENU, MoveWindow,
    SW_HIDE, SW_SHOW, SendMessageW, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_SETFONT, WS_CHILD, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

/// EDIT が一度に抱えられる文字数の上限。
///
/// 本文は [`TEXT_PREVIEW_LIMIT_BYTES`] で頭打ちだが、そこはバイト数で、UTF-16 の文字数とは
/// 一致しない（1 バイト文字ばかりのファイルが最大長になったときが最悪）。上限まで読んだ本文に
/// 「以下省略」の注記も付くので、素の上限より十分大きい値を明示しておく。既定のままだと
/// OS のバージョンによって切り詰められる。
///
/// [`TEXT_PREVIEW_LIMIT_BYTES`]: crate::application::preview::TEXT_PREVIEW_LIMIT_BYTES
const TEXT_LIMIT_CHARS: usize = 4 * 1024 * 1024;

/// 本文を載せる読み取り専用の EDIT。
pub struct TextBody {
    hwnd: HWND,
}

impl TextBody {
    /// 親の子として非表示で生成する。
    ///
    /// 失敗したら `None`。そのときテキストのプレビューは**空のペイン**になる（本文を描く経路は
    /// この EDIT だけなので、代わりの描画は持たない）。`CreateWindowExW` がここで失敗するのは
    /// プロセスがウィンドウを作れない状況で、ホスト自身（`PreviewHost::create`）や検索バーも
    /// 同様に失敗する。
    pub fn create(parent: HWND, id: i32) -> Option<Self> {
        // 折り返しは EDIT の既定（`ES_AUTOHSCROLL` を付けないこと）で、従来の `DT_WORDBREAK` と
        // 同じ見え方になる。`ES_NOHIDESEL` は検索バーへフォーカスが移っても選択を残すために要る
        // ——これが無いと「見つかった場所」が入力欄へ移った瞬間に見えなくなる。
        let style = WS_CHILD.0
            | WS_VSCROLL.0
            | ES_MULTILINE as u32
            | ES_READONLY as u32
            | ES_NOHIDESEL as u32
            | ES_AUTOVSCROLL as u32;
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                w!(""),
                WINDOW_STYLE(style),
                0,
                0,
                0,
                0,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )
        }
        .ok()?;
        unsafe {
            SendMessageW(
                hwnd,
                EM_SETLIMITTEXT,
                Some(WPARAM(TEXT_LIMIT_CHARS)),
                Some(LPARAM(0)),
            );
        }
        Some(Self { hwnd })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// スクロールバーの配色をテーマへ合わせる。
    ///
    /// 面と文字は親の `WM_CTLCOLOREDIT` が担うので、ここで触るのは非クライアント側だけ。
    /// ライトへ戻すときはテーマを外す（`DarkMode_Explorer` を当てたままだと暗いつまみが残る）。
    pub fn apply_theme(&self, dark: bool) {
        crate::presentation::dark_mode::allow_dark_mode_for_window(self.hwnd, dark);
        unsafe {
            let _ = SetWindowTheme(
                self.hwnd,
                if dark {
                    w!("DarkMode_Explorer")
                } else {
                    PCWSTR::null()
                },
                PCWSTR::null(),
            );
        }
    }

    /// 本文のフォントを差し替える（DPI 変更時, #1126）。
    pub fn set_font(&self, font: Option<HFONT>) {
        unsafe {
            SendMessageW(
                self.hwnd,
                WM_SETFONT,
                Some(WPARAM(font.map(|f| f.0 as usize).unwrap_or(0))),
                Some(LPARAM(1)),
            );
        }
    }

    /// 本文を差し替える。渡す文字列は [`normalize_newlines`] 済みであること。
    ///
    /// 検索の位置合わせは EDIT が持っている文字列の UTF-16 オフセットで行うので、
    /// **ここへ渡した文字列と検索対象の文字列は同一でなければならない**。改行の正規化を
    /// この中でやらないのはそのためで、呼び出し側が正規化済みの 1 本を両方へ配る。
    pub fn set_text(&self, body: &str) {
        let wide: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
        }
    }

    pub fn set_bounds(&self, rc: &RECT) {
        unsafe {
            let _ = MoveWindow(
                self.hwnd,
                rc.left,
                rc.top,
                (rc.right - rc.left).max(0),
                (rc.bottom - rc.top).max(0),
                true,
            );
        }
    }

    pub fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    pub fn set_focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// 範囲を選択してその位置までスクロールする（検索の候補ジャンプ）。位置は UTF-16 オフセット。
    pub fn select(&self, start: u32, end: u32) {
        unsafe {
            SendMessageW(
                self.hwnd,
                EM_SETSEL,
                Some(WPARAM(start as usize)),
                Some(LPARAM(end as isize)),
            );
            SendMessageW(self.hwnd, EM_SCROLLCARET, Some(WPARAM(0)), Some(LPARAM(0)));
        }
    }

    /// 現在の選択範囲（UTF-16 オフセットの `(start, end)`）。選択が無ければ両方がキャレット位置。
    pub fn selection(&self) -> (u32, u32) {
        let mut start = 0u32;
        let mut end = 0u32;
        unsafe {
            SendMessageW(
                self.hwnd,
                EM_GETSEL,
                Some(WPARAM(&mut start as *mut u32 as usize)),
                Some(LPARAM(&mut end as *mut u32 as isize)),
            );
        }
        (start, end)
    }
}

/// EDIT が行末として解釈できるよう改行を `\r\n` へ揃える。
///
/// **EDIT は `\r\n` しか改行として扱わない。** 素の `\n`（LF のみ）を流し込むと改行されずに
/// 制御文字のグリフが並び、`\r` だけのファイル（古い Mac）も同様になる。プレビューはファイルの
/// 中身をそのまま載せる器なので、この正規化を通らない経路があってはならない。
///
/// 正規化は**検索の位置合わせにも効く**。返した文字列がそのまま EDIT の中身になるので、
/// 検索は必ずこの戻り値に対して行う（元の本文で数えると `\n` 1 個につき 1 単位ずつずれる）。
pub fn normalize_newlines(body: &str) -> String {
    // 追加されるのは高々「改行の数」ぶんなので、素の長さから始めれば再確保はほぼ起きない。
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                // CRLF は 1 つの改行として畳む（`\r` を見た時点で続く `\n` を食べる）。
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\r\n");
            }
            '\n' => out.push_str("\r\n"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_line_feeds_become_crlf() {
        assert_eq!(normalize_newlines("a\nb"), "a\r\nb");
    }

    /// 既に CRLF の本文を二重に変換しない（`\r\n\n` になると空行が増える）。
    #[test]
    fn existing_crlf_is_left_as_one_break() {
        assert_eq!(normalize_newlines("a\r\nb"), "a\r\nb");
    }

    /// `\r` だけの本文（古い Mac 由来）も改行として扱う。
    #[test]
    fn lone_carriage_returns_become_crlf() {
        assert_eq!(normalize_newlines("a\rb"), "a\r\nb");
    }

    /// 連続した改行は連続した改行のまま（空行が潰れない）。
    #[test]
    fn consecutive_breaks_are_preserved() {
        assert_eq!(normalize_newlines("a\n\nb"), "a\r\n\r\nb");
        assert_eq!(normalize_newlines("a\r\n\r\nb"), "a\r\n\r\nb");
    }

    /// 混在していても行数は変わらない。
    #[test]
    fn mixed_endings_yield_the_same_number_of_lines() {
        let out = normalize_newlines("a\rb\nc\r\nd");
        assert_eq!(out, "a\r\nb\r\nc\r\nd");
        assert_eq!(out.matches("\r\n").count(), 3);
    }

    #[test]
    fn text_without_breaks_is_unchanged() {
        assert_eq!(normalize_newlines("abc"), "abc");
        assert_eq!(normalize_newlines(""), "");
    }

    /// 末尾の改行も落とさない。
    #[test]
    fn a_trailing_break_survives() {
        assert_eq!(normalize_newlines("a\n"), "a\r\n");
    }
}
