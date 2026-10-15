use crate::application::roles_updater::ViewId;
use crate::domain::config::{AppConfig, CloseTabFocus};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::startup_tabs::StartupTab;
use crate::presentation::windows::window_state::tab::TabAttributes;
use crate::presentation::windows::window_state::{
    ClosedTab, DirWatcherController, HomeController, NavigationController, PaneLifecycleController,
    RolesController,
};
use crate::presentation::windows::window_state::{
    LayoutController, SeedOrigin, TabSeed, WindowState,
};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_INSERT, VK_NEXT, VK_PRIOR};

/// # Safety
///
/// This function is unsafe because it performs Win32 window operations for tab management.
pub unsafe fn handle(
    state: &mut WindowState,
    window: HWND,
    vkey: u16,
    ctrl_pressed: bool,
) -> Option<LRESULT> {
    if !ctrl_pressed {
        return None;
    }

    if vkey == VK_INSERT.0 {
        unsafe { open_new_tab(state, window) };
        return Some(LRESULT(0));
    }

    if vkey == VK_F4.0 {
        unsafe { close_active_tab(state, window) };
        return Some(LRESULT(0));
    }

    if vkey == VK_PRIOR.0 || vkey == VK_NEXT.0 {
        unsafe { switch_tab(state, window, vkey == VK_NEXT.0) };
        return Some(LRESULT(0));
    }

    None
}

/// `Ctrl+Insert`（[`menu::IDM_TAB_NEW`](crate::presentation::components::menu::IDM_TAB_NEW)）:
/// カレントパスを新規タブで開く。IPC 起動と共通の経路 (#487)。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn open_new_tab(state: &mut WindowState, window: HWND) {
    let pane_idx = state.ui.pane_manager.active_pane_index();
    unsafe { open_new_tab_in_pane(state, window, pane_idx) };
}

/// `pane_index` のペインで新規タブを開く。開く場所は設定
/// （`window.new_tab_location`, #1261）に従い、既定はそのペインのカレントパス。
///
/// タブバー右端の + ボタン（#679）は**押されたバーのペイン**を指定してここへ来る。アクティブ
/// ペインを見る [`open_new_tab`] では、非アクティブ側のバーの + が反対のペインにタブを作って
/// しまう。開いたペインは `open_path_in_new_tab` がアクティブにする。
///
/// 新規タブの入口（`Ctrl+Insert` / タブバーの + / メニュー `IDM_TAB_NEW`）は**すべてここへ
/// 合流する**。設定の分岐をここ 1 か所に置くことで、入口が増えても取りこぼさない。逆に、
/// パスを指定して開く経路（IPC・「新しいタブで開く」）は `open_path_in_new_tab` を直接呼ぶ
/// ため、この設定の影響を受けない（開く場所が明示されているので当然）。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn open_new_tab_in_pane(state: &mut WindowState, window: HWND, pane_index: usize) {
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    let current_path = pane.get_current_path().clone();
    // 設定は開くたびに読む。設定ダイアログで変えた直後の新規タブから効かせるため
    // （`WindowState` 側に写しを持つと、ダイアログ側の保存と二重管理になる）。
    let config = state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default();
    let path = new_tab_path(&config, current_path);
    unsafe {
        NavigationController::open_path_in_new_tab(state, window, pane_index, path, None, None);
    }
}

/// `path` を `pane_index` の**バックグラウンド**新規タブとして開く（#1418）。中クリック・
/// コマンド・右クリックメニュー（一覧 / ツリー / パンくずセグメント（#1714））の共通経路。
///
/// **設定 `window.new_tab_find_existing`（#1712）が `"pane"` のときは、そのペインに同じ場所の
/// タブが既にあれば新規タブを作らずそこへ切り替える。** 探す範囲をそのペインに限るのは
/// 「タブが増えるのは中クリックしたペイン」という #1418 の規則と対称にするため。判定キーは
/// [`find_tab_at`] を参照。`Ctrl+Insert` とタブバーの + （[`open_new_tab_in_pane`]）はこの
/// 設定の対象外——あちらは「いま居る場所をもう 1 枚」＝**アクティブタブ自身と必ず一致する**
/// ので、合流させるとタブの複製が永久にできなくなる。
///
/// **新しいタブがタブ列のどこへ入るかは設定（`window.new_tab_position`, #1994）に従う。**
/// 既定は末尾＝従来どおり。「アクティブタブの隣」を選んでいるときは、**同じタブから連続して
/// 開いた分が開いた順に右へ並ぶ**（毎回その隣へ挿すと逆順になる。[`Pane::add_tab_positioned`]）。
///
/// [`Pane::add_tab_positioned`]: crate::presentation::components::pane::Pane::add_tab_positioned
///
/// [`NavigationController::open_path_in_new_tab`] との違いは「開いたタブへ移らない」こと。
/// アクティブタブ・アクティブペイン・キーボードフォーカス・ディレクトリ監視・Panel 通知は
/// **どれも触らない**——見えている場所が変わらない操作なので、変えると中クリックのたびに
/// 手元が飛ぶ。
///
/// **列挙はここでは投入しない（遅延ロード）。** タブを活性化する経路は
/// [`switch_tab`]（`Ctrl+PageUp`/`PageDown`）・タブバーのクリック（`on_tab_selected`）・
/// タブクローズ（[`close_active_tab`]）の 3 つで、**いずれも切替後に `refresh_pane` を呼ぶ**。
/// ここで列挙しても切替時にもう一度列挙されて捨てられるだけなので、開いた瞬間に走らせる意味が
/// 無い（到達不能な NAS を中クリックで何枚も開いても、見に行くまで読みにいかない）。
/// 代わりに印 `Tab::deferred_settle` を立て、活性化時の初回列挙を `NavKind::Settle` で
/// 投入させる（#2054）。
///
/// ただし ListView は**ここで作る**。タブ切替の各経路は「タブは既にビューを持っている」前提で
/// 可視を切り替えるだけなので、生成を先送りすると切り替えた先が永久に空白になる。生成直後の
/// ウィンドウは `WS_VISIBLE` 付きなので隠し、`ViewPlaceholder::Loading` を載せておく
/// （初回列挙は `NavKind::Settle`（#2054）で投入するので `request_navigation` が
/// 「読み込み中」を立てるが、FS を解決できず `Replace` へ倒れたとき
/// （[`NavigationController::refresh_listing_request`]）は立てないので、生成時にも載せておく）。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn open_path_in_background_tab(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    path: VirtualPath,
) {
    // 既存タブへの合流（#1712）。設定は開くたびに読む（`open_new_tab_in_pane` と同じ規約で、
    // 設定ダイアログで変えた直後の 1 回目から効かせるため）。
    let config = state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default();
    if config.new_tab_finds_existing()
        && let Some(pane) = state.ui.pane_manager.panes.get(pane_index)
        && let Some(found) = find_tab_at(pane, &path)
    {
        // 切替はタブだけ。アクティブペインもフォーカスも動かさない（隠れる一覧が
        // フォーカスを持っていたときだけ置き直す）。合流先が既にアクティブタブなら
        // `activate_tab` が何もしないので、見えている場所はそのまま。
        unsafe { activate_tab(state, window, pane_index, found, TabFocus::KeepUnlessHidden) };
        return;
    }

    let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
        return;
    };
    // 挿入位置（#1994）。基準は手元のタブ——背景タブは表示中のタブを動かさないので、
    // 連打したぶんはこのタブの右へ開いた順に積み上がる。
    let anchor = pane.active_tab_index();
    let new_tab_index = pane.add_tab_positioned(path, config.new_tab_position(), anchor);
    settle_background_tab(state, window, pane_index, new_tab_index);
}

/// タブセットの 1 枚（`StartupTab`）を `pane_index` のペインの**末尾**へ背景タブとして足し、
/// 入った位置を返す（#1396）。ペインが無ければ `None`。
///
/// [`open_path_in_background_tab`] と同じく列挙は遅延させ ListView は隠して作るが、
/// 2 つの設定を**適用しない**:
///
/// - **既存タブへの合流（`new_tab_finds_existing`, #1712）。** タブセットの置き換えは
///   「足してから旧タブを閉じる」順で動くので、同じ場所の旧タブへ合流すると、その旧タブが
///   直後に閉じられてセットのタブが欠ける。
/// - **挿入位置（`new_tab_position`, #1994）。** セットは保存した並びを再現するもので、
///   アクティブタブの隣へ挿すと並びが崩れる（#1994 で「復元はこの設定の影響を受けさせない」と
///   決めてある）。
///
/// 属性（#1395 のロック）はタブへ載せたうえで [`Pane::sync_tab_locks`] で帯へ反映する。
/// `Tab::attrs` の書き込み口は [`set_tab_locked`] とここ（とテスト・起動時の復元）だけ。
///
/// [`Pane::sync_tab_locks`]: crate::presentation::components::pane::Pane::sync_tab_locks
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn append_tab_with_attrs(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    tab: StartupTab,
) -> Option<usize> {
    let pane = state.ui.pane_manager.panes.get_mut(pane_index)?;
    let new_tab_index = pane.add_tab(tab.path);
    pane.tabs[new_tab_index].attrs = tab.attrs;
    if tab.attrs != TabAttributes::default() {
        pane.sync_tab_locks();
    }
    settle_background_tab(state, window, pane_index, new_tab_index);
    Some(new_tab_index)
}

/// 作ったばかりの背景タブに、初回列挙の遅延（#2054）の印と隠した ListView を持たせる。
/// [`open_path_in_background_tab`] と [`append_tab_with_attrs`] が共有する（理由は前者の doc）。
fn settle_background_tab(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    new_tab_index: usize,
) {
    use crate::presentation::components::specs::ListViewOperation;
    use crate::presentation::constants::id;
    use crate::presentation::itemviews::item_list_view::{ItemListView, ViewPlaceholder};

    // 初回列挙を Settle にする印。#2054
    state.ui.pane_manager.panes[pane_index].tabs[new_tab_index].deferred_settle = true;
    let listview_id = if pane_index == 0 {
        id::LIST_VIEW
    } else {
        id::LIST_VIEW_2
    };
    if let Ok(lv) = ItemListView::new(window, listview_id, &state.ui.theme_state.theme) {
        lv.set_visible(false);
        lv.set_placeholder(ViewPlaceholder::Loading);
        let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
        state.ui.pane_manager.panes[pane_index].tabs[new_tab_index].list_view = Some(boxed_lv);
    }
}

/// `pane` のタブから `path` と**同じ場所**を開いているものを探す（#1712）。
///
/// 判定は [`VirtualPath::normalize`] を通した同士の `==`。**正規 URL 文字列
/// （`to_canonical_url()`）では判定しない**——正規 URL は両方向に外れる:
///
/// - ドライブ相対（#958）を揃えない（`W:` と `W:\` が別文字列のまま残る）。揃えるのは
///   `normalize_path_buf` の側。
/// - Google Drive / Box は綴りに `file_id:表示名` を含むので、同じフォルダーでも表示名の
///   解決が違う経路では別文字列になる。`VirtualPath` の `PartialEq` は file_id チェーンだけを
///   見るのでそこを取りこぼさない。
///
/// 根拠は `domain::virtual_path` の
/// `test_same_location_identity_uses_normalized_eq` で固定してある。
fn find_tab_at(
    pane: &crate::presentation::components::pane::Pane,
    path: &VirtualPath,
) -> Option<usize> {
    let target = path.normalize();
    pane.tabs
        .iter()
        .position(|tab| tab.navigator.get_current_path().normalize() == target)
}

/// タブを切り替えたあと、キーボードフォーカスをどこへ置くか（[`activate_tab`]）。
pub enum TabFocus {
    /// そのペインのコンテンツビュー（一覧／ホーム）へ**必ず**寄せる。`Ctrl+PageUp`/`PageDown`
    /// はツリーから押しても一覧へ移る従来どおりの挙動。
    ContentView,
    /// **隠れる側がフォーカスを持っていたときだけ**置き直す。既存タブへの合流（#1712）は
    /// こちら。
    ///
    /// 中クリックはツリーやアドレス欄に手を置いたまま押せるので、合流のたびにフォーカスを
    /// 一覧へ引き寄せない（新規タブを作る側は #1418 でフォーカスを触らないと決めてあり、
    /// 合流だけ動くと同じ操作の結果が設定で変わる）。ただし**隠した窓がフォーカスを持ったまま
    /// だとキー入力の宛先が消える**ので、そのときだけ新しいコンテンツビューへ移す。
    KeepUnlessHidden,
}

/// `pane_index` のペインで `tab_index` のタブを表に出す。
///
/// タブ切替に必要な後始末——隠す／出す・帯の選択・ホームとの入れ替え・再列挙・監視の
/// 張り替え・Panel 通知・レイアウト——を 1 か所に持つ。`Ctrl+PageUp`/`PageDown`
/// （[`switch_tab`]）と、既存タブへの合流（#1712）が共有する。**合流が「本物のタブ切替」と
/// 同じ手順を通ることをコードで保証する**のが狙いで、別々に書くと片方だけ監視の張り替えを
/// 落とすといった食い違いが入る。
///
/// 既にアクティブなタブ・範囲外の index では何もしない。
///
/// `PanelHost::url_changed` は**そのペインがアクティブなときだけ**送る。非アクティブ側の
/// タブが変わってもアクティブ URL は変わらないため（#1418 の中クリックは逆ペインにも届く）。
///
/// 切替先の可視とフォーカスは `HomeController::sync` → フォーカスの 2 段で決める（#681）。
/// ここで一覧を直接 `set_visible(true)` + `SetFocus` してはいけない: 切替先が `home://` だと
/// `sync` はその一覧を隠してホームを出すだけで**フォーカスは移さない**ため、フォーカスが
/// 隠れた一覧に残って矢印／Enter／Space がホームへ届かなくなる。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn activate_tab(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    tab_index: usize,
    focus: TabFocus,
) {
    let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
        return;
    };
    if tab_index >= pane.tabs.len() || tab_index == pane.active_tab_index() {
        return;
    }

    // 「これから隠す側がフォーカスを持っているか」は**隠す前**に見る（[`TabFocus`]）。
    // ホームビューはタブではなくペインが持つので、`home://` のタブから離れるときは
    // そちらがフォーカス保持者になる。
    let focused = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
    let hiding_the_focus = !focused.0.is_null()
        && (pane
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.get_handle())
            == Some(focused)
            || pane.home_view.as_ref().map(|hv| hv.handle()) == Some(focused));

    if let Some(lv) = &pane.active_tab().list_view {
        lv.set_visible(false);
    }
    pane.set_active_tab_index(tab_index);
    if let Some(tc) = pane.tab_control.as_mut() {
        tc.set_current_sel(tab_index);
    }

    // `refresh_pane` より前に置くのは、列挙が非同期で、完了時の同期（`apply_items_to_pane`）
    // だけに任せると切り替えた瞬間に前のタブの見た目が残るため。
    crate::presentation::windows::window_state::HomeController::sync(state, window, pane_index);
    match focus {
        TabFocus::ContentView => {
            LayoutController::focus_content_view(state, pane_index);
        }
        TabFocus::KeepUnlessHidden if hiding_the_focus => {
            LayoutController::focus_content_view(state, pane_index);
        }
        TabFocus::KeepUnlessHidden => {}
    }

    let _ = NavigationController::refresh_pane(state, pane_index, None);
    // 切替後タブのフォルダーへ監視を張り替える (#536)。
    DirWatcherController::reattach_watcher(state, window, pane_index);
    if pane_index == state.ui.pane_manager.active_pane_index() {
        PanelHost::url_changed(state, window);
    }
    trigger_layout(window, state);
}

/// ファイルドラッグがタブの上で滞留したので、そのタブへ切り替える（#1498）。
///
/// 一覧のスプリング遷移（#902, `handle_spring_navigate`）の**タブ版**で、守る規則も同じ 2 つ:
///
/// - **アクティブペインを切り替えない。** 選択由来ソースのドラッグ（#597 / 手動内部 D&D）は
///   ドロップ時にアクティブペインの選択をソースとして読むため、ここで切り替えると別ペインの
///   選択を転送してしまう。[`activate_tab`] はアクティブペインを触らないので、帯のクリック
///   （`on_tab_selected`）ではなくこちらへ合流させる。
/// - **切替の前にドラッグソースを凍結する。** 切替でそのペインの一覧・選択が入れ替わるため、
///   凍結しないと選択由来ソースが失われる。切替が起きない場合（同じタブ・範囲外）にも凍結する
///   が、そのとき凍結される値は「凍結が無いときに読まれる値」とまったく同じなので影響しない
///   （凍結は 1 ドラッグにつき 1 回で、ドラッグ開始時に必ず捨てられる）。
///
/// フォーカスは [`TabFocus::KeepUnlessHidden`]——ドラッグ中はポインタが操作の主で、隠れる一覧が
/// フォーカスを持っていたときだけ置き直せばよい。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn switch_tab_for_drag_hover(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    tab_index: usize,
) {
    crate::presentation::windows::window_state::FileOperationController::freeze_drag_source(state);
    unsafe {
        activate_tab(
            state,
            window,
            pane_index,
            tab_index,
            TabFocus::KeepUnlessHidden,
        )
    };
}

/// 新規タブを開く場所を決める（#1261）。設定が「ホーム」なら `home://`、それ以外
/// （未設定・未知の値を含む）は `current_path` をそのまま返す。
fn new_tab_path(config: &AppConfig, current_path: VirtualPath) -> VirtualPath {
    if config.new_tab_opens_home() {
        HomeController::home_path()
    } else {
        current_path
    }
}

/// `pane_index` の `tab_index` のタブのロック状態を書き換える（#1395）。
///
/// **`Tab::attrs` の `locked` を書き換えるのはここだけにする**（起動時の復元
/// ——`startup_tabs` が読んだ属性を `initialization.rs` の `make_pane` がタブへ載せる——と、
/// タブセット（#1396）が属性ごとタブを作る [`append_tab_with_attrs`]、ペイン間移動（#1417）の
/// [`transfer_tab`]、およびテストを除く）。タブバーの錠表示は同じ呼び出しの中で
/// [`Pane::sync_tab_locks`] へ反映し、器とバーが食い違う瞬間を作らない。
///
/// メニュー・コマンド・右クリックメニューの「タブをロック」は全てここへ合流する。
/// 範囲外の index では何もしない。
///
/// [`Pane::sync_tab_locks`]: crate::presentation::components::pane::Pane::sync_tab_locks
pub fn set_tab_locked(state: &mut WindowState, pane_index: usize, tab_index: usize, locked: bool) {
    let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
        return;
    };
    let Some(tab) = pane.tabs.get_mut(tab_index) else {
        return;
    };
    tab.attrs.locked = locked;
    pane.sync_tab_locks();
}

/// `pane_index` の `tab_index` のタブのロック状態をトグルする（#1395）。
///
/// 現在値の反転を [`set_tab_locked`] へ委ねるだけで、書き込み口は 1 つのまま保たれる。
/// 範囲外の index では何もしない。
pub fn toggle_tab_lock(state: &mut WindowState, pane_index: usize, tab_index: usize) {
    let Some(locked) = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .and_then(|pane| pane.tabs.get(tab_index))
        .map(|tab| tab.attrs.locked)
    else {
        return;
    };
    set_tab_locked(state, pane_index, tab_index, !locked);
}

/// パス `path` の色帯を変更する（#1437）。パレット・タブの右クリックメニュー（`TabMenuCommand`）
/// はすべてここへ合流する。書き込み口はこれと [`rename_tab`] の 2 つだけ。
///
/// `TabDecorationManager` のキーはパス単位なので、同じ場所を開いている**すべての**タブへ
/// 反映する（`apply_decoration` は正規 URL が一致するタブだけへ触る、`Pane` 側の不変条件）。
pub fn set_tab_color(
    state: &mut WindowState,
    path: &VirtualPath,
    color: Option<crate::domain::tag::TagColor>,
) {
    let key = path.to_canonical_url();
    state.services.tab_decoration_manager.set_color(&key, color);
    LayoutController::persist_tab_decorations(state);
    propagate_decorations(state, vec![key], false);
}

/// この窓のタブのうち、`keys`（正規 URL）の場所を開いているものだけへ装飾を反映する（#1437）。
/// [`AppMessage::TabDecorationsChanged`] の配送先でもある。
///
/// [`AppMessage::TabDecorationsChanged`]:
///     crate::presentation::windows::main_window::app_message::AppMessage::TabDecorationsChanged
pub fn apply_decorations_here(state: &mut WindowState, keys: &[String], text_changed: bool) {
    for pane in state.ui.pane_manager.panes.iter_mut() {
        for key in keys {
            pane.apply_decoration(key, text_changed);
        }
    }
}

