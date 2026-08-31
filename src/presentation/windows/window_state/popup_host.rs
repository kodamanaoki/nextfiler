//! ポップアップメニューを開く唯一の合流点（#1725）。
//!
//! # なぜ 1 か所に寄せるのか
//!
//! ポップアップは**モーダルループ**で、閉じるまで戻らない。自前ポップアップ（#853）の
//! [`pump`] は自分が消費しないメッセージを `DispatchMessageW` し、標準メニューへ落ちたとき
//! （`with_style` が無い／窓を作れなかった）は `TrackPopupMenu` が OS の中で同じことをする。
//! どちらの経路でも、メニュー表示中に `ListDirComplete` のような通常の `AppMessage` が main の
//! `wnd_proc` へ**再入**する。
//!
//! 再入先は `GWLP_USERDATA` から別の `&mut WindowState` を作る。つまり**ポップアップを回して
//! いる間、`WindowState` の排他参照を 1 つも生かしておけない**——呼び出し元が握ったままだと
//! 排他参照が重なり、Rust 上は未定義動作になる。実害は「メニュー表示中に届いた列挙結果が、
//! メニューを閉じた後に使う `state` と食い違う」形で出うる。
//!
//! 再入は `wnd_proc` の入口からも起きる。シェルのコンテキストメニュー（#797）を装着した状態で
//! ポップアップを開くと、`main_window.rs` の先頭が `(*state_ptr).ui.active_shell_menu` を読んで
//! メニューメッセージを転送する——外側が `&mut` を握っていれば、そこで既に重なっている。
//!
//! # 借用を 3 つの区間へ割る（PR#1724 レビュー P2 で採った形）
//!
//! 1. **開く前**——[`with_state`] の `build` が `&mut WindowState` を受け取り、メニューと
//!    持ち越したい値を**値で**返す。返り値の型は呼び出し側が先に決めるので、`WindowState` を
//!    借りたものは入れられない（借用はここで閉じる）。
//! 2. **メニュー中**——借用ゼロ。再入した `AppMessage` は普通に処理されてよい。
//! 3. **閉じた後**——`GWLP_USERDATA` から**取り直して** `act` を呼ぶ。引数のポインタを使い
//!    回さないのは、ループ中に窓が壊れていれば userdata が null になっており、そこで止まれる
//!    ため。
//!
//! # 門番
//!
//! `MenuBuilder::show_popup` を呼んでよいのはこのモジュールだけで、**開く関数**（[`open`] /
//! [`with_state`]）は `WindowState` を引数に取らない。どちらも
//! `tests/popup_state_borrow_test.rs` が走査して縛っている（場所を名指ししないので、次に足す
//! メニューにもそのまま効く）。
//!
//! 開く前の支度（[`active_list_anchor`]）だけは `WindowState` を借りる。これは `build` の中
//! ——上の区間 1——で呼ぶもので、モーダルループを跨がない。
//!
//! [`pump`]: crate::presentation::components::popup_menu

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyMenu, GWLP_USERDATA, GetWindowLongPtrW, SendMessageW, WM_COMMAND,
};

use crate::presentation::components::menu_builder::MenuBuilder;
use crate::presentation::windows::window_state::WindowState;

/// 開くメニュー一式と、閉じた後まで持ち越す値。
///
/// `data` に入れられるのは `WindowState` を借りていない値だけ——[`with_state`] の `build` は
/// 引数の寿命が呼び出しごとに閉じる形（HRTB）で受け取るので、借りたものを載せると型が付かない。
pub struct PopupRequest<T> {
    /// 組み上がったメニュー。`HMENU` の破棄はホストが引き受ける。
    pub menu: MenuBuilder,
    /// メニューのオーナーウィンドウ。
    pub owner: HWND,
    /// 開く位置（スクリーン座標）。
    pub at: (i32, i32),
    /// 閉じた後の処理へ渡す値。
    pub data: T,
}

impl PopupRequest<()> {
    /// 持ち越す値が無いときの組み立て。
    pub fn new(menu: MenuBuilder, owner: HWND, at: (i32, i32)) -> Self {
        Self {
            menu,
            owner,
            at,
            data: (),
        }
    }
}

impl<T> PopupRequest<T> {
    /// 閉じた後まで持ち越す値を添える。
    pub fn with_data<U>(self, data: U) -> PopupRequest<U> {
        PopupRequest {
            menu: self.menu,
            owner: self.owner,
            at: self.at,
            data,
        }
    }
}

/// メニューを開き、選ばれたコマンド id を返す（0 = 未選択）。`HMENU` はここで破棄する。
///
/// `WindowState` を一切持たない経路（ドライブバーのドロップダウン・右ドラッグのドロップ
/// メニュー）はこちらを直に使う。`WindowState` を触る経路は [`with_state`] を使うこと
/// ——このモジュールの外で借用を跨がせないため。
///
/// # Safety
///
/// UI スレッドから呼ぶこと。`owner` は有効なウィンドウであること。
pub unsafe fn open(menu: MenuBuilder, owner: HWND, at: (i32, i32)) -> usize {
    let cmd = unsafe { menu.show_popup(owner, at.0, at.1) };
    // `CreatePopupMenu` で作った `HMENU` は自分で破棄する（サブメニューは親にぶら下がって
    // いるので一緒に落ちる）。アイコンの `HBITMAP` は `MenuBuilder` の `Drop` が解放する。
    unsafe {
        let _ = DestroyMenu(menu.build());
    }
    cmd
}

