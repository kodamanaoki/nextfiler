//! UI スレッド単位の初期化とメッセージループ（#798）。
//!
//! 多窓化以前は `MainWindow` が OLE / GDI+ の初期化とメッセージループを抱えていた。どちらも
//! **スレッドの物**であって窓の物ではない——2 枚目の窓を建てるときに `OleInitialize` を
//! もう一度呼ぶ形にはできない。ここへ分け、`main` は `init()` → 窓を建てる →
//! `run_message_loop()` の順に呼ぶ。
//!
//! 全窓は同じスレッドで 1 本のループから配送される。窓ごとにスレッドを持つ設計は採らない
//! （`WindowState` と共有 `Arc` の全面 `Send` 化が要り、得るものが無い）。代償として
//! 窓 A の UI スレッド停止（`Path::exists()` の SMB ブロック等）は窓 B も止める。

use crate::presentation::key_event_filter::KeyEventFilter;
use std::collections::HashMap;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GA_ROOT, GetAncestor, GetMessageW, MSG, TranslateMessage,
};

/// スレッド単位の初期化の所有権。`Drop` で `init` と対称に解放する。
///
/// 解放は**メッセージループが抜けた後**（全窓が壊れた後）でなければならない。窓が生きている
/// 間に OLE を落とすとクリップボードや D&D が壊れる。`main` はこのガードを窓より長く生かす
/// （変数の宣言順）。
pub struct UiThreadGuard {
    /// UI スレッドで `OleInitialize` に成功したか。終了時の `OleUninitialize` を
    /// このスレッドが OLE 初期化を所有している場合だけ呼ぶために保持する。
    ole_initialized: bool,
    /// GDI+ の初期化トークン（#675 の角丸描画用）。終了時に同一スレッドで解放する。
    /// 初期化に失敗した場合は `None`（角丸描画が効かないだけで動作は続く）。
    gdiplus_token: Option<crate::presentation::gdiplus::GdiplusToken>,
}

/// UI スレッドを初期化する。**窓を建てる前に 1 回**呼ぶ。
pub fn init() -> UiThreadGuard {
    // UIスレッドで OLE を初期化する。OleInitialize は STA COM（CoInitializeEx）の
    // 上位互換であり、WM_CREATE 内の SHCreateItemFromParsingName 等のシェルAPIに加え、
    // RegisterDragDrop（OleInitialize が前提）も成立させる。
    let hr = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
    let ole_initialized = hr.is_ok();
    if !ole_initialized {
        log::warn!("OleInitialize failed on UI thread: {:?}", hr);
    }

    // 角丸バックプレートを GDI+ で描くため、最初の描画より前に初期化する (#675)。
    let gdiplus_token = crate::presentation::gdiplus::startup();

    UiThreadGuard {
        ole_initialized,
        gdiplus_token,
    }
}

impl Drop for UiThreadGuard {
    fn drop(&mut self) {
        // 初期化と同一の UI スレッドで GDI+ / OLE を解放する（`init` の startup /
        // OleInitialize と対称）。GDI+ は描画が終わってから、OLE より先に落とす。
        if let Some(token) = self.gdiplus_token.take() {
            crate::presentation::gdiplus::shutdown(token);
        }
        // OleInitialize が成功した（このスレッドが OLE 初期化を所有する）場合のみ呼ぶ。
        // クリップボードのフラッシュ（#872）は `WindowState` が生きている `WM_DESTROY`
        // （`handle_wm_destroy`）で所有判定つきに済ませてある。
        if self.ole_initialized {
            unsafe { windows::Win32::System::Ole::OleUninitialize() };
        }
    }
}

/// メッセージループ。最後の窓が `PostQuitMessage` するまで回る。
///
/// キーフィルター（`KeyEventFilter`）は主窓 1 枚に紐づく（`GWLP_USERDATA` から
/// `WindowState` を引く）ので、**メッセージの宛先の主窓ごとに 1 つ**持つ。宛先は
/// `GetAncestor(msg.hwnd, GA_ROOT)` で、台帳（`window_registry`）に載っている窓だけが対象
/// ——モードレスダイアログ（ジョブ一覧）の下にフォーカスがあるときは素通しする（従来も
/// `process_keydown` のフォーカス判定で素通ししていた）。例外はフローティングプレビュー
/// （#1443）で、オーナーの主窓のフィルターへ渡す。
pub fn run_message_loop() {
    let mut filters: HashMap<isize, KeyEventFilter> = HashMap::new();
    unsafe {
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).into() {
            // 壊れた窓のフィルターを捨てる。台帳より多いときだけ走査する（窓が閉じた直後の
            // 1 回だけで、通常のメッセージでは比較 1 回で済む）。
            if filters.len() > super::window_registry::count() {
                filters.retain(|&raw, _| {
                    super::window_registry::contains(HWND(raw as *mut std::ffi::c_void))
                });
            }
            // フローティングプレビュー（#1443）は台帳に載らないので、オーナーの主窓へ読み替える。
            // 読み替えないと別窓の中のキーは `F3`・送り・`/` のどれにも届かない。
            let root = crate::presentation::components::preview_window::key_root(GetAncestor(
                message.hwnd,
                GA_ROOT,
            ));
            if super::window_registry::contains(root) {
                let filter = filters
                    .entry(root.0 as isize)
                    .or_insert_with(|| KeyEventFilter::new(root));
                if filter.process_keydown(&message) {
                    continue;
                }
            }
            // ホイールはフォーカスを持つ窓へ届くが、タブバーはフォーカスを取らないので
            // 帯の上で回しても永久に届かない。カーソル下がタブバーのときだけ宛先を
            // 振り替える（#1257）。他コントロールの経路はそのまま。
            crate::presentation::components::tab_control::retarget_wheel(&mut message);
            // プレビューペインも同じ理由でフォーカスを取らないことがある（画像を見ている間は
            // 一覧にフォーカスが残る）。カーソル下がペインならそちらへ振り替える（#1362）。
            crate::presentation::components::preview_host::retarget_wheel(&mut message);
            // ジョブ一覧（#2019）はモードレスなので、`Tab` の巡回と `Esc` の取り消しは
            // ここで `IsDialogMessageW` を通さないと一切効かない（進捗ダイアログで両方
            // 効かないのはこれが無いため）。宛先が一覧とその子のときだけ通す。
            if crate::presentation::dialogs::job_list_dialog::pretranslate(&message) {
                continue;
            }
            // 完了時アクションのカウントダウン（#1460）も同じ理由のモードレス窓。
            if crate::presentation::dialogs::finish_action_countdown_dialog::pretranslate(&message)
            {
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}