/// 装飾の変更（#1437）を**全窓へ**届ける。この窓へはその場で、他の窓へは
/// [`AppMessage::TabDecorationsChanged`] の投函で。
///
/// `TabDecorationManager` は `SharedServices` の 1 つを全窓が共有するので、別の窓にも同じ場所を
/// 開いたタブがありうる。この窓の分まで投函にしないのは、呼び出し元（とテスト）が戻った時点で
/// 帯が揃っていることを期待するため（窓の登録簿が空のテストでは投函先が無い）。
///
/// [`AppMessage::TabDecorationsChanged`]:
///     crate::presentation::windows::main_window::app_message::AppMessage::TabDecorationsChanged
pub fn propagate_decorations(state: &mut WindowState, keys: Vec<String>, text_changed: bool) {
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
    apply_decorations_here(state, &keys, text_changed);
    let own = state.ui.main_window;
    for hwnd in crate::presentation::windows::window_registry::all() {
        if Some(hwnd) != own {
            post_app_message(
                hwnd,
                AppMessage::TabDecorationsChanged {
                    keys: keys.clone(),
                    text_changed,
                },
            );
        }
    }
}

/// パス `path` のカスタム名を変更する（#1437）。[`ModalDialogKind::TabRename`] の配送先で、
/// メニュー・コマンドはどちらもダイアログを直接開かず、ここへ投函する（#1940）。
///
/// [`tab_set_controller::TabSetController::handle_save`] と同じ 3 段構成
/// （開く前 → モーダル中は借用ゼロ → 閉じた後）。書き込み口は [`set_tab_color`] とこの 2 つだけ。
///
/// [`ModalDialogKind::TabRename`]:
///     crate::presentation::windows::main_window::app_message::ModalDialogKind::TabRename
/// [`tab_set_controller::TabSetController::handle_save`]:
///     crate::presentation::windows::window_state::tab_set_controller::TabSetController::handle_save
///
/// # Safety
///
/// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
pub unsafe fn rename_tab(window: HWND, path: VirtualPath) {
    use crate::presentation::windows::window_state::popup_host;

    struct RenamePrep {
        initial_value: String,
        font: windows::Win32::Graphics::Gdi::HFONT,
        dialog_service: std::sync::Arc<dyn crate::presentation::dialogs::service::DialogService>,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager:
            std::sync::Arc<crate::application::registered_folder_manager::RegisteredFolderManager>,
    }

    let key = path.to_canonical_url();

    // --- 1. 開く前 ---
    let Some(state) = (unsafe { popup_host::state_of(window) }) else {
        return;
    };
    let existing_label = state
        .services
        .tab_decoration_manager
        .get(&key)
        .and_then(|decoration| decoration.label);
    let had_label = existing_label.is_some();
    let initial_value = match existing_label {
        Some(label) => label,
        None => state
            .ui
            .pane_manager
            .panes
            .iter()
            .find_map(|pane| {
                pane.tabs
                    .iter()
                    .find(|tab| tab.navigator.get_current_path().to_canonical_url() == key)
                    .map(|tab| pane.tab_caption(tab))
            })
            .unwrap_or_default(),
    };
    let prep = RenamePrep {
        initial_value,
        font: state.ui.theme_state.ui_font.unwrap_or_default(),
        dialog_service: state.services.dialog_service.clone(),
        history_manager: state.services.history_manager.clone(),
        registered_folder_manager: state.services.registered_folder_manager.clone(),
    };

    // --- 2. モーダル中: 借用ゼロ ---
    let name = prep
        .dialog_service
        .show_input_dialog(
            window,
            crate::fl!("tab-rename-title").as_str(),
            &prep.initial_value,
            Vec::new(),
            prep.font,
            prep.history_manager,
            prep.registered_folder_manager,
        )
        .unwrap_or_else(|e| {
            log::error!("show_input_dialog failed: {e}");
            None
        });
    // キャンセル（`None`）なら何もしない。空文字は「クリア」の意思表示なので、そのまま
    // `set_label` へ渡す（trim・空判定は manager 側が行う）。
    let Some(name) = name else {
        return;
    };
    // カスタム名が無いまま初期値（今の表示名）を変えずに確定したら、何も付けない。付けると
    // `home://` の「ホーム」のようなロケール依存の見出しがその言語のまま固定される
    // （`relabel_tab_for_locale` はカスタム名のタブを飛ばす）。
    if unchanged_default_name(had_label, &prep.initial_value, &name) {
        return;
    }

    // --- 3. 閉じた後 ---
    let Some(state) = (unsafe { popup_host::state_of(window) }) else {
        return;
    };
    state
        .services
        .tab_decoration_manager
        .set_label(&key, Some(name));
    LayoutController::persist_tab_decorations(state);
    propagate_decorations(state, vec![key], true);
}

/// 名前の入力（[`rename_tab`]）が「何も変えていない」か。カスタム名が無く、確定した値が
/// 初期値（今の表示名）と同じなら真。カスタム名があれば、同じ値でも付け直すだけで害は無い。
fn unchanged_default_name(had_label: bool, initial_value: &str, entered: &str) -> bool {
    !had_label && entered.trim() == initial_value.trim()
}

/// `Ctrl+F4`（[`menu::IDM_TAB_CLOSE`](crate::presentation::components::menu::IDM_TAB_CLOSE)）:
/// アクティブタブを閉じる。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn close_active_tab(state: &mut WindowState, window: HWND) {
    use crate::presentation::components::toast_notification::ToastOptions;

    let pane_idx = state.ui.pane_manager.active_pane_index();
    let Some(pane) = state.ui.pane_manager.panes.get(pane_idx) else {
        return;
    };
    let active = pane.active_tab_index();
    // ロック中のタブ（#1395）は明示のクローズを拒否する。範囲クローズ・自動クローズ
    // （`close_tabs`）は黙って除外するだけだが、単独クローズは「押したのに何も起きない」を
    // 説明する警告を出す。
    if pane.tabs.get(active).is_some_and(|tab| tab.attrs.locked) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!("toast-tab-locked")));
        }
        return;
    }
    unsafe { close_tabs(state, window, pane_idx, &[active]) };
}

/// アクティブタブを閉じたあとの落とし先を設定から読む（#1992）。
///
/// **設定は閉じるたびに読む**（`open_new_tab_in_pane` と同じ規約）。`WindowState` 側に写しを
/// 持つと、設定ダイアログでの変更と二重管理になる。読むのは**アクティブタブが実際に消える
/// ときだけ**——非アクティブなタブだけを閉じる一括クローズでは落とし先が要らない。
pub(crate) fn close_tab_focus(state: &WindowState) -> CloseTabFocus {
    state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default()
        .close_tab_focus()
}

/// **アクティブタブ自身が消える**とき、どのタブをアクティブにするか（表示 index、#1734 /
/// #1992）。残るタブが 1 枚も無ければ `None`。
///
/// **閉じる経路 2 本（[`close_tabs`] と
/// [`PaneLifecycleController::close_tab`]）の落とし先はここだけが決める。** 片方だけ規則を
/// 変える改変が通る形にしないため、`Win32` も `WindowState` も要らない純関数にしてある。
///
/// # 引数
///
/// - `targets`: これから閉じる表示 index（重複・範囲外があってもよい）。
/// - `view_ids`: 閉じる**前**の並びでの各タブの同一性。長さがタブ数になる。
/// - `active`: 閉じる前のアクティブタブの表示 index。
/// - `recent_first`: このペインの活性化履歴を**新しい順**に並べたもの
///   （[`Pane::activation_history_recent_first`]）。先頭は `active` のタブ自身。
///
/// # 規則
///
/// どの方針でも選ぶのは**残るタブ**だけ。一括クローズでは基準の隣が一緒に消えることが
/// あるため、「右」は *右で最初に残るタブ* を意味する。左右は互いにフォールバックし
/// （右端を閉じたら左へ回る＝#1992 以前からの挙動）、`Recent` は履歴に残るタブが無ければ
/// `Right` と同じ規則へ倒す（起動直後にタブを復元した直後など、履歴が 1 件しか無い場合）。
///
/// # なぜ [`Pane::remove_tab`] の既定に任せられないか（PR #1998 レビュー P2）
///
/// `remove_tab` はアクティブを**番号で据え置く**（範囲外になったときだけ末尾へ詰める）。
/// 1 枚だけ消すならその番号がそのまま「閉じた次のタブ」を指すが、一括では**アクティブより
/// 下の index が減るたびに、据え置いた番号が 1 枚ずつ後ろのタブを指す**。
/// `[T0, T1(active), T2(押した), T3]` で T2 の「左をすべて閉じる」を選ぶと、T1 を消した時点で
/// は番号 1 が T2 で正しいのに、続く T0 の削除で番号 1 が T3 へずれる——押した基準を飛び越えて
/// 別フォルダーへ表示・監視・再列挙が切り替わる。
///
/// [`PaneLifecycleController::close_tab`]:
///     crate::presentation::windows::window_state::PaneLifecycleController::close_tab
/// [`Pane::activation_history_recent_first`]:
///     crate::presentation::components::pane::Pane::activation_history_recent_first
///
/// [`Pane::remove_tab`]: crate::presentation::components::pane::Pane::remove_tab
pub(crate) fn next_active_after_close(
    focus: CloseTabFocus,
    targets: &[usize],
    view_ids: &[ViewId],
    active: usize,
    recent_first: &[ViewId],
) -> Option<usize> {
    let tab_count = view_ids.len();
    let survives = |index: &usize| *index < tab_count && !targets.contains(index);
    let to_right = || (active + 1..tab_count).find(survives);
    let to_left = || (0..active.min(tab_count)).rev().find(survives);

    match focus {
        CloseTabFocus::Right => to_right().or_else(to_left),
        CloseTabFocus::Left => to_left().or_else(to_right),
        CloseTabFocus::First => (0..tab_count).find(survives),
        CloseTabFocus::Last => (0..tab_count).rev().find(survives),
        // 履歴の先頭は閉じようとしているアクティブタブ自身だが、それは `targets` に
        // 入っているので `survives` が落とす。履歴に無い（＝一度も表示していない）タブは
        // 候補にならないため、全滅したときは `Right` の規則へ倒す。
        CloseTabFocus::Recent => recent_first
            .iter()
            .filter_map(|id| view_ids.iter().position(|view_id| view_id == id))
            .find(survives)
            .or_else(|| to_right().or_else(to_left)),
    }
}

/// `pane_index` の `indices` にあるタブをまとめて閉じる（#1428）。実際に 1 枚でも閉じたら `true`。
///
/// **タブを閉じるコマンドはすべてここへ合流する**——アクティブタブ 1 枚
/// （[`close_active_tab`]）も、他 / 左 / 右の一括クローズも同じ手順を通る。閉じたあとの
/// 後始末（ホームとの入れ替え・再列挙・監視の張り替え・Panel 通知・フォーカス復元・レイアウト）は
/// 枚数に依らず 1 度でよく、別々に書くと片方だけ落とす。帯のクリック由来の
/// [`PaneLifecycleController::close_tab`] だけは別経路のまま——あちらは**最後の 1 枚なら
/// ペインごと畳む**という別の責務を持ち、閉じたあとに**アクティブペインをそのペインへ移す**
/// （クリックされた側を操作対象にする）。
///
/// 規約が 3 つある:
///
/// - **`indices` は昇順・重複なしでなくてよい。** 呼び出し側は「アクティブより左」のような
///   範囲で渡してくるので、正規化はここで行う。範囲外の index は落とす。
/// - **最後の 1 枚は閉じない。** 全部を指定されたら何もしない（[`Pane::remove_tab`] と同じ
///   規則）。どれを残すかをここで勝手に選ぶより、呼び出し側の指定が誤りだと分かる形にする。
/// - **切替の後始末はアクティブタブを閉じたときだけ走る。** 閉じたのが非アクティブのタブだけ
///   なら見えている場所は変わっていないので、再列挙も監視の張り替えも要らない。
///   キー / パレット由来の一括クローズは基準がアクティブタブなのでここへ来ないが、
///   **右クリックメニュー由来（#1734）は基準が押したタブ**なので、非アクティブなタブを
///   基準に「他 / 左 / 右」を選ぶとアクティブタブが閉じる。この枝は到達する。
/// - **フォーカスの復元はアクティブ**ペイン**を触ったときだけ。** [`LayoutController`] の復元先は
///   常に `active_pane_index()` で、`pane_index` を見ない。コマンド由来の 4 つの入口は必ず
///   アクティブペインを渡すので違いが出ないが、#1991 の自動クローズは**背景ペインに対しても
///   呼ばれる**——そこで無条件に復元すると、隣のペインで F2 のその場リネームやアドレスバーへ
///   入力している最中に、他マシンの削除がフォーカスを奪う。
///
/// [`PaneLifecycleController::close_tab`]:
///     crate::presentation::windows::window_state::PaneLifecycleController::close_tab
/// [`Pane::remove_tab`]: crate::presentation::components::pane::Pane::remove_tab
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn close_tabs(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    indices: &[usize],
) -> bool {
    unsafe { close_tabs_inner(state, window, pane_index, indices, true) }
}

/// [`close_tabs`] と同じ手順だが、閉じたタブ履歴（#1343）へ**残さない**。
///
/// 「閉じた」のではなく居場所を変えただけの削除向け——移動（`transfer_tab`、#1417）・
/// タブセットの自動タブ置き換え（`TabSetController`、#1396）に使う。一度 `close_tabs` で
/// 積んでから `pop_closed_tab` で取り除くやり方は、履歴が上限に達していると最古の本物の
/// 記録を押し出してしまうため使わない（[`PaneManager::remove_tab_unrecorded`] と同じ理由）。
///
/// [`PaneManager::remove_tab_unrecorded`]:
///     crate::presentation::windows::window_state::PaneManager::remove_tab_unrecorded
///
/// # Safety
/// Win32 window operations for tab management.
pub(crate) unsafe fn close_tabs_unrecorded(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    indices: &[usize],
) -> bool {
    unsafe { close_tabs_inner(state, window, pane_index, indices, false) }
}

unsafe fn close_tabs_inner(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    indices: &[usize],
    record: bool,
) -> bool {
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return false;
    };
    let tab_count = pane.tabs.len();

    // ロック中のタブ（#1395）は対象から取り除く。トーストは出さない——ここは自動クローズ
    // （dir watcher）からも呼ばれる合流点で、利用者の操作ではない経路にも警告が出てしまう。
    let mut targets: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|&i| i < tab_count && !pane.tabs[i].attrs.locked)
        .collect();
    targets.sort_unstable();
    targets.dedup();
    if targets.is_empty() || targets.len() >= tab_count {
        return false;
    }

    // **アクティブタブは同一性で追随させる。** [`Pane::remove_tab`] はアクティブを番号で
    // 据え置く（範囲外になったときだけ末尾へ詰める）ので、左側のタブを閉じるとそのままでは
    // 表示中の一覧と選択中のタブがすり替わる。[`Pane::move_tab`] が `follow_index` で同じ
    // 問題を解いているのと対になる。アクティブ自身が対象に入るとき（`close_active_tab`、
    // および右クリックメニューから非アクティブなタブを基準に「他 / 左 / 右」を選んだとき
    // #1734）も、**落とし先を同一性で確定してから**消す（下の `next_active_view_id`）。
    let active = pane.active_tab_index();
    let active_is_closing = targets.contains(&active);
    let closed_before_active = targets.iter().filter(|&&i| i < active).count();

    // **アクティブ自身が対象に入るときの落とし先も、削除前に同一性で確定する**
    // （#1734、PR #1998 レビュー P2。決め方は [`next_active_after_close`]）。方針は設定
    // （`window.close_tab_focus`, #1992）で、既定は従来どおり「右のタブ」。
    let next_active_view_id = active_is_closing
        .then(|| {
            let view_ids: Vec<ViewId> = pane.tabs.iter().map(|tab| tab.view_id).collect();
            let recent_first: Vec<ViewId> = pane.activation_history_recent_first().collect();
            next_active_after_close(
                close_tab_focus(state),
                &targets,
                &view_ids,
                active,
                &recent_first,
            )
        })
        .flatten()
        .and_then(|index| pane.tabs.get(index).map(|tab| tab.view_id));

    // 破棄するタブの view_id は**削除の前に**拾う（削除後は index がずれる）。ロール解決の
    // 解決状態と in-flight ジョブを捨てるのはタブ / ペイン削除の全経路の責務（#477）。
    let removed_view_ids: Vec<_> = targets
        .iter()
        .filter_map(|&i| pane.tabs.get(i).map(|t| t.view_id))
        .collect();

    // メタデータ全件走査（#1385）は、タブを取り除くと JobId を持つ者がいなくなるので先に止める。
    for &view_id in &removed_view_ids {
        crate::presentation::windows::window_state::MetadataSortController::cancel_for_view(
            state, view_id,
        );
    }

    // **降順で消す。** 昇順だと 1 枚消すたびに後続の index がずれる。ListView の破棄は
    // `Tab` の drop に任せる（`ItemListView` の `Drop` が `DestroyWindow` する）——帯の
    // クリック経路（`PaneLifecycleController::close_tab`）と同じ形。記録（#1343）は
    // `record` が真のときだけ `PaneManager::remove_tab` が行う（偽なら
    // `PaneManager::remove_tab_unrecorded` で記録に残さず取り除く）。
    for &index in targets.iter().rev() {
        // #1405: 閉じる前に、そのタブが表示していたフォルダーの最後のカーソル位置を記憶する。
        // 記録するかどうかは閉じたタブ履歴（`record`）とは独立——カーソル記憶は「閉じた」の
        // 意味を問わず、居場所を変えただけの削除（`record == false`）でも同じフォルダーへ
        // 戻ってくる可能性は変わらない。
        NavigationController::remember_tab_cursor(state, pane_index, index);
        if record {
            state.ui.pane_manager.remove_tab(pane_index, index);
        } else {
            state
                .ui
                .pane_manager
                .remove_tab_unrecorded(pane_index, index);
        }
    }
    {
        let pane = &mut state.ui.pane_manager.panes[pane_index];
        let followed = if active_is_closing {
            next_active_view_id
                .and_then(|view_id| pane.tabs.iter().position(|tab| tab.view_id == view_id))
        } else {
            Some(active - closed_before_active)
        };
        if let Some(index) = followed {
            pane.set_active_tab_index(index);
            if let Some(tc) = pane.tab_control.as_mut() {
                tc.set_current_sel(index);
            }
        }
    }

    for view_id in removed_view_ids {
        RolesController::cleanup_roles_for_view(state, view_id);
    }

    // **切替の後始末は「アクティブタブが変わったとき」だけ。** キー / パレット由来の
    // 他 / 左 / 右の一括クローズは基準がアクティブタブなので絶対にそれを閉じず、表示中の
    // タブも開いているフォルダーも変わっていない（右クリックメニュー由来 #1734 は基準が
    // 押したタブなので、アクティブタブが対象に入りうる——そのときはここを通る）。
    // ここを無条件に通すと、隣のタブを整理しただけで再列挙が飛ぶ——`search://` を表示中なら
    // 数万件の走査が頭からやり直しになり、NAS / SFTP / クラウドでは往復 1 回ぶんの列挙が
    // 無駄に走る。
    if active_is_closing {
        // 新しいアクティブタブの可視を確定する。**フォーカス復元より前**に行うこと（#681）:
        // 次のタブが `home://` なら見せるのはホームビューで、一覧は隠れたままにする。ここで
        // 一覧だけを可視にすると、下の `restore_active_pane_focus` が呼ぶ
        // `HomeView::set_focus` が「まだ非表示」で no-op になり、キーボードフォーカスが
        // どこにも戻らない（refresh は `NavKind::Replace` なので完了時にも focus を置かない）。
        crate::presentation::windows::window_state::HomeController::sync(state, window, pane_index);
        let _ = NavigationController::refresh_pane(state, pane_index, None);
        // タブクローズでアクティブタブが変わるため、監視を新タブのフォルダーへ即時張り替える (#536)。
        DirWatcherController::reattach_watcher(state, window, pane_index);
        // タブクローズでアクティブタブの URL が変わるため、全 Panel へ通知する。
        PanelHost::url_changed(state, window);
        // Restore focus to the list view in the newly active tab
        // 触ったのがアクティブペインのときだけ（上の規約 4 つ目）。背景ペインのタブが閉じても
        // 手元のフォーカスは動かさない。
        if pane_index == state.ui.pane_manager.active_pane_index() {
            LayoutController::restore_active_pane_focus(state);
        }
    }
    // レイアウトだけは枚数が変われば必ず要る（タブ帯の幅配分と + ボタンの位置が動く）。
    trigger_layout(window, state);
    true
}

/// 一括クローズが「どのタブを基準にどちら側を閉じるか」（#1428 / #1734）。
///
/// **基準は引数で受け取る。** キー / パレット由来はアクティブタブを渡すが、タブの右クリック
/// メニュー（#1734）は**押したタブ**を渡す——押したタブがアクティブとは限らず、そこで
/// アクティブを見に行くと利用者が指していないタブの隣が閉じる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseRange {
    /// 基準タブ以外すべて（[`menu::IDM_TAB_CLOSE_OTHERS`]）。
    ///
    /// [`menu::IDM_TAB_CLOSE_OTHERS`]: crate::presentation::components::menu::IDM_TAB_CLOSE_OTHERS
    Others,
    /// 基準タブより左すべて（[`menu::IDM_TAB_CLOSE_LEFT`]）。
    ///
    /// [`menu::IDM_TAB_CLOSE_LEFT`]: crate::presentation::components::menu::IDM_TAB_CLOSE_LEFT
    Left,
    /// 基準タブより右すべて（[`menu::IDM_TAB_CLOSE_RIGHT`]）。
    ///
    /// [`menu::IDM_TAB_CLOSE_RIGHT`]: crate::presentation::components::menu::IDM_TAB_CLOSE_RIGHT
    Right,
}