/// `WindowState` を触る経路のポップアップを、借用を跨がせずに開く。
///
/// `build` が `None` を返せば開かない。`act` は**選ばれなくても呼ぶ**（0 が渡る）——メニューを
/// 出した側には、閉じたときに畳む後始末があることが多い（シェルメニューの解除など）。
///
/// # `act` が「後でやること」を返すのはなぜか
///
/// `WM_COMMAND` の送出やシェル項目の実行は、**それ自体がまた `wnd_proc` へ再入する**
/// （`SendMessageW` は同期・`IContextMenu::InvokeCommand` はダイアログを出しうる）。`act` の中で
/// 呼ぶと、今度は `act` が持っている借用と重なる——ポップアップで直したのと同じ形が 1 つ後ろへ
/// ずれるだけになる。そこで `act` は**やることを閉じた値で返し**、ホストが借用を閉じてから
/// 実行する。返り値の型は呼び出し側が先に決めるので、ここにも `WindowState` を借りたものは
/// 入れられない。何もしないときは `|| {}` を返す。
///
/// # Safety
///
/// `window` はメインウィンドウで、`GWLP_USERDATA` に有効な `WindowState`（または null）が
/// 載っていること。UI スレッドから呼ぶこと。
pub unsafe fn with_state<T, A: FnOnce()>(
    window: HWND,
    build: impl FnOnce(&mut WindowState) -> Option<PopupRequest<T>>,
    act: impl FnOnce(&mut WindowState, usize, T) -> A,
) {
    // --- 1. 開く前: 必要な値を取り出して借用を閉じる ---
    let Some(request) = (unsafe { state_of(window) }).and_then(build) else {
        return;
    };
    let PopupRequest {
        menu,
        owner,
        at,
        data,
    } = request;

    // --- 2. メニュー中: WindowState の借用はゼロ ---
    let cmd = unsafe { open(menu, owner, at) };

    // --- 3. 閉じた後: 取り直してから実行する ---
    let Some(state) = (unsafe { state_of(window) }) else {
        return;
    };
    let after = act(state, cmd, data);

    // --- 4. 借用を閉じてから、再入しうるものを実行する ---
    after();
}

/// ポップアップを出す画面座標（アクティブペインの一覧の左上から少し内側）。
///
/// **カーソル位置には出さない。** これを使うのはキーボード / コマンドパレットからも開ける
/// ポップアップ（ユーザーコマンドのランチャー #867・タグのクイック付与 #1410）で、マウス
/// カーソルの位置に出すと「別モニターのどこか」に開きうる。一覧の角なら常に画面内で、
/// 操作対象の近くになる。
///
/// 一覧がまだ無い（起動直後・ヘッドレス）ときはウィンドウの左上へ落とす。
pub fn active_list_anchor(state: &WindowState, window: HWND) -> (i32, i32) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    let target = state
        .ui
        .pane_manager
        .panes
        .get(state.ui.pane_manager.active_pane_index())
        .and_then(|pane| pane.active_tab().list_view.as_ref())
        .map(|list_view| list_view.get_handle())
        .filter(|hwnd| !hwnd.0.is_null())
        .unwrap_or(window);

    let mut rect = RECT::default();
    // SAFETY: 有効なウィンドウハンドルと、書き込み先の RECT を渡している。
    if unsafe { GetWindowRect(target, &mut rect) }.is_err() {
        return (0, 0);
    }
    let offset = state.ui.theme_state.theme.scale(8);
    (rect.left + offset, rect.top + offset)
}

/// メインウィンドウの `GWLP_USERDATA` から `WindowState` を借りる。
///
/// モーダルループを跨ぐ処理が、借用を細切れにして持ち直すための入口。**引数で受け取った
/// 生ポインタを使い回さずここで取り直す**ことで、ループ中に窓が壊れた場合は `None` になる。
///
/// ポップアップ専用ではない。モーダルダイアログを開く側（#1940、
/// `AppMessage::ShowModalDialog` の各ハンドラー）も、区間 1 と区間 3 の借用をここから作る
/// ——縛る規約が同じ（`tests/modal_dialog_borrow_test.rs`）なので、取り直し口も 1 つにする。
///
/// # Safety
///
/// 返した参照が生きている間、同じ窓の `WindowState` へ他から可変参照を作らないこと
/// （＝この参照を握ったままメッセージループを回さないこと）。
pub unsafe fn state_of<'a>(window: HWND) -> Option<&'a mut WindowState> {
    // テストは `HWND(null)` で回るので、載せてある `WindowState` を先に見る（#1942、
    // `crate::tests::modal_pump` のモジュールコメント）。載っていなければ製品の経路そのまま
    // ——既定は null なので、製品が負うのは thread-local を 1 回読むことだけ。
    //
    // **載っている間は `window` を見ない。** 足場が扱えるのは 1 つの `WindowState` だけで、
    // 複数の窓を跨ぐテストを書くならこの取り直し口ごと作り直すことになる（`with_modal_pump`
    // が入れ子を禁じているのと同じ理由）。
    if let Some(ptr) = crate::tests::modal_pump::installed_state() {
        return Some(unsafe { &mut *ptr });
    }
    let ptr = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *mut WindowState;
    (!ptr.is_null()).then(|| unsafe { &mut *ptr })
}

/// 選ばれた項目を `WM_COMMAND` としてメインウィンドウへ回す。
///
/// `TPM_RETURNCMD` は選択を戻り値で返すだけで `WM_COMMAND` を自動送出しないため、メニューバー・
/// コマンドパレットと同じディスパッチへ合流させたい経路はこれを通す。0（未選択）は送らない。
///
/// # Safety
///
/// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
pub unsafe fn forward_as_command(window: HWND, cmd: usize) {
    if cmd == 0 {
        return;
    }
    unsafe {
        SendMessageW(
            window,
            WM_COMMAND,
            Some(WPARAM(cmd & 0xFFFF)),
            Some(LPARAM(0)),
        );
    }
}
