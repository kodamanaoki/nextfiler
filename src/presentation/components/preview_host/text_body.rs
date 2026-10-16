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
//!
//! # 矩形（ブロック）選択は EDIT の上に重ねる（#2003）
//!
//! EDIT の選択は「開始〜終了」の 1 区間しか表せず、`EM_SETSEL` もその形しか受けないので、
//! 行ごとに桁範囲を持つ矩形選択は EDIT では表現できない。かといって RichEdit へ移っても矩形
//! 選択は無く、自前の行レイアウトへ踏み込むと #1362 が避けた費用をそのまま払う。ここでは
//! **EDIT を残し、サブクラスで 3 つを足す**——(1) 行 index × x ピクセルの選択モデル
//! （[`super::block_selection`]）、(2) EDIT を `WM_PRINTCLIENT` でメモリ DC へ描かせて矩形を
//! 重ね、更新矩形ぶんだけ転送するダブルバッファの重ね描き、(3) `Alt`+ドラッグのマウス処理と
//! 行ごとの切り出し。
//!
//! **重ね描きが成立する不変条件は「矩形があるあいだ EDIT 自身の選択は空」である。** EDIT は
//! 選択の変化を `WM_PAINT` を経ずに直接描く（実測: `EM_SETSEL` の直後、`UpdateWindow` の前に
//! ハイライト色が載り、paint 回数は増えない）。EDIT の選択が動くと重ね描きの上から塗られる
//! ので、矩形を始めるときに EDIT の選択をキャレットだけへ畳み、EDIT の選択が変わる操作
//! （`EM_SETSEL`・キーボード移動・Alt なしクリック）では矩形のほうを捨てる。スクロールは
//! `ScrollWindow` で画素ごと動くので、矩形は行に張り付いたまま動き、露出した帯だけが
//! `WM_PAINT` で描き直される。EDIT に画面へ直接描かせてから矩形を重ねる 2 段階は、ドラッグの
//! たびに「地色の文字 → 反転色」が画面に出て激しくちらつく（実機で確認）ので採らない。
//!
//! キーボードでの伸長（#2050、`Alt+Shift+矢印/Home/End`）も同じ矩形モデルに載る。矩形が無ければ
//! EDIT のキャレットを anchor にして始め（[`caret_point`]）、以後は active だけを 1 行 / 1 桁
//! ずつ動かす（[`step_block`]）。作る・伸ばすの合流点は [`begin_block_at_point`] /
//! [`extend_block_to_point`] の 2 つで、マウスもキーボードもそこへ落ちる。`Alt` 併用キーは
//! `WM_SYSKEYDOWN` で届くので、下の「キーで捨てる」（`WM_KEYDOWN`）には掛からない。
//!
//! 行の同定は `EM_LINEINDEX` / `EM_GETFIRSTVISIBLELINE`（32bit）で行い、`EM_CHARFROMPOS` は
//! 使わない——戻り値が 16bit に丸まる（#1362 の `EM_GETSEL` と同型。70,000 行で実測）。
//! x → 桁は `GetTextExtentExPointW` の累積幅で、タブだけは GDI が展開しないので自前で
//! `8 × tmAveCharWidth` の位置へ飛ばす。

use super::block_selection::{
    BlockPoint, BlockSelection, BlockStep, RowSpan, char_boundaries, join_rows, line_at, row_span,
    step_x,
};
use std::cell::RefCell;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject, ETO_CLIPPED, EndPaint,
    ExtTextOutW, FillRect, GetDC, GetSysColor, GetSysColorBrush, GetTextExtentExPointW,
    GetTextMetricsW, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, IntersectClipRect, InvalidateRect,
    PAINTSTRUCT, ReleaseDC, SRCCOPY, ScreenToClient, SelectObject, SetBkMode, SetTextColor,
    SetViewportOrgEx, TEXTMETRICW, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    EM_GETFIRSTVISIBLELINE, EM_GETLINE, EM_GETLINECOUNT, EM_GETRECT, EM_GETSEL, EM_LINEFROMCHAR,
    EM_LINEINDEX, EM_LINELENGTH, EM_LINESCROLL, EM_SCROLLCARET, EM_SETLIMITTEXT, EM_SETSEL,
    SetWindowTheme,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_LWIN,
    VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, ES_AUTOVSCROLL, ES_MULTILINE, ES_NOHIDESEL, ES_READONLY, GetCaretPos,
    GetCursorPos, GetParent, HMENU, KillTimer, MoveWindow, PRF_CLIENT, SW_HIDE, SW_SHOW,
    SendMessageW, SetTimer, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CAPTURECHANGED, WM_CONTEXTMENU, WM_COPY, WM_CTLCOLORSTATIC, WM_GETFONT, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_PRINTCLIENT,
    WM_SETFONT, WM_SETTEXT, WM_SIZE, WM_TIMER, WS_CHILD, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

/// 本文 EDIT のサブクラス ID。
const BODY_SUBCLASS_ID: usize = 1;

/// 矩形選択のドラッグ中、ペインの外へ出たときの自動スクロールのタイマー ID（#2003）。
const BLOCK_SCROLL_TIMER_ID: usize = 0x2003;
/// 自動スクロールの間隔（ms）。EDIT 自身のドラッグ選択の自動スクロールと同程度の速さ。
const BLOCK_SCROLL_INTERVAL_MS: u32 = 50;
/// EDIT の既定のタブ幅は平均文字幅の 8 倍（`EM_SETTABSTOPS` を送っていない本文に対して）。
const EDIT_DEFAULT_TAB_CHARS: i32 = 8;

/// 矩形選択の状態（#2003）。サブクラスへ `dwRefData` として生ポインタで渡す。
///
/// `RefCell` なのは、`TextBody` のメソッド（`&self`）とサブクラス手続きの両方から触るため。
/// UI スレッドの上でしか動かないので競合はしないが、**借用を握ったまま Win32 を呼ばない**
/// （`SetFocus` / `EM_LINESCROLL` は同期で再入する）。
#[derive(Default)]
struct BlockState {
    /// 現在の矩形。`None` は選択なし。
    ///
    /// **`Alt`+クリックの直後、最初にマウスが動くまでは幅 0 の矩形がここに居る**（anchor と
    /// active が同じ点）。それを「選択がある」と外へ見せると、その一瞬に `Ctrl+C` が来た
    /// ときに空文字列でクリップボードを上書きする。外へ出す入口は [`Self::selected`] に
    /// 限り、幅 0 はそこで `None` に畳む。ドラッグを終えた時点で幅 0 なら捨てる（`end_drag`）。
    selection: Option<BlockSelection>,
    /// `Alt`+ドラッグの最中か（マウスを捕捉している）。
    dragging: bool,
}

impl BlockState {
    /// 幅のある矩形。幅 0（クリックしただけ）は選択と見なさない。
    fn selected(&self) -> Option<BlockSelection> {
        self.selection.filter(|s| !s.is_empty())
    }
}

/// 矩形選択の算出に要る EDIT の寸法。塗るたび・切り出すたびに EDIT から取り直す。
#[derive(Debug, Clone, Copy)]
struct EditMetrics {
    /// 書式矩形（`EM_GETRECT`）。本文はこの中に描かれ、行の x 原点は `left`。
    /// **左余白（`EM_GETMARGINS`）は既にこの矩形へ畳まれている**（実測: 余白 3 のとき
    /// `left` = 3 で、`EM_POSFROMCHAR(0).x` も 3）。余白をもう一度足すと全桁が右へずれる。
    fmt: RECT,
    first_visible: i32,
    line_count: i32,
    /// 1 行の高さ。EDIT は `tmHeight` で行を刻む（external leading は足さない。実測）。
    line_height: i32,
    /// タブ幅（ピクセル）。
    tab_width: i32,
    /// 平均文字幅（`tmAveCharWidth`）。等幅フォントなので「1 桁」の幅に一致する。キーボードで
    /// 行末より右へ矩形を伸ばすときの 1 歩（#2050）。
    ave_char_width: i32,
    font: HFONT,
}

impl EditMetrics {
    /// 行の x 原点（桁 0 の x）。横スクロールは無い（`ES_AUTOHSCROLL` を付けていない）ので
    /// 全行で同じ。
    fn origin_x(&self) -> i32 {
        self.fmt.left
    }

    /// 見た目の行 `line` の上端 y。
    fn line_top(&self, line: i32) -> i32 {
        self.fmt.top + (line - self.first_visible) * self.line_height
    }

    /// 書式矩形に収まる最後の行（部分的に見えている行を含む）。
    fn last_visible(&self) -> i32 {
        if self.line_height <= 0 {
            return self.first_visible;
        }
        let rows = (self.fmt.bottom - self.fmt.top + self.line_height - 1) / self.line_height;
        (self.first_visible + rows).min(self.line_count - 1)
    }