/// `tab_count` 枚の帯で `anchor` を基準に [`CloseRange`] が閉じる index を返す（#1734）。
///
/// **Win32 も `WindowState` も要らない純関数にしてある。** 右クリックメニューはこの結果が
/// 空かどうかで項目を淡色化する（[`MainWindowActions::show_tab_context_menu`]）ので、
/// 「閉じるものが無い」の判定が**掲載側と実行側で 1 つ**になる。別々に書くと、淡色でないのに
/// 押しても何も起きない（またはその逆）が静かに生まれる。
///
/// 基準が範囲外なら空を返す。閉じられる枚数の上限（最後の 1 枚は閉じない）は
/// [`close_tabs`] が見るので、ここでは基準を除くだけでよい——`anchor` 自身は必ず残るため、
/// どの範囲でも全枚数にはならない。
///
/// [`MainWindowActions::show_tab_context_menu`]:
///     crate::presentation::windows::main_window_actions::MainWindowActions
///
/// `locked` はロック中のタブ（#1395）を表示 index で示す（`true` の index は対象から除く）。
/// 長さが `tab_count` に足りない index は「ロックされていない」とみなす。**除外は静かに行う**
/// ——右クリックメニューの淡色化（[`MainWindowActions::show_tab_context_menu`]）もここを引くので、
/// 全部ロックなら空を返し、その項目が淡色になる。
pub fn close_range_targets(
    range: CloseRange,
    tab_count: usize,
    anchor: usize,
    locked: &[bool],
) -> Vec<usize> {
    if anchor >= tab_count {
        return Vec::new();
    }
    let is_locked = |i: &usize| locked.get(*i).copied().unwrap_or(false);
    match range {
        CloseRange::Others => (0..tab_count)
            .filter(|&i| i != anchor && !is_locked(&i))
            .collect(),
        CloseRange::Left => (0..anchor).filter(|i| !is_locked(i)).collect(),
        CloseRange::Right => (anchor + 1..tab_count).filter(|i| !is_locked(i)).collect(),
    }
}

/// `pane_index` の `anchor` を基準に `range` のタブを閉じる（#1428 / #1734）。
///
/// 対象の計算は [`close_range_targets`]、閉じる手順は [`close_tabs`] が持つ。ここは 2 つを
/// 繋ぐだけで判断を持たない。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn close_tabs_in_range(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    anchor: usize,
    range: CloseRange,
) {
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    let locked: Vec<bool> = pane.tabs.iter().map(|tab| tab.attrs.locked).collect();
    let targets = close_range_targets(range, pane.tabs.len(), anchor, &locked);
    unsafe { close_tabs(state, window, pane_index, &targets) };
}

/// アクティブペインのアクティブタブを基準に `range` のタブを閉じる（#1428）。
///
/// キー / コマンドパレット由来の入口。基準を「アクティブタブ」に決めているのは**ここだけ**で、
/// 実際に閉じる処理は [`close_tabs_in_range`] と共有する（#1734 の右クリックメニューは同じ
/// 関数へ押したタブを渡す）。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn close_tabs_around_active(state: &mut WindowState, window: HWND, range: CloseRange) {
    let pane_index = state.ui.pane_manager.active_pane_index();
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    let anchor = pane.active_tab_index();
    unsafe { close_tabs_in_range(state, window, pane_index, anchor, range) };
}

/// `Ctrl+PageUp` / `Ctrl+PageDown`
/// （[`menu::IDM_TAB_PREV`](crate::presentation::components::menu::IDM_TAB_PREV) /
/// [`IDM_TAB_NEXT`](crate::presentation::components::menu::IDM_TAB_NEXT)）: タブを切り替える。
/// `forward=true` で次タブ（PageDown）、`false` で前タブ（PageUp）。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn switch_tab(state: &mut WindowState, window: HWND, forward: bool) {
    let pane_idx = state.ui.pane_manager.active_pane_index();

    let pane = &state.ui.pane_manager.panes[pane_idx];
    let tab_count = pane.tabs.len();
    if tab_count > 1 {
        let next = if forward {
            // Next (Ctrl+PageDown)
            (pane.active_tab_index() + 1) % tab_count
        } else {
            // Previous (Ctrl+PageUp)
            (pane.active_tab_index() + tab_count - 1) % tab_count
        };
        // 切替そのものは [`activate_tab`] が行う。キーの切替はツリーから押しても一覧へ
        // フォーカスを寄せる（従来どおり）ので `ContentView`。
        unsafe { activate_tab(state, window, pane_idx, next, TabFocus::ContentView) };
    }
}

/// アクティブタブと同じ場所を新規タブで開いて切り替える
/// （[`menu::IDM_TAB_DUPLICATE`](crate::presentation::components::menu::IDM_TAB_DUPLICATE)、#1428）。
///
/// [`open_new_tab`] との違いは**設定「新規タブで開く場所」（#1261）を見ない**こと。あちらは
/// ホーム設定だと `home://` を開くため複製にならない。開く場所が明示されている経路
/// （IPC・「新しいタブで開く」）が [`NavigationController::open_path_in_new_tab`] を直接呼ぶのと
/// 同じ理由でここも直接呼ぶ。
///
/// 増えたタブの位置は**設定（`window.new_tab_position`, #1994）に従う**（既定は末尾）。
/// 開いたらそこへ切り替えるのは [`open_new_tab`] と同じ。「アクティブタブの隣」を選んで
/// いるときの基準は**複製元のタブ**で、ここから来た複製はアクティブタブ自身が基準になる
/// （右クリックメニュー経由の [`duplicate_tab`] は押したタブ）。引き継ぐ状態（カーソル・
/// マーク・スクロール・ナビゲーション履歴）は [`duplicate_tab`] を参照。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn duplicate_active_tab(state: &mut WindowState, window: HWND) {
    let pane_index = state.ui.pane_manager.active_pane_index();
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    let tab_index = pane.active_tab_index();
    unsafe { duplicate_tab(state, window, pane_index, tab_index) };
}

/// `pane_index` の `tab_index` のタブを複製する（#1734）。
///
/// 複製元を**明示で受け取る**のが [`duplicate_active_tab`] との違い。右クリックメニューは
/// 押したタブを渡すので、`pane.get_current_path()`（＝アクティブタブの場所）を見てはならない
/// ——非アクティブなタブを押したときに、見えている別のタブが複製される。**採るものすべてに
/// 同じことが言える**ので、履歴も表示状態も `tab_index` のタブから採る（#1993）。
///
/// 引き継ぐのは次の 3 つ（#1993）:
///
/// - **カーソル行とマーク（チェック集合）とスクロール位置。** 複製直後の新タブはまだ列挙前
///   なので、`SelectionRestore` を「列挙完了後に復帰させるヒント」として持ち越す（#1049 /
///   #1407 の仕組みをそのまま使う）。復帰は実体パスが第一候補なので、複製元と複製先で並びが
///   違っても同じ行を指す。
/// - **ナビゲーション履歴。** 戻る／進む（#1037）が複製直後からそのまま使える。
/// - ツリーの展開状態は**引き継ぐ対象が無い**——ツリーはウィンドウに 1 本で、タブごとに持って
///   いない（[`TabSeed`] の解説）。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn duplicate_tab(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    tab_index: usize,
) {
    let Some(tab) = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .and_then(|pane| pane.tabs.get(tab_index))
    else {
        return;
    };
    let path = tab.navigator.get_current_path().clone();
    let (history, history_index) = tab.navigator.get_history();
    let history = history.to_vec();
    let seed = TabSeed {
        origin: SeedOrigin::Duplicate {
            source_index: tab_index,
        },
        history,
        history_index,
        selection: NavigationController::capture_tab_selection(state, pane_index, tab_index),
    };
    unsafe {
        NavigationController::open_path_in_new_tab(
            state,
            window,
            pane_index,
            path,
            None,
            Some(seed),
        );
    }
}

/// ペイン間のタブ移動／複製（#1417）の種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferMode {
    /// 移動。元タブは閉じる（ロックも運ぶ）。
    Move,
    /// 複製。元タブはそのまま残り、属性は運ばない（既存の [`duplicate_tab`] と同じ規約）。
    Copy,
}

/// ペイン間のタブ移動／複製が実行できるか（#1417）。**右クリックメニューの掲載（淡色化）と
/// 実行可否の唯一の源。** Win32 も `WindowState` も要らない純関数にしてあるのは、右クリック
/// メニュー側の掲載と実行で答えが食い違わないことを保証するため——別々に書くと「淡色でない
/// のに押しても何も起きない」が静かに生まれる（[`close_range_targets`] と同じ設計）。
///
/// **コマンドパレット／メニューバーの `move-tab-to-other-pane` / `copy-tab-to-other-pane`
/// の `enabled` はここを使わない**（`command_registry.rs` の `is_dual_pane`）。単一ペインの
/// 判定だけを見て、元ペインの枚数条件はコマンド側では絞らない——`CommandContext` に元ペイン
/// の枚数が無いため（`Default` の `0` が候補を消す罠）。その条件は実行側の
/// `toast-tab-move-last` で説明する。
///
/// - 単一ペイン（`pane_count < 2`）ならどちらも不可。
/// - 移動は元ペインに 2 枚以上（1 枚だけの移動は「ペインが空になる」ため拒否）。
/// - 複製は元ペインに 1 枚あれば足りる。
///
/// **「最後の 1 枚の移動」を拒否する判定はここにある一方、利用者へのトースト
/// （`toast-tab-move-last`）は [`transfer_tab`] 側が出す**——ここは純粋な bool を返すだけで、
/// 「単一ペインだから不可」と「最後の 1 枚だから不可」を区別しない。呼び出し側（`transfer_tab`）
/// はその 2 つを別の入力（`pane_count` と `source_tab_count`）から見分けてトーストの要否を選ぶ。
pub fn transfer_availability(
    pane_count: usize,
    source_tab_count: usize,
    mode: TransferMode,
) -> bool {
    if pane_count < 2 {
        return false;
    }
    match mode {
        TransferMode::Move => source_tab_count >= 2,
        TransferMode::Copy => source_tab_count >= 1,
    }
}

/// ドラッグ＆ドロップ（#1417）の落とし先から [`transfer_tab`] への引数を組む純関数。
///
/// 掲載側（帯のドラッグ表示）と実行側で答えが食い違わないよう、`AppMessage::TabDroppedOnPane`
/// のハンドラーはこの関数だけを見て決める。
///
/// - `to_pane` が `transfer_tab` の決め打つ「もう一方のペイン」と食い違う（同じペイン・
///   2 ペイン前提から外れた番号）なら `None`——帯が答えたペインは信用の外に置く。
/// - [`TabDropTarget::Slot`] は移動でその index へ挿す。
/// - [`TabDropTarget::NewTab`]（+ ボタン）は複製で、挿す位置は新規タブと同じ既定に従う
///   （`insert_at` は `None`）。
pub fn drop_transfer(
    from_pane: usize,
    to_pane: usize,
    target: crate::presentation::components::tab_control::TabDropTarget,
) -> Option<(TransferMode, Option<usize>)> {
    use crate::presentation::components::tab_control::TabDropTarget;

    if to_pane == from_pane || to_pane >= 2 || from_pane >= 2 {
        return None;
    }
    Some(match target {
        TabDropTarget::Slot(slot) => (TransferMode::Move, Some(slot)),
        TabDropTarget::NewTab => (TransferMode::Copy, None),
    })
}

/// アクティブペインのアクティブタブを、もう一方のペインへ移動／複製する（#1417）。
///
/// 入口（コマンド／右クリックメニュー／ドラッグ）はすべて [`transfer_tab`] へ合流する。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn transfer_active_tab(state: &mut WindowState, window: HWND, mode: TransferMode) {
    let from_pane = state.ui.pane_manager.active_pane_index();
    let Some(pane) = state.ui.pane_manager.panes.get(from_pane) else {
        return;
    };
    let tab_index = pane.active_tab_index();
    unsafe { transfer_tab(state, window, from_pane, tab_index, mode, None) };
}

/// `from_pane` の `tab_index` のタブを、もう一方のペイン（2 ペイン前提の `1 - from_pane`）へ
/// 移動／複製する（#1417）。
///
/// コマンド 2・右クリックメニュー 2・ドラッグ 1 の**全入口の合流点**。手順は次の順で、
/// 順序そのものが規約:
///
/// 1. **先に相手ペインへ新タブを作ってから、元タブを閉じる。** 逆にすると、相手ペイン側の
///    生成が何らかの理由で失敗したとき（新タブ数が増えていない）、既に閉じた元タブを失う。
///    このタブ数の増減チェックは `duplicate_tab` には無い比較で、移動は「必ずどこかに 1 枚残る」
///    という保証がある分だけ慎重にする。
/// 2. **移動のときだけ、閉じたタブの記録（#1343）から取り除く。** `close_tabs` は「閉じた」と
///    しか知らないので必ず記録へ積むが、移動は閉じたのではなく居場所を変えただけなので、
///    「閉じたタブを開き直す」メニューに移動した分が並ぶのはおかしい（#1396 のタブセット置き換えが
///    `pop_closed_tab` で同じことをしている前例）。
/// 3. **ロックはタブ属性の器 `TabAttributes` ごと運ぶ。** 複製は運ばない（`duplicate_tab` と同じ
///    規約——ロックは「このタブを閉じ間違えない」印であって、複製された別タブへ同じ意味を
///    持たせる理由が無い）。
///
/// 単一ペイン（`panes.len() < 2`）では何もしない（トーストなし）。元ペインに 1 枚しかない
/// タブの移動は拒否し、`toast-tab-move-last` を警告で出す（複製はこの制約を受けない）。
/// 判定は [`transfer_availability`] を参照。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn transfer_tab(
    state: &mut WindowState,
    window: HWND,
    from_pane: usize,
    tab_index: usize,
    mode: TransferMode,
    insert_at: Option<usize>,
) {
    use crate::presentation::components::toast_notification::ToastOptions;

    let pane_count = state.ui.pane_manager.panes.len();
    let Some(source_pane) = state.ui.pane_manager.panes.get(from_pane) else {
        return;
    };
    if tab_index >= source_pane.tabs.len() {
        return;
    }
    let source_tab_count = source_pane.tabs.len();

    if pane_count < 2 {
        // 単一ペインでは移動も複製も何もしない。押し間違いを説明する材料が無いので
        // トーストも出さない（呼び出し元は淡色化で防ぐのが本筋）。
        return;
    }
    if !transfer_availability(pane_count, source_tab_count, mode) {
        // ここへ来るのは「移動」かつ「元ペインが 1 枚だけ」の場合だけ（単一ペインは上で
        // 弾いてあり、複製は常に許可されるため）。
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!("toast-tab-move-last")));
        }
        return;
    }

    // 2 ペイン前提を明示する。`pane_count >= 2` は上で確かめてあるが、`from_pane` 自体が
    // 2 以上（3 ペイン以降が増えたときの取り違え等）なら `1 - from_pane` が来ないインデックス
    // を指すので、ここで弾く。
    if from_pane >= 2 {
        return;
    }
    let to_pane = 1 - from_pane;
    if to_pane >= state.ui.pane_manager.panes.len() {
        return;
    }

    // 場所・履歴・表示状態は複製と同じ 1 つのタブから採る（#1993 の規約と同じ）。
    let Some(tab) = state
        .ui
        .pane_manager
        .panes
        .get(from_pane)
        .and_then(|pane| pane.tabs.get(tab_index))
    else {
        return;
    };
    let path = tab.navigator.get_current_path().clone();
    let (history, history_index) = tab.navigator.get_history();
    let history = history.to_vec();
    let selection = NavigationController::capture_tab_selection(state, from_pane, tab_index);
    let attrs = tab.attrs;
    let seed = TabSeed {
        origin: SeedOrigin::Transfer { index: insert_at },
        history,
        history_index,
        selection,
    };

    // 生成された新タブの特定は `active_tab_index()` に頼らない——`open_path_in_new_tab` が
    // 新タブをアクティブにするのはあくまで実装の現状で、その前提が崩れても壊れないように、
    // 生成前の相手ペインの `view_id` 集合に無いタブを探す形にする。
    let before_view_ids: Vec<ViewId> = state
        .ui
        .pane_manager
        .panes
        .get(to_pane)
        .map(|pane| pane.tabs.iter().map(|tab| tab.view_id).collect())
        .unwrap_or_default();

    unsafe {
        NavigationController::open_path_in_new_tab(state, window, to_pane, path, None, Some(seed));
    }

    let Some(to_pane_ref) = state.ui.pane_manager.panes.get(to_pane) else {
        return;
    };
    let Some(new_tab_index) = to_pane_ref
        .tabs
        .iter()
        .position(|tab| !before_view_ids.contains(&tab.view_id))
    else {
        // ペインが無い等で相手ペインへ挿さらなかった（`open_path_in_new_tab` はペインが
        // あれば必ずタブを挿すので、ここへ来るのはその防衛）。元タブはまだ閉じていないので
        // 何もせず抜ける——失う先が無い。
        return;
    };

    if mode == TransferMode::Move {
        // 新タブへロックを載せる。既定値でなければ帯へ反映する
        // （`append_tab_with_attrs` と同じ規約）。
        if attrs != TabAttributes::default()
            && let Some(to_pane_mut) = state.ui.pane_manager.panes.get_mut(to_pane)
        {
            if let Some(new_tab) = to_pane_mut.tabs.get_mut(new_tab_index) {
                new_tab.attrs = attrs;
            }
            to_pane_mut.sync_tab_locks();
        }

        // 元タブのロックを外してから閉じる（`close_tabs` はロック中のタブを対象から除くため、
        // ロックを運んだ移動では外さないと元タブが閉じ残る）。
        if let Some(source_pane_mut) = state.ui.pane_manager.panes.get_mut(from_pane)
            && let Some(source_tab) = source_pane_mut.tabs.get_mut(tab_index)
        {
            source_tab.attrs.locked = false;
        }
        // 「閉じた」のではなく居場所を変えただけなので、閉じたタブ履歴（#1343）には残さない
        // （#1396 のタブセット置き換えと同じ扱い、`close_tabs_unrecorded` の doc 参照）。
        if !unsafe { close_tabs_unrecorded(state, window, from_pane, &[tab_index]) }
            && let Some(source_pane_mut) = state.ui.pane_manager.panes.get_mut(from_pane)
            && let Some(source_tab) = source_pane_mut.tabs.get_mut(tab_index)
        {
            // 閉じられなかった元タブはロックを戻す（外したまま残すと、利用者が付けた
            // ロックが移動の失敗で黙って消える）。
            //
            // ここは事前条件（元 2 枚以上・直前でロックを外した）から到達しない防衛
            // ——`close_tabs_unrecorded` の失敗は「対象が空」（ロック中、または最後の
            // 1 枚）でしか起きず、直前に外したロックとこの `transfer_availability` の
            // チェックでどちらも排除済みのため。もし到達したら、元タブがロック無しで
            // 残ったまま相手ペインにロック付きの写しができる（重複した状態）。
            source_tab.attrs.locked = attrs.locked;
        }
    }
}

/// タブを一覧の右端へ落として 2 ペイン化するとき（#1497）の運び方。
///
/// 2 枚以上なら移動、最後の 1 枚なら複製。移動すると元ペインが空になるので
/// （[`transfer_availability`] が拒否する）、最後の 1 枚は「2 ペイン化して同じ場所を
/// 開く」に倒す——ペイン化の操作を、落としたのに何も起きない行き止まりにしないため。
pub fn split_transfer_mode(source_tab_count: usize) -> TransferMode {
    if source_tab_count >= 2 {
        TransferMode::Move
    } else {
        TransferMode::Copy
    }
}

/// スクリーン座標 `screen_pt` が 2 ペイン化の落とし先（#1497）なら、新しいペインが現れる
/// 範囲（スクリーン座標）を返す。目印の掲載（`AppMessage::TabSplitHover`）と実行
/// （`AppMessage::TabDroppedToSplit`）は**ここだけを見る**——別々に書くと「目印が出たのに
/// 離しても何も起きない」が静かに生まれる（[`transfer_availability`] と同じ設計）。
///
/// 単一ペインのときだけ。区域と範囲は `MainWindowLayout::split_drop_zone` /
/// `split_preview_rect`（配置と同じ数 `pane_content_rect` から引く）。
pub fn split_drop_preview(
    state: &WindowState,
    window: HWND,
    screen_pt: windows::Win32::Foundation::POINT,
) -> Option<windows::Win32::Foundation::RECT> {
    use crate::presentation::windows::main_window_layout::MainWindowLayout;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};

    if window.0.is_null() {
        return None;
    }
    let mut pt = screen_pt;
    unsafe {
        let _ = ScreenToClient(window, &mut pt);
    }
    let rect = split_drop_preview_client(
        state.ui.pane_manager.panes.len(),
        state.ui.layout_state.pane_content_rect,
        state.ui.layout_state.pane_splitter_pos,
        MainWindowLayout::pane_gap(state),
        pt,
    )?;
    let mut top_left = POINT {
        x: rect.left,
        y: rect.top,
    };
    let mut bottom_right = POINT {
        x: rect.right,
        y: rect.bottom,
    };
    unsafe {
        let _ = ClientToScreen(window, &mut top_left);
        let _ = ClientToScreen(window, &mut bottom_right);
    }
    Some(windows::Win32::Foundation::RECT {
        left: top_left.x,
        top: top_left.y,
        right: bottom_right.x,
        bottom: bottom_right.y,
    })
}

