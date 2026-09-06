//! プレビュー本文を載せる読み取り専用の EDIT 子ウィンドウ（#1362）。
//!
//! #795 から #1361 までの本文表示は `DrawTextW(DT_WORDBREAK)` の一発描画で、**ペインに収まら
//! ない部分は単に見えなかった**（スクロールバーも無い）。本文内検索・範囲選択・コピーを足すに
//! あたって自前の行レイアウトを起こすこともできるが、行分割・ヒットテスト・キャレット・選択
//! 範囲・クリップボード・キーボード移動・IME を全部書き起こすことになる。ここでは代わりに
//! **読み取り専用の EDIT を 1 枚敷く**——選択・`Ctrl+C`・スクロール・`PageUp`/`Home` などが
//! Win32 の実装でそのまま入り、検索の候補ジャンプも `EM_SETSEL` + `EM_SCROLLCARET` で足りる。
//!
//! 配色は親（[`super::PreviewHost`]）が返すブラシと文字色で与える。**`ES_READONLY` の EDIT が
//! 親へ送るのは `WM_CTLCOLOREDIT` ではなく `WM_CTLCOLORSTATIC`** なので、親は両方を受ける
//! （`dialog_theme::on_ctl_color` も同じ規則で分岐している）。EDIT へ `DarkMode_CFD` を掛けると
//! `WM_CTLCOLOR*` が飛ばなくなる（#833 実測）ので、ここで当てるのはスクロールバーのための
//! `DarkMode_Explorer` だけにする。

use windows::Win32::Foundation::RECT;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    EM_GETSEL, EM_SCROLLCARET, EM_SETLIMITTEXT, EM_SETSEL, SetWindowTheme,
};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, ES_AUTOVSCROLL, ES_MULTILINE, ES_NOHIDESEL, ES_READONLY, GetParent, HMENU,
    MoveWindow, SW_HIDE, SW_SHOW, SendMessageW, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CONTEXTMENU, WM_SETFONT, WS_CHILD, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

/// 本文 EDIT のサブクラス ID。
const BODY_SUBCLASS_ID: usize = 1;