    /// 書式矩形に**まるごと**収まる最後の行。キーボードで矩形を下へ伸ばしたとき、ここより下の行へ
    /// 行くならスクロールで追随する（#2050）。半分だけ見えている行で止めると、伸ばした先の
    /// 文字が読めない。
    fn last_fully_visible(&self) -> i32 {
        if self.line_height <= 0 {
            return self.first_visible;
        }
        let rows = ((self.fmt.bottom - self.fmt.top) / self.line_height).max(1);
        self.first_visible + rows - 1
    }
}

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
    /// 矩形選択の状態（#2003）。サブクラス手続きが `dwRefData` 経由で同じ Box を見る。
    block: Box<RefCell<BlockState>>,
}

impl Drop for TextBody {
    fn drop(&mut self) {
        // サブクラスは `block` の生ポインタを持っているので、Box を落とす前に外す。
        // ホスト（親）の `WM_DESTROY` で `HostState` ごと落ちる時点では EDIT はまだ生きている
        // （子の破棄は親の `WM_DESTROY` の後）。外せなかった（窓が既に無い）なら以後この
        // 手続きは呼ばれないので、そのまま落として問題ない。
        unsafe {
            let _ = RemoveWindowSubclass(self.hwnd, Some(body_subclass_proc), BODY_SUBCLASS_ID);
        }
    }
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
        let block: Box<RefCell<BlockState>> = Box::default();
        unsafe {
            SendMessageW(
                hwnd,
                EM_SETLIMITTEXT,
                Some(WPARAM(TEXT_LIMIT_CHARS)),
                Some(LPARAM(0)),
            );
            // 右クリックを親（ホスト）へ通し、矩形選択を載せる（下の `body_subclass_proc` 参照）。
            // `dwRefData` は Box の中身へのポインタ。Box は `TextBody` が所有し、`Drop` で
            // サブクラスを外してから落ちる。
            let _ = SetWindowSubclass(
                hwnd,
                Some(body_subclass_proc),
                BODY_SUBCLASS_ID,
                &*block as *const RefCell<BlockState> as usize,
            );
        }
        Some(Self { hwnd, block })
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

    /// EDIT 自身の（線形の）選択が空でないか。
    pub fn has_linear_selection(&self) -> bool {
        let (start, end) = self.selection();
        start != end
    }

    /// EDIT 自身の選択をクリップボードへ（`WM_COPY`。読み取り専用でも効く）。
    pub fn copy_linear_selection(&self) {
        unsafe {
            SendMessageW(self.hwnd, WM_COPY, Some(WPARAM(0)), Some(LPARAM(0)));
        }
    }

    // --- 矩形選択（#2003）---

    /// 幅のある矩形選択があるか。
    pub fn has_block_selection(&self) -> bool {
        self.block.borrow().selected().is_some()
    }

    /// 矩形選択を捨てる（塗りも消す）。無ければ何もしない。
    pub fn clear_block_selection(&self) {
        unsafe { clear_block(self.hwnd, &self.block) };
    }

    /// 矩形選択を EDIT クライアント座標 `(x, y)` から始める。
    ///
    /// マウスの `Alt`+クリックが通る関数で、テストからも同じ経路で矩形を作れるように公開
    /// している。EDIT 自身の選択はキャレットだけへ畳む（モジュール doc の不変条件）。
    pub fn begin_block_at(&self, x: i32, y: i32) {
        unsafe { begin_block(self.hwnd, &self.block, x, y, false) };
    }

    /// 矩形選択の対角を `(x, y)` へ伸ばす。矩形が無ければ何もしない。
    pub fn extend_block_to(&self, x: i32, y: i32) {
        unsafe { extend_block(self.hwnd, &self.block, x, y) };
    }

    /// 矩形選択の対角をキーボードで 1 歩動かす（#2050、`Alt+Shift+矢印/Home/End`）。
    ///
    /// 矩形が無ければ EDIT のキャレット位置を anchor にして始め、そこから 1 歩動かす。
    /// 動かした先の行が見えていなければ `EM_LINESCROLL` で追随する（マウスの自動スクロールと
    /// 同じ見え方）。本文が無い（フォント未設定）なら何もしない。
    pub fn extend_block_by(&self, step: BlockStep) {
        unsafe { step_block(self.hwnd, &self.block, step) };
    }

    /// 矩形選択の中身。各行の該当する桁範囲を切り出し、`\r\n` で連結したもの。
    /// 矩形が無ければ `None`。
    pub fn block_text(&self) -> Option<String> {
        let selection = self.block.borrow().selected()?;
        unsafe { Some(block_text(self.hwnd, selection)) }
    }
}