/// [`split_drop_preview`] の判定の中核（クライアント座標、Win32 不要）。単一ペインで、`pt` が
/// 一覧面 `area` の右端 1/4 にあるときだけ、新しいペインの一覧が占める範囲を返す。
pub(crate) fn split_drop_preview_client(
    pane_count: usize,
    area: windows::Win32::Foundation::RECT,
    pane_splitter_pos: f32,
    gap: i32,
    pt: windows::Win32::Foundation::POINT,
) -> Option<windows::Win32::Foundation::RECT> {
    use crate::presentation::windows::main_window_layout::MainWindowLayout;

    (pane_count == 1 && MainWindowLayout::split_drop_zone(area, pt))
        .then(|| MainWindowLayout::split_preview_rect(area, pane_splitter_pos, gap))
}

/// 単一ペインの `from_pane` の `tab_index` のタブで 2 ペイン目を作り、そこへ運ぶ（#1497）。
///
/// タブドラッグの右端ドロップ（`AppMessage::TabDroppedToSplit`）の合流点。手順:
///
/// 1. 単一ペインでなければ何もしない（2 ペインのときのペイン間移動は帯どうしの #1417）。
/// 2. [`LayoutController::set_pane_mode`] で 2 ペインにする。増えなければ諦める。
/// 3. **`set_dual_mode` が作った仮タブ（左ペインの現在地）を `view_id` で控え**、
///    [`transfer_tab`] で運んだあとで記録せずに閉じる——残すと新しいペインに頼んでいない
///    タブが 1 枚余る。閉じたのではなく「作らなかった」ものなので、閉じたタブ履歴（#1343）
///    には積まない（`close_tabs_unrecorded`）。
///
/// 運び方は [`split_transfer_mode`]。ロック等の属性・履歴・カーソルの扱いは
/// [`transfer_tab`] の規約そのまま。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn split_tab_to_new_pane(
    state: &mut WindowState,
    window: HWND,
    from_pane: usize,
    tab_index: usize,
) {
    if state.ui.pane_manager.panes.len() != 1 {
        return;
    }
    let Some(source_tab_count) = state
        .ui
        .pane_manager
        .panes
        .get(from_pane)
        .map(|pane| pane.tabs.len())
    else {
        return;
    };
    if tab_index >= source_tab_count {
        return;
    }
    let mode = split_transfer_mode(source_tab_count);

    LayoutController::set_pane_mode(state, window, true);
    let Some(new_pane) = state.ui.pane_manager.panes.get(1) else {
        // 器を作れなかった（ビューの生成失敗など）。`set_dual_mode` は失敗をペインが
        // 増えないという形で表すので、ここで黙って諦める（`open_path_in_other_pane` と同じ）。
        return;
    };
    let placeholders: Vec<ViewId> = new_pane.tabs.iter().map(|tab| tab.view_id).collect();

    unsafe { transfer_tab(state, window, from_pane, tab_index, mode, None) };

    let Some(new_pane) = state.ui.pane_manager.panes.get(1) else {
        return;
    };
    let indices: Vec<usize> = new_pane
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, tab)| placeholders.contains(&tab.view_id))
        .map(|(index, _)| index)
        .collect();
    // 運べなかったとき（相手ペインへ挿さらなかった）は仮タブが唯一のタブなので、
    // `close_tabs_unrecorded` が「最後の 1 枚」として拒否し、2 ペインのまま残る。
    unsafe { close_tabs_unrecorded(state, window, 1, &indices) };
}

/// 直近に閉じたタブを `pane_index` へ開き直す（#1343）。履歴が空なら何もしない。
///
/// **ペインがもう無ければ記録に触らず何もしない**——右クリックメニュー経由は投函
/// （`AppMessage::ReopenClosedTab`）なので、配達までにそのペインが畳まれていることがある。
/// 先に `pop` すると、戻す先の無い記録が黙って消える。
///
/// 記録の取り出し（LIFO の [`PaneManager::pop_closed_tab`]）と復元本体
/// （[`reopen_closed_entry`]）を分けてあるのは、タブ一覧ポップアップ（#1392）が index 指定で
/// 取り出した記録も同じ復元本体へ通すため。
///
/// [`PaneManager::pop_closed_tab`]:
///     crate::presentation::windows::window_state::PaneManager::pop_closed_tab
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn reopen_closed_tab(state: &mut WindowState, window: HWND, pane_index: usize) {
    if state.ui.pane_manager.panes.get(pane_index).is_none() {
        return;
    }
    let Some(closed) = state.ui.pane_manager.pop_closed_tab() else {
        return;
    };
    unsafe { reopen_closed_entry(state, window, pane_index, closed) };
}

/// 閉じたタブの記録 `closed` を `pane_index` へ開き直す（#1343 / #1392）。
///
/// 復元先の位置は #1993 の複製と同じ規約——**同じペインへ戻すなら元の表示 index**（範囲外なら
/// 末尾へ丸まる）、**別のペインへ戻すなら末尾**。引き継ぐのも複製と同じ 3 つ（ナビゲーション
/// 履歴・履歴上の現在位置・表示状態）で、[`NavigationController::open_path_in_new_tab`] へ
/// `SeedOrigin::Reopen` の `TabSeed` を渡すだけで済む——設定 `window.new_tab_position`
/// （#1994）を通さない分岐はあちら側が持つ。
///
/// 「同じペイン」は [`PaneId`](crate::presentation::components::pane::PaneId) で見る——
/// ペイン番号は昇格・作り直しで別物を指す（PR #2213 レビュー P2）。
///
/// ペインがもう無ければ何もしない。記録は呼び出し側が取り出し済みなので、呼び出し側が
/// ペインの有無を先に確かめる責任を持つ（[`reopen_closed_tab`] はそうしている。タブ一覧
/// #1392 は常にアクティブペインへ戻すので不在になりえない）。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn reopen_closed_entry(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    closed: ClosedTab,
) {
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    let pane_id = pane.id;
    let pane_len = pane.tabs.len();
    let index = if closed.pane_id == pane_id {
        closed.tab_index
    } else {
        pane_len
    };
    let seed = TabSeed {
        origin: SeedOrigin::Reopen { index },
        history: closed.history,
        history_index: closed.history_index,
        selection: closed.selection,
    };
    unsafe {
        NavigationController::open_path_in_new_tab(
            state,
            window,
            pane_index,
            closed.path,
            None,
            Some(seed),
        );
    }
}

/// アクティブペインへ直近に閉じたタブを開き直す（コマンド `reopen-closed-tab` の実体、#1343）。
///
/// 同じペインで閉じたタブなら元の位置、別のペインで閉じたタブなら末尾へ入る（詳細は
/// [`reopen_closed_tab`]）。設定 `window.new_tab_position`（#1994）は通さない——タブ複製
/// （#1993）と違い「複製元の隣」という基準が無く、元の位置へ戻すことに意味があるため。
/// 上限は [`ClosedTabHistory`](crate::presentation::windows::window_state::ClosedTabHistory) の
/// [`CLOSED_TAB_HISTORY_LIMIT`](crate::presentation::windows::window_state::closed_tabs::CLOSED_TAB_HISTORY_LIMIT)。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn reopen_closed_tab_in_active_pane(state: &mut WindowState, window: HWND) {
    let pane_index = state.ui.pane_manager.active_pane_index();
    unsafe { reopen_closed_tab(state, window, pane_index) };
}

/// アクティブペインの `tab_index` 番目（0 起点）のタブへ切り替える（#1428）。
///
/// 番号選択コマンド（`IDM_TAB_SELECT_1`〜`IDM_TAB_SELECT_8`・`IDM_TAB_SELECT_LAST`）の実体。
/// 範囲外・同じタブなら [`activate_tab`] が何もしない——タブが 3 枚のときに「5 番目へ」を
/// 押しても無反応で、末尾へ寄せたりはしない（押し間違いで表示が飛ぶほうが害が大きい）。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn select_tab_at(state: &mut WindowState, window: HWND, tab_index: usize) {
    let pane_index = state.ui.pane_manager.active_pane_index();
    unsafe { activate_tab(state, window, pane_index, tab_index, TabFocus::ContentView) };
}

/// アクティブペインの最後のタブへ切り替える
/// （[`menu::IDM_TAB_SELECT_LAST`](crate::presentation::components::menu::IDM_TAB_SELECT_LAST)、
/// #1428）。枚数に依らず末尾を指す。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn select_last_tab(state: &mut WindowState, window: HWND) {
    let pane_index = state.ui.pane_manager.active_pane_index();
    let Some(last) = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .and_then(|p| p.tabs.len().checked_sub(1))
    else {
        return;
    };
    unsafe { activate_tab(state, window, pane_index, last, TabFocus::ContentView) };
}

/// `pane_index` の `tab_index` 番目のタブへジャンプする（タブ一覧ポップアップ Enter、#1392）。
///
/// 帯クリック（`on_tab_selected`）と違い**切替本体は [`activate_tab`] へ合流する**。
/// ペインをまたぐ指定では先にアクティブペインを切り替える——`activate_tab` はペイン内の切替
/// しか行わないため、逆ペインの**表示中タブ**（`tab_index` がそのペインの `active_tab_index`
/// と同じ）を指定すると `activate_tab` は「既にアクティブ」として早期 return し、ペイン切替
/// そのものが素通りしてしまう。その場合だけ [`LayoutController::focus_pane`]（アクティブ化＋
/// 帯通知＋コンテンツビューへのフォーカスを揃える唯一の場所、#1404）でペイン切替の後始末を行う。
///
/// `pane_index` / `tab_index` が範囲外なら何もしない。
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn jump_to_tab(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    tab_index: usize,
) {
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    if tab_index >= pane.tabs.len() {
        return;
    }
    let active_tab_index = pane.active_tab_index();
    let pane_changed = pane_index != state.ui.pane_manager.active_pane_index();
    if tab_index != active_tab_index {
        if pane_changed {
            state.ui.pane_manager.set_active_pane_index(pane_index);
        }
        unsafe { activate_tab(state, window, pane_index, tab_index, TabFocus::ContentView) };
    } else if pane_changed {
        LayoutController::focus_pane(state, window, pane_index);
    }
}

/// アクティブタブを 1 つ左（`forward=false`）/ 右（`forward=true`）へ動かす（#1428）。動いたら
/// `true`。
///
/// ドラッグ並べ替え（#901）のキーボード版なので、反映も同じ
/// [`PaneLifecycleController::reorder_tab`] へ合流する——並ぶ順が変わるだけで**表示中のタブは
/// 変わらない**ため、再列挙・監視の張り替え・Panel 通知・レイアウト再計算はどれも要らない
/// （`Pane::move_tab` がアクティブタブを同一性で追随させ、`set_current_sel` が窓の外へ出た
/// タブを送り込む）。
///
/// **端では何もしない。** [`switch_tab`] は前後へ巡回するが、こちらは巡回させない——末尾の
/// タブで右を押すたびに先頭へ飛ぶと、並べ替えの途中で列全体が回ってしまう。
///
/// [`PaneLifecycleController::reorder_tab`]:
///     crate::presentation::windows::window_state::PaneLifecycleController::reorder_tab
pub fn move_active_tab(state: &mut WindowState, forward: bool) -> bool {
    let pane_index = state.ui.pane_manager.active_pane_index();
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return false;
    };
    let from = pane.active_tab_index();
    let to = if forward {
        if from + 1 >= pane.tabs.len() {
            return false;
        }
        from + 1
    } else {
        if from == 0 {
            return false;
        }
        from - 1
    };
    PaneLifecycleController::reorder_tab(state, pane_index, from, to);
    true
}