/// EDIT が一度に抱えられる文字数の上限。
///
/// 本文は [`TEXT_PREVIEW_FULL_LIMIT_BYTES`]（全文読み込み, #2002）で頭打ちだが、そこはバイト数
/// で、UTF-16 の文字数とは一致しない。最悪は 1 バイト文字ばかりのファイルで、8MiB のバイト列が
/// そのまま 8Mi 文字になる。さらに [`to_edit_text`] が改行を `\r\n` へ揃えるので、全部が改行なら
/// **倍の 16Mi 文字**になり、そこへ「以下省略」の注記が数十文字乗る。境界ちょうどで足りなく
/// なる値を選ばないよう、素の上限の 4 倍を明示しておく（上限を積むだけなので余らせても費用は
/// 無い）。既定のままだと OS のバージョンによって切り詰められる（#1362 の実測）。
///
/// **ここが本文より小さいと、載らなかった範囲へ検索が一致を返す**（EDIT に無い場所を
/// `EM_SETSEL` で指すことになる）。全文の上限を上げるならここも一緒に上げること。
///
/// [`TEXT_PREVIEW_FULL_LIMIT_BYTES`]: crate::application::preview::TEXT_PREVIEW_FULL_LIMIT_BYTES
const TEXT_LIMIT_CHARS: usize = 32 * 1024 * 1024;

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
            // 右クリックを親（ホスト）へ通す（下の `body_subclass_proc` 参照）。
            let _ = SetWindowSubclass(hwnd, Some(body_subclass_proc), BODY_SUBCLASS_ID, 0);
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

    /// 本文を差し替える。渡す文字列は [`to_edit_text`] 済みであること。
    ///
    /// 検索の位置合わせは EDIT が持っている文字列の UTF-16 オフセットで行うので、
    /// **ここへ渡した文字列と検索対象の文字列は同一でなければならない**。正規化を
    /// この中でやらないのはそのためで、呼び出し側が正規化済みの 1 本を両方へ配る。
    ///
    /// 渡すのは NUL 終端の文字列なので、[`to_edit_text`] を通していない本文に `U+0000` が
    /// 混じっていると**そこから先が載らない**（そして検索だけが載っていない領域を指す）。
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

    /// 本文をすべて選ぶ（`Ctrl+A`）。
    ///
    /// **`ES_READONLY` の EDIT は `Ctrl+A` を実装していない**（実測。同じ窓を
    /// `EM_SETREADONLY(0)` で書き込み可へ戻すと効く）。既定処理へ渡しても何も起きないので、
    /// キーの受け口（`PreviewKeyHandler`）から明示的にここを呼ぶ。
    ///
    /// 終端は `-1`。長さを数えて渡すと 32bit の位置として解釈が割れるが、`-1` は「末尾」の
    /// 一義になる（アドレスバーの `select_all` と同じ流儀）。
    pub fn select_all(&self) {
        unsafe {
            SendMessageW(self.hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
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

/// 本文 EDIT のサブクラス。右クリックだけを親へ通す。
///
/// **EDIT クラスは `WM_CONTEXTMENU` を自分で処理して標準メニュー（コピー / すべて選択）を出し、
/// 親へ転送しない。** 本文の EDIT は内容領域のほぼ全域を覆うので、素のままだと
/// 「文字コードを指定して再表示」（#1361）へ繋がるホストの `WM_CONTEXTMENU` には
/// **12 論理px の余白でしか当たらなくなる**。ここで親へ回して従来どおりの入口を保つ。
///
/// 選択とコピーは `Ctrl+C` / `Ctrl+A` と、右クリックメニューに載せた項目（ホスト側）で行える。
unsafe extern "system" fn body_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_CONTEXTMENU
            && let Ok(parent) = GetParent(hwnd)
        {
            // `wparam` は本来メニューを要求したウィンドウ。親が自分の分岐（表示中の内容で
            // 出し分ける）を引けるよう、送り元を親に付け替えて転送する。
            return SendMessageW(
                parent,
                WM_CONTEXTMENU,
                Some(WPARAM(parent.0 as usize)),
                Some(lparam),
            );
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// 本文を EDIT へ載せられる形へ直す。
///
/// 直すのは 2 点で、どちらも**そのままだと EDIT の中身が本文と別物になる**。
///
/// 1. **改行を `\r\n` へ揃える。** EDIT は `\r\n` しか改行として扱わない。素の `\n`（LF のみ）を
///    流し込むと改行されずに制御文字のグリフが並び、`\r` だけのファイル（古い Mac）も同様になる。
/// 2. **`U+0000` を `U+FFFD` へ置き換える。** 本文は `SetWindowTextW` へ NUL 終端の文字列として
///    渡すので、**中に NUL があるとそこから先が EDIT に載らない**。NUL 詰めのログや復号の残骸で
///    実際に起きる。置き換えは 1 文字 → 1 文字（どちらも UTF-16 で 1 単位）なので、
///    オフセットの対応は崩れない。
///
/// この正規化は**検索の位置合わせの土台**でもある。返した文字列がそのまま EDIT の中身になるので、
/// 検索は必ずこの戻り値に対して行う——元の本文で数えると、`\n` 1 個につき 1 単位ずつずれるか、
/// NUL より後ろで「EDIT に存在しない場所」に一致を返す。
pub fn to_edit_text(body: &str) -> String {
    // 増えるのは高々「改行の数」ぶんなので、素の長さから始めれば再確保はほぼ起きない。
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
            '\0' => out.push('\u{FFFD}'),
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
        assert_eq!(to_edit_text("a\nb"), "a\r\nb");
    }

    /// 既に CRLF の本文を二重に変換しない（`\r\n\n` になると空行が増える）。
    #[test]
    fn existing_crlf_is_left_as_one_break() {
        assert_eq!(to_edit_text("a\r\nb"), "a\r\nb");
    }

    /// `\r` だけの本文（古い Mac 由来）も改行として扱う。
    #[test]
    fn lone_carriage_returns_become_crlf() {
        assert_eq!(to_edit_text("a\rb"), "a\r\nb");
    }

    /// 連続した改行は連続した改行のまま（空行が潰れない）。
    #[test]
    fn consecutive_breaks_are_preserved() {
        assert_eq!(to_edit_text("a\n\nb"), "a\r\n\r\nb");
        assert_eq!(to_edit_text("a\r\n\r\nb"), "a\r\n\r\nb");
    }

    /// 混在していても行数は変わらない。
    #[test]
    fn mixed_endings_yield_the_same_number_of_lines() {
        let out = to_edit_text("a\rb\nc\r\nd");
        assert_eq!(out, "a\r\nb\r\nc\r\nd");
        assert_eq!(out.matches("\r\n").count(), 3);
    }

    #[test]
    fn text_without_breaks_is_unchanged() {
        assert_eq!(to_edit_text("abc"), "abc");
        assert_eq!(to_edit_text(""), "");
    }

    /// 末尾の改行も落とさない。
    #[test]
    fn a_trailing_break_survives() {
        assert_eq!(to_edit_text("a\n"), "a\r\n");
    }

    /// **NUL は置き換える。** 素通しすると `SetWindowTextW` がそこで切り、EDIT に載らない領域へ
    /// 検索が一致を返す（選択が別の場所に付く／どこにも付かない）。
    #[test]
    fn an_embedded_nul_is_replaced_so_the_rest_still_loads() {
        let out = to_edit_text("a\0b");
        assert_eq!(out, "a\u{FFFD}b");
        assert!(!out.contains('\0'), "NUL が残っていると本文が途中で切れる");
    }

    /// 置き換えは 1 文字 → 1 文字で、UTF-16 の長さも変わらない（検索のオフセットが崩れない）。
    #[test]
    fn the_nul_replacement_keeps_the_utf16_length() {
        let src = "ab\0cd";
        let out = to_edit_text(src);
        assert_eq!(
            out.encode_utf16().count(),
            src.encode_utf16().count(),
            "長さが変わるとオフセットの対応が崩れる"
        );
    }
}