/// 本文 EDIT のサブクラス。右クリックを親へ通し、矩形選択を載せる。
///
/// **EDIT クラスは `WM_CONTEXTMENU` を自分で処理して標準メニュー（コピー / すべて選択）を出し、
/// 親へ転送しない。** 本文の EDIT は内容領域のほぼ全域を覆うので、素のままだと
/// 「文字コードを指定して再表示」（#1361）へ繋がるホストの `WM_CONTEXTMENU` には
/// **12 論理px の余白でしか当たらなくなる**。ここで親へ回して従来どおりの入口を保つ。
/// その結果 EDIT 標準のコピーメニューも出なくなるので、コピーの入口はキー（`Ctrl+C`）と
/// ホストの右クリックメニュー（`IDM_PREVIEW_COPY_TEXT`）になる。
///
/// 矩形選択（#2003）のメッセージはここが**唯一の合流点**である。EDIT の状態が変わる操作
/// （`WM_SETTEXT` / `WM_SETFONT` / `WM_SIZE` / `EM_SETSEL` / キー / Alt なしクリック）は
/// 呼び出し元がどこであれ EDIT へのメッセージに畳まれるので、呼び出し元ごとに「矩形を捨てる」
/// を書かず、ここで一括して捨てる。
unsafe extern "system" fn body_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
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
        // SAFETY: `dwRefData` は `TextBody::create` が渡した `Box<RefCell<BlockState>>` の中身で、
        // `TextBody::drop` がサブクラスを外すまで生きている。
        let Some(block) = (data as *const RefCell<BlockState>).as_ref() else {
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_PAINT => {
                // 借用を外してから描く（描画の中で EDIT へ送るメッセージがこの手続きを再入する）。
                let selection = block.borrow().selected();
                let Some(selection) = selection else {
                    return DefSubclassProc(hwnd, msg, wparam, lparam);
                };
                // **矩形があるあいだはダブルバッファで描く。** EDIT に画面へ直接描かせてから
                // その上に矩形を塗ると、行ごとに「地色で塗られた文字 → 反転色」の 2 段階が
                // 画面に出て、ドラッグ中はそれが毎回走るので激しくちらつく（実機で確認）。
                // 代わりに EDIT を `WM_PRINTCLIENT` でメモリ DC へ描かせ、矩形を重ねてから
                // 更新矩形ぶんだけを 1 回で転送する。`DefSubclassProc` は次の手続きへ渡す
                // だけなので、ここから `WM_PRINTCLIENT` を渡してもこの腕は再入しない。
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.is_invalid() {
                    paint_buffered(hwnd, hdc, &ps.rcPaint, selection);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = client_point(lparam);
                if GetKeyState(VK_MENU.0 as i32) < 0 {
                    // `Alt`+クリックで矩形を始める（`Shift` も押していれば既存の矩形を伸ばす）。
                    // EDIT の既定処理へは渡さない——渡すと EDIT 自身のドラッグ選択が始まり、
                    // 不変条件（EDIT の選択は空）が崩れる。フォーカスは EDIT が取るはずだった
                    // ぶんを自分で取る。
                    let _ = SetFocus(Some(hwnd));
                    let extend = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    begin_block(hwnd, block, x, y, extend);
                    block.borrow_mut().dragging = true;
                    SetCapture(hwnd);
                    return LRESULT(0);
                }
                // Alt なしのクリックは EDIT のキャレット移動・選択。矩形は捨てて素通し。
                clear_block(hwnd, block);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            WM_MOUSEMOVE if block.borrow().dragging => {
                let (x, y) = client_point(lparam);
                drag_block_to(hwnd, block, x, y);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == BLOCK_SCROLL_TIMER_ID => {
                // ペインの外で止まっているカーソルぶんのスクロールを続ける。捕捉が外れていたら
                // （`WM_CAPTURECHANGED` を取りこぼした場合の保険）止める。
                if block.borrow().dragging && GetCapture() == hwnd {
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() {
                        let _ = ScreenToClient(hwnd, &mut pt);
                        drag_block_to(hwnd, block, pt.x, pt.y);
                    }
                } else {
                    let _ = KillTimer(Some(hwnd), BLOCK_SCROLL_TIMER_ID);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP if block.borrow().dragging => {
                // `ReleaseCapture` は同期で `WM_CAPTURECHANGED` を起こし、そこでドラッグを
                // 終える（外から捕捉を取り上げられた場合と同じ経路にする）。
                let _ = ReleaseCapture();
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                end_drag(hwnd, block);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            WM_LBUTTONDBLCLK => {
                clear_block(hwnd, block);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            WM_KEYDOWN => {
                // 修飾キー単独では捨てない（`Ctrl` を押した時点で消えると `Ctrl+C` が
                // 空振りする）。それ以外のキーは EDIT のキャレットか選択を動かすので捨てる。
                // `Ctrl+C` / `Esc` 自体はキーのレーン（`PreviewKeyHandler`）が先に消費して
                // いるので、矩形があるあいだここへは届かない。
                let vk = wparam.0 as u16;
                let is_modifier =
                    [VK_SHIFT.0, VK_CONTROL.0, VK_MENU.0, VK_LWIN.0, VK_RWIN.0].contains(&vk);
                if !is_modifier {
                    clear_block(hwnd, block);
                }
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            // 本文・フォント・寸法が変わると行の折り返しが変わり、矩形の行 index も x も
            // 別の場所を指す。EDIT 自身の選択が変わるときは重ね描きの上から塗られる。
            // どれも矩形を捨てる（`EM_SETSEL` は `begin_block` 自身も送るので、そちらは
            // 先に捨ててから送っている）。
            WM_SETTEXT | WM_SETFONT | WM_SIZE => {
                clear_block(hwnd, block);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            EM_SETSEL => {
                clear_block(hwnd, block);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// `WM_LBUTTONDOWN` などの `lParam` からクライアント座標を取り出す（符号付き 16bit × 2）。
fn client_point(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

/// EDIT から寸法一式を取る。フォントが無い（`WM_SETFONT` 前）なら `None`。
unsafe fn edit_metrics(hwnd: HWND) -> Option<EditMetrics> {
    unsafe {
        let font =
            HFONT(SendMessageW(hwnd, WM_GETFONT, Some(WPARAM(0)), Some(LPARAM(0))).0 as *mut _);
        let mut fmt = RECT::default();
        SendMessageW(
            hwnd,
            EM_GETRECT,
            Some(WPARAM(0)),
            Some(LPARAM(&mut fmt as *mut RECT as isize)),
        );
        let first_visible = SendMessageW(
            hwnd,
            EM_GETFIRSTVISIBLELINE,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        )
        .0 as i32;
        let line_count =
            SendMessageW(hwnd, EM_GETLINECOUNT, Some(WPARAM(0)), Some(LPARAM(0))).0 as i32;

        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return None;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let mut tm = TEXTMETRICW::default();
        let ok = GetTextMetricsW(hdc, &mut tm).as_bool();
        SelectObject(hdc, old);
        ReleaseDC(Some(hwnd), hdc);
        if !ok || tm.tmHeight <= 0 {
            return None;
        }
        Some(EditMetrics {
            fmt,
            first_visible,
            line_count,
            line_height: tm.tmHeight,
            tab_width: tm.tmAveCharWidth * EDIT_DEFAULT_TAB_CHARS,
            ave_char_width: tm.tmAveCharWidth,
            font,
        })
    }
}

/// 見た目の行 `line` の文字列（改行を含まない。`EM_GETLINE`）。
unsafe fn line_text(hwnd: HWND, line: i32) -> Vec<u16> {
    unsafe {
        let index = SendMessageW(
            hwnd,
            EM_LINEINDEX,
            Some(WPARAM(line as usize)),
            Some(LPARAM(0)),
        )
        .0;
        if index < 0 {
            return Vec::new();
        }
        let len = SendMessageW(
            hwnd,
            EM_LINELENGTH,
            Some(WPARAM(index as usize)),
            Some(LPARAM(0)),
        )
        .0
        .max(0) as usize;
        if len == 0 {
            return Vec::new();
        }
        // `EM_GETLINE` は先頭の 1 ワードにバッファ長を入れて渡す。コピーされた長さが返る。
        let mut buf = vec![0u16; len + 1];
        buf[0] = (len + 1).min(u16::MAX as usize) as u16;
        let copied = SendMessageW(
            hwnd,
            EM_GETLINE,
            Some(WPARAM(line as usize)),
            Some(LPARAM(buf.as_mut_ptr() as isize)),
        )
        .0
        .clamp(0, len as isize) as usize;
        buf.truncate(copied);
        buf
    }
}

/// 行の文字ごとの x 境界（クライアント座標）。`hdc` にはフォントが選択済みであること。
unsafe fn boundaries_on(hdc: HDC, metrics: &EditMetrics, chars: &[u16]) -> Vec<i32> {
    let origin = metrics.origin_x();
    let mut boundaries = char_boundaries(chars, metrics.tab_width, |run| unsafe {
        let mut dx = vec![0i32; run.len()];
        let mut size = SIZE::default();
        let ok = GetTextExtentExPointW(
            hdc,
            PCWSTR(run.as_ptr()),
            run.len() as i32,
            i32::MAX,
            None,
            Some(dx.as_mut_ptr()),
            &mut size,
        )
        .as_bool();
        if !ok {
            // 測れなければ幅 0 で並べる（塗りが行頭に寄るだけで落ちはしない）。
            dx.fill(0);
        }
        dx
    });
    for b in &mut boundaries {
        *b += origin;
    }
    boundaries
}

/// EDIT クライアント座標の点を矩形の点へ写す。x は書式矩形の横幅へ、行は本文の範囲へ畳む。
fn block_point(metrics: &EditMetrics, x: i32, y: i32) -> BlockPoint {
    BlockPoint {
        line: line_at(
            y,
            metrics.fmt.top,
            metrics.first_visible,
            metrics.line_height,
            metrics.line_count,
        ),
        x: x.clamp(metrics.fmt.left, metrics.fmt.right.max(metrics.fmt.left)),
    }
}

/// 矩形を `(x, y)` から始める（`extend` なら既存の矩形の対角をそこへ動かす）。
///
/// マウスの入口。EDIT のキャレットはクリックした行の行頭へ畳む。
unsafe fn begin_block(hwnd: HWND, block: &RefCell<BlockState>, x: i32, y: i32, extend: bool) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        let point = block_point(&metrics, x, y);
        let caret = SendMessageW(
            hwnd,
            EM_LINEINDEX,
            Some(WPARAM(point.line as usize)),
            Some(LPARAM(0)),
        )
        .0;
        begin_block_at_point(hwnd, block, point, caret.max(0) as usize, extend);
    }
}

/// 矩形を `point` から始める（`extend` なら既存の矩形の対角をそこへ動かす）。マウス
/// （[`begin_block`]）とキーボード（[`step_block`]）の合流点。
///
/// `caret` は EDIT 自身の選択を畳む先（UTF-16 オフセット）。矩形があるあいだ EDIT の選択は
/// 空でなければならない（モジュール doc の不変条件）が、**キャレットの位置そのものは
/// 入口ごとに違う**——マウスは行頭、キーボードは anchor にしたキャレットをそのまま残す。
unsafe fn begin_block_at_point(
    hwnd: HWND,
    block: &RefCell<BlockState>,
    point: BlockPoint,
    caret: usize,
    extend: bool,
) {
    unsafe {
        let existing = block.borrow().selection;
        let selection = match existing {
            Some(mut sel) if extend => {
                sel.extend_to(point);
                sel
            }
            _ => BlockSelection::new(point),
        };
        // EDIT 自身の選択をキャレットだけへ畳む（不変条件）。`EM_SETSEL` はサブクラスで
        // 「矩形を捨てる」に繋いであるので、**畳んでから**矩形を置く。
        block.borrow_mut().selection = None;
        SendMessageW(
            hwnd,
            EM_SETSEL,
            Some(WPARAM(caret)),
            Some(LPARAM(caret as isize)),
        );
        block.borrow_mut().selection = Some(selection);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// 見た目の行 `line` の文字列と桁境界（クライアント座標）をまとめて取る。
unsafe fn line_boundaries(
    hwnd: HWND,
    metrics: &EditMetrics,
    line: i32,
) -> Option<(Vec<u16>, Vec<i32>)> {
    unsafe {
        let chars = line_text(hwnd, line);
        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return None;
        }
        let old_font = SelectObject(hdc, HGDIOBJ(metrics.font.0));
        let boundaries = boundaries_on(hdc, metrics, &chars);
        SelectObject(hdc, old_font);
        ReleaseDC(Some(hwnd), hdc);
        Some((chars, boundaries))
    }
}

/// EDIT のキャレットを矩形の点へ写す。フォントが無ければ `None`。
///
/// 戻り値の 2 つ目はキャレットのオフセット（`EM_GETSEL` の始点。畳む先として
/// `begin_block_at_point` へ渡す）。
///
/// **行は表示上のキャレット（`GetCaretPos`）から決める。** 本文は自動折り返しなので、折り返し
/// 境界では前の見た目行の末尾と次の見た目行の先頭が同じオフセットを共有する。そのオフセットを
/// `EM_LINEFROMCHAR` へ渡すと必ず「文字を含む側」（次の行の先頭）に決まるが、EDIT はキャレットを
/// 前の行の末尾に描いている（実測: 折り返し行で `End` を押すと `EM_GETSEL` = 次行の先頭、
/// `EM_LINEFROMCHAR` = 次行、`GetCaretPos` = 前行の右端。`EM_SETSEL` で同じオフセットを
/// 指しても同じ）。表示と違う行を anchor にすると、`Alt+Shift+↓` の対象行が 1 つずれる。
/// キャレットの y から行を引き、桁はその行の先頭からのオフセット差で決める（境界ちょうどなら
/// 前の行の末尾＝`chars.len()` になる）。
///
/// `GetCaretPos` はフォーカスを持つ窓のキャレットしか返さないので、この EDIT にフォーカスが
/// 無いとき（ホスト自身にある等）と、読んだ座標がオフセットと整合しないときは
/// `EM_LINEFROMCHAR` へ落とす。
unsafe fn caret_point(hwnd: HWND, metrics: &EditMetrics) -> Option<(BlockPoint, usize)> {
    unsafe {
        let mut start = 0u32;
        let mut end = 0u32;
        SendMessageW(
            hwnd,
            EM_GETSEL,
            Some(WPARAM(&mut start as *mut u32 as usize)),
            Some(LPARAM(&mut end as *mut u32 as isize)),
        );
        let caret = start.min(end) as usize;
        let last_line = (metrics.line_count - 1).max(0);
        let line_start_of = |line: i32| -> usize {
            SendMessageW(
                hwnd,
                EM_LINEINDEX,
                Some(WPARAM(line as usize)),
                Some(LPARAM(0)),
            )
            .0
            .max(0) as usize
        };

        // 表示上のキャレットの行。オフセットがその行の範囲（末尾の境界を含む）に無ければ
        // 信用しない（キャレットがまだ置かれていない・別の窓のものを読んだ）。
        let mut pt = POINT::default();
        let visual_line = if GetFocus() == hwnd && GetCaretPos(&mut pt).is_ok() {
            let line = line_at(
                pt.y,
                metrics.fmt.top,
                metrics.first_visible,
                metrics.line_height,
                metrics.line_count,
            );
            let line_start = line_start_of(line);
            let len = line_text(hwnd, line).len();
            (line_start..=line_start + len)
                .contains(&caret)
                .then_some(line)
        } else {
            None
        };
        let line = visual_line.unwrap_or_else(|| {
            SendMessageW(hwnd, EM_LINEFROMCHAR, Some(WPARAM(caret)), Some(LPARAM(0)))
                .0
                .max(0) as i32
        });
        let line = line.clamp(0, last_line);
        let line_start = line_start_of(line);
        let (chars, boundaries) = line_boundaries(hwnd, metrics, line)?;
        let col = caret.saturating_sub(line_start).min(chars.len());
        Some((
            BlockPoint {
                line,
                x: boundaries[col],
            },
            caret,
        ))
    }
}

/// キーボードで矩形の対角を 1 歩動かす（#2050）。矩形が無ければキャレットを anchor にして始める。
///
/// 縦（`Up` / `Down`）は行 ±1 を本文の範囲へ畳み、横（`Left` / `Right` / `Home` / `End`）は
/// active の行の桁境界で [`step_x`] が決める。動かした先の行が書式矩形の外なら、その行が
/// まるごと見えるところまで `EM_LINESCROLL` で追随する。**スクロールしてから対角を置く**
/// （`drag_block_to` と同じ順。`extend_block_to_point` の描き直し矩形はスクロール後の寸法で
/// 計算しなければ、動いた分だけずれた帯を無効化する）。
unsafe fn step_block(hwnd: HWND, block: &RefCell<BlockState>, step: BlockStep) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        if block.borrow().selection.is_none() {
            let Some((point, caret)) = caret_point(hwnd, &metrics) else {
                return;
            };
            begin_block_at_point(hwnd, block, point, caret, false);
        }
        let Some(active) = block.borrow().selection.map(|s| s.active) else {
            return;
        };
        let last_line = (metrics.line_count - 1).max(0);
        let line = match step {
            BlockStep::Up => (active.line - 1).max(0),
            BlockStep::Down => (active.line + 1).min(last_line),
            _ => active.line.clamp(0, last_line),
        };
        let x = match step {
            BlockStep::Up | BlockStep::Down => active.x,
            _ => {
                let Some((chars, boundaries)) = line_boundaries(hwnd, &metrics, line) else {
                    return;
                };
                step_x(&boundaries, &chars, active.x, step, metrics.ave_char_width)
                    .clamp(metrics.fmt.left, metrics.fmt.right.max(metrics.fmt.left))
            }
        };
        // 見えていない行へ動くならスクロールで追随する。
        let scroll = if line < metrics.first_visible {
            line - metrics.first_visible
        } else if line > metrics.last_fully_visible() {
            line - metrics.last_fully_visible()
        } else {
            0
        };
        if scroll != 0 {
            SendMessageW(
                hwnd,
                EM_LINESCROLL,
                Some(WPARAM(0)),
                Some(LPARAM(scroll as isize)),
            );
        }
        extend_block_to_point(hwnd, block, BlockPoint { line, x });
    }
}

/// 矩形の対角を `(x, y)` へ動かす。矩形が無ければ何もしない。
unsafe fn extend_block(hwnd: HWND, block: &RefCell<BlockState>, x: i32, y: i32) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        let point = block_point(&metrics, x, y);
        extend_block_to_point(hwnd, block, point);
    }
}

/// 矩形の対角を `point` へ動かす。矩形が無ければ何もしない。マウス（[`extend_block`]）と
/// キーボード（[`step_block`]）の合流点。寸法は取り直す（呼び出し側がスクロールした後の
/// `first_visible` で描き直し矩形を計算するため）。
unsafe fn extend_block_to_point(hwnd: HWND, block: &RefCell<BlockState>, point: BlockPoint) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        let mut state = block.borrow_mut();
        let Some(sel) = state.selection.as_mut() else {
            return;
        };
        if sel.active == point {
            return;
        }
        let before = *sel;
        sel.extend_to(point);
        let after = *sel;
        drop(state);
        // 描き直すのは新旧の矩形が掛かる行だけ。x が変わればその行は全部塗り直しになるが、
        // 行の外（矩形に無関係な行）まで描き直す理由は無い。
        let (top0, bottom0) = before.rows();
        let (top1, bottom1) = after.rows();
        let dirty = RECT {
            left: metrics.fmt.left,
            top: metrics.line_top(top0.min(top1)),
            right: metrics.fmt.right,
            bottom: metrics.line_top(bottom0.max(bottom1) + 1),
        };
        let _ = InvalidateRect(Some(hwnd), Some(&dirty), false);
    }
}

/// ドラッグ中のカーソル位置で矩形を伸ばし、書式矩形の外なら 1 行スクロールしてタイマーで続ける。
unsafe fn drag_block_to(hwnd: HWND, block: &RefCell<BlockState>, x: i32, y: i32) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        let outside = if y < metrics.fmt.top {
            Some(-1isize)
        } else if y >= metrics.fmt.bottom {
            Some(1)
        } else {
            None
        };
        if let Some(step) = outside {
            // スクロールすると `first_visible` が変わるので、伸ばす先は**スクロール後**の
            // 寸法で決める（`extend_block` が取り直す）。
            SendMessageW(hwnd, EM_LINESCROLL, Some(WPARAM(0)), Some(LPARAM(step)));
            SetTimer(
                Some(hwnd),
                BLOCK_SCROLL_TIMER_ID,
                BLOCK_SCROLL_INTERVAL_MS,
                None,
            );
        } else {
            let _ = KillTimer(Some(hwnd), BLOCK_SCROLL_TIMER_ID);
        }
        // 書式矩形の外の y は端の行へ畳む（`line_at` が `first_visible` 基準でクランプする）。
        let y = y.clamp(
            metrics.fmt.top,
            (metrics.fmt.bottom - 1).max(metrics.fmt.top),
        );
        extend_block(hwnd, block, x, y);
    }
}

/// ドラッグを終える。幅 0 の矩形は捨てる。
unsafe fn end_drag(hwnd: HWND, block: &RefCell<BlockState>) {
    unsafe {
        let mut state = block.borrow_mut();
        if !state.dragging {
            return;
        }
        state.dragging = false;
        let empty = state.selection.is_some_and(|s| s.is_empty());
        if empty {
            state.selection = None;
        }
        drop(state);
        let _ = KillTimer(Some(hwnd), BLOCK_SCROLL_TIMER_ID);
        if empty {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// 矩形を捨てる。あったときだけ塗り直す。
unsafe fn clear_block(hwnd: HWND, block: &RefCell<BlockState>) {
    unsafe {
        let (had, was_dragging) = {
            let mut state = block.borrow_mut();
            (
                state.selection.take().is_some(),
                std::mem::replace(&mut state.dragging, false),
            )
        };
        // **ドラッグの途中で矩形が捨てられる経路がある**（ボタンを押したまま本文が差し替わる
        // ——文字コードの指定し直しや監視由来の再読み込み）。矩形だけ捨てて捕捉と
        // 自動スクロールのタイマーを残すと、ボタンを離すまでペインが勝手にスクロールし続ける。
        // ここで一緒に畳む。`ReleaseCapture` の `WM_CAPTURECHANGED` は `dragging` が既に偽
        // なので何もしない。
        if was_dragging {
            let _ = KillTimer(Some(hwnd), BLOCK_SCROLL_TIMER_ID);
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
        }
        if had {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// 更新矩形 `rc_paint` を、EDIT の描画と矩形の塗りをメモリ DC で合成してから `hdc` へ 1 回で
/// 転送する（`WM_PAINT` の本体。ちらつき対策）。
///
/// EDIT には `WM_PRINTCLIENT` で描かせる。**地はこちらで塗ってから渡す**——EDIT は
/// `WM_PRINTCLIENT` では文字の載る所しか塗らず（`PRF_ERASEBKGND` を付けても、EDIT の地は
/// `WM_ERASEBKGND` でなく自前の `WM_PAINT` の中で塗られている。実 EDIT で実測）、メモリ DC の
/// 初期内容（黒）が行末より右に残る。ブラシは EDIT 自身と同じく親の `WM_CTLCOLORSTATIC`
/// から取る（読み取り専用の EDIT が送るのはこちら。モジュール doc 参照）。
unsafe fn paint_buffered(hwnd: HWND, hdc: HDC, rc_paint: &RECT, selection: BlockSelection) {
    unsafe {
        // **バッファは更新矩形の大きさだけ。** クライアント全体ぶんを毎回確保すると、
        // 高 DPI の大画面ではドラッグ中の paint ごとに数十 MiB になり、確保に失敗しやすい。
        // 原点を更新矩形の左上へずらしておけば、EDIT も矩形の塗りもクライアント座標のまま
        // 描ける。バッファが作れなければ直描きへ落とす（ちらつくが欠けはしない。
        // `BeginPaint` 済みなので何も描かずに帰ると更新領域だけが検証され、本文が消える）。
        let width = rc_paint.right - rc_paint.left;
        let height = rc_paint.bottom - rc_paint.top;
        if width <= 0 || height <= 0 {
            return;
        }
        let memdc = CreateCompatibleDC(Some(hdc));
        let bitmap = if memdc.is_invalid() {
            HBITMAP::default()
        } else {
            CreateCompatibleBitmap(hdc, width, height)
        };
        if memdc.is_invalid() || bitmap.is_invalid() {
            if !memdc.is_invalid() {
                let _ = DeleteDC(memdc);
            }
            paint_direct(hwnd, hdc, selection, rc_paint);
            return;
        }
        let old = SelectObject(memdc, HGDIOBJ(bitmap.0));
        let _ = SetViewportOrgEx(memdc, -rc_paint.left, -rc_paint.top, None);
        paint_direct(hwnd, memdc, selection, rc_paint);
        let _ = BitBlt(
            hdc,
            rc_paint.left,
            rc_paint.top,
            width,
            height,
            Some(memdc),
            rc_paint.left,
            rc_paint.top,
            SRCCOPY,
        );
        SelectObject(memdc, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(memdc);
    }
}

/// `rc` の範囲を `hdc` へ描く（地 → EDIT の本文 → 矩形の塗り）。バッファにも画面にも使う。
unsafe fn paint_direct(hwnd: HWND, hdc: HDC, selection: BlockSelection, rc: &RECT) {
    unsafe {
        // 描く範囲を更新矩形へ絞る（EDIT は全行を描こうとするので、クリップで切る）。
        let _ = IntersectClipRect(hdc, rc.left, rc.top, rc.right, rc.bottom);
        erase_background(hwnd, hdc, rc);
        let _ = DefSubclassProc(
            hwnd,
            WM_PRINTCLIENT,
            WPARAM(hdc.0 as usize),
            LPARAM(PRF_CLIENT as isize),
        );
        paint_block(hwnd, hdc, selection);
    }
}

/// `rc` を EDIT の地色で塗る。ブラシは親の `WM_CTLCOLORSTATIC` が返すもの（親が無ければ
/// システムの窓色）。
unsafe fn erase_background(hwnd: HWND, hdc: HDC, rc: &RECT) {
    unsafe {
        let brush = GetParent(hwnd)
            .ok()
            .map(|parent| {
                SendMessageW(
                    parent,
                    WM_CTLCOLORSTATIC,
                    Some(WPARAM(hdc.0 as usize)),
                    Some(LPARAM(hwnd.0 as isize)),
                )
                .0
            })
            .filter(|b| *b != 0)
            .map(|b| HBRUSH(b as *mut _))
            .unwrap_or_else(|| GetSysColorBrush(COLOR_WINDOW));
        FillRect(hdc, rc, brush);
    }
}

/// 見えている範囲の矩形を塗り直す。`hdc` は更新領域へクリップ済み。
///
/// EDIT 自身の選択と同じ系統色（`COLOR_HIGHLIGHT` / `COLOR_HIGHLIGHTTEXT`）で塗る。テーマの
/// トークンではなくシステム色なのは、同じ窓で線形選択をしたときと見え方を揃えるため
/// （EDIT の選択はテーマを介さずシステム色で描かれる）。
unsafe fn paint_block(hwnd: HWND, hdc: HDC, selection: BlockSelection) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        let (top, bottom) = selection.rows();
        let (x0, x1) = selection.x_range();
        let first = top.max(metrics.first_visible);
        let last = bottom.min(metrics.last_visible());
        if first > last {
            return;
        }
        let brush = CreateSolidBrush(COLORREF(GetSysColor(COLOR_HIGHLIGHT)));
        let old_font = SelectObject(hdc, HGDIOBJ(metrics.font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(GetSysColor(COLOR_HIGHLIGHTTEXT)));
        for line in first..=last {
            let chars = line_text(hwnd, line);
            let boundaries = boundaries_on(hdc, &metrics, &chars);
            let span = row_span(&boundaries, &chars, x0, x1);
            let y = metrics.line_top(line);
            let rc = RECT {
                left: span.fill.0,
                top: y,
                right: span.fill.1,
                bottom: y + metrics.line_height,
            };
            if rc.right <= rc.left {
                continue;
            }
            FillRect(hdc, &rc, brush);
            draw_highlighted_runs(hdc, &chars, &boundaries, span, &rc);
        }
        SelectObject(hdc, old_font);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

/// 塗った矩形の上へ、その桁範囲の文字を反転色で描き直す。タブは描かない（EDIT も描かない。
/// 文字として渡すとフォントの代替グリフが出る）ので、タブで区切った run ごとに置く。
unsafe fn draw_highlighted_runs(
    hdc: HDC,
    chars: &[u16],
    boundaries: &[i32],
    span: RowSpan,
    clip: &RECT,
) {
    const TAB: u16 = 0x0009;
    let (a, b) = span.cols;
    let mut i = a;
    while i < b.min(chars.len()) {
        if chars[i] == TAB {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.min(chars.len()) && chars[i] != TAB {
            i += 1;
        }
        let run = &chars[start..i];
        unsafe {
            let _ = ExtTextOutW(
                hdc,
                boundaries[start],
                clip.top,
                ETO_CLIPPED,
                Some(clip),
                PCWSTR(run.as_ptr()),
                run.len() as u32,
                None,
            );
        }
    }
}

/// 矩形の中身を行ごとに切り出して `\r\n` で連結する。
unsafe fn block_text(hwnd: HWND, selection: BlockSelection) -> String {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return String::new();
        };
        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return String::new();
        }
        let old_font = SelectObject(hdc, HGDIOBJ(metrics.font.0));
        let (top, bottom) = selection.rows();
        let (x0, x1) = selection.x_range();
        let mut rows: Vec<Vec<u16>> = Vec::with_capacity((bottom - top + 1).max(0) as usize);
        for line in top..=bottom.min(metrics.line_count - 1) {
            let chars = line_text(hwnd, line);
            let boundaries = boundaries_on(hdc, &metrics, &chars);
            let (a, b) = row_span(&boundaries, &chars, x0, x1).cols;
            rows.push(chars[a.min(chars.len())..b.min(chars.len())].to_vec());
        }
        SelectObject(hdc, old_font);
        ReleaseDC(Some(hwnd), hdc);
        let refs: Vec<&[u16]> = rows.iter().map(|r| r.as_slice()).collect();
        join_rows(&refs)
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

    // --- 矩形選択（#2003）。本物の EDIT を message-only な親の下に立てて測る ---

    use windows::Win32::UI::Controls::EM_POSFROMCHAR;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, HWND_MESSAGE};

    /// 等幅フォントを当て、折り返しが起きない幅で本文を載せた EDIT。
    struct Fixture {
        parent: HWND,
        body: Option<TextBody>,
        font: HFONT,
    }

    impl Fixture {
        fn with(text: &str) -> Self {
            let parent = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    w!(""),
                    WINDOW_STYLE::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
            }
            .expect("message-only な親ウィンドウ");
            let body = TextBody::create(parent, 1).expect("本文の EDIT");
            let font = super::super::create_mono_font(96).expect("等幅フォント");
            body.set_font(Some(font));
            body.set_bounds(&RECT {
                left: 0,
                top: 0,
                right: 600,
                bottom: 300,
            });
            body.set_text(&to_edit_text(text));
            Self {
                parent,
                body: Some(body),
                font,
            }
        }

        fn body(&self) -> &TextBody {
            self.body.as_ref().unwrap()
        }

        /// `EM_POSFROMCHAR` の x（EDIT 自身が置いた位置）。
        fn pos_x(&self, index: usize) -> i32 {
            let pos = unsafe {
                SendMessageW(
                    self.body().hwnd(),
                    EM_POSFROMCHAR,
                    Some(WPARAM(index)),
                    Some(LPARAM(0)),
                )
            }
            .0;
            (pos & 0xFFFF) as u16 as i16 as i32
        }

        fn line_index(&self, line: i32) -> usize {
            unsafe {
                SendMessageW(
                    self.body().hwnd(),
                    EM_LINEINDEX,
                    Some(WPARAM(line as usize)),
                    Some(LPARAM(0)),
                )
            }
            .0 as usize
        }

        /// 行 `line` の桁 `col` の境界の少し右（最寄りの境界が `col` になる x）と、行の中央の y。
        fn point(&self, line: i32, col: usize) -> (i32, i32) {
            let metrics = unsafe { edit_metrics(self.body().hwnd()) }.expect("寸法");
            let x = self.pos_x(self.line_index(line) + col) + 1;
            let y = metrics.line_top(line) + metrics.line_height / 2;
            (x, y)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // EDIT（子）より先に `TextBody` を落としてサブクラスを外す。
            self.body.take();
            unsafe {
                let _ = DestroyWindow(self.parent);
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
        }
    }

    /// **自前で測った桁の境界が、EDIT 自身の文字位置と一致する。** タブ（GDI は展開しない）と
    /// 全角（幅が 2 倍）を含む行で、全桁を `EM_POSFROMCHAR` と突き合わせる。ここがずれると
    /// 重ね描きの縁がグリフの途中に来て、コピーされる桁も見た目と食い違う。
    #[test]
    fn boundaries_agree_with_the_edit_for_tabs_and_wide_chars() {
        let fx = Fixture::with("ab\tc日本語\tx");
        let hwnd = fx.body().hwnd();
        let metrics = unsafe { edit_metrics(hwnd) }.expect("寸法");
        let chars = unsafe { line_text(hwnd, 0) };
        assert_eq!(String::from_utf16_lossy(&chars), "ab\tc日本語\tx");
        let hdc = unsafe { GetDC(Some(hwnd)) };
        let old = unsafe { SelectObject(hdc, HGDIOBJ(metrics.font.0)) };
        let boundaries = unsafe { boundaries_on(hdc, &metrics, &chars) };
        unsafe {
            SelectObject(hdc, old);
            ReleaseDC(Some(hwnd), hdc);
        }
        assert_eq!(boundaries.len(), chars.len() + 1);
        for (i, &b) in boundaries.iter().enumerate().take(chars.len()) {
            assert_eq!(
                b,
                fx.pos_x(i),
                "桁 {i} の x が EDIT と食い違う: {boundaries:?}"
            );
        }
        assert!(
            boundaries[3] > boundaries[2] + metrics.tab_width / 2,
            "タブが展開されていない: {boundaries:?}"
        );
    }

    /// **矩形は各行の同じ桁範囲を切り出し、`\r\n` で繋ぐ。** マウスと同じ経路
    /// （`begin_block_at` / `extend_block_to`）で行 0 桁 2 から行 2 桁 5 へ引く。
    #[test]
    fn block_text_takes_the_same_columns_from_every_visual_line() {
        let fx = Fixture::with("0123456789\nabcdefghij\nKLMNOPQRST");
        let body = fx.body();
        assert!(!body.has_block_selection());
        assert_eq!(body.block_text(), None);

        let (x0, y0) = fx.point(0, 2);
        let (x1, y1) = fx.point(2, 5);
        body.begin_block_at(x0, y0);
        body.extend_block_to(x1, y1);

        assert!(body.has_block_selection());
        assert_eq!(body.block_text().as_deref(), Some("234\r\ncde\r\nMNO"));
        // 不変条件: 矩形があるあいだ EDIT 自身の選択は空（キャレットのみ）。
        assert!(!body.has_linear_selection());

        // 逆向き（右下から左上）でも同じ矩形。
        body.begin_block_at(x1, y1);
        body.extend_block_to(x0, y0);
        assert_eq!(body.block_text().as_deref(), Some("234\r\ncde\r\nMNO"));
    }

    /// 矩形が本文より短い行にかかると、その行は空（または届く所まで）になり、行数は保つ。
    #[test]
    fn short_lines_inside_the_block_yield_empty_or_partial_rows() {
        let fx = Fixture::with("0123456789\nab\n\nKLMNOPQRST");
        let body = fx.body();
        let (x0, y0) = fx.point(0, 4);
        let (x1, y1) = fx.point(3, 7);
        body.begin_block_at(x0, y0);
        body.extend_block_to(x1, y1);
        assert_eq!(body.block_text().as_deref(), Some("456\r\n\r\n\r\nOPQ"));
    }

    /// **EDIT の状態が変わる操作はどれも矩形を捨てる。** 呼び出し元ごとではなくサブクラス
    /// 1 か所（`WM_SETTEXT` / `WM_SETFONT` / `WM_SIZE` / `EM_SETSEL`）で捨てていることの実証。
    #[test]
    fn the_block_is_dropped_when_the_text_or_layout_changes() {
        let fx = Fixture::with("0123456789\nabcdefghij\nKLMNOPQRST");
        let body = fx.body();
        let make = || {
            let (x0, y0) = fx.point(0, 2);
            let (x1, y1) = fx.point(2, 5);
            body.begin_block_at(x0, y0);
            body.extend_block_to(x1, y1);
            assert!(body.has_block_selection(), "前提: 矩形が立っている");
        };

        make();
        body.set_text(&to_edit_text("0123456789\nabcdefghij\nKLMNOPQRST"));
        assert!(!body.has_block_selection(), "set_text（WM_SETTEXT）");

        make();
        body.set_font(Some(fx.font));
        assert!(!body.has_block_selection(), "set_font（WM_SETFONT）");

        make();
        body.set_bounds(&RECT {
            left: 0,
            top: 0,
            right: 500,
            bottom: 300,
        });
        assert!(!body.has_block_selection(), "set_bounds（WM_SIZE）");

        make();
        body.select(1, 3);
        assert!(
            !body.has_block_selection(),
            "select（EM_SETSEL・検索ジャンプ）"
        );
        assert!(body.has_linear_selection());

        make();
        body.select_all();
        assert!(!body.has_block_selection(), "select_all（EM_SETSEL）");

        make();
        body.clear_block_selection();
        assert!(!body.has_block_selection(), "clear_block_selection");
        assert_eq!(body.block_text(), None);
    }

    // --- キーボードでの伸長（#2050）---

    /// **キャレットを anchor に、キーボードだけで矩形を作れる。** 行 1 桁 2 にキャレットを置き、
    /// `Down`×2・`Right`×3 で「各行の桁 2〜5」になる。EDIT の線形選択は空のまま（不変条件）で、
    /// キャレットは anchor の位置から動かない（マウスの行頭畳みとは違う）。
    #[test]
    fn a_block_can_be_built_from_the_keyboard_alone() {
        let fx = Fixture::with("0123456789\nabcdefghij\nKLMNOPQRST\nuvwxyz");
        let body = fx.body();
        let caret = fx.line_index(1) + 2;
        body.select(caret as u32, caret as u32);
        assert!(!body.has_block_selection());

        body.extend_block_by(BlockStep::Down);
        // 幅 0 の矩形はまだ「選択」ではない（`Ctrl+C` が空文字列を載せないため）。
        assert!(!body.has_block_selection(), "Down だけでは幅 0");
        body.extend_block_by(BlockStep::Down);
        for _ in 0..3 {
            body.extend_block_by(BlockStep::Right);
        }
        assert!(body.has_block_selection());
        assert_eq!(body.block_text().as_deref(), Some("cde\r\nMNO\r\nwxy"));
        assert!(!body.has_linear_selection(), "不変条件: EDIT の選択は空");
        assert_eq!(
            body.selection(),
            (caret as u32, caret as u32),
            "キャレットは anchor の位置のまま"
        );

        // anchor は固定で active だけが動く: Up で 2 行に戻り、Left で 1 桁縮む。
        body.extend_block_by(BlockStep::Up);
        body.extend_block_by(BlockStep::Left);
        assert_eq!(body.block_text().as_deref(), Some("cd\r\nMN"));

        // 上下の端で止まる（行 0 より上・最終行より下には行かない）。
        for _ in 0..10 {
            body.extend_block_by(BlockStep::Up);
        }
        assert_eq!(body.block_text().as_deref(), Some("23\r\ncd"));
        for _ in 0..10 {
            body.extend_block_by(BlockStep::Down);
        }
        assert_eq!(body.block_text().as_deref(), Some("cd\r\nMN\r\nwx"));
    }

    /// `Home` / `End` は active の行の行頭 / 行末へ。行末は active の行のもので、anchor の行が
    /// 長くてもそちらには合わせない。
    #[test]
    fn home_and_end_stretch_the_active_edge_to_the_line_bounds() {
        let fx = Fixture::with("0123456789\nabcde");
        let body = fx.body();
        let caret = fx.line_index(0) + 3;
        body.select(caret as u32, caret as u32);
        body.extend_block_by(BlockStep::Down);
        body.extend_block_by(BlockStep::LineEnd);
        assert_eq!(body.block_text().as_deref(), Some("34\r\nde"));
        body.extend_block_by(BlockStep::LineStart);
        assert_eq!(body.block_text().as_deref(), Some("012\r\nabc"));
    }

    /// **短い行（空行）へ降りても、右へ伸ばせる。** 行末で止まると、空行を跨いだ矩形を
    /// 広げられない。等幅なので平均文字幅の 1 歩が隣の行の 1 桁に一致する。
    #[test]
    fn stepping_past_a_short_line_keeps_the_rectangle_width() {
        let fx = Fixture::with("0123456789\n\nKLMNOPQRST");
        let body = fx.body();
        let caret = fx.line_index(0) + 2;
        body.select(caret as u32, caret as u32);
        body.extend_block_by(BlockStep::Down);
        body.extend_block_by(BlockStep::Down);
        for _ in 0..3 {
            body.extend_block_by(BlockStep::Right);
        }
        assert_eq!(body.block_text().as_deref(), Some("234\r\n\r\nMNO"));

        // 空行が active のときも 1 歩ずつ広がる（行末で止まらない）。
        body.extend_block_by(BlockStep::Up);
        body.extend_block_by(BlockStep::Right);
        assert_eq!(body.block_text().as_deref(), Some("2345\r\n"));
        body.extend_block_by(BlockStep::Down);
        assert_eq!(body.block_text().as_deref(), Some("2345\r\n\r\nMNOP"));
    }

    /// **折り返し境界のキャレットは、表示されている行（前の見た目行の末尾）を anchor にする。**
    ///
    /// 折り返し行で `End` を押すと `EM_GETSEL` は次の見た目行の先頭と同じオフセットになり、
    /// `EM_LINEFROMCHAR` はその「文字を含む側」＝次の行を返す（前提として固定）。EDIT が
    /// 描いているキャレットは前の行の右端なので、そこから `Alt+Shift+↓` を押せば矩形は
    /// 前の行の末尾から始まらなければならない。キャレットは可視かつフォーカスのある窓にしか
    /// 無いので、この fixture だけ画面外の可視ポップアップを親にする。
    #[test]
    fn a_caret_on_a_wrap_boundary_anchors_the_visible_line() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus, VK_END};
        use windows::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WS_POPUP, WS_VISIBLE};

        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP | WS_VISIBLE,
                -32000,
                -32000,
                200,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("画面外の可視ポップアップ");
        let mut fx = Fixture {
            parent,
            body: Some(TextBody::create(parent, 1).expect("本文の EDIT")),
            font: super::super::create_mono_font(96).expect("等幅フォント"),
        };
        let body = fx.body.as_ref().unwrap();
        body.set_font(Some(fx.font));
        // 幅 90px（書式矩形は約 58px）で "0123456789abcdefghij" が 3 つの見た目行に折り返す。
        body.set_bounds(&RECT {
            left: 0,
            top: 0,
            right: 90,
            bottom: 300,
        });
        body.set_visible(true);
        body.set_text(&to_edit_text("0123456789abcdefghij"));
        let hwnd = body.hwnd();
        let line0 = unsafe { line_text(hwnd, 0) };
        let line1 = unsafe { line_text(hwnd, 1) };
        let n0 = line0.len();
        assert!(
            fx.line_index(1) == n0 && !line1.is_empty() && n0 >= 2,
            "前提: 折り返している（line0={:?} line1={:?}）",
            String::from_utf16_lossy(&line0),
            String::from_utf16_lossy(&line1)
        );

        unsafe {
            let _ = SetFocus(Some(hwnd));
            assert_eq!(GetFocus(), hwnd, "前提: EDIT にフォーカス");
            release_modifier_keys();
            body.select(0, 0);
            // `End` で折り返し境界へ（EDIT が `WM_KEYDOWN` で自分で処理する）。
            SendMessageW(
                hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_END.0 as usize)),
                Some(LPARAM(0)),
            );
            let line_from_char =
                SendMessageW(hwnd, EM_LINEFROMCHAR, Some(WPARAM(n0)), Some(LPARAM(0))).0;
            assert_eq!(
                body.selection(),
                (n0 as u32, n0 as u32),
                "前提: 境界のオフセット"
            );
            assert_eq!(
                line_from_char, 1,
                "前提: EM_LINEFROMCHAR は境界を次の行に決める"
            );
        }

        body.extend_block_by(BlockStep::Down);
        body.extend_block_by(BlockStep::Left);
        body.extend_block_by(BlockStep::Left);
        let expect = format!(
            "{}\r\n{}",
            String::from_utf16_lossy(&line0[n0 - 2..]),
            String::from_utf16_lossy(&line1[n0 - 2..])
        );
        assert_eq!(
            body.block_text(),
            Some(expect),
            "anchor が表示上の行（行 0 の末尾）でない"
        );

        // フォーカスが無い（キャレットが無い）ときは `EM_LINEFROMCHAR` へ落ち、次の行の先頭が
        // anchor になる（表示と食い違うが、フォーカスの無い EDIT にはそもそも表示上の
        // キャレットが無い）。
        body.clear_block_selection();
        unsafe {
            let _ = SetFocus(Some(parent));
        }
        body.select(n0 as u32, n0 as u32);
        body.extend_block_by(BlockStep::Down);
        body.extend_block_by(BlockStep::Right);
        body.extend_block_by(BlockStep::Right);
        let line2 = unsafe { line_text(hwnd, 2) };
        let expect = format!(
            "{}\r\n{}",
            String::from_utf16_lossy(&line1[..2]),
            String::from_utf16_lossy(&line2[..2.min(line2.len())])
        );
        assert_eq!(
            body.block_text(),
            Some(expect),
            "フォールバックは次の行の先頭"
        );

        fx.body.take();
    }

    /// このスレッドのキー状態から修飾キーを下ろす（#2688）。
    ///
    /// EDIT は `WM_KEYDOWN` の処理中に `GetKeyState(VK_CONTROL)` を読み、立っていれば `End` を
    /// `Ctrl+End`（本文の末尾）として扱う。スレッドのキー状態は**生まれた瞬間の物理キー状態を
    /// 引き継ぎ**、メッセージを汲まないテストでは離しが反映されないので、libtest がワーカー
    /// スレッドを作った瞬間に机上で Ctrl が押されていると、そのテストの間ずっと Ctrl が残る
    /// （実測: 外から Ctrl を 300ms 押す間の `text_body` 全件で 18 回中 2 回、`End` が末尾へ）。
    /// 下ろすのはキーを送る直前なので、Ctrl がどの経路で立っていても効く。
    /// キー状態はスレッドごとなので、ここで下ろしても他のテストには漏れない。
    unsafe fn release_modifier_keys() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetKeyboardState, SetKeyboardState, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_RCONTROL,
            VK_RMENU, VK_RSHIFT,
        };
        let mut keys = [0u8; 256];
        unsafe {
            GetKeyboardState(&mut keys).expect("GetKeyboardState");
            for vk in [
                VK_CONTROL,
                VK_LCONTROL,
                VK_RCONTROL,
                VK_SHIFT,
                VK_LSHIFT,
                VK_RSHIFT,
                VK_MENU,
                VK_LMENU,
                VK_RMENU,
                VK_LWIN,
                VK_RWIN,
            ] {
                keys[vk.0 as usize] = 0;
            }
            SetKeyboardState(&keys).expect("SetKeyboardState");
            assert!(
                GetKeyState(VK_CONTROL.0 as i32) >= 0,
                "前提: このスレッドの Ctrl が下りている"
            );
        }
    }

    /// **見えていない行へ伸ばすとスクロールで追随する。** 300px の窓に収まらない 60 行の本文で
    /// `Down` を繰り返すと `EM_GETFIRSTVISIBLELINE` が進み、active の行がまるごと見える。
    /// 戻るときも同じ（`Up` で先頭へ戻れば 0 に戻る）。
    #[test]
    fn stepping_outside_the_viewport_scrolls_the_edit() {
        let text: Vec<String> = (0..60).map(|i| format!("line{i:02}")).collect();
        let fx = Fixture::with(&text.join("\n"));
        let body = fx.body();
        let hwnd = body.hwnd();
        let first_visible = || unsafe {
            SendMessageW(
                hwnd,
                EM_GETFIRSTVISIBLELINE,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0 as i32
        };
        assert_eq!(first_visible(), 0);
        let metrics = unsafe { edit_metrics(hwnd) }.expect("寸法");
        let rows = (metrics.fmt.bottom - metrics.fmt.top) / metrics.line_height;
        assert!(rows < 60, "本文が窓に収まってしまう（rows={rows}）");

        body.select(0, 0);
        body.extend_block_by(BlockStep::Right);
        for _ in 0..40 {
            body.extend_block_by(BlockStep::Down);
        }
        let after = unsafe { edit_metrics(hwnd) }.expect("寸法");
        assert!(first_visible() > 0, "追随スクロールしていない");
        assert!(
            after.last_fully_visible() >= 40 && after.first_visible <= 40,
            "行 40 がまるごと見えていない: first={} last_full={}",
            after.first_visible,
            after.last_fully_visible()
        );
        assert_eq!(
            body.block_text().map(|t| t.lines().count()),
            Some(41),
            "矩形は 41 行"
        );

        for _ in 0..40 {
            body.extend_block_by(BlockStep::Up);
        }
        assert_eq!(first_visible(), 0, "先頭へ戻れば 0 へ戻る");
        assert_eq!(body.block_text().as_deref(), Some("l"));
    }

    /// 幅 0 の矩形（Alt+クリックだけで動かさない）はドラッグを終えた時点で捨てる。
    #[test]
    fn a_click_without_a_drag_leaves_no_block() {
        let fx = Fixture::with("0123456789\nabcdefghij");
        let body = fx.body();
        let (x0, y0) = fx.point(0, 2);
        body.begin_block_at(x0, y0);
        body.extend_block_to(x0, y0 + 1);
        // ドラッグ終了の経路（`WM_CAPTURECHANGED`）を通す。
        body.block.borrow_mut().dragging = true;
        unsafe { end_drag(body.hwnd(), &body.block) };
        assert!(!body.has_block_selection());
    }

    /// **ダブルバッファの 1 回描きで、EDIT の本文と矩形の塗りが同じ絵に載る。** メモリ DC へ
    /// `paint_buffered` を掛け、矩形の中で文字の無い所（短い行の続き）が `COLOR_HIGHLIGHT`、
    /// 矩形の外が地色であることを画素で見る。`WM_PRINTCLIENT` が EDIT に効かなければ地が
    /// 未定義のまま（多くは黒）になり、矩形の外の画素が地色にならない。
    #[test]
    fn buffered_paint_renders_the_edit_and_the_block_in_one_pass() {
        use windows::Win32::Graphics::Gdi::GetPixel;

        let fx = Fixture::with("0123456789\nab\nKLMNOPQRST");
        let body = fx.body();
        let hwnd = body.hwnd();
        let (x0, y0) = fx.point(0, 2);
        let (x1, y1) = fx.point(2, 5);
        body.begin_block_at(x0, y0);
        body.extend_block_to(x1, y1);
        let selection = body.block.borrow().selection.expect("矩形");
        let metrics = unsafe { edit_metrics(hwnd) }.expect("寸法");

        let client = RECT {
            left: 0,
            top: 0,
            right: 600,
            bottom: 300,
        };
        let (highlight, inside, outside, corner) = unsafe {
            let screen = GetDC(Some(hwnd));
            let memdc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, 600, 300);
            let old = SelectObject(memdc, HGDIOBJ(bitmap.0));
            // 転送先を番兵色で埋め、描かれなかった所を区別できるようにする。
            let sentinel = CreateSolidBrush(COLORREF(0x00FF00FF));
            let _ = FillRect(memdc, &client, sentinel);
            let _ = DeleteObject(HGDIOBJ(sentinel.0));
            paint_buffered(hwnd, memdc, &client, selection);
            // 行 1（"ab"）の桁 3〜4 の位置は矩形の中だが文字が無い。
            let y_row1 = metrics.line_top(1) + metrics.line_height / 2;
            let x_in = (fx.pos_x(fx.line_index(0) + 3) + fx.pos_x(fx.line_index(0) + 4)) / 2;
            let x_out = fx.pos_x(fx.line_index(0) + 8);
            let inside = GetPixel(memdc, x_in, y_row1).0;
            let outside = GetPixel(memdc, x_out, y_row1).0;
            // 矩形の外で、本文にも掛からない別の点（行 0 の行末より右）。地色の対照。
            let corner = GetPixel(
                memdc,
                fx.pos_x(fx.line_index(0) + 10) + 40,
                metrics.line_top(0) + metrics.line_height / 2,
            )
            .0;
            SelectObject(memdc, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(memdc);
            ReleaseDC(Some(hwnd), screen);
            (GetSysColor(COLOR_HIGHLIGHT), inside, outside, corner)
        };
        assert_eq!(inside, highlight, "矩形の中（文字の無い所）は選択色");
        assert_ne!(outside, highlight, "矩形の外は選択色でない");
        assert_ne!(
            outside, 0x00FF00FF,
            "矩形の外が描かれていない（番兵色のまま）"
        );
        assert_eq!(
            outside, corner,
            "矩形の外は EDIT の地色（行末より右の点と同じ色）。違えば地が塗られていない"
        );
    }

    /// **Alt+クリックしただけ（幅 0）の矩形は「選択」として外へ見せない。** 見せると、
    /// 最初にマウスが動くまでの一瞬に `Ctrl+C` が来たとき空文字列でクリップボードを上書きする。
    #[test]
    fn a_zero_width_block_is_not_reported_as_a_selection() {
        let fx = Fixture::with("0123456789\nabcdefghij");
        let body = fx.body();
        let (x0, y0) = fx.point(0, 2);
        body.begin_block_at(x0, y0);
        assert!(
            body.block.borrow().selection.is_some(),
            "前提: 内部には矩形が立っている"
        );
        assert!(!body.has_block_selection());
        assert_eq!(body.block_text(), None);
        // 幅が付けば選択になる。
        let (x1, y1) = fx.point(1, 5);
        body.extend_block_to(x1, y1);
        assert!(body.has_block_selection());
    }

    /// **ドラッグの途中で矩形が捨てられたら、ドラッグも終える。** 本文の差し替え（`set_text`）
    /// はサブクラスの `WM_SETTEXT` で矩形を捨てるが、そこで `dragging` を残すと自動スクロールの
    /// タイマーと捕捉が生き残り、ボタンを離すまでペインが勝手にスクロールし続ける。
    #[test]
    fn dropping_the_block_mid_drag_also_ends_the_drag() {
        let fx = Fixture::with("0123456789\nabcdefghij\nKLMNOPQRST");
        let body = fx.body();
        let (x0, y0) = fx.point(0, 2);
        let (x1, y1) = fx.point(2, 5);
        body.begin_block_at(x0, y0);
        body.extend_block_to(x1, y1);
        body.block.borrow_mut().dragging = true;

        body.set_text(&to_edit_text("0123456789\nabcdefghij\nKLMNOPQRST"));

        assert!(!body.has_block_selection());
        assert!(
            !body.block.borrow().dragging,
            "矩形と一緒にドラッグ状態も畳まれていない"
        );
    }

    /// **絵文字（サロゲート対）の行でも境界は EDIT と一致し、矩形は対をまたいで切らない。**
    /// 対の中間（境界 2）は候補にならず、対の途中まで矩形を引いても `block_text` は絵文字を
    /// まるごと返す（片方だけなら U+FFFD になる）。
    #[test]
    fn a_surrogate_pair_is_copied_whole() {
        let fx = Fixture::with("a😀b");
        let body = fx.body();
        let hwnd = body.hwnd();
        let metrics = unsafe { edit_metrics(hwnd) }.expect("寸法");
        let chars = unsafe { line_text(hwnd, 0) };
        assert_eq!(chars.len(), 4, "a + サロゲート対 + b");
        let hdc = unsafe { GetDC(Some(hwnd)) };
        let old = unsafe { SelectObject(hdc, HGDIOBJ(metrics.font.0)) };
        let boundaries = unsafe { boundaries_on(hdc, &metrics, &chars) };
        unsafe {
            SelectObject(hdc, old);
            ReleaseDC(Some(hwnd), hdc);
        }
        // 有効な境界（0, 1, 3）は EDIT の文字位置と一致する。
        for i in [0usize, 1, 3] {
            assert_eq!(boundaries[i], fx.pos_x(i), "桁 {i}: {boundaries:?}");
        }
        assert!(
            boundaries[3] > boundaries[1],
            "絵文字に幅が無い: {boundaries:?}"
        );

        // 絵文字の途中（左端から 1/4 と 3/4）まで引いても、切り出しは対をまたがない。
        let quarter = (boundaries[3] - boundaries[1]) / 4;
        let y = metrics.line_top(0) + metrics.line_height / 2;
        body.begin_block_at(boundaries[1] + quarter, y);
        body.extend_block_to(boundaries[3] - quarter, y);
        let text = body.block_text().expect("矩形");
        assert!(!text.contains('\u{FFFD}'), "対が割れた: {text:?}");
        assert_eq!(text, "😀");
    }
}