fn trigger_layout(window: HWND, state: &mut WindowState) {
    unsafe {
        let mut rect = windows::Win32::Foundation::RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
        crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
            window,
            state,
            rect.right - rect.left,
            rect.bottom - rect.top,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{
        CLOSE_TAB_FOCUS_FIRST, CLOSE_TAB_FOCUS_LAST, CLOSE_TAB_FOCUS_LEFT, CLOSE_TAB_FOCUS_RECENT,
        CLOSE_TAB_FOCUS_RIGHT, NEW_TAB_LOCATION_CURRENT, NEW_TAB_LOCATION_HOME, WindowConfig,
    };

    fn config_with(location: Option<&str>) -> AppConfig {
        AppConfig {
            window: WindowConfig {
                new_tab_location: location.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn current() -> VirtualPath {
        VirtualPath::Physical(std::path::PathBuf::from("C:\\Users\\foo"))
    }

    /// 既定（未設定）はカレントパスのまま＝従来の挙動 (#1261)。
    #[test]
    fn test_new_tab_path_defaults_to_current_path() {
        let path = new_tab_path(&config_with(None), current());
        assert_eq!(path, current());
        assert!(!HomeController::is_home(&path));
    }

    /// 「ホーム」設定なら `home://` を開く。`is_home` が真になる形であることまで確かめる
    /// （文字列が一致していてもラップが違うとホームビューへ切り替わらない）。
    #[test]
    fn test_new_tab_path_home_setting_opens_home() {
        let path = new_tab_path(&config_with(Some(NEW_TAB_LOCATION_HOME)), current());
        assert!(HomeController::is_home(&path));
        assert_eq!(path, HomeController::home_path());
    }

    /// バックグラウンドの新規タブ（#1418）。**開いても表示中のタブが変わらない**ことが
    /// この経路の存在理由なので、増えた事実と「動いていない」ことを対で固定する。
    ///
    /// `ItemListView::new` は親ウィンドウが無いテストでは失敗して `list_view` が `None` の
    /// ままになるが、ここで見たいのはタブの増え方とアクティブの据え置きなので影響しない。
    #[test]
    fn opening_a_background_tab_keeps_the_visible_tab_and_pane() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };

        let mut state = create_test_state();
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        let before = state.ui.pane_manager.panes[0].get_current_path().clone();
        let target = VirtualPath::from_physical(std::path::PathBuf::from("D:\\work"));

        // 非アクティブな 1 番ペインへ開く（逆ペインの中クリックに相当）。
        unsafe {
            open_path_in_background_tab(&mut state, HWND(std::ptr::null_mut()), 1, target.clone());
        }

        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            2,
            "指定したペインにタブが 1 枚増えるべき"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].tabs[1]
                .navigator
                .get_current_path(),
            &target,
            "増えたタブは指定パスを指すべき"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            0,
            "アクティブタブは動かさない（開いたタブへ移らないのがこの経路の要件）"
        );
        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            0,
            "アクティブペインも動かさない（逆ペインを 1 回中クリックしただけで操作対象が移ると驚く）"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &before,
            "見えている場所は変わらない"
        );
    }

    /// バックグラウンドタブは**列挙を投入しない**（遅延ロード、#1418）。切替の全経路が
    /// 切替後に `refresh_pane` を呼ぶので、ここで走らせても捨てられるだけ。投入を足すと
    /// 中クリック 1 回ごとに到達の遅い場所を読みにいく。
    #[test]
    fn opening_a_background_tab_does_not_start_listing() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                VirtualPath::from_physical(std::path::PathBuf::from("D:\\work")),
            );
        }

        assert!(
            state.ui.pane_manager.panes[0]
                .tabs
                .iter()
                .all(|t| t.in_flight_listing.is_none()),
            "開いた時点では列挙ジョブを載せない"
        );
    }

    /// 背景タブは開いた時点で `deferred_settle` を立て、活性化（`switch_tab` → `refresh_pane`）
    /// で初回列挙が投入されると同時に印が消費されること（#2054）。
    #[test]
    fn a_background_tab_settles_on_its_first_activation() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state,
        };

        let mut state = create_test_state();
        let _rx = attach_listing_job_manager(&mut state);

        unsafe {
            open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath("D:\\work"));
        }

        assert!(
            state.ui.pane_manager.panes[0].tabs[1].deferred_settle,
            "新規タブには印が立つべき"
        );
        assert!(
            !state.ui.pane_manager.panes[0].tabs[0].deferred_settle,
            "既存タブに印が波及してはいけない"
        );

        unsafe {
            switch_tab(&mut state, null_hwnd(), true);
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            1,
            "活性化した先が新規タブであるべき"
        );
        let job = state.ui.pane_manager.panes[0].tabs[1]
            .in_flight_listing
            .expect("活性化経路（refresh_pane）で初回列挙が投入されること");
        assert!(
            state.ui.pane_manager.panes[0].tabs[1].deferred_settle,
            "投入しただけでは印を落とさない（列挙が失敗したら次の再列挙で再試行する）"
        );

        // 列挙の成功を届ける（ワーカーの完了通知は state へ届かないので手で流す）。
        let target = vpath("D:\\work");
        let canonical = target.to_canonical_url();
        let fs = state.services.file_system.clone();
        crate::presentation::windows::window_state::DirectoryListingController::handle_list_dir_complete(
            &mut state,
            null_hwnd(),
            crate::application::job_manager::ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: target.clone(),
                result: Ok(crate::application::navigator::PreparedListing {
                    path: target,
                    fs,
                    items: vec![],
                    kind: crate::application::navigator::NavKind::Settle,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert!(
            !state.ui.pane_manager.panes[0].tabs[1].deferred_settle,
            "列挙が確定したら印は落ちる（以後の F5 は Replace）"
        );
        assert!(
            state
                .services
                .history_manager
                .get_history()
                .unwrap()
                .contains(&canonical),
            "背景タブで開いた場所がアドレス履歴に載ること（#2054 の主題）"
        );
    }

    /// 背景タブを活性化して初回列挙（Settle）が走っている間に**元のタブへ戻っても**、届いた
    /// 完了でその場所は履歴に載る（PR#2058 レビュー）。
    ///
    /// 切替は切替先タブの in-flight しか捨てないので Settle のジョブは生き残り、完了は隠れた
    /// タブへ届く。そこで登録しないと、印は落ちているのに履歴に載らず、再活性化は `Replace` で
    /// 二度と登録されない。
    #[test]
    fn a_background_tab_is_registered_even_if_the_user_switches_away_before_it_lands() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state,
        };

        let mut state = create_test_state();
        let _rx = attach_listing_job_manager(&mut state);
        let target = vpath("D:\\work");
        unsafe {
            open_path_in_background_tab(&mut state, null_hwnd(), 0, target.clone());
            switch_tab(&mut state, null_hwnd(), true);
        }
        let job = state.ui.pane_manager.panes[0].tabs[1]
            .in_flight_listing
            .expect("前提: 活性化で初回列挙が投入されている");

        // 完了を待たずに元のタブへ戻る。背景タブのジョブは捨てられない。
        unsafe { switch_tab(&mut state, null_hwnd(), false) };
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 0);
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[1].in_flight_listing,
            Some(job),
            "前提: 切替は切替先の in-flight しか捨てないので、背景タブのジョブは生き残る"
        );

        let fs = state.services.file_system.clone();
        crate::presentation::windows::window_state::DirectoryListingController::handle_list_dir_complete(
            &mut state,
            null_hwnd(),
            crate::application::job_manager::ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: target.clone(),
                result: Ok(crate::application::navigator::PreparedListing {
                    path: target.clone(),
                    fs,
                    items: vec![],
                    kind: crate::application::navigator::NavKind::Settle,
                    target_name: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert!(
            state
                .services
                .history_manager
                .get_history()
                .unwrap()
                .contains(&target.to_canonical_url()),
            "隠れたタブへ届いた完了でも、その場所はアドレス履歴に載る"
        );
        assert!(
            !state.ui.pane_manager.panes[0].tabs[1].deferred_settle,
            "登録まで済んだので印は落ちる"
        );
    }

    /// 固定の `AppConfig` を返す `ConfigStore`。設定の値だけを差し替えるために使う。
    struct FixedConfigStore(AppConfig);

    impl crate::domain::config::ConfigStore for FixedConfigStore {
        fn load(&self) -> AppConfig {
            self.0.clone()
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    /// 既存タブへの合流（#1712）を `on` / `off` にしたテスト状態。
    fn state_with_find_existing(on: bool) -> WindowState {
        use crate::domain::config::NEW_TAB_FIND_EXISTING_PANE;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        let config = AppConfig {
            window: WindowConfig {
                new_tab_find_existing: on.then(|| NEW_TAB_FIND_EXISTING_PANE.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(config)));
        state
    }

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::from_physical(std::path::PathBuf::from(path))
    }

    /// [`set_tab_locked`] は `Tab::attrs.locked` とタブバーの錠表示の両方を書き換える（#1395）。
    /// どちらかしか変わらなければ、器とバーが食い違う瞬間ができてしまう。
    #[test]
    fn set_tab_locked_updates_tab_and_bar() {
        use crate::presentation::components::specs::TabControlOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockTabControl;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(vpath("D:\\work"));

        let mut mock_tc = Box::new(MockTabControl::new());
        mock_tc.insert_tab(0, "C", None);
        mock_tc.insert_tab(1, "D", None);
        let locked_bar = mock_tc.locked.clone();
        state.ui.pane_manager.panes[0].tab_control = Some(mock_tc);

        set_tab_locked(&mut state, 0, 1, true);

        assert!(
            state.ui.pane_manager.panes[0].tabs[1].attrs.locked,
            "モデル側の locked が立つべき"
        );
        assert!(
            !state.ui.pane_manager.panes[0].tabs[0].attrs.locked,
            "他のタブへ波及してはいけない"
        );
        assert_eq!(
            *locked_bar.lock().unwrap(),
            vec![false, true],
            "タブバーの錠表示も反映されるべき"
        );

        set_tab_locked(&mut state, 0, 1, false);
        assert!(
            !state.ui.pane_manager.panes[0].tabs[1].attrs.locked,
            "解除も反映されるべき"
        );
        assert_eq!(*locked_bar.lock().unwrap(), vec![false, false]);
    }

    /// 範囲外の index では何も起きない（パニックしない）。
    #[test]
    fn set_tab_locked_ignores_out_of_range_index() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        set_tab_locked(&mut state, 0, 5, true);
        set_tab_locked(&mut state, 5, 0, true);
        assert!(!state.ui.pane_manager.panes[0].tabs[0].attrs.locked);
    }

    /// [`toggle_tab_lock`] は現在値を反転させ、書き込み口（[`set_tab_locked`]）へ委ねる。
    #[test]
    fn toggle_tab_lock_flips_current_value() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        assert!(!state.ui.pane_manager.panes[0].tabs[0].attrs.locked);

        toggle_tab_lock(&mut state, 0, 0);
        assert!(state.ui.pane_manager.panes[0].tabs[0].attrs.locked);

        toggle_tab_lock(&mut state, 0, 0);
        assert!(!state.ui.pane_manager.panes[0].tabs[0].attrs.locked);
    }

    /// [`set_tab_color`] は `TabDecorationManager` へキー（正規 URL）単位で書き込み、
    /// **同じ場所を開いている全ペインのタブ**へ `apply_decoration` を反映する（#1437）。
    #[test]
    fn set_tab_color_applies_to_all_tabs_with_same_path() {
        use crate::domain::tag::TagColor;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };
        use crate::tests::mocks::ui_mock::MockTabControl;

        let mut state = create_test_state();
        push_second_pane(&mut state);
        // 両ペインとも既定のタブは "C:\\"（`pane_test_support` の初期パス）で、同じキーを指す。
        let mut calls_per_pane = Vec::new();
        for pane in state.ui.pane_manager.panes.iter_mut() {
            let mock_tc = Box::new(MockTabControl::new());
            calls_per_pane.push(mock_tc.calls.clone());
            pane.tab_control = Some(mock_tc);
            pane.sync_tabs();
        }

        let path = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        for calls in &calls_per_pane {
            calls.lock().unwrap().clear();
        }
        set_tab_color(&mut state, &path, Some(TagColor::Red));

        let key = path.to_canonical_url();
        assert_eq!(
            state
                .services
                .tab_decoration_manager
                .get(&key)
                .and_then(|d| d.color),
            Some(TagColor::Red),
            "manager に保存されているべき"
        );

        for (i, calls) in calls_per_pane.iter().enumerate() {
            let calls = calls.lock().unwrap();
            assert!(
                calls
                    .iter()
                    .any(|c: &String| c == &format!("set_tab_color(0, {:?})", Some(TagColor::Red))),
                "ペイン{i}の帯へ色が反映されていない: {calls:?}"
            );
        }
    }

    /// `color: None` は `TabDecorationManager` のエントリを消す（ラベルが無ければ削除）。
    #[test]
    fn set_tab_color_none_clears_entry() {
        use crate::domain::tag::TagColor;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        let path = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        let key = path.to_canonical_url();

        set_tab_color(&mut state, &path, Some(TagColor::Blue));
        assert!(state.services.tab_decoration_manager.get(&key).is_some());

        set_tab_color(&mut state, &path, None);
        assert!(
            state.services.tab_decoration_manager.get(&key).is_none(),
            "色を外すとラベルが無ければエントリごと消えるべき"
        );
    }

    /// カスタム名が無いまま初期値を変えずに確定したら「変更なし」（#1437）。付けてしまうと
    /// `home://` の見出しがその言語のまま固定される。カスタム名があれば同じ値でも付け直してよい。
    #[test]
    fn confirming_the_default_name_unchanged_is_a_no_op() {
        assert!(unchanged_default_name(false, "ホーム", "ホーム"));
        assert!(unchanged_default_name(false, "ホーム", " ホーム "));
        assert!(!unchanged_default_name(false, "ホーム", "作業"));
        assert!(!unchanged_default_name(true, "作業", "作業"));
    }

    /// 合流 ON で同じ場所を開くと、タブは増えず**そのタブへ切り替わる**（#1712）。
    #[test]
    fn find_existing_switches_to_the_tab_instead_of_adding_one() {
        let mut state = state_with_find_existing(true);
        state.ui.pane_manager.panes[0].add_tab(vpath("D:\\work"));
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 0);

        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                vpath("D:\\work"),
            );
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "同じ場所のタブが既にあるなら増やさない"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            1,
            "見つけたタブへ切り替える（合流の観測点）"
        );
    }

    /// 合流（#1712）した先は既存タブなので、`deferred_settle` を立ててはいけない
    /// （立てると次の活性化で履歴を Settle 置き換えしてしまう）。
    #[test]
    fn joining_an_existing_tab_does_not_mark_it() {
        let mut state = state_with_find_existing(true);
        state.ui.pane_manager.panes[0].add_tab(vpath("D:\\work"));

        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                vpath("D:\\work"),
            );
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "合流先は既に列挙済み。Settle にすると履歴を置き換える"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .tabs
                .iter()
                .all(|t| !t.deferred_settle),
            "合流先は既に列挙済み。Settle にすると履歴を置き換える"
        );
    }

    /// 合流の同一性は **`normalize()` を通した比較**（#1712）。ドライブ相対（`W:`, #958）で
    /// 開いても、ドライブルートのタブへ合流する。
    ///
    /// 素の `==` でも正規 URL 文字列でも、この形は一致せずタブが増えてしまう
    /// （どちらもドライブ相対を揃えない。`domain::virtual_path` の
    /// `test_same_location_identity_uses_normalized_eq` で固定してある）。
    #[test]
    fn find_existing_matches_drive_relative_spelling() {
        let mut state = state_with_find_existing(true);
        state.ui.pane_manager.panes[0].add_tab(vpath("W:\\"));

        unsafe {
            open_path_in_background_tab(&mut state, HWND(std::ptr::null_mut()), 0, vpath("W:"));
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "`W:` と `W:\\` は同じ場所なので増やさない"
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
    }

    /// 合流 OFF（既定）は同じ場所でも新しいタブを作り、表示中のタブも動かさない。
    /// **設定を無視して常に合流する実装との差**がここで出る。
    #[test]
    fn without_find_existing_the_same_path_opens_another_tab() {
        let mut state = state_with_find_existing(false);
        state.ui.pane_manager.panes[0].add_tab(vpath("D:\\work"));

        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                vpath("D:\\work"),
            );
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            3,
            "既定は従来どおり常に新規タブ"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "バックグラウンドで開くので表示中のタブは動かない"
        );
    }

    /// 探す範囲は**そのペインのタブだけ**（#1418 の「タブが増えるのは中クリックしたペイン」と
    /// 対称）。逆ペインに同じ場所のタブがあっても、こちらのペインには新しいタブが増える。
    #[test]
    fn find_existing_does_not_look_at_the_other_pane() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_find_existing(true);
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.pane_manager.panes[1].add_tab(vpath("D:\\work"));

        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                vpath("D:\\work"),
            );
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "逆ペインのタブは合流先にならない"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            0,
            "逆ペインの表示は動かさない"
        );
    }

    /// 逆ペインへの合流（逆ペインの中クリック）は、そのペインのタブだけを切り替える。
    /// **アクティブペインは動かさない**——#1418 の「1 回中クリックしただけで操作対象が
    /// 移らない」規則を合流経路でも守る。
    #[test]
    fn merging_into_the_other_pane_keeps_the_active_pane() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_find_existing(true);
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.pane_manager.panes[1].add_tab(vpath("D:\\work"));

        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                1,
                vpath("D:\\work"),
            );
        }

        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            2,
            "合流したのでタブは増えない"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            1,
            "そのペインのタブは切り替わる"
        );
        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            0,
            "アクティブペインは動かさない"
        );
    }

    /// 合流先が既にアクティブタブなら何も起きない（見えている場所がその場所なので、
    /// 切り替える先が無い）。
    #[test]
    fn find_existing_on_the_active_tab_changes_nothing() {
        let mut state = state_with_find_existing(true);
        let current = state.ui.pane_manager.panes[0].get_current_path().clone();

        unsafe {
            open_path_in_background_tab(&mut state, HWND(std::ptr::null_mut()), 0, current.clone());
        }

        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1);
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 0);
        assert_eq!(state.ui.pane_manager.panes[0].get_current_path(), &current);
    }

    /// 選択が 1 件載っているペインを持つテスト状態（ドラッグソース相当）。
    fn state_with_selection() -> WindowState {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::FocusedPane;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state();
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let lv = MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "dragged.txt".to_string(),
            std::path::PathBuf::from("C:\\src\\dragged.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        *lv.item_count.lock().unwrap() = 1;
        lv.checked_indices.lock().unwrap().push(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state
    }

    /// ドラッグ滞留での切替（#1498）は、**切り替える前にドラッグソースを凍結する**。
    ///
    /// 切替でその一覧が隠れて別のタブの一覧が表に出るため、凍結しないと選択由来ソース
    /// （#597 / 手動内部 D&D）が失われ、ドロップ時に「何も選ばれていない」状態を読む。
    /// 一覧のスプリング遷移（#902）が遷移前に凍結しているのとまったく同じ理由。
    #[test]
    fn drag_hover_switch_freezes_the_source_before_switching() {
        let mut state = state_with_selection();
        state.ui.pane_manager.panes[0].add_tab(vpath("D:\\work"));

        unsafe {
            switch_tab_for_drag_hover(&mut state, HWND(std::ptr::null_mut()), 0, 1);
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            1,
            "滞留したタブへ切り替わる"
        );
        let frozen = state
            .ui
            .frozen_drag_source
            .as_ref()
            .expect("切替の前にソースを凍結しているべき");
        assert_eq!(
            frozen.sources.as_ref().map(|s| s.len()),
            Some(1),
            "凍結されるのは切替**前**の選択（切替後の一覧は空）"
        );
    }

    /// **アクティブペインは動かさない**（#902 と同じ理由）。選択由来ソースのドラッグは
    /// ドロップ時にアクティブペインの選択を読むので、逆ペインのタブへ滞留しただけで
    /// アクティブが移ると、別ペインの選択を転送してしまう。
    #[test]
    fn drag_hover_switch_keeps_the_active_pane() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_selection();
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.pane_manager.panes[1].add_tab(vpath("D:\\work"));

        unsafe {
            switch_tab_for_drag_hover(&mut state, HWND(std::ptr::null_mut()), 1, 1);
        }

        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            1,
            "滞留した側のタブは切り替わる"
        );
        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            0,
            "アクティブペインは動かさない"
        );
    }

    /// 明示的な `"current"` と未知の値はどちらもカレントパスへ倒す。
    #[test]
    fn test_new_tab_path_current_and_unknown_stay_on_current_path() {
        for value in [NEW_TAB_LOCATION_CURRENT, "somewhere-else"] {
            let path = new_tab_path(&config_with(Some(value)), current());
            assert_eq!(path, current(), "{value:?} should keep the current path");
        }
    }

    // ===== タブ操作の拡充（#1428）=====

    /// 4 枚のタブを持つ 1 ペインを作り、`active` 番目をアクティブにする。返り値の 2 つ目は
    /// **タブ帯（`MockTabControl`）が持つ選択 index**。
    ///
    /// **帯を必ず挿すのが要点。** `tab_control` が `None` のままだと `set_current_sel` の行が
    /// 一度も実行されず、帯の選択追随を丸ごと削っても全テストが緑のままになる。実機では
    /// 「一覧は `D:\two` を表示しているのに帯は `D:\three` が選択中」というずれになる。
    ///
    /// **タブごとにパスを変えておく。** 閉じたあと・並べ替えたあとに「同じタブが選ばれた
    /// ままか」を index で見ると、番号が繰り上がっただけの取り違えを見逃す（`remove_tab` は
    /// アクティブを番号で据え置くので、まさにそこが壊れる）。判定はパスで行う。
    fn state_with_tabs(active: usize) -> (WindowState, std::sync::Arc<std::sync::Mutex<usize>>) {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::ui_mock::MockTabControl;

        let mut state = create_test_state();
        let tab_control = Box::new(MockTabControl::new());
        let selected = tab_control.current_sel.clone();
        state.ui.pane_manager.panes[0].tab_control = Some(tab_control);
        // `Pane::new` の初期タブは帯を挿す前に作られているので、まず現状を帯へ写す。
        state.ui.pane_manager.panes[0].sync_tabs();
        for name in ["D:\\one", "D:\\two", "D:\\three"] {
            state.ui.pane_manager.panes[0].add_tab(vpath(name));
        }
        state.ui.pane_manager.panes[0].switch_tab(active);
        (state, selected)
    }

    /// 落とし先の方針を `state` へ差し込む（#1992）。閉じる経路は設定を**閉じるたびに
    /// 読む**ので、`state` へ挿すだけで方針が効く。
    fn set_close_tab_focus(state: &mut WindowState, value: &str) {
        let config = AppConfig {
            window: WindowConfig {
                close_tab_focus: Some(value.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(config)));
    }

    fn tab_paths(state: &WindowState) -> Vec<VirtualPath> {
        state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect()
    }

    fn active_path(state: &WindowState) -> VirtualPath {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone()
    }

    fn null_hwnd() -> HWND {
        HWND(std::ptr::null_mut())
    }

    /// 設定した方針が**コマンド経路（`Ctrl+F4`）で実際に効く**こと（#1992）。
    ///
    /// 純関数の表（`each_close_tab_focus_picks_its_own_survivor`）だけでは、`close_tabs` が
    /// 設定を読まずに既定を渡していても緑のままになる——**設定 → 表示中のタブ**まで通す。
    /// 足場は `[one, two, three(active), four]`（`state_with_tabs` の初期タブ + 3 枚）で、
    /// 方針ごとに答えが分かれる並びを選んである。
    #[test]
    fn the_configured_focus_decides_which_tab_shows_after_ctrl_f4() {
        for (value, expected) in [
            (CLOSE_TAB_FOCUS_RIGHT, r"D:\three"),
            (CLOSE_TAB_FOCUS_LEFT, r"D:\one"),
            (CLOSE_TAB_FOCUS_FIRST, "C:\\"),
            (CLOSE_TAB_FOCUS_LAST, r"D:\three"),
        ] {
            let (mut state, selected) = state_with_tabs(2);
            set_close_tab_focus(&mut state, value);

            unsafe { close_active_tab(&mut state, null_hwnd()) };

            assert_eq!(active_path(&state), vpath(expected), "{value}");
            assert_eq!(
                *selected.lock().unwrap(),
                state.ui.pane_manager.panes[0].active_tab_index(),
                "{value}: 帯の選択もモデルと同じ位置を指す"
            );
        }
    }

    /// 「直前にアクティブだったタブ」（#1992）。**index からは決まらない唯一の方針**なので、
    /// 隣でも端でもないタブへ落ちる履歴を組んで測る。
    ///
    /// 足場は `[C:\, one, two, three]`。`three` → `one` → `two` の順に表示し、`two` を
    /// 閉じる。index 由来の 4 方針はいずれも `one` を選ばない（右＝`three` / 左＝`one` は
    /// 一致してしまうので **左だけは避けられない**——代わりに「右」を対照に置く）。
    #[test]
    fn the_recent_focus_lands_on_the_previously_shown_tab() {
        let (mut state, _) = state_with_tabs(3);
        {
            let pane = &mut state.ui.pane_manager.panes[0];
            pane.switch_tab(1); // one
            pane.switch_tab(2); // two（これを閉じる）
        }
        set_close_tab_focus(&mut state, CLOSE_TAB_FOCUS_RECENT);

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert_eq!(
            active_path(&state),
            vpath(r"D:\one"),
            "直前に表示していたタブへ戻らない"
        );

        // 対照: 同じ足場で既定（右）なら別のタブ（`three`）へ落ちる。これが無いと、
        // たまたま一致する並びで「履歴を見ている」と読み違える。
        let (mut state, _) = state_with_tabs(3);
        {
            let pane = &mut state.ui.pane_manager.panes[0];
            pane.switch_tab(1);
            pane.switch_tab(2);
        }
        unsafe { close_active_tab(&mut state, null_hwnd()) };
        assert_eq!(
            active_path(&state),
            vpath(r"D:\three"),
            "対照: 既定は右のタブ"
        );
    }

    /// 起動直後（セッション復元の直後）に `Recent` で閉じると、**既定（右）へ倒れる**
    /// （#1992）。
    ///
    /// 履歴はセッション内の状態なので、復元直後はアクティブタブ 1 件しか無い。ここで
    /// `Pane::new` が積んだ先頭タブが残っていると、**このセッションで一度も表示していない
    /// タブ**へ落ちる——`state_with_tabs` は必ず `switch_tab` を踏むのでその形にならず、
    /// 起動経路（`initialization.rs` の `make_pane`）と同じ組み立てをここで再現する。
    #[test]
    fn recent_falls_back_to_the_default_right_after_a_session_restore() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        for name in [r"D:\one", r"D:\two", r"D:\three"] {
            state.ui.pane_manager.panes[0].add_tab(vpath(name));
        }
        // 起動時の復元と同じ据え方（`switch_tab` は通らない）。
        state.ui.pane_manager.panes[0].restore_active_tab_index(2);
        set_close_tab_focus(&mut state, CLOSE_TAB_FOCUS_RECENT);

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert_eq!(
            active_path(&state),
            vpath(r"D:\three"),
            "履歴が復元したアクティブタブ 1 件だけなら右のタブへ倒れる"
        );
    }

    /// **左を閉じても表示中のタブは変わらない。** `Pane::remove_tab` はアクティブを番号で
    /// 据え置くため、素で呼ぶと 2 枚消えた時点でアクティブが別のタブへすり替わる。
    /// パスで確かめるのはそのため（index だけ見ると `0` になっているのは正しく見える）。
    #[test]
    fn closing_left_tabs_keeps_the_active_tab() {
        let (mut state, selected) = state_with_tabs(2);
        let before = active_path(&state);

        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Left) };

        assert_eq!(tab_paths(&state).len(), 2, "左の 2 枚が閉じるべき");
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "繰り上がってアクティブは先頭になる"
        );
        assert_eq!(active_path(&state), before, "表示中のタブは変わらない");
        assert_eq!(
            *selected.lock().unwrap(),
            0,
            "帯の選択もモデルと同じ位置を指す（ここがずれるとクリック位置と表示が食い違う）"
        );
    }

    /// 右を閉じる側。アクティブより左は動かないので index も据え置きになる。
    #[test]
    fn closing_right_tabs_keeps_the_active_tab() {
        let (mut state, selected) = state_with_tabs(1);
        let before = active_path(&state);

        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Right) };

        assert_eq!(tab_paths(&state).len(), 2, "右の 2 枚が閉じるべき");
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
        assert_eq!(active_path(&state), before, "表示中のタブは変わらない");
        assert_eq!(*selected.lock().unwrap(), 1, "帯の選択も据え置き");
    }

    /// 「他を閉じる」はアクティブ 1 枚だけを残す。
    #[test]
    fn closing_other_tabs_leaves_only_the_active_one() {
        let (mut state, selected) = state_with_tabs(2);
        let before = active_path(&state);

        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Others) };

        assert_eq!(tab_paths(&state), vec![before], "残るのはアクティブだけ");
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 0);
        assert_eq!(*selected.lock().unwrap(), 0, "帯の選択も先頭へ繰り上がる");
    }

    /// **非アクティブのタブだけ閉じても再列挙しない**（#1428）。表示中のタブも開いている
    /// フォルダーも変わっていないためで、ここを無条件に通すと隣のタブを整理しただけで
    /// `search://` の走査が頭からやり直しになる。
    ///
    /// 観測には列挙ジョブを据えるのが必須——`job_manager` が `None` のままだと
    /// `request_navigation` が投入前に return するので、門を外しても `in_flight_listing` は
    /// `None` のままで緑になる。**アクティブ自身を閉じる側を対照に置く**のも同じ理由で、
    /// 対照が無いと「そもそも列挙が一度も走らない足場」を「抑止できている」と読み違える。
    #[test]
    fn closing_inactive_tabs_does_not_re_enumerate() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let (mut state, _) = state_with_tabs(1);
        let _rx = attach_listing_job_manager(&mut state);

        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Right) };

        assert!(
            state.ui.pane_manager.panes[0]
                .tabs
                .iter()
                .all(|t| t.in_flight_listing.is_none()),
            "非アクティブのタブを閉じただけでは列挙を投入しない"
        );

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "対照: アクティブを閉じたら切替が起きるので新しいタブを列挙する"
        );
    }

    /// `Ctrl+F4` は [`close_tabs`] へ委譲する。**アクティブ自身を閉じる枝**
    /// （`active_is_closing`）は一括クローズのテストが 1 本も踏まないので、ここで規則を
    /// 固定する——既定（`CloseTabFocus::Right`）の「閉じた位置の次のタブ。右が無ければ左」。
    #[test]
    fn closing_the_active_tab_lands_on_the_next_one() {
        let (mut state, selected) = state_with_tabs(1);

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert_eq!(tab_paths(&state).len(), 3, "1 枚だけ閉じる");
        assert_eq!(active_path(&state), vpath("D:\\two"), "閉じた次のタブへ");
        assert_eq!(*selected.lock().unwrap(), 1);
    }

    /// 末尾を閉じたときだけは直前のタブへ落ちる（既定の左へのフォールバック）。
    #[test]
    fn closing_the_last_tab_lands_on_the_previous_one() {
        let (mut state, selected) = state_with_tabs(3);

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert_eq!(tab_paths(&state).len(), 3);
        assert_eq!(
            active_path(&state),
            vpath("D:\\two"),
            "末尾なら直前のタブへ"
        );
        assert_eq!(*selected.lock().unwrap(), 2);
    }

    /// 端では何も起きない。1 枚しかないペインで「他を閉じる」も同じ（`remove_tab` の
    /// 「最後の 1 枚は閉じない」と揃える）。
    #[test]
    fn closing_at_the_edges_does_nothing() {
        for (active, range) in [(0, CloseRange::Left), (3, CloseRange::Right)] {
            let (mut state, _) = state_with_tabs(active);
            let before = tab_paths(&state);
            unsafe { close_tabs_around_active(&mut state, null_hwnd(), range) };
            assert_eq!(tab_paths(&state), before, "端では 1 枚も閉じない");
        }

        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        let mut single = create_test_state();
        let before = tab_paths(&single);
        unsafe { close_tabs_around_active(&mut single, null_hwnd(), CloseRange::Others) };
        assert_eq!(tab_paths(&single), before, "1 枚しかなければ閉じない");
    }

    /// **背景ペインのタブを閉じてもフォーカスは動かさない** (#1991)。
    ///
    /// [`LayoutController::restore_active_pane_focus`] の行き先は常に `active_pane_index()` で、
    /// [`close_tabs`] に渡した `pane_index` を見ない。コマンド由来の 4 つの入口は必ずアクティブ
    /// ペインを渡すので違いが出ないが、#1991 の自動クローズは背景ペインに対しても呼ばれる。
    ///
    /// **対照を置く**——同じ手順をアクティブペインへ向ければフォーカスは復元される。片側だけ見ると
    /// 「そもそも復元が消えた」変異でも緑になる。
    ///
    /// [`LayoutController::restore_active_pane_focus`]:
    ///     crate::presentation::windows::window_state::LayoutController::restore_active_pane_focus
    #[test]
    fn closing_a_tab_in_a_background_pane_does_not_move_focus() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;
        use crate::tests::mocks::MockListView;

        /// 両ペインに一覧を据え、`target_pane` の 2 枚目のタブを閉じたときに
        /// **ペイン 0 の一覧が `set_focus` を受けたか**を返す。
        fn focus_restored_when_closing_in(target_pane: usize) -> bool {
            use crate::presentation::windows::window_state::pane_test_support::create_test_state;

            let mut state = create_test_state();
            push_second_pane(&mut state);
            state.ui.pane_manager.set_active_pane_index(0);

            // **ペイン 0 は全タブに一覧を据えて、全部を観測する。** 復元先はそのとき
            // アクティブなタブの一覧で、それは閉じる対象によって変わる——閉じたのがペイン 0 の
            // 2 枚目なら残った 1 枚目が、背景ペインを閉じたならペイン 0 の 2 枚目が行き先になる。
            // 片方だけ据えると、対照側が「一覧が無いので呼ばれなかった」で緑になる。
            let mut watched = Vec::new();
            for pane_index in [0, 1] {
                let pane = &mut state.ui.pane_manager.panes[pane_index];
                pane.add_tab(vpath("D:\\one"));
                pane.switch_tab(1);
                for tab_index in 0..pane.tabs.len() {
                    let lv = MockListView::new();
                    if pane_index == 0 {
                        watched.push(lv.calls.clone());
                    }
                    pane.tabs[tab_index].list_view = Some(Box::new(lv));
                }
            }
            assert_eq!(watched.len(), 2, "前提: ペイン 0 の 2 枚とも観測する");

            // 閉じるのは対象ペインのアクティブタブ（＝切替の後始末が走る枝）。
            let active = state.ui.pane_manager.panes[target_pane].active_tab_index();
            assert!(
                unsafe { close_tabs(&mut state, null_hwnd(), target_pane, &[active]) },
                "前提: 2 枚あるので 1 枚は閉じられる"
            );

            watched
                .iter()
                .any(|calls| calls.lock().unwrap().iter().any(|c| c == "set_focus"))
        }

        assert!(
            !focus_restored_when_closing_in(1),
            "背景ペイン（1）のタブを閉じても、アクティブペイン（0）へフォーカスを移さない"
        );
        assert!(
            focus_restored_when_closing_in(0),
            "対照: アクティブペイン自身のタブを閉じたときは従来どおり復元する"
        );
    }

    /// [`close_range_targets`] の表。基準タブは**どの範囲でも必ず残る**ので、全枚数を
    /// 返すことは無い（[`close_tabs`] の「最後の 1 枚は閉じない」に当たらない）。
    ///
    /// 空を返す組み合わせは、右クリックメニューが項目を淡色化する条件そのものである
    /// （#1734。判定を 2 か所へ割らないための共有点）。
    #[test]
    fn close_range_targets_are_relative_to_the_anchor() {
        let cases: [(CloseRange, usize, usize, Vec<usize>); 9] = [
            (CloseRange::Others, 4, 1, vec![0, 2, 3]),
            (CloseRange::Left, 4, 1, vec![0]),
            (CloseRange::Right, 4, 1, vec![2, 3]),
            // 端と 1 枚だけ——ここが空になる＝メニューでは淡色。
            (CloseRange::Left, 4, 0, vec![]),
            (CloseRange::Right, 4, 3, vec![]),
            (CloseRange::Others, 1, 0, vec![]),
            (CloseRange::Left, 1, 0, vec![]),
            (CloseRange::Right, 1, 0, vec![]),
            // 基準が範囲外（帯とモデルが一瞬ずれた場合）は何も返さない。
            (CloseRange::Others, 3, 5, vec![]),
        ];
        for (range, count, anchor, expected) in cases {
            assert_eq!(
                close_range_targets(range, count, anchor, &vec![false; count]),
                expected,
                "{range:?} / {count} 枚 / 基準 {anchor}"
            );
        }
    }

    /// ロック中のタブ（#1395）は範囲クローズの対象から静かに除外される。全部ロックなら空
    /// （＝メニューでは淡色。判定を共有する [`TabMenuEffect::is_enabled`] の前提）。
    #[test]
    fn close_range_targets_skip_locked() {
        // `[locked, plain, locked, plain]`。基準は index 1（plain）。
        let locked = vec![true, false, true, false];
        assert_eq!(
            close_range_targets(CloseRange::Others, 4, 1, &locked),
            vec![3],
            "他を閉じる: ロック中の 0・2 は残る"
        );
        assert_eq!(
            close_range_targets(CloseRange::Left, 4, 1, &locked),
            Vec::<usize>::new(),
            "左を閉じる: 唯一の左（0）がロック中なので空"
        );
        assert_eq!(
            close_range_targets(CloseRange::Right, 4, 1, &locked),
            vec![3],
            "右を閉じる: 2 はロック中なので除外、3 だけ残る"
        );

        // 基準以外の全部がロック中なら空。
        let all_locked = vec![false, true, true, true];
        assert_eq!(
            close_range_targets(CloseRange::Others, 4, 0, &all_locked),
            Vec::<usize>::new(),
            "他が全部ロック中なら空"
        );
    }

    /// **基準はアクティブタブではなく引数で決まる**（#1734）。非アクティブなタブを基準に
    /// 「他を閉じる」と、残るのはその**押したタブ**であってアクティブタブではない。
    ///
    /// アクティブタブ（`D:\\three`）を基準にした対照を並べてある——対照が無いと、たまたま
    /// 両者が一致する足場で「基準を運べている」と読み違える。
    #[test]
    fn closing_around_an_explicit_anchor_spares_that_tab() {
        let (mut state, selected) = state_with_tabs(3);

        unsafe { close_tabs_in_range(&mut state, null_hwnd(), 0, 1, CloseRange::Others) };

        assert_eq!(
            tab_paths(&state),
            vec![vpath("D:\\one")],
            "残るのは押したタブ（アクティブだった D:\\three ではない）"
        );
        assert_eq!(*selected.lock().unwrap(), 0);

        let (mut state, _) = state_with_tabs(3);
        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Others) };
        assert_eq!(
            tab_paths(&state),
            vec![vpath("D:\\three")],
            "対照: 基準を渡さない入口はアクティブタブを残す"
        );
    }

    /// `tab_count` 枚ぶんのダミー view_id（`ViewId(0)` から連番）。表駆動の検査が
    /// 「index → 同一性」だけを要求するので、中身に意味は要らない。
    fn view_ids(tab_count: usize) -> Vec<ViewId> {
        (0..tab_count as u64).map(ViewId).collect()
    }

    /// [`next_active_after_close`] の表（#1734、PR #1998 レビュー P2）。既定の
    /// [`CloseTabFocus::Right`] のみを見る（他の方針は
    /// `each_close_tab_focus_picks_its_own_survivor`）。
    ///
    /// **前へのフォールバックは結果としては `remove_tab` の丸め込みと一致する**ので、
    /// `close_tabs` 越しの検査では枝を消しても緑のままだった（実測）。規則を 1 か所に
    /// 閉じ込めた以上、両方の枝はここで直接測る。
    #[test]
    fn the_next_active_tab_is_the_nearest_survivor() {
        // (説明, 対象, 枚数, アクティブ, 期待)
        let cases = [
            (
                "次に残るタブへ（1 枚だけ閉じる）",
                &[1usize][..],
                4,
                1,
                Some(2),
            ),
            (
                "アクティブより下も消える一括でも、次に残るタブ（#1998 P2 の形）",
                &[0, 1][..],
                4,
                1,
                Some(2),
            ),
            (
                "他を閉じる: 残る 1 枚は押したタブ",
                &[0, 1, 2][..],
                4,
                1,
                Some(3),
            ),
            ("末尾を閉じたら直前へ", &[3][..], 4, 3, Some(2)),
            (
                "後ろが全部消えるなら手前の最も近い生存タブ",
                &[2, 3][..],
                4,
                2,
                Some(1),
            ),
            (
                "残るタブが 1 枚も無ければ落とし先も無い",
                &[0, 1][..],
                2,
                0,
                None,
            ),
        ];
        for (desc, targets, count, active, expected) in cases {
            assert_eq!(
                next_active_after_close(
                    CloseTabFocus::Right,
                    targets,
                    &view_ids(count),
                    active,
                    &[],
                ),
                expected,
                "{desc}"
            );
        }
    }

    /// 方針ごとの落とし先（#1992）。**同じ足場に 5 つの方針を通す**ので、どれか 1 つの腕を
    /// 消しても別の方針の期待値が落ちる——腕ごとに別の足場を組むと、取り違えが「両方とも
    /// 同じ答え」で隠れる。
    ///
    /// 足場は `[T0, T1, T2(active), T3, T4]` で T2 だけを閉じる。左右が別の答えを返し、
    /// 先頭 / 末尾もそれぞれ別の index になる並びを選んである。活性化履歴は
    /// **T2（アクティブ・閉じる対象）→ T4 → T0** の順で新しいものとし、`Recent` が
    /// 「閉じる対象を飛ばして次に新しい T4」を選ぶことを見る。
    #[test]
    fn each_close_tab_focus_picks_its_own_survivor() {
        let ids = view_ids(5);
        let targets = [2usize];
        let recent_first = [ids[2], ids[4], ids[0]];
        let cases = [
            (CloseTabFocus::Right, Some(3)),
            (CloseTabFocus::Left, Some(1)),
            (CloseTabFocus::First, Some(0)),
            (CloseTabFocus::Last, Some(4)),
            (CloseTabFocus::Recent, Some(4)),
        ];
        for (focus, expected) in cases {
            assert_eq!(
                next_active_after_close(focus, &targets, &ids, 2, &recent_first),
                expected,
                "{focus:?}"
            );
        }
    }

    /// 端で閉じたときのフォールバック（#1992）。`Right` は右が全滅なら左へ、`Left` は
    /// 左が全滅なら右へ回る——**「右のタブ」を選んだ利用者が末尾を閉じても落とし先が
    /// 無くならない**ことが、既定（従来の挙動）の要。
    #[test]
    fn the_left_and_right_policies_fall_back_to_each_other_at_the_ends() {
        let ids = view_ids(3);
        assert_eq!(
            next_active_after_close(CloseTabFocus::Right, &[2], &ids, 2, &[]),
            Some(1),
            "末尾を閉じたら右が無いので左へ"
        );
        assert_eq!(
            next_active_after_close(CloseTabFocus::Left, &[0], &ids, 0, &[]),
            Some(1),
            "先頭を閉じたら左が無いので右へ"
        );
    }

    /// `Recent` は**履歴に残るタブが無ければ既定（右）へ倒す**（#1992）。履歴は
    /// セッション内の状態なので、起動直後にタブを復元した直後は 1 件しか無い——そこで
    /// `None` を返すと落とし先が消えて `remove_tab` の丸め込み任せに戻ってしまう。
    #[test]
    fn recent_falls_back_to_the_default_rule_when_the_history_is_empty() {
        let ids = view_ids(4);
        assert_eq!(
            next_active_after_close(CloseTabFocus::Recent, &[1], &ids, 1, &[]),
            Some(2),
            "履歴が空なら右のタブ"
        );
        assert_eq!(
            next_active_after_close(CloseTabFocus::Recent, &[1], &ids, 1, &[ids[1]]),
            Some(2),
            "履歴が閉じる対象しか持たないときも右のタブ"
        );
    }

    /// **アクティブタブ自身が一括クローズに含まれるときは、次のアクティブを同一性で追う**
    /// （#1734。PR レビュー P2）。
    ///
    /// [`Pane::remove_tab`] はアクティブを**番号で据え置く**ので、降順に消していく途中で
    /// アクティブより下の index が減ると、据え置いた番号が 1 枚ずつ後ろのタブを指す。
    /// `[T0, T1(active), T2(押した), T3]` で T2 の「左をすべて閉じる」を選ぶと、T1 を消した
    /// 時点では番号 1 が T2 を指して正しいが、続く T0 の削除で番号 1 が T3 へずれる
    /// ——**押した基準を飛び越えて別フォルダーへ表示・監視・再列挙が切り替わる**。
    ///
    /// 足場は「アクティブより下にも対象がある」形でなければならない。アクティブが対象の
    /// 先頭になる並び（`close_active_tab` や「他を閉じる」）ではずれが起きず、直しても
    /// 壊しても同じ結果になる。
    #[test]
    fn closing_across_the_active_tab_lands_on_the_anchor() {
        let (mut state, selected) = state_with_tabs(1);
        let anchor_path = state.ui.pane_manager.panes[0].tabs[2]
            .navigator
            .get_current_path()
            .clone();

        // 押したのは 2 番目。対象は 0（非アクティブ）と 1（アクティブ）の 2 枚。
        unsafe { close_tabs_in_range(&mut state, null_hwnd(), 0, 2, CloseRange::Left) };

        assert_eq!(tab_paths(&state).len(), 2, "左の 2 枚が閉じる");
        assert_eq!(
            active_path(&state),
            anchor_path,
            "アクティブが消えたら押したタブへ落ちる（その後ろのタブではない）"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "繰り上がって先頭になる"
        );
        assert_eq!(
            *selected.lock().unwrap(),
            0,
            "帯の選択もモデルと同じ位置を指す"
        );
    }

    /// **複製は押したタブの場所を写す。** `pane.get_current_path()`（アクティブタブの場所）を
    /// 見ていると、非アクティブなタブを押したときに見えている別のタブが複製される。
    #[test]
    fn duplicating_copies_the_given_tab_not_the_active_one() {
        let (mut state, _) = state_with_tabs(3);

        unsafe { duplicate_tab(&mut state, null_hwnd(), 0, 1) };

        assert_eq!(
            tab_paths(&state).last(),
            Some(&vpath("D:\\one")),
            "末尾に増えるのは押したタブと同じ場所"
        );
    }

    /// [`close_tabs`] の正規化。範囲外は落とし、重複は 1 回だけ数え、**全部を指定されたら
    /// 何もしない**（どれを残すかをここで勝手に選ばない）。
    #[test]
    fn close_tabs_normalizes_the_given_indices() {
        let (mut state, _) = state_with_tabs(0);
        let all: Vec<usize> = (0..4).collect();
        assert!(
            !unsafe { close_tabs(&mut state, null_hwnd(), 0, &all) },
            "全部を指定されたら 1 枚も閉じない"
        );
        assert_eq!(tab_paths(&state).len(), 4);

        // 重複と範囲外を混ぜても、消えるのは 1 番目の 1 枚だけ。
        assert!(unsafe { close_tabs(&mut state, null_hwnd(), 0, &[1, 1, 99]) });
        assert_eq!(tab_paths(&state).len(), 3);
        assert_eq!(
            tab_paths(&state)[1],
            vpath("D:\\two"),
            "閉じたのは `D:\\\\one` の 1 枚だけ"
        );
    }

    /// ロック中のタブ（#1395）は `close_tabs` へ渡っても消えない。呼び出し元は dir watcher
    /// も含むので、ここは黙って除外するだけ（トーストは出さない）。
    #[test]
    fn close_tabs_leaves_locked_target() {
        let (mut state, _) = state_with_tabs(0);
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = true;
        let before = tab_paths(&state)[1].clone();

        assert!(
            unsafe { close_tabs(&mut state, null_hwnd(), 0, &[1, 2]) },
            "ロックされていない 2 は閉じられる"
        );

        assert_eq!(tab_paths(&state).len(), 3, "ロック中の 1 枚は残る");
        assert!(
            tab_paths(&state).contains(&before),
            "ロック中のタブがまだ存在する"
        );
    }

    /// タブを閉じる前に、そこで表示していたフォルダーの最後のカーソル位置を記憶する（#1405）。
    #[test]
    fn closing_a_tab_records_its_cursor() {
        let (mut state, _) = state_with_tabs(0);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[], 0);
        let closing_path = tab_paths(&state)[1].clone();

        assert!(unsafe { close_tabs(&mut state, null_hwnd(), 0, &[1]) });

        let pos = state
            .services
            .history_manager
            .remembered_cursor(&closing_path.to_canonical_url())
            .expect("閉じたタブの表示から記憶されるべき");
        assert_eq!(pos.name, "b.txt");
    }

    /// 番号選択は 0 起点へ直して渡す（`select-tab-3` は 3 番目＝index 2）。範囲外の番号では
    /// **何もしない**——末尾へ寄せると押し間違いで表示が飛ぶ。
    #[test]
    fn selecting_a_tab_by_number_lands_on_that_tab() {
        let (mut state, _) = state_with_tabs(0);

        unsafe { select_tab_at(&mut state, null_hwnd(), 2) };
        assert_eq!(active_path(&state), vpath("D:\\two"), "3 番目のタブへ");

        unsafe { select_tab_at(&mut state, null_hwnd(), 9) };
        assert_eq!(
            active_path(&state),
            vpath("D:\\two"),
            "無い番号では動かない（末尾へ寄せない）"
        );

        unsafe { select_last_tab(&mut state, null_hwnd()) };
        assert_eq!(active_path(&state), vpath("D:\\three"), "末尾のタブへ");
    }

    /// 並べ替えは**動かしたタブが選ばれたまま追随する**。列の順が変わったことと、表示中の
    /// タブが変わっていないことを対で固定する（片方だけ見ると、順は変わったのに別のタブが
    /// 選ばれている状態を見逃す）。
    #[test]
    fn moving_the_active_tab_carries_the_selection() {
        let (mut state, selected) = state_with_tabs(1);

        assert!(move_active_tab(&mut state, true), "右へ動くべき");

        assert_eq!(
            tab_paths(&state)[1],
            vpath("D:\\two"),
            "1 つ右のタブが手前へ入れ替わる"
        );
        assert_eq!(tab_paths(&state)[2], vpath("D:\\one"));
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            2,
            "アクティブは動かしたタブを追う"
        );
        assert_eq!(active_path(&state), vpath("D:\\one"));
        assert_eq!(*selected.lock().unwrap(), 2, "帯の選択も動かしたタブを追う");
    }

    /// **端では巡回しない**（前後のタブ切替と違う点）。末尾で右を押すたびに先頭へ飛ぶと、
    /// 並べ替えの途中で列全体が回ってしまう。
    #[test]
    fn moving_the_active_tab_stops_at_the_edges() {
        let (mut head, _) = state_with_tabs(0);
        let before = tab_paths(&head);
        assert!(!move_active_tab(&mut head, false), "先頭で左は動かない");
        assert_eq!(tab_paths(&head), before);

        let (mut tail, _) = state_with_tabs(3);
        let before = tab_paths(&tail);
        assert!(!move_active_tab(&mut tail, true), "末尾で右は動かない");
        assert_eq!(tab_paths(&tail), before);
    }

    /// 複製は**設定「新規タブで開く場所」を見ない**（`new-tab` との唯一の違い）。ホーム設定でも
    /// アクティブタブと同じ場所が増えることを固定する——ここが `open_new_tab` と同じ経路へ
    /// 合流すると、ホーム設定の利用者は複製が一切できなくなる。
    #[test]
    fn duplicating_a_tab_ignores_the_new_tab_location_setting() {
        let (mut state, _) = state_with_tabs(1);
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(
            config_with(Some(NEW_TAB_LOCATION_HOME)),
        )));
        let before = active_path(&state);
        let count = state.ui.pane_manager.panes[0].tabs.len();

        unsafe { duplicate_active_tab(&mut state, null_hwnd()) };

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            count + 1,
            "タブが 1 枚増える"
        );
        let paths = tab_paths(&state);
        assert_eq!(paths[paths.len() - 1], before, "増えるのは末尾で、同じ場所");
        assert!(
            !HomeController::is_home(&paths[paths.len() - 1]),
            "ホーム設定に引きずられない"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            count,
            "複製したタブへ切り替わる"
        );
    }

    // ===== 複製で引き継ぐ表示状態とナビゲーション履歴（#1993）=====

    /// `tab_idx` のタブへ `MockListView` を差し込み、カーソル・マーク・スクロール位置を
    /// 仕込む。`set_model` は選択・マーク・スクロールをすべて先頭/空/0 へ戻すので、モデルを
    /// 流し込んだ**後**に狙いの状態を上書きする順で組む。
    fn seed_view_on_tab(
        state: &mut WindowState,
        tab_idx: usize,
        names: &[&str],
        focused: i32,
        checked: &[i32],
        scroll_top: usize,
    ) {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::mk_item;
        use crate::tests::mocks::ui_mock::MockListView;

        let lv = MockListView::new();
        let items: Vec<_> = names.iter().map(|n| mk_item(n)).collect();
        lv.set_model(Box::new(FileItemModel::new(items)));
        *lv.selected_index.lock().unwrap() = Some(focused);
        *lv.checked_indices.lock().unwrap() = checked.to_vec();
        lv.set_viewport(scroll_top, scroll_top + 5);
        state.ui.pane_manager.panes[0].tabs[tab_idx].list_view = Some(Box::new(lv));
    }

    /// 複製元がナビゲーション履歴の途中に居るとき、複製先も**同じ位置**へ据わり、
    /// 「進む」先が残っていること（#1993）。
    ///
    /// `push` で据えると戻る側だけが残って進む側が消える退行があり得るので、
    /// `can_go_back()` だけでなく `can_go_forward()` まで見て見抜く。
    #[test]
    fn duplicating_a_tab_carries_the_navigation_history() {
        let (mut state, _) = state_with_tabs(1);
        let current = active_path(&state);
        assert!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .adopt_history(vec![vpath("D:\\a"), current.clone(), vpath("D:\\c")], 1,),
            "history[1] が現在地と一致する規約を満たしているべき"
        );

        unsafe { duplicate_active_tab(&mut state, null_hwnd()) };

        let duplicated = &state.ui.pane_manager.panes[0].tabs[4];
        let (history, index) = duplicated.navigator.get_history();
        assert_eq!(
            history.to_vec(),
            vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")],
            "履歴のスタックをそのまま引き継ぐ"
        );
        assert_eq!(index, 1, "位置も引き継ぐ");
        assert!(
            duplicated.navigator.can_go_forward(),
            "進む先が残っていること（push で据えると消える）"
        );
    }

    /// 複製先はカーソル行・マーク・スクロール位置も引き継ぐ（#1993）。
    ///
    /// `capture_tab_selection` が採る値そのものを固定する——ここが崩れると、複製の
    /// 表示状態が新タブの空のビューに置き換わっても検出できない。
    #[test]
    fn duplicating_a_tab_carries_the_cursor_marks_and_scroll() {
        use crate::presentation::windows::window_state::pane_test_support::mk_item;

        let (mut state, _) = state_with_tabs(1);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[0, 2], 3);

        let restore = NavigationController::capture_tab_selection(&state, 0, 1);

        assert_eq!(restore.path, Some(mk_item("b.txt").path));
        assert_eq!(restore.name, Some("b.txt".to_string()));
        assert_eq!(restore.index, Some(1));
        assert_eq!(
            restore.checked_paths,
            [mk_item("a.txt").path, mk_item("c.txt").path]
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
        );
        assert_eq!(restore.scroll_offset, Some(3));
    }

    /// 複製は**押したタブ**を基準にする（#1993）。右クリックメニュー（#1734）はアクティブ
    /// タブとは限らないタブを対象にできるので、ここをアクティブタブ決め打ちにすると、
    /// 見えている別のタブの場所・履歴・選択が複製先へ移ってしまう。
    #[test]
    fn duplicating_an_inactive_tab_reads_that_tab_not_the_active_one() {
        let (mut state, _) = state_with_tabs(2);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt"], 1, &[], 0);
        seed_view_on_tab(&mut state, 2, &["y.txt", "z.txt"], 1, &[], 0);
        assert!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .adopt_history(vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")], 1,)
        );

        unsafe { duplicate_tab(&mut state, null_hwnd(), 0, 1) };

        let duplicated = &state.ui.pane_manager.panes[0].tabs[4];
        assert_eq!(
            duplicated.navigator.get_current_path(),
            &vpath("D:\\one"),
            "押したタブ（tabs[1]）の場所であるべき（アクティブは D:\\two）"
        );
        let (history, index) = duplicated.navigator.get_history();
        assert_eq!(
            (history.to_vec(), index),
            (vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")], 1),
            "押したタブの履歴であるべき"
        );

        // 対照: 2 つのタブの選択が別物であること。ここが同じ値になったら、採る側が
        // アクティブタブ決め打ちに戻っている。
        assert_eq!(
            NavigationController::capture_tab_selection(&state, 0, 1).name,
            Some("b.txt".to_string())
        );
        assert_eq!(
            NavigationController::capture_tab_selection(&state, 0, 2).name,
            Some("z.txt".to_string())
        );
    }

    /// 複製先の初回列挙に紐づく復帰ヒントは、**投入できたジョブ**へ、**複製元**のカーソルで
    /// 紐づく（#1993）。
    ///
    /// プレースホルダー（`ViewPlaceholder::Loading`）は検証しない——新タブの
    /// `ItemListView::new(null_hwnd())` はテストでは失敗して `list_view` が `None` になり得る。
    #[test]
    fn the_duplicate_binds_the_selection_hint_to_the_submitted_listing_job() {
        let (mut state, _) = state_with_tabs(1);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[], 0);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        unsafe { duplicate_active_tab(&mut state, null_hwnd()) };

        let duplicated = &state.ui.pane_manager.panes[0].tabs[4];
        let job = duplicated
            .in_flight_listing
            .expect("初回列挙が投入されているべき");
        let pending = duplicated
            .pending_selection
            .as_ref()
            .expect("復帰ヒントが紐づいているべき");
        assert_eq!(pending.job, job, "同じジョブへ紐づくべき");
        assert_eq!(
            pending.restore.name,
            Some("b.txt".to_string()),
            "複製元のカーソルであるべき（新タブの空のビューからではない）"
        );
    }

    /// 複製元にカーソルがあれば、そのフォルダーの記憶したカーソル位置（#1405）より優先する。
    /// 記憶は「複製元に採れる選択が無いとき」（`navigate_seeded`）の代替であって、複製元の
    /// 表示状態を持ち越せているときまで割り込ませてはいけない。
    #[test]
    fn the_duplicate_prefers_the_source_tabs_selection_over_remembered_cursor() {
        let (mut state, _) = state_with_tabs(1);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[], 0);
        let key = vpath("D:\\one").to_canonical_url();
        state.services.history_manager.record_cursor(
            key,
            crate::domain::config::SavedCursorPosition {
                name: "remembered.txt".to_string(),
                index: None,
                scroll_offset: None,
            },
        );
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        unsafe { duplicate_tab(&mut state, null_hwnd(), 0, 1) };

        let duplicated = &state.ui.pane_manager.panes[0].tabs[4];
        let pending = duplicated
            .pending_selection
            .as_ref()
            .expect("復帰ヒントが紐づいているべき");
        assert_eq!(
            pending.restore.name,
            Some("b.txt".to_string()),
            "複製元のカーソルを記憶より優先するべき"
        );
    }

    // -----------------------------------------------------------------------
    // 新規タブの挿入位置（#1994）
    // -----------------------------------------------------------------------

    use crate::domain::config::NEW_TAB_POSITION_ADJACENT;

    /// 挿入位置の方針を `state` へ差し込む。開く経路は設定を**開くたびに読む**ので、
    /// `state` へ挿すだけで効く。
    fn set_new_tab_position(state: &mut WindowState, value: &str) {
        let config = AppConfig {
            window: WindowConfig {
                new_tab_position: Some(value.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(config)));
    }

    /// 既定（末尾）では背景タブは末尾へ増える。**設定を読まずに常に隣へ挿す実装との差**が
    /// ここで出る。
    #[test]
    fn a_background_tab_appends_at_the_end_by_default() {
        let (mut state, selected) = state_with_tabs(1);

        unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(r"E:\new")) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
                vpath(r"E:\new"),
            ]
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
        assert_eq!(*selected.lock().unwrap(), 1, "帯の選択も動かない");
    }

    /// `"adjacent"` では背景タブがアクティブタブの右隣へ入る。**手元は動かさない**
    /// （#1418 の規則）ので、表示中のタブも帯の選択もそのまま。
    #[test]
    fn a_background_tab_lands_next_to_the_active_tab_when_configured() {
        let (mut state, selected) = state_with_tabs(1);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(r"E:\new")) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"E:\new"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ]
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            1,
            "背景タブは表示中のタブを動かさない"
        );
        assert_eq!(*selected.lock().unwrap(), 1);
    }

    /// **連続して開いても開いた順に右へ並ぶ**（#1994 の本命）。毎回「アクティブの隣」へ
    /// 挿す実装だと `[C, B, A]` と逆順になる。
    #[test]
    fn background_tabs_opened_in_a_row_keep_their_order() {
        let (mut state, _) = state_with_tabs(0);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        for name in [r"E:\a", r"E:\b", r"E:\c"] {
            unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(name)) };
        }

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"E:\a"),
                vpath(r"E:\b"),
                vpath(r"E:\c"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "開いた順に右へ並ぶ"
        );
    }

    /// タブの複製（#1993）も挿入位置の設定に従う——**入口を問わず一律**が #1994 の規約。
    /// **基準は押したタブ**で、表示中のタブではない（右クリックメニュー #1734 は非アクティブな
    /// タブを押せる）。足場は「押したタブ ≠ アクティブタブ、かつどちらも末尾でない」形で
    /// なければならない——末尾を押すと隣も末尾も同じ位置になり、直しても壊しても緑になる。
    #[test]
    fn a_duplicated_tab_lands_next_to_its_source_when_configured() {
        let (mut state, _) = state_with_tabs(3);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        // 押したのは 1 番目（非アクティブ）。表示中は 3 番目。
        unsafe { duplicate_tab(&mut state, null_hwnd(), 0, 1) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "複製は押したタブの右隣（アクティブタブの隣＝末尾ではない）"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            2,
            "複製先がアクティブになる"
        );
    }

    /// 前面で開く経路（`Ctrl+Insert` / タブバーの +）も設定に従い、**開いたタブへ移る**。
    #[test]
    fn a_new_tab_lands_next_to_the_active_tab_when_configured() {
        let (mut state, selected) = state_with_tabs(1);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        unsafe { open_new_tab_in_pane(&mut state, null_hwnd(), 0) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "カレントパスをもう 1 枚、アクティブタブの右隣へ"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            2,
            "開いたタブへ移る"
        );
        // 帯の選択は**新しいタブを指さない**のが正しい。前面で開く経路では
        // `Pane::set_active_tab_index` が帯に触らず、`update_active_tab_text`（初回列挙の
        // 完了時）が据えるため。ここで見るのは「挿し込みで**別のタブへ滑らない**」ことで、
        // 元のタブ（`D:\one`）を指したままなら `insert_tab` のずらし規則が効いている。
        assert_eq!(
            *selected.lock().unwrap(),
            1,
            "挿し込みが手前で起きていないので帯は元のタブを指したまま"
        );
    }

    /// 前面で開いたあと**そのタブが基準になる**（開いたタブへ移るため）。連鎖は前の基準
    /// （先頭タブ）に紐づいたままなので、ここでは引き継がれずやり直しになる。
    #[test]
    fn opening_from_the_new_tab_restarts_the_chain() {
        let (mut state, _) = state_with_tabs(0);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        // 先頭タブから前面で 1 枚。開いたタブ（index 1）がアクティブになる。
        unsafe { open_new_tab_in_pane(&mut state, null_hwnd(), 0) };
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);

        // 手元はそのまま＝基準が新しいタブへ移ったので、その隣へ入る。
        unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(r"E:\bg")) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"C:\"),
                vpath(r"E:\bg"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
        );
    }

    /// **背景・前面・複製が混ざっても、同じタブから開いたぶんは開いた順に右へ並ぶ**
    /// （セルフレビュー high）。連鎖を「読むが更新しない」経路があると、最後に開いた
    /// `E:\bg2` が先に開いた複製の左へ割り込む。
    #[test]
    fn mixing_background_and_foreground_opens_keeps_the_order() {
        let (mut state, _) = state_with_tabs(0);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        // 先頭タブから背景で 1 枚。
        unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(r"E:\bg1")) };
        // 同じ先頭タブを右クリック複製（前面）。開いた先へ移るので手元を戻す。
        unsafe { duplicate_tab(&mut state, null_hwnd(), 0, 0) };
        state.ui.pane_manager.panes[0].switch_tab(0);
        // また同じ先頭タブから背景で 1 枚。
        unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(r"E:\bg2")) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"E:\bg1"),
                vpath(r"C:\"),
                vpath(r"E:\bg2"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "複製を挟んでも、後から開いた bg2 が複製より右に来る"
        );
    }

    // ===== 閉じたタブの復元（#1343）=====

    /// タブを閉じるコマンド（`Ctrl+F4`）は閉じたタブ履歴へ記録する。
    #[test]
    fn closing_a_tab_by_command_records_it_for_reopening() {
        let (mut state, _) = state_with_tabs(1);

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);
        let closed = state
            .ui
            .pane_manager
            .pop_closed_tab()
            .expect("記録されているべき");
        assert_eq!(closed.path, vpath(r"D:\one"));
        assert_eq!(closed.tab_index, 1);
        assert_eq!(closed.pane_id, state.ui.pane_manager.panes[0].id);
    }

    /// 復元は元の位置へ戻り、戻したタブがアクティブになる。
    #[test]
    fn reopening_puts_the_tab_back_where_it_was_and_activates_it() {
        let (mut state, _) = state_with_tabs(1);

        unsafe { close_active_tab(&mut state, null_hwnd()) };
        assert_eq!(
            tab_paths(&state),
            vec![vpath(r"C:\"), vpath(r"D:\two"), vpath(r"D:\three")],
            "前提: one が消えた並び"
        );

        unsafe { reopen_closed_tab_in_active_pane(&mut state, null_hwnd()) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "元の位置（index 1）へ戻る"
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
        assert!(state.ui.pane_manager.closed_tabs().is_empty());
    }

    /// 復元は設定「新規タブの挿入位置」（#1994）を通さない——元居た位置（index 0）へ戻り、
    /// 「隣」設定が指す位置（アクティブタブの隣）には入らない。
    #[test]
    fn reopening_ignores_the_new_tab_position_setting() {
        let (mut state, _) = state_with_tabs(3);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);
        unsafe { close_tabs(&mut state, null_hwnd(), 0, &[0]) };

        unsafe { reopen_closed_tab_in_active_pane(&mut state, null_hwnd()) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "隣（index 3）ではなく元の位置（index 0）へ戻る"
        );
    }

    /// 復元はナビゲーション履歴と表示状態（カーソル・マーク・スクロール）も引き継ぎ、
    /// 選択復帰ヒントは投入できたジョブへ紐づく（#1993 と同じ規約）。
    #[test]
    fn reopening_carries_the_history_and_binds_the_selection_hint() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, mk_item,
        };

        let (mut state, _) = state_with_tabs(1);
        assert!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .adopt_history(vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")], 1),
            "history[1] が現在地と一致する規約を満たしているべき"
        );
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[0, 2], 3);
        let _rx = attach_listing_job_manager(&mut state);

        unsafe { close_active_tab(&mut state, null_hwnd()) };
        unsafe { reopen_closed_tab_in_active_pane(&mut state, null_hwnd()) };

        let restored = &state.ui.pane_manager.panes[0].tabs[1];
        let (history, index) = restored.navigator.get_history();
        assert_eq!(
            history.to_vec(),
            vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")],
            "履歴のスタックを引き継ぐ"
        );
        assert_eq!(index, 1, "位置も引き継ぐ");
        assert!(
            restored.navigator.can_go_forward(),
            "進む先が残っていること"
        );

        let job = restored
            .in_flight_listing
            .expect("初回列挙が投入されているべき");
        let pending = restored
            .pending_selection
            .as_ref()
            .expect("復帰ヒントが紐づいているべき");
        assert_eq!(pending.job, job, "同じジョブへ紐づくべき");
        assert_eq!(pending.restore.path, Some(mk_item("b.txt").path));
        assert_eq!(
            pending.restore.checked_paths,
            [mk_item("a.txt").path, mk_item("c.txt").path]
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
        );
        assert_eq!(pending.restore.scroll_offset, Some(3));
    }

    /// 一括クローズ（他を閉じる）で消えたタブは、復元を繰り返すと元の並び順に戻る。
    ///
    /// **降順で消して push するからこそ、pop（LIFO）で昇順に戻る**——この順序が契約。
    #[test]
    fn bulk_closed_tabs_reopen_in_their_original_order() {
        let (mut state, _) = state_with_tabs(1);

        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Others) };
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 3);

        for _ in 0..3 {
            unsafe { reopen_closed_tab_in_active_pane(&mut state, null_hwnd()) };
        }

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
        );
    }

    /// 閉じたときと別のペインへ復元すると、元の位置ではなく末尾へ入る。
    #[test]
    fn reopening_into_another_pane_appends_at_the_end() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let (mut state, _) = state_with_tabs(1);
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].add_tab(vpath("E:\\x"));

        unsafe { close_tabs(&mut state, null_hwnd(), 0, &[1]) };
        unsafe { reopen_closed_tab(&mut state, null_hwnd(), 1) };

        let pane1_paths: Vec<_> = state.ui.pane_manager.panes[1]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect();
        assert_eq!(
            pane1_paths.last(),
            Some(&vpath(r"D:\one")),
            "末尾へ入る（元の位置 index 1 ではない）"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            pane1_paths.len() - 1,
            "復元したタブがアクティブになる"
        );
    }

    /// 履歴が空なら何もしない。
    #[test]
    fn reopening_with_an_empty_history_does_nothing() {
        let (mut state, _) = state_with_tabs(1);

        unsafe { reopen_closed_tab_in_active_pane(&mut state, null_hwnd()) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
    }

    /// 戻す先のペインがもう無ければ**記録に触らない**。右クリックメニュー経由は投函なので、
    /// 配達までにそのペインが畳まれていることがある——先に `pop` する形だと、戻す先の無い
    /// 記録が黙って消える（セルフレビュー medium）。
    #[test]
    fn reopening_into_a_missing_pane_keeps_the_record() {
        let (mut state, _) = state_with_tabs(1);
        unsafe { close_active_tab(&mut state, null_hwnd()) };
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            1,
            "前提: 1 件記録"
        );

        unsafe { reopen_closed_tab(&mut state, null_hwnd(), 7) };

        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            1,
            "存在しないペインへは戻さず、記録も消さない"
        );
        assert_eq!(tab_paths(&state).len(), 3, "タブも増えない");
    }

    /// 左ペインの最後の 1 枚を閉じてペインごと畳むと、右ペインが 0 番へ昇格する。番号だけで
    /// 「同じペイン」を見ていた旧実装はこれを見分けられず、昇格前に左ペインで閉じたタブの
    /// 記録を「同じペイン」として元の位置へ挿してしまう（PR #2213 レビュー P2）。
    #[test]
    fn reopening_after_the_left_pane_collapsed_treats_the_promoted_pane_as_another_pane() {
        use crate::presentation::windows::window_state::PaneLifecycleController;
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;
        use windows::Win32::Foundation::LPARAM;

        let (mut state, _) = state_with_tabs(1);
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].add_tab(vpath(r"E:\x"));
        state.ui.pane_manager.panes[1].add_tab(vpath(r"E:\y"));

        // 左ペイン（0）の D:\one を index 1 で閉じる → 記録される。
        unsafe { close_tabs(&mut state, null_hwnd(), 0, &[1]) };
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);

        // 左ペインの残り 3 枚を帯クリック経路で全部閉じ、ペインごと畳む。
        // 3 回目で最後の 1 枚が消え、旧ペイン 1 が 0 番へ昇格する。
        for _ in 0..3 {
            PaneLifecycleController::close_tab(&mut state, null_hwnd(), 0, LPARAM(0));
        }
        assert_eq!(
            state.ui.pane_manager.panes.len(),
            1,
            "前提: 旧ペイン0が畳まれ旧ペイン1が0番へ昇格している"
        );
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            4,
            "前提: D:\\one の記録 + 畳む過程の3枚分が積まれている"
        );

        // 畳む過程で積まれた 3 件を捨てて、最初の D:\one の記録を先頭へ戻す。
        for _ in 0..3 {
            state.ui.pane_manager.pop_closed_tab();
        }
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);

        let paths_before_reopen: Vec<_> = state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect();
        assert_eq!(
            paths_before_reopen,
            vec![vpath(r"C:\"), vpath(r"E:\x"), vpath(r"E:\y")],
            "前提: 昇格した旧ペイン1の並び"
        );

        unsafe { reopen_closed_tab(&mut state, null_hwnd(), 0) };

        let paths_after_reopen: Vec<_> = state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect();
        assert_eq!(
            paths_after_reopen,
            vec![
                vpath(r"C:\"),
                vpath(r"E:\x"),
                vpath(r"E:\y"),
                vpath(r"D:\one"),
            ],
            "昇格した別物のペインなので末尾へ入る（ペイン番号だけ見る旧実装は index 1 へ挿す）"
        );
    }

    /// 右ペインを閉じてから 1 ペイン→2 ペインを作り直すと、新しいペイン 1 は別物になる
    /// （生成のたびに `Pane::new` が新しい `PaneId` を発行するため）。番号だけで「同じペイン」を
    /// 見ていた旧実装は元の index へ挿してしまう（PR #2213 レビュー P2）。
    #[test]
    fn reopening_into_a_recreated_second_pane_appends_at_the_end() {
        use crate::presentation::windows::window_state::PaneLifecycleController;
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let (mut state, _) = state_with_tabs(1);
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].add_tab(vpath(r"E:\x"));

        // 右ペイン（1）の先頭（C:\）を index 0 で閉じる → 記録される。
        unsafe { close_tabs(&mut state, null_hwnd(), 1, &[0]) };
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);

        let old_pane1_id = state.ui.pane_manager.panes[1].id;

        // 1 ペイン→2 ペインで作り直す。新しいペイン 1 は別物。
        PaneLifecycleController::set_dual_mode(&mut state, false, null_hwnd());
        assert_eq!(
            state.ui.pane_manager.panes.len(),
            1,
            "前提: 1 ペインへ畳まれた"
        );
        PaneLifecycleController::set_dual_mode(&mut state, true, null_hwnd());
        assert_eq!(
            state.ui.pane_manager.panes.len(),
            2,
            "前提: 2 ペインへ戻った"
        );
        assert_ne!(
            state.ui.pane_manager.panes[1].id, old_pane1_id,
            "前提: 作り直したペイン1は別物"
        );

        state.ui.pane_manager.panes[1].add_tab(vpath(r"E:\z"));
        let pane_len_before_reopen = state.ui.pane_manager.panes[1].tabs.len();
        assert_eq!(pane_len_before_reopen, 2, "前提: 作り直したペイン1は2枚");

        unsafe { reopen_closed_tab(&mut state, null_hwnd(), 1) };

        let pane1_paths: Vec<_> = state.ui.pane_manager.panes[1]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect();
        assert_eq!(pane1_paths.len(), pane_len_before_reopen + 1);
        assert_eq!(
            pane1_paths.last(),
            Some(&vpath(r"C:\")),
            "末尾へ入る（元の位置 index 0 ではない。別物のペインへ番号で挿す旧実装は先頭へ挿す）"
        );
    }

    // ===== タブ一覧ポップアップ（#1392）のジャンプ =====

    /// 逆ペインの背景タブへ跳ぶと、アクティブペインとそのタブの両方が切り替わる。
    #[test]
    fn jumping_to_the_other_pane_switches_the_active_pane() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };

        let mut state = create_test_state();
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        unsafe {
            open_path_in_background_tab(&mut state, null_hwnd(), 1, vpath(r"D:\work"));
        }

        unsafe { jump_to_tab(&mut state, null_hwnd(), 1, 1) };

        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            1,
            "指定したペインがアクティブになるべき"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            1,
            "指定したタブがそのペインのアクティブタブになるべき"
        );
    }

    /// 逆ペインの**表示中タブ**（`activate_tab` が早期 return する対象）へ跳んでも、
    /// ペイン切替そのものは素通りしない。
    #[test]
    fn jumping_to_the_visible_tab_of_the_other_pane_still_switches_panes() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };

        let mut state = create_test_state();
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);

        unsafe { jump_to_tab(&mut state, null_hwnd(), 1, 0) };

        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            1,
            "対象タブが既にそのペインのアクティブタブでも、ペイン切替は起きるべき"
        );
    }

    /// 範囲外の `pane_index` / `tab_index` はどちらも何もしない。
    #[test]
    fn jumping_out_of_range_does_nothing() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        let active_pane_before = state.ui.pane_manager.active_pane_index();
        let active_tab_before = state.ui.pane_manager.panes[0].active_tab_index();

        unsafe { jump_to_tab(&mut state, null_hwnd(), 5, 0) };
        unsafe { jump_to_tab(&mut state, null_hwnd(), 0, 5) };

        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            active_pane_before
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            active_tab_before
        );
    }

    // ===== ペイン間のタブ移動／複製（#1417）=====

    /// `state_with_tabs` の 1 ペイン状態へもう 1 つペインを足す。相手ペインは `push_second_pane`
    /// の既定どおり `C:\` の 1 枚だけ（「元ペインに 1 枚しかない」テストの前提と揃える）。
    fn state_with_tabs_and_second_pane(
        active: usize,
    ) -> (WindowState, std::sync::Arc<std::sync::Mutex<usize>>) {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let (mut state, selected) = state_with_tabs(active);
        push_second_pane(&mut state);
        (state, selected)
    }

    /// 閉じたタブ履歴（#1343）が上限まで埋まっているときにタブを移動しても、既存の記録は
    /// 1 件も押し出されない。移動は「閉じた」のではなく居場所を変えただけなので、履歴へ
    /// 積んでから取り除く実装（push→pop）だと、履歴が上限に達している間は積んだ拍子に
    /// 最古の本物の記録が `remove(0)` で落ちてしまう——`close_tabs_unrecorded` で最初から
    /// 記録しない実装ならそれが起きない。
    #[test]
    fn moving_a_tab_keeps_existing_closed_tab_records_even_when_full() {
        use crate::presentation::windows::window_state::closed_tabs::CLOSED_TAB_HISTORY_LIMIT;

        let (mut state, _) = state_with_tabs_and_second_pane(1);

        // pane 0 の履歴を上限まで埋める：タブを足してすぐ閉じる、を繰り返す。
        for i in 0..CLOSED_TAB_HISTORY_LIMIT {
            let index = state.ui.pane_manager.panes[0].add_tab(vpath(&format!("D:\\filler{i}")));
            assert!(state.ui.pane_manager.remove_tab(0, index));
        }
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            CLOSED_TAB_HISTORY_LIMIT,
            "前提: 履歴が上限まで埋まっている"
        );
        let before: Vec<_> = state
            .ui
            .pane_manager
            .closed_tabs()
            .iter_recent_first()
            .map(|(_, closed)| closed.path.clone())
            .collect();

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            CLOSED_TAB_HISTORY_LIMIT,
            "移動は「閉じた」扱いにならないので件数は変わらない"
        );
        let after: Vec<_> = state
            .ui
            .pane_manager
            .closed_tabs()
            .iter_recent_first()
            .map(|(_, closed)| closed.path.clone())
            .collect();
        assert_eq!(
            before, after,
            "最古・最新を含め、既存の記録が 1 件も入れ替わっていないべき"
        );
    }

    /// 移動は相手ペインの新タブへ、複製元と同じ履歴・カーソル・マーク・スクロール位置を運ぶ
    /// （#1993 の複製と同じ運び方）。
    #[test]
    fn moving_a_tab_carries_history_and_cursor_to_the_other_pane() {
        use crate::presentation::windows::window_state::pane_test_support::mk_item;

        let (mut state, _) = state_with_tabs_and_second_pane(1);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[0, 2], 3);
        assert!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .adopt_history(vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")], 1,)
        );
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            1,
            "相手ペインがアクティブになる"
        );
        let new_tab = state.ui.pane_manager.panes[1].active_tab();
        assert_eq!(
            new_tab.navigator.get_current_path(),
            &vpath("D:\\one"),
            "移動元の場所であるべき"
        );
        let (history, index) = new_tab.navigator.get_history();
        assert_eq!(
            (history.to_vec(), index),
            (vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")], 1),
            "履歴を引き継ぐべき"
        );
        let job = new_tab
            .in_flight_listing
            .expect("初回列挙が投入されているべき");
        let pending = new_tab
            .pending_selection
            .as_ref()
            .expect("選択ヒントが紐づいているべき");
        assert_eq!(pending.job, job);
        assert_eq!(
            pending.restore.name,
            Some("b.txt".to_string()),
            "カーソル行を引き継ぐべき"
        );
        assert_eq!(
            pending.restore.checked_paths,
            [mk_item("a.txt").path, mk_item("c.txt").path]
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
            "マークを引き継ぐべき"
        );
        assert_eq!(
            pending.restore.scroll_offset,
            Some(3),
            "スクロール位置を引き継ぐべき"
        );
    }

    /// 移動すると元ペインからそのタブが消える（枚数が 1 減る）。
    #[test]
    fn moving_a_tab_removes_it_from_the_source_pane() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        let before = state.ui.pane_manager.panes[0].tabs.len();

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            before - 1,
            "元ペインのタブが 1 枚減るべき"
        );
    }

    /// 複製は元のタブをそのまま残し、相手ペインだけ増える。
    #[test]
    fn copying_a_tab_keeps_the_source() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        let before_source = state.ui.pane_manager.panes[0].tabs.len();
        let before_target = state.ui.pane_manager.panes[1].tabs.len();

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Copy, None) };

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            before_source,
            "複製元は枚数が変わらないべき"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            before_target + 1,
            "相手ペインは 1 枚増えるべき"
        );
    }

    /// 移動は「閉じた」のではなく居場所を変えただけなので、閉じたタブ履歴（#1343）へは
    /// 残さない（#1396 のタブセット置き換えと同じ扱い）。
    #[test]
    fn moving_a_tab_does_not_record_a_closed_tab() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            0,
            "移動は閉じたタブ履歴に残らないべき"
        );
    }

    /// 移動はロック（`TabAttributes` 全体）を運ぶ。
    #[test]
    fn moving_a_locked_tab_carries_the_lock() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        set_tab_locked(&mut state, 0, 1, true);

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert!(
            state.ui.pane_manager.panes[1].active_tab().attrs.locked,
            "移動先のタブがロックされているべき"
        );
    }

    /// 複製はロックを運ばない（既存の `duplicate_tab` と同じ規約）。
    #[test]
    fn copying_does_not_carry_the_lock() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        set_tab_locked(&mut state, 0, 1, true);

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Copy, None) };

        assert!(
            !state.ui.pane_manager.panes[1].active_tab().attrs.locked,
            "複製先のタブはロックされていないべき"
        );
        assert!(
            state.ui.pane_manager.panes[0].tabs[1].attrs.locked,
            "複製元のロックはそのまま残るべき"
        );
    }

    /// 元ペインに 1 枚しかないタブの移動は拒否し、両ペインの枚数は変わらない。
    #[test]
    fn moving_the_last_tab_of_a_pane_is_refused() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        // 相手ペイン（1）は `push_second_pane` で 1 枚だけ。そちらを動かそうとする。
        let before_source = state.ui.pane_manager.panes[1].tabs.len();
        let before_target = state.ui.pane_manager.panes[0].tabs.len();
        assert_eq!(before_source, 1, "前提: 相手ペインは 1 枚だけ");

        unsafe { transfer_tab(&mut state, null_hwnd(), 1, 0, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            before_source,
            "拒否されるので枚数は変わらないべき"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            before_target,
            "相手側も増えないべき"
        );
    }

    /// 単一ペインでは移動も複製も何もしない。
    #[test]
    fn transfer_does_nothing_in_single_pane_mode() {
        for mode in [TransferMode::Move, TransferMode::Copy] {
            let (mut state, _) = state_with_tabs(1);
            let before = state.ui.pane_manager.panes[0].tabs.len();

            unsafe { transfer_active_tab(&mut state, null_hwnd(), mode) };

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                before,
                "{mode:?}: 単一ペインでは何も起きないべき"
            );
        }
    }

    /// `insert_at: Some(0)` は設定を通さずそのスロットへ挿す（ドロップ先指定）。
    #[test]
    fn a_dropped_tab_lands_at_the_given_slot() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);
        state.ui.pane_manager.panes[1].add_tab(vpath("E:\\x"));

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Copy, Some(0)) };

        assert_eq!(
            state.ui.pane_manager.panes[1].tabs[0]
                .navigator
                .get_current_path(),
            &vpath("D:\\one"),
            "指定したスロット（0 番）へ入るべき（設定 Adjacent を無視する）"
        );
    }

    /// アクティブタブを移動すると、元ペインは既定の落とし先（#1992 の `Right`）に従う。
    #[test]
    fn moving_the_active_tab_activates_the_next_per_close_tab_focus() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &vpath("D:\\two"),
            "既定（Right）は消えたタブの右隣を選ぶべき"
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
    }

    /// [`transfer_availability`] は単一ペイン・元の枚数・種別の組み合わせで判定する。
    #[test]
    fn test_transfer_availability() {
        assert!(
            !transfer_availability(1, 5, TransferMode::Move),
            "単一ペインは移動不可"
        );
        assert!(
            !transfer_availability(1, 5, TransferMode::Copy),
            "単一ペインは複製も不可"
        );
        assert!(
            !transfer_availability(2, 1, TransferMode::Move),
            "元ペインが 1 枚だけの移動は不可"
        );
        assert!(
            transfer_availability(2, 1, TransferMode::Copy),
            "元ペインが 1 枚でも複製は可"
        );
        assert!(
            transfer_availability(2, 2, TransferMode::Move),
            "元ペインが 2 枚以上あれば移動可"
        );
    }

    /// [`drop_transfer`] は同じペインへの落下・範囲外のペイン番号を `None` で弾く。
    #[test]
    fn drop_transfer_rejects_same_or_out_of_range_pane() {
        use crate::presentation::components::tab_control::TabDropTarget;

        assert_eq!(
            drop_transfer(0, 0, TabDropTarget::Slot(0)),
            None,
            "同じペイン"
        );
        assert_eq!(
            drop_transfer(1, 1, TabDropTarget::NewTab),
            None,
            "同じペイン"
        );
        assert_eq!(
            drop_transfer(0, 2, TabDropTarget::Slot(0)),
            None,
            "2 ペイン前提から外れた行き先"
        );
        assert_eq!(
            drop_transfer(2, 0, TabDropTarget::Slot(0)),
            None,
            "2 ペイン前提から外れた元ペイン"
        );
    }

    /// [`drop_transfer`] は [`TabDropTarget::Slot`] を移動＋その index、
    /// [`TabDropTarget::NewTab`] を複製＋既定位置へ対応づける。
    #[test]
    fn drop_transfer_maps_target_to_mode_and_insert_at() {
        use crate::presentation::components::tab_control::TabDropTarget;

        assert_eq!(
            drop_transfer(0, 1, TabDropTarget::Slot(3)),
            Some((TransferMode::Move, Some(3)))
        );
        assert_eq!(
            drop_transfer(1, 0, TabDropTarget::NewTab),
            Some((TransferMode::Copy, None))
        );
    }

    // ===== タブの右端ドロップで 2 ペイン化（#1497）=====

    /// 最後の 1 枚は複製、2 枚以上は移動。最後の 1 枚を移動にすると元ペインが空になる
    /// （`transfer_tab` が拒否して、落としたのにタブが運ばれない）。
    #[test]
    fn split_transfer_mode_copies_the_last_tab() {
        assert_eq!(split_transfer_mode(1), TransferMode::Copy);
        assert_eq!(split_transfer_mode(2), TransferMode::Move);
        assert_eq!(split_transfer_mode(5), TransferMode::Move);
    }

    /// 運んだタブ 1 枚だけの右ペインができ、左ペインは 1 枚減る。`set_dual_mode` の仮タブ
    /// （左の現在地）が残ると右ペインが 2 枚になる。
    #[test]
    fn split_tab_to_new_pane_moves_tab_into_a_fresh_right_pane() {
        let (mut state, _) = state_with_tabs(0);
        let before = state.ui.pane_manager.panes[0].tabs.len();

        unsafe { split_tab_to_new_pane(&mut state, null_hwnd(), 0, 2) };

        assert_eq!(state.ui.pane_manager.panes.len(), 2, "2 ペインになるべき");
        let right: Vec<VirtualPath> = state.ui.pane_manager.panes[1]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect();
        assert_eq!(
            right,
            vec![vpath("D:\\two")],
            "右ペインは運んだタブ 1 枚だけ"
        );
        assert_eq!(
            tab_paths(&state),
            vec![vpath("C:\\"), vpath("D:\\one"), vpath("D:\\three")],
            "左ペインからそのタブだけが消えるべき"
        );
        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), before - 1);
    }

    /// 仮タブも運んだタブも「閉じた」ものではないので、閉じたタブ履歴（#1343）は増えない。
    #[test]
    fn split_tab_to_new_pane_keeps_closed_tab_history() {
        let (mut state, _) = state_with_tabs(0);

        unsafe { split_tab_to_new_pane(&mut state, null_hwnd(), 0, 1) };

        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            0,
            "閉じたタブ履歴に何も積まないべき"
        );
    }

    /// 移動はロック（`TabAttributes`）を新しいペインへ運ぶ。
    #[test]
    fn split_tab_to_new_pane_carries_lock() {
        let (mut state, _) = state_with_tabs(0);
        set_tab_locked(&mut state, 0, 1, true);

        unsafe { split_tab_to_new_pane(&mut state, null_hwnd(), 0, 1) };

        let right = &state.ui.pane_manager.panes[1];
        assert_eq!(right.tabs.len(), 1);
        assert!(right.tabs[0].attrs.locked, "ロックを運ぶべき");
        assert_eq!(
            right.tabs[0].navigator.get_current_path(),
            &vpath("D:\\one")
        );
    }

    /// タブ 1 枚の単一ペインでは複製に倒れ、左のタブは残り、右に同じ場所が開く。
    #[test]
    fn split_tab_to_new_pane_duplicates_the_only_tab() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1, "前提: 1 枚");

        unsafe { split_tab_to_new_pane(&mut state, null_hwnd(), 0, 0) };

        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1, "左は残る");
        assert_eq!(state.ui.pane_manager.panes[1].tabs.len(), 1, "右は 1 枚");
        assert_eq!(
            state.ui.pane_manager.panes[1].tabs[0]
                .navigator
                .get_current_path(),
            state.ui.pane_manager.panes[0].tabs[0]
                .navigator
                .get_current_path(),
            "右は左と同じ場所"
        );
    }

    /// 落とし先（目印と実行の唯一の判定）は単一ペインかつ右端 1/4 のときだけ。2 ペインで
    /// 目印が出ると、離しても `split_tab_to_new_pane` が何もしない「出たのに効かない」になる。
    #[test]
    fn split_drop_preview_client_requires_single_pane_and_right_quarter() {
        use windows::Win32::Foundation::{POINT, RECT};

        let area = RECT {
            left: 0,
            top: 40,
            right: 400,
            bottom: 440,
        };
        let inside = POINT { x: 350, y: 200 };
        let left = POINT { x: 250, y: 200 };

        let rect = split_drop_preview_client(1, area, 0.5, 2, inside).expect("右端は落とし先");
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (202, 40, 400, 440)
        );
        assert_eq!(split_drop_preview_client(1, area, 0.5, 2, left), None);
        assert_eq!(
            split_drop_preview_client(2, area, 0.5, 2, inside),
            None,
            "2 ペインでは落とし先にならない"
        );
    }

    /// 2 ペインのときは何もしない（ペイン間移動は帯どうしの #1417 の担当）。
    #[test]
    fn split_tab_to_new_pane_is_noop_in_dual_pane() {
        let (mut state, _) = state_with_tabs_and_second_pane(0);
        let left = tab_paths(&state);
        let right = state.ui.pane_manager.panes[1].tabs.len();

        unsafe { split_tab_to_new_pane(&mut state, null_hwnd(), 0, 1) };

        assert_eq!(tab_paths(&state), left);
        assert_eq!(state.ui.pane_manager.panes[1].tabs.len(), right);
    }
}
