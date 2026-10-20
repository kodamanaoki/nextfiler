//! オーナードロー統一ビュー [`ItemListView`] が親へ送るカスタム通知（`ILVN_*`）を処理する。
//!
//! ネイティブ ListView の `LVN_*` / `NM_*` 通知に代わり、`ItemListView` は `WM_NOTIFY` に
//! 独自コード（[`ILVN_SCROLL_BEGIN`] 他）を載せて送る。本ハンドラーが分岐するのは以下の 16 コードで、
//! それ以外（`ILVN_EXPAND_NEEDED` 等のツリー専用）は `None` を返して素通りさせる:
//!
//! - 可視範囲ロール解決: `ILVN_SCROLL_BEGIN`（pause）/ `ILVN_SCROLL_END`（resume）/
//!   `ILVN_VIEWPORT_CHANGED`（update）
//! - ナビゲーション: `ILVN_ITEM_ACTIVATED`（フォルダー進入・実行）/ `ILVN_BACKSPACE`（上へ移動 / 検索）/
//!   `ILVN_SPRING_NAVIGATE`（ドラッグ滞留でのフォルダー進入 #902）/
//!   `ILVN_MIDDLE_CLICK`（中クリックでフォルダーをバックグラウンドの新規タブへ #1418）/
//!   `ILVN_BLANK_DBLCLK`（余白のダブルクリックで親フォルダーへ #1506・設定で有効化）
//! - ペイン・選択: `ILVN_GOT_FOCUS`（アクティブペイン切替）/ `ILVN_COMMAND_TARGET_CHANGED`
//!   （コマンド可否・ステータスバー・プレビューの追随）
//! - 一覧の操作: `ILVN_DROP`（内部 D&D の転送投入 #587）/ `ILVN_HEADER_CLICK`（ソート #540）/
//!   `ILVN_COLUMN_RESIZED`（列幅保存 #834）/ `ILVN_RENAME_COMMIT`（インラインリネーム #899）/
//!   `ILVN_ICON_SIZE_CHANGED`（Ctrl+ホイールの表示段 #883）/ `ILVN_GROUP_CHANGED`（グループの
//!   折りたたみ #880）
//!
//! [`ItemListView`]: crate::presentation::itemviews::item_list_view::ItemListView

use crate::domain::virtual_path::VirtualPath;
use crate::presentation::constants::id;
use crate::presentation::itemviews::item_list_view::{
    ILVN_BACKSPACE, ILVN_BLANK_DBLCLK, ILVN_COLUMN_RESIZED, ILVN_COMMAND_TARGET_CHANGED, ILVN_DROP,
    ILVN_GOT_FOCUS, ILVN_GROUP_CHANGED, ILVN_HEADER_CLICK, ILVN_ICON_SIZE_CHANGED,
    ILVN_ITEM_ACTIVATED, ILVN_LEFT_ARROW, ILVN_MIDDLE_CLICK, ILVN_RENAME_COMMIT, ILVN_RIGHT_ARROW,
    ILVN_SCROLL_BEGIN, ILVN_SCROLL_END, ILVN_SPRING_NAVIGATE, ILVN_TIP_THUMBNAIL_WANTED,
    ILVN_VIEWPORT_CHANGED,
};
use crate::presentation::keyboard::KeyboardHandler;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::{
    DirectoryListingController, NavigationController, RolesController, StatusUiController,
    ViewSettingsController,
};
use crate::presentation::windows::window_state::{
    PendingInlineEdit, SearchController, WindowState,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT};
use windows::Win32::UI::Controls::NMHDR;

/// 通知元コントロール ID（`idFrom`）からペイン番号を求める。
fn pane_index_from_id(id_from: i32) -> Option<usize> {
    if id_from == id::LIST_VIEW {
        Some(0)
    } else if id_from == id::LIST_VIEW_2 {
        Some(1)
    } else {
        None
    }
}

/// # Safety
///
/// This function is unsafe because it handles Win32 notifications and raw pointer operations.
pub unsafe fn handle(
    state: &mut WindowState,
    window: HWND,
    lparam: LPARAM,
    _nmhdr: *const NMHDR,
    code: u32,
) -> Option<LRESULT> {
    let nmhdr = lparam.0 as *const NMHDR;
    if nmhdr.is_null() {
        return None;
    }
    let id_from = unsafe { (*nmhdr).idFrom } as i32;
    let pane_index = pane_index_from_id(id_from)?;

    match code {
        ILVN_SCROLL_BEGIN => {
            RolesController::pause_roles_for_active_tab(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_SCROLL_END => {
            RolesController::resume_roles_for_active_tab(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_VIEWPORT_CHANGED => {
            RolesController::update_roles_viewport_for_active_tab(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_GROUP_CHANGED => {
            // グループ見出しの折りたたみ/展開で可視集合と表示順が変わった（#880）。
            // `update_viewport` だけでは `entry.items` が旧い並びのまま残り、可視 index と
            // 解決対象がずれるため、可視集合を組み直してから再投入する。
            RolesController::resync_role_items_for_pane(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_GOT_FOCUS => {
            handle_got_focus(state, window, pane_index, unsafe { (*nmhdr).hwndFrom });
            Some(LRESULT(0))
        }
        ILVN_COMMAND_TARGET_CHANGED => {
            // 非アクティブペインの選択変化でも届くが、可否・選択サマリはアクティブペインだけを
            // 見て決まるため（`command_context` / `update_status_info`）、そのまま再計算してよい。
            StatusUiController::update_command_states(state);
            // 選択が変わったのでステータスバーの「M 個選択 (サイズ)」を追随させる（#680）。
            // Part 0 のみ更新する軽量経路を使い、クラウドアイコンの認証問い合わせは走らせない。
            StatusUiController::update_status_info(state);
            // 選択（フォーカス）が変わったので、表示中ならプレビューを追随させる（#795）。
            crate::presentation::windows::window_state::PreviewController::update_for_selection(
                state, pane_index,
            );
            Some(LRESULT(0))
        }
        ILVN_ITEM_ACTIVATED => {
            handle_item_activated(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_MIDDLE_CLICK => {
            handle_middle_click(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_BLANK_DBLCLK => {
            handle_blank_dblclick(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_BACKSPACE => {
            handle_backspace(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_LEFT_ARROW => {
            handle_side_arrow(state, window, pane_index, true);
            Some(LRESULT(0))
        }
        ILVN_RIGHT_ARROW => {
            handle_side_arrow(state, window, pane_index, false);
            Some(LRESULT(0))
        }
        ILVN_DROP => Some(LRESULT(handle_drop(state, window, pane_index) as isize)),
        ILVN_HEADER_CLICK => {
            handle_header_click(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_COLUMN_RESIZED => {
            handle_column_resized(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_ICON_SIZE_CHANGED => {
            handle_icon_size_changed(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_RENAME_COMMIT => {
            handle_rename_commit(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_SPRING_NAVIGATE => {
            handle_spring_navigate(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_TIP_THUMBNAIL_WANTED => {
            // インフォチップに添えるサムネイル（#1435）。ビューは投入の手段を持たない。
            RolesController::request_tip_thumbnail(state, pane_index);
            Some(LRESULT(0))
        }
        _ => None,
    }
}

/// インラインリネーム（#899）の確定（`ILVN_RENAME_COMMIT`）。通知元ペインのビューから
/// `(表示 index, 新しい名前)` を引き取り、ダイアログ経路と同じ改名ジョブ投入（Undo 登録込み）
/// へ流す。
///
/// `Tab` / `Shift+Tab` での確定（#1453）ではビューが隣の行の表示 index も添える。**その場では
/// 開かず**タブの保留値へ積む——投入した改名が着地すると再列挙・監視差分がモデルを作り直し、
/// 先に開いた編集を畳んでしまう。開くのは一覧が落ち着いた時点の
/// [`FileOperationController::try_begin_pending_inline_rename`] で、新規作成（#884）と同じ経路。
///
/// 表示 index は再列挙をまたぐと別の行を指すので、**ここで**名前と実体パスへ解決してから積む。
/// パスまで控えるのは、横断集約の一覧（`search://` / タグ）に同名の行が並びうるため。
fn handle_rename_commit(state: &mut WindowState, window: HWND, pane_index: usize) {
    let Some((index, new_name, advance)) = ({
        let lv = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref();
        // 隣の行は確定内容と**同じ borrow で**引き取る。ここで取り損ねると、次の確定まで
        // 居座って無関係な改名の後に編集が開く。
        lv.and_then(|lv| {
            lv.take_pending_rename().map(|(index, name)| {
                let advance = lv
                    .take_pending_advance()
                    .and_then(|next| lv.item_at(next))
                    .map(|item| PendingInlineEdit::by_item(item.name, item.path));
                (index, name, advance)
            })
        })
    }) else {
        return;
    };
    let submitted =
        crate::presentation::windows::window_state::FileOperationController::commit_inline_rename(
            state, window, pane_index, index, new_name,
        );
    // 投入できなかったときは再列挙が起きない。積んだままだと、後から無関係な理由（監視差分・
    // 手動更新・タブ復帰）で走った再列挙で不意にその場編集が始まる。
    if let (true, Some(next)) = (submitted, advance) {
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .pending_inline_rename = Some(next);
    }
}

/// 列ヘッダードラッグでの列幅変更確定（`ILVN_COLUMN_RESIZED`、#834）。通知元ペインのビューから
/// 確定した列幅マップ（列 config キー → 96dpi 論理 px）を引き取り、アクティブフォルダーの
/// `ViewProperties.column_widths`（#478 経路）へ即保存する。
///
/// オートフィット（#1499）のメニュー経路からも呼ぶため `pub(crate)`。あちらはビューの
/// `WM_NOTIFY` を経由しない——`WindowState` を借りたままモーダルメニューの後始末をしている
/// 最中に親へ同期通知を投げると再入する（#1725）ので、引き取りだけを直に呼ぶ。
pub(crate) fn handle_column_resized(state: &mut WindowState, pane_index: usize) {
    let Some(widths) = ({
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        tab.list_view
            .as_ref()
            .and_then(|lv| lv.take_pending_column_widths())
    }) else {
        return;
    };
    DirectoryListingController::persist_column_widths_for_pane(state, pane_index, widths);
}

/// Ctrl+ホイールでの表示段変更（`ILVN_ICON_SIZE_CHANGED`、#883）。通知元ペインのビューから確定した
/// `(表示モード, アイコンサイズ)` を引き取り、メニュー経路と同じ後処理
/// （[`ViewSettingsController::set_display_ladder`]）へ合流させる。
///
/// ビュー側は既に幾何とサムネイル LRU を更新済みなので `already_applied = true` で渡す。残るのは
/// 解決ゲートの更新・新サイズでのロール再投入・`ViewProperties` への保存で、それらは入口ごとに
/// 書かず必ずこの 1 か所へ寄せる。
///
/// 対象は**通知元のペイン**（`pane_index`）で、アクティブペインではない。実際にはホイールは
/// フォーカスのあるビューへ届き、フォーカス取得でアクティブペインも切り替わるので普段は一致
/// するが、一致を前提にすると外れたときに「ビューは新しい段なのに保存と再投入は別ペインへ行く」
/// 半端な状態になる。
fn handle_icon_size_changed(state: &mut WindowState, pane_index: usize) {
    let Some((mode, size)) = ({
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        tab.list_view
            .as_ref()
            .and_then(|lv| lv.take_pending_icon_size())
    }) else {
        return;
    };
    ViewSettingsController::set_display_ladder(state, pane_index, mode, size, true);
}

/// 列ヘッダークリック（`ILVN_HEADER_CLICK`、#540 Phase 2）。通知元ペインのビューから確定した
/// ソート要求 `SortSpec` を引き取り、ソートコマンド（#1480）と同じ入口
/// [`ViewSettingsController::request_sort`] へ渡す（件数に応じた同期/背景の振り分けはそちら）。
fn handle_header_click(state: &mut WindowState, pane_index: usize) {
    let Some(spec) = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| lv.take_pending_sort())
    else {
        return;
    };
    ViewSettingsController::request_sort(state, pane_index, spec);
}

/// 内部 D&D（#587）のドロップ確定（`ILVN_DROP`）。通知元ペインのビューから確定情報を引き取り、
/// 転送を投入する。
///
/// 戻り値は `ILVN_DROP` の LRESULT になる（1＝受理）。ドラッグ元のビューがマークの控えの後始末に
/// 使う（#2463）。
fn handle_drop(state: &mut WindowState, window: HWND, pane_index: usize) -> bool {
    let Some(drop) = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| lv.take_pending_drop())
    else {
        return false;
    };
    crate::presentation::windows::window_state::FileOperationController::handle_internal_drop(
        state, window, drop,
    )
}

/// フォーカス獲得（`ILVN_GOT_FOCUS`）: アクティブペインを切り替え、フォーカス追跡を更新する。
/// ネイティブ ListView の `NM_SETFOCUS` + `NM_CLICK`（アクティブペイン化）相当。
fn handle_got_focus(state: &mut WindowState, window: HWND, pane_index: usize, hwnd_from: HWND) {
    // 二段ストロークの 2 打目待ち（#1351）はフォーカスを得たビューへ持ち越さない。
    crate::presentation::windows::window_state::KeyPrefixController::cancel(state);
    state.ui.pane_manager.set_active_pane_index(pane_index);
    state.ui.layout_state.last_focused_pane =
        crate::presentation::windows::window_state::FocusedPane::ListView;
    state.ui.last_focused_hwnd = Some(hwnd_from);
    // ペイン切替もアクティブ URL の変更。全 Panel（アドレスバー/ツリー）へ通知する。
    // これは `update_status_bar` まで流れるため、コマンドバーのボタン可否（#677）も
    // ここで一緒に追随する（ツリー側にはこの経路が無いので、あちらは明示的に更新している）。
    PanelHost::url_changed(state, window);
    // A→B のペインフォーカス移動では B 側の選択サマリが変わらず `ILVN_COMMAND_TARGET_CHANGED`
    // が出ないため、フォーカス獲得経路でも新 active ペインの選択でプレビューを更新する（#795）。
    crate::presentation::windows::window_state::PreviewController::update_for_selection(
        state, pane_index,
    );
}

/// 疑似ルートの合成リスティングの種別。項目の `path` は現在パスとの `join` では解決できず、
/// 種別ごとの専用経路（未ログインサービスのログイン確認を含む）が要る。
///
/// 活性化（ダブルクリック / Enter）とスプリング遷移（#902）が同じ判定を共有するための単一
/// ソース。スプリング側は「`Some(_)` なら何もしない」だけなので、種別が増えてもドラッグ中に
/// モーダルを出す経路へ落ちることはない。
enum SyntheticListing {
    /// OneDrive トップノード（`onedrive-root://`, #608）。
    OneDriveRoot,
    /// SharePoint トップ／サイトノード（`sharepoint-root://` / `sharepoint-site://`, #609）。
    SharePoint,
    /// ピン留めセクション（`pinned://`, #657）。
    Pinned,
    /// クラウドセクション（`cloud://`, #656）。
    Cloud,
    /// タグセクション（`tag://`, #1318）。子は各タグの集約ロケーション（`tag://{id}`）で、
    /// カレントとの `join` では組み立てられない（表示名を連ねてしまう）。
    Tags,
}

/// ペイン `pane_index` の現在パスが疑似ルートの合成リスティングならその種別。
fn synthetic_listing(state: &WindowState, pane_index: usize) -> Option<SyntheticListing> {
    let current = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .navigator
        .get_current_path();
    if matches!(
        current,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH
    ) {
        return Some(SyntheticListing::OneDriveRoot);
    }
    if matches!(
        current,
        VirtualPath::Physical(p)
            if {
                let s = p.to_string_lossy();
                s == crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH
                    || s.starts_with(
                        crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_SITE_PREFIX,
                    )
            }
    ) {
        return Some(SyntheticListing::SharePoint);
    }
    if crate::presentation::utils::is_pinned_root(current) {
        return Some(SyntheticListing::Pinned);
    }
    if crate::presentation::utils::is_cloud_root(current) {
        return Some(SyntheticListing::Cloud);
    }
    if crate::presentation::utils::is_tag_root(current) {
        return Some(SyntheticListing::Tags);
    }
    None
}

/// 通常の（疑似ルートでない）ディレクトリ項目へ入る。活性化とスプリング遷移（#902）の共通経路。
///
/// 検索結果（`search://`）の行は行自身のロケーション、シェルパス（`::{...}`）/絶対パスは
/// そのまま、ID ベースのクラウド（GDrive/Box）は file_id チェーン、それ以外は表示名で join。
/// 導出規則は `VirtualPath` 側に一本化（サブツリー一括適用 #485 の走査と同一キーを得るための
/// 単一ソース）。描画・履歴登録・ツリー同期は `handle_list_dir_complete` に集約。
///
/// `drive_entry` は行がドライブのルートを指すときにドライブ記憶（#1350）を効かせるか。
/// 活性化は `true`、スプリング遷移は `false`——ドラッグ中の滞留で開くのはドロップ先を探す
/// 操作で、行が指す場所（ルート）とは別のフォルダーへ開くとドロップ先を取り違える。
fn navigate_into_directory_item(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    item: &crate::domain::FileItem,
    drive_entry: bool,
) {
    let current = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .navigator
        .get_current_path();
    let target_path = current.child_for_listing_item(&item.path.to_string_lossy(), &item.name);
    // ドライブ一覧（`drives://`）の行がドライブのルートそのものを指すときはドライブへの
    // 入場（#1350）。記憶先の有無で行き先を差し替える。それ以外の通常の子フォルダーは
    // 従来どおり。
    if drive_entry
        && NavigationController::drive_memory_key(&target_path).is_some()
        && target_path.is_root_location()
    {
        NavigationController::navigate_to_drive(state, window, pane_index, target_path);
    } else {
        NavigationController::navigate_to_path(
            state,
            window,
            pane_index,
            target_path,
            Some(String::new()),
        );
    }
}

/// ドラッグ滞留によるスプリング遷移（`ILVN_SPRING_NAVIGATE`、#902）。通知元ペインのビューから
/// 遷移先の表示インデックスを引き取り、ダブルクリックと同じフォルダー進入経路へ流す。
///
/// 活性化（[`handle_item_activated`]）との違いは 3 点:
///
/// - **アクティブペインを切り替えない**。選択由来ソースのドラッグ（#597 / 手動内部 D&D）は
///   ドロップ時にアクティブペインの選択をソースとして読むため、ここで切り替えると別ペインの
///   選択を転送してしまう。
/// - **疑似ルート配下と検索結果ではスプリングしない**。前者は未ログインサービスのログイン確認
///   （モーダル）へ落ちる経路があり、ドラッグ中にモーダルを出すと操作が詰まる。後者は実体の
///   無いロケーションで、ドラッグ中に検索を抜ける挙動の驚きが大きい。
/// - **遷移の前にドラッグソースを凍結する**（[`FileOperationController::freeze_drag_source`]）。
///   遷移でこのペインの一覧・選択が作り直されるため、凍結しないと選択由来ソースが失われる。
fn handle_spring_navigate(state: &mut WindowState, window: HWND, pane_index: usize) {
    let Some(index) = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| lv.take_pending_spring())
    else {
        return;
    };
    // 実体を持たない一覧（検索結果 #482 / タグ集約 #1318 / 疑似ルートの合成リスティング）では
    // スプリングしない。
    if state.ui.pane_manager.panes[pane_index]
        .get_current_path()
        .is_synthetic_view()
        || synthetic_listing(state, pane_index).is_some()
    {
        return;
    }
    let Some(item) = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| lv.item_at(index))
    else {
        return;
    };
    // 遷移で一覧・選択が作り直される前に、ドラッグのソースを凍結する。
    crate::presentation::windows::window_state::FileOperationController::freeze_drag_source(state);
    match item.file_type {
        crate::domain::FileType::ParentDir => {
            // フィルター中でも必ず移動する（#1442）。ここで解除に倒すと、ドラッグを中止せずに
            // 上へ戻る唯一の手段が消える。
            NavigationController::navigate_go_up_ignoring_filter(state, window, pane_index);
        }
        crate::domain::FileType::Directory => {
            navigate_into_directory_item(state, window, pane_index, &item, false);
        }
        // ビュー側が `is_dir` の行しか候補にしないのでここには来ない。
        _ => {}
    }
}

/// 中クリック（`ILVN_MIDDLE_CLICK`、#1418）。カーソル下のフォルダーを、**そのペインの**
/// バックグラウンド新規タブで開く。
///
/// 対象を絞る規則はスプリング遷移（[`handle_spring_navigate`]）と同じ [`synthetic_listing`] を
/// 引く。疑似ルートの合成リスティング（`cloud://` / `pinned://` / OneDrive・SharePoint のトップ）
/// は項目パスを通常の join で解決できず、未ログインならログイン確認モーダルへ落ちる経路がある
/// ——見えている場所を変えないはずの操作からモーダルが飛び出すのは驚きが大きい。
/// 検索結果（#482）は項目が実体のロケーションを持ち `child_for_listing_item` がそれを
/// そのまま使うので、見つけたフォルダーをそのまま新規タブにできる。
///
/// **アクティブペインは切り替えない**（スプリング遷移と同じ）。中クリックは見えている場所を
/// 変えない操作なので、逆ペインを 1 回中クリックしただけで以後のコマンドの対象が移ると驚く。
/// タブは中クリックしたペインに増えるので、対象の取り違えも起きない。
fn handle_middle_click(state: &mut WindowState, window: HWND, pane_index: usize) {
    let Some(index) = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| lv.take_pending_middle_click())
    else {
        return;
    };
    let Some(target) = new_tab_target_at(state, pane_index, index) else {
        return;
    };
    unsafe {
        crate::presentation::keyboard::tab_ops::open_path_in_background_tab(
            state, window, pane_index, target,
        );
    }
}

/// 一覧の表示 `index` の行を「新しいタブで開く」対象として解決する（#1418）。開けないなら `None`。
///
/// **中クリックとコマンド（`IDM_TAB_OPEN_IN_NEW_TAB`）はここ 1 か所を共有する。** 入口ごとに
/// 書くと、除外条件を足したときに片方だけ直して食い違う。
///
/// 対象は `Directory` の行だけ。`..`（`ParentDir`）は「開く場所」ではなく移動操作、書庫
/// （`Archive`）は進入に `enter_archive` の解決が要るので、どちらもこの 1 行導出には乗せない。
/// パスの導出は `VirtualPath::child_for_listing_item`（#485 で一本化された単一ソース）。
/// 検索結果（`search://`）の行が「現在地の子」ではなく任意の場所にある実体であることも、
/// その 1 か所が引き受ける（#1715。ここに個別分岐を書くと、活性化・`IDM_FILE_OPEN` と
/// 3 か所へ散って片方だけ直る）。
pub(crate) fn new_tab_target_at(
    state: &WindowState,
    pane_index: usize,
    index: usize,
) -> Option<VirtualPath> {
    if synthetic_listing(state, pane_index).is_some() {
        return None;
    }
    let item = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)?
        .active_tab()
        .list_view
        .as_ref()?
        .item_at(index)?;
    if item.file_type != crate::domain::FileType::Directory {
        return None;
    }
    let current = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .navigator
        .get_current_path();
    let raw = item.path.to_string_lossy();
    Some(current.child_for_listing_item(&raw, &item.name))
}

/// アクティブタブのフォーカス行を「新しいタブで開く」対象として解決する（#1418）。
/// コマンド（`IDM_TAB_OPEN_IN_NEW_TAB`）と一覧の右クリックメニューが使う。
pub(crate) fn focused_new_tab_target(
    state: &WindowState,
    pane_index: usize,
) -> Option<VirtualPath> {
    let index = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)?
        .active_tab()
        .list_view
        .as_ref()?
        .get_focused_item_index()?;
    if index < 0 {
        return None;
    }
    new_tab_target_at(state, pane_index, index as usize)
}

/// 行の活性化（`ILVN_ITEM_ACTIVATED` = List のダブルクリック / Enter）。
/// ネイティブ ListView の `NM_DBLCLK` / `NM_RETURN` 相当。
fn handle_item_activated(state: &mut WindowState, window: HWND, pane_index: usize) {
    if state.ui.search_state.is_searching {
        SearchController::end_search(state, window);
        StatusUiController::update_ui_state(state);
    }

    state.ui.pane_manager.set_active_pane_index(pane_index);
    let active_idx = pane_index;

    let Some(item) = state.ui.pane_manager.panes[active_idx]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| {
            lv.get_focused_item_index()
                .and_then(|index| lv.item_at(index as usize))
        })
    else {
        return;
    };

    match item.file_type {
        crate::domain::FileType::ParentDir => {
            // 行を選んで開く操作なので、フィルター中でもそのまま移動する（#1442）。`..` は照合語に
            // 依らず常に可視なので、フィルター中の「上へ」を 2 段階にしても導線は残る。
            NavigationController::navigate_go_up_ignoring_filter(state, window, active_idx);
        }
        crate::domain::FileType::Directory => {
            open_directory_listing_item(state, window, active_idx, &item);
        }
        crate::domain::FileType::Archive => {
            // アーカイブに入る。現在地が物理／アーカイブ内のいずれでも、
            // enter_archive がネスト（アーカイブ内アーカイブ）を含めて解決する。
            let current = state.ui.pane_manager.panes[active_idx]
                .active_tab()
                .navigator
                .get_current_path();
            let new_path = VirtualPath::enter_archive(current, item.path.clone());
            NavigationController::navigate_to_path(
                state,
                window,
                active_idx,
                new_path,
                Some(String::new()),
            );
        }
        _ => {
            // ファイルの実行。Enter キー経路（`handle_execute_file`）と同じ能力ベースの
            // 分岐へ合流する（ローカルはシェル、クラウドは Office URI / Web URL、#857）。
            crate::presentation::windows::window_state::FileExecuteController::open_file_item(
                state, active_idx, &item.path, &item.name, window,
            );
        }
    }
}

/// 一覧のフォルダー行（`FileType::Directory`）を開く。行き先の解決から遷移までの単一経路。
///
/// **入口はこれを共有する**——一覧の活性化（ダブルクリック / Enter）、`IDM_FILE_OPEN`
/// （右クリック「開く」／コマンドパレット Open）、`IDM_FILE_EXECUTE`（`X`）。疑似ルートの
/// 合成リスティングの行は「現在地の子」ではなく各サービスの実体を指すため、現在地との join は
/// 先頭が疑似スキームのゴミパスになり `UnsupportedScheme` で止まる。**入口ごとに分岐を書くと
/// 取りこぼしが入口の数だけ再発する**（#1718: 活性化は 4 種を分岐していたのに `IDM_FILE_OPEN`
/// はピン留めしか持たず、`onedrive-root://` の同じ行で Enter は開けるのに「開く」は
/// `このスキームには対応していません: onedrive-root://` のモーダルになっていた）。
///
/// 合成でない場所は [`navigate_into_directory_item`] 経由で
/// [`VirtualPath::child_for_listing_item`] へ——検索結果・ID ベースのクラウドの規則はそちらが
/// 持つ（#485 / #1715）。
///
/// ドラッグ中に走るスプリング遷移（#902）だけはここを通さない。合成リスティングには未ログイン
/// サービスのログイン確認（モーダル）へ落ちる経路があり、ドラッグ中に出ると操作が詰まるため、
/// あちらは同じ [`synthetic_listing`] を引いて**遷移しない**側に倒している。
pub(crate) fn open_directory_listing_item(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    item: &crate::domain::FileItem,
) {
    let item_path = item.path.to_string_lossy();
    // UNC の共有ルート（サーバーの共有一覧・ピン留めの行など、#1489）は、アドレスバーと同じ
    // SMB の下ごしらえを通す。素で移動すると、資格情報の要る共有が接続ダイアログでなく
    // 列挙エラーで終わる。
    if crate::domain::virtual_path::unc_share_root(&item.path).is_some() {
        use crate::presentation::keyboard::navigation::UncPreflight;
        if let UncPreflight::Proceed =
            crate::presentation::keyboard::KeyboardHandler::preflight_unc(window, &item_path)
        {
            NavigationController::navigate_to_path(
                state,
                window,
                pane_index,
                VirtualPath::Physical(item.path.clone()),
                Some(String::new()),
            );
        }
        return;
    }
    match synthetic_listing(state, pane_index) {
        Some(SyntheticListing::OneDriveRoot) => {
            handle_onedrive_root_child_activated(state, window, pane_index, &item_path);
        }
        Some(SyntheticListing::SharePoint) => {
            let target = VirtualPath::from_string(&item_path);
            NavigationController::navigate_to_path(
                state,
                window,
                pane_index,
                target,
                Some(String::new()),
            );
        }
        Some(SyntheticListing::Pinned) => {
            open_pinned_listing_item(state, window, pane_index, &item_path);
        }
        Some(SyntheticListing::Cloud) => {
            handle_cloud_root_child_activated(state, window, pane_index, &item_path);
        }
        Some(SyntheticListing::Tags) => {
            // 行が持つのは `tag://{id}` そのもの。復元してそのままナビゲートする（#1318）。
            let target = VirtualPath::from_string(&item_path);
            NavigationController::navigate_to_path(
                state,
                window,
                pane_index,
                target,
                Some(String::new()),
            );
        }
        None => navigate_into_directory_item(state, window, pane_index, item, true),
    }
}

/// OneDrive トップノードの ListView 列挙（#608）で、Personal / Business 項目が
/// 実行（ダブルクリック / Enter）されたときの遷移。実 URL ならその URL へナビゲート、
/// 未ログインのプレースホルダーならログイン確認ダイアログを出す（ツリーの leaf 選択と同じ）。
fn handle_onedrive_root_child_activated(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    item_path: &str,
) {
    use crate::infrastructure::onedrive_root_filesystem::{
        ONEDRIVE_BUSINESS_PATH, ONEDRIVE_PERSONAL_PATH,
    };
    use crate::presentation::windows::treeview_notify_handler::{
        LoginTarget, confirm_login_if_needed,
    };

    if item_path == ONEDRIVE_PERSONAL_PATH {
        confirm_login_if_needed(state, window, LoginTarget::OneDrivePersonal);
        return;
    }
    if item_path == ONEDRIVE_BUSINESS_PATH {
        confirm_login_if_needed(state, window, LoginTarget::OneDriveBusiness);
        return;
    }
    let target = VirtualPath::from_string(item_path);
    NavigationController::navigate_to_path(state, window, pane_index, target, Some(String::new()));
}

/// クラウドセクション（`cloud://`）配下の項目ダブルクリック（#656）。
/// 未ログインサービスはツリー選択時（`treeview_notify_handler`）と同じログイン確認を出し、
/// それ以外は from_string で解決した各サービスルートへナビゲートする。
/// `pinned://` 一覧の項目を開く（#657 レビュー）。ダブルクリック/Enter の activation、
/// 右クリック「開く」(`IDM_FILE_OPEN`)、実行(`X`)、コマンドパレット Open が共有する単一経路。
///
/// ピン項目の `item.path` は実体ロケーション（ローカルは絶対パス、クラウドは正規 URL）で、
/// カレント（疑似ルート `pinned://`）との `join` はゴミパスになる。サービスルートのピンは
/// `cloud://` と同じ [`handle_cloud_root_child_activated`] に合流させて未ログイン時のログイン
/// 確認を経由し、それ以外は `item.path` を実体へ復元してナビゲートする。
///
/// 呼び出し側はカレントが `pinned://`（[`utils::is_pinned_root`]）のとき、または場所へ移動
/// （#1425）のピンの行を確定したときに呼ぶ（どちらも `item_path` はピン留めの値そのもの）。
pub(crate) fn open_pinned_listing_item(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    item_path: &str,
) {
    // クラウドサービスルートのピンは cloud:// 一覧と同じ起動経路（ログイン確認付き）へ。
    if crate::application::navigator::service_svg_id(item_path).is_some() {
        handle_cloud_root_child_activated(state, window, pane_index, item_path);
        return;
    }
    let target = VirtualPath::from_string(item_path);
    // ピン留めされたドライブのルート（#1350）も同じ入場経路へ。それ以外のピン項目は
    // 従来どおり実体のロケーションへそのまま遷移する。
    if NavigationController::drive_memory_key(&target).is_some() && target.is_root_location() {
        NavigationController::navigate_to_drive(state, window, pane_index, target);
    } else {
        NavigationController::navigate_to_path(
            state,
            window,
            pane_index,
            target,
            Some(String::new()),
        );
    }
}

fn handle_cloud_root_child_activated(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    item_path: &str,
) {
    use crate::presentation::windows::treeview_notify_handler::{
        LoginTarget, confirm_box_login_if_needed, confirm_dropbox_login_if_needed,
        confirm_google_drive_login_if_needed, confirm_login_if_needed,
        confirm_pcloud_login_if_needed,
    };

    // SharePoint 疑似ルートは未認証ならログイン確認、認証済みなら疑似 FS へナビゲート。
    if item_path == crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH {
        let is_authed = state
            .services
            .auth_services
            .get(crate::domain::auth::ServiceType::SharePoint)
            .as_ref()
            .and_then(|a| a.is_authenticated().ok())
            .unwrap_or(false);
        if !is_authed {
            confirm_login_if_needed(state, window, LoginTarget::SharePointRoot);
            return;
        }
    }

    let target = VirtualPath::from_string(item_path);
    // onedrive-root:// は疑似 FS がログイン状態を問わず列挙するため確認不要。
    if matches!(target, VirtualPath::Dropbox { .. })
        && confirm_dropbox_login_if_needed(state, window)
    {
        return;
    }
    if matches!(target, VirtualPath::GoogleDrive { .. })
        && confirm_google_drive_login_if_needed(state, window)
    {
        return;
    }
    if matches!(target, VirtualPath::Box { .. }) && confirm_box_login_if_needed(state, window) {
        return;
    }
    if matches!(target, VirtualPath::PCloud { .. }) && confirm_pcloud_login_if_needed(state, window)
    {
        return;
    }
    NavigationController::navigate_to_path(state, window, pane_index, target, Some(String::new()));
}

/// Backspace（`ILVN_BACKSPACE`）。ネイティブ ListView の `LVN_KEYDOWN`(VK_BACK) 相当。
/// 検索中はクエリ末尾を削り、そうでなければ親フォルダーへ移動する。
fn handle_backspace(state: &mut WindowState, window: HWND, pane_index: usize) {
    if state.ui.search_state.is_searching {
        // 検索中: クエリ末尾1文字削除、1文字なら検索終了。
        // 削るときは照合器も組み直す必要があるので `pop_char` を通す（#864）。
        let dict = state.ui.migemo.dictionary();
        if state.ui.search_state.pop_char(dict) {
            state.ui.search_state.last_match_index = None;
            KeyboardHandler::perform_search_and_jump(state, false);
        } else {
            SearchController::end_search(state, window);
            StatusUiController::update_ui_state(state);
        }
    } else {
        // Backspace - Go up（ルートでは設定により `drives://` へ, #1482）
        // 元フォルダー名 (target_name) は prepare_go_up が自動設定する。
        // 描画・履歴登録・ツリー同期は handle_list_dir_complete で実行される。
        NavigationController::navigate_go_up_from_backspace(state, window, pane_index);
    }
}

/// ←/→（`ILVN_LEFT_ARROW` / `ILVN_RIGHT_ARROW`, #1482）。設定 on のとき、**左ペインの ← と
/// 右ペインの → だけ**が親フォルダーへ移動する（反対側の矢印は隣のペインへ向かう方向なので
/// 何もしない）。検索中は何もしない（検索の入力・移動と競合させない）。
fn handle_side_arrow(state: &mut WindowState, window: HWND, pane_index: usize, left: bool) {
    if !state.ui.ui_components.side_arrow_go_up
        || state.ui.search_state.is_searching
        || !side_arrow_goes_up(pane_index, left)
    {
        return;
    }
    // 親の無い場所では何もしない。`navigate_go_up` はそこで「その場所の読み直し」に落ちるため、
    // 矢印を押しっぱなしにすると SMB 共有やクラウドのルートを打鍵の数だけ再列挙してしまう。
    // 矢印はカーソル移動のついでに押されるキーなので、行き先が無いなら空振りに留める。
    let has_parent = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .is_some_and(|pane| pane.get_current_path().parent().is_some());
    if !has_parent {
        return;
    }
    state.ui.pane_manager.set_active_pane_index(pane_index);
    NavigationController::navigate_go_up(state, window, pane_index);
}

/// ←/→ が「親フォルダーへ」になるペインか。左ペイン（0）は ←、右ペイン（1）は →。
fn side_arrow_goes_up(pane_index: usize, left: bool) -> bool {
    (pane_index == 0 && left) || (pane_index == 1 && !left)
}

/// 一覧の余白のダブルクリック（`ILVN_BLANK_DBLCLK` = List/Grid で行に当たらないダブル
/// クリック, #1506）。設定 `[navigation] blank_double_click_go_up` が on のときだけ親フォルダーへ
/// 移動する。
///
/// **`..` 行の活性化ではなく「上へ」と同じ [`NavigationController::navigate_go_up`] を通す。**
/// 余白は目で見て選んだ対象ではないので、即時フィルター（#1442）の 2 段階もそのまま適用される
/// のが筋（`navigate_go_up_ignoring_filter` へ繋ぐと、フィルターで絞り込んでいる最中に余白を
/// 叩いただけで絞り込みごと場所が変わる）。
///
/// 設定は押すたびに読む——`ConfigStore::load` を通すのは #1712（新しいタブで開く）と同じ規約で、
/// 設定ダイアログで変えた直後の 1 回目から効かせるため。打鍵のたびに走る `ILVN_BACKSPACE` と
/// 違い、ダブルクリックは TOML の解析を挟んでも体感に出ない頻度なのでキャッシュを持たない。
fn handle_blank_dblclick(state: &mut WindowState, window: HWND, pane_index: usize) {
    let enabled = state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default()
        .blank_double_click_goes_up();
    if !enabled {
        return;
    }
    state.ui.pane_manager.set_active_pane_index(pane_index);
    NavigationController::navigate_go_up(state, window, pane_index);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::itemviews::item_list_view::ILVN_MIDDLE_CLICK;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockListView;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use windows::Win32::UI::Controls::NMHDR;

    fn item(name: &str, file_type: FileType) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            file_type,
            0,
            None,
            0,
        )
    }

    /// アクティブタブへ `items` を積んだ `MockListView` を差し込み、中クリックの保留値を
    /// 仕込むためのハンドルを返す（`Box<dyn ...>` へ入れた後は中を覗けないため）。
    fn attach_list(state: &mut WindowState, items: Vec<FileItem>) -> Arc<Mutex<Option<usize>>> {
        let mock = MockListView::new();
        *mock.item_count.lock().unwrap() = items.len() as i32;
        *mock.model_items.lock().unwrap() = items;
        let pending = mock.pending_middle_click.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        pending
    }

    /// 実際の `WM_NOTIFY` 経路で通知を送る（入口の配線まで含めて見るため、ハンドラーを直接
    /// 叩かない）。
    fn send(state: &mut WindowState, code: u32) {
        let nmhdr = NMHDR {
            hwndFrom: HWND(std::ptr::null_mut()),
            idFrom: crate::presentation::constants::id::LIST_VIEW as usize,
            code,
        };
        let lparam = LPARAM(&nmhdr as *const NMHDR as isize);
        unsafe {
            handle(state, HWND(std::ptr::null_mut()), lparam, &nmhdr, code);
        }
    }

    fn tab_urls(state: &WindowState) -> Vec<String> {
        state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().to_canonical_url())
            .collect()
    }

    /// フォルダー行の中クリックはバックグラウンドの新規タブを開く（#1418）。
    #[test]
    fn middle_clicking_a_folder_opens_a_background_tab() {
        let mut state = create_test_state();
        let pending = attach_list(&mut state, vec![item("docs", FileType::Directory)]);
        *pending.lock().unwrap() = Some(0);

        send(&mut state, ILVN_MIDDLE_CLICK);

        let urls = tab_urls(&state);
        assert_eq!(urls.len(), 2, "タブが 1 枚増えるべき: {urls:?}");
        assert!(
            urls[1].to_lowercase().contains("docs"),
            "増えたタブは中クリックしたフォルダーを指すべき: {urls:?}"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "表示中のタブは切り替わらない"
        );
    }

    /// フォルダー以外（ファイル・`..`・書庫）では何も起きない。フォルダー限定にしていないと、
    /// ファイルの上での中クリックが開けない場所のタブを増やす。
    #[test]
    fn middle_clicking_a_non_folder_row_opens_nothing() {
        for file_type in [FileType::File, FileType::ParentDir, FileType::Archive] {
            let mut state = create_test_state();
            let pending = attach_list(&mut state, vec![item("x", file_type)]);
            *pending.lock().unwrap() = Some(0);

            send(&mut state, ILVN_MIDDLE_CLICK);

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "{file_type:?} の行ではタブを増やさない"
            );
        }
    }

    /// 疑似ルートの合成リスティング（`cloud://` 等）は対象外。項目パスを通常の連結で解決
    /// できず、未ログインならログイン確認モーダルへ落ちる経路がある（スプリング遷移 #902 と
    /// 同じ [`synthetic_listing`] を共有している）。
    #[test]
    fn middle_clicking_inside_a_synthetic_listing_opens_nothing() {
        let mut state = create_test_state();
        let cloud_root = VirtualPath::from_physical(PathBuf::from(
            crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH,
        ));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(cloud_root);
        let pending = attach_list(&mut state, vec![item("OneDrive", FileType::Directory)]);
        *pending.lock().unwrap() = Some(0);

        send(&mut state, ILVN_MIDDLE_CLICK);

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            1,
            "合成リスティングではタブを増やさない"
        );
    }

    // ===== 余白のダブルクリックで「上へ」（#1506）=====

    /// 余白のダブルクリック（#1506）を `on` / `off` にし、`C:\Work\Sub` を開いた状態を作る。
    /// 戻り値は投入された列挙要求の受け口。
    fn setup_blank_dblclick(on: bool) -> (WindowState, std::sync::mpsc::Receiver<VirtualPath>) {
        use crate::domain::config::{AppConfig, NavigationConfig};
        use crate::presentation::windows::window_state::pane_test_support::{
            FixedConfigStore, attach_listing_job_manager,
        };

        let mut state = create_test_state();
        let config = AppConfig {
            navigation: Some(NavigationConfig {
                blank_double_click_go_up: Some(on),
                double_click: None,
                remember_drive_dirs: None,
                remember_cursor_positions: None,
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\Work\Sub")));
        attach_list(&mut state, vec![item("child", FileType::Directory)]);
        let requested = attach_listing_job_manager(&mut state);
        (state, requested)
    }

    /// 「移動を始めたか」を**同期的に**観測する。列挙ジョブの投入そのものは非同期なので、
    /// `Receiver::try_recv` で「来ていない」を見ると単なる競争になる（#1690）。`in_flight_listing`
    /// はナビゲーションが戻る前に立つので、否定側の断定はこちらで行う。
    fn listing_in_flight(state: &WindowState) -> bool {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_some()
    }

    /// 設定 on なら余白のダブルクリックで親フォルダーへ移動する（#1506）。
    #[test]
    fn a_blank_dblclick_goes_up_when_enabled() {
        let (mut state, requested) = setup_blank_dblclick(true);

        send(&mut state, ILVN_BLANK_DBLCLK);

        assert!(listing_in_flight(&state), "移動を始めるべき");
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("親フォルダーへの列挙要求が投入されるべき");
        assert_eq!(path, VirtualPath::from_physical(PathBuf::from(r"C:\Work")));
    }

    /// **既定（設定 off）では何も起きない。** 余白は選択解除のために押す場所でもあるので、
    /// オプトインにしていないと今までどおり押した利用者の足元で場所が変わる。
    #[test]
    fn a_blank_dblclick_does_nothing_when_disabled() {
        let (mut state, _requested) = setup_blank_dblclick(false);

        send(&mut state, ILVN_BLANK_DBLCLK);

        assert!(!listing_in_flight(&state), "設定 off では移動を始めない");
    }

    /// 余白のダブルクリックは **`..` 行の活性化ではなく「上へ」**（#1506）。
    ///
    /// 判別できるのは即時フィルター中の扱い（#1442）で、`navigate_go_up_ignoring_filter` へ
    /// 繋ぎ替えると絞り込み中に余白を叩いただけで絞り込みごと場所が変わる。余白は目で見て
    /// 選んだ対象ではないので、`..` 行と同じ「必ず移動」側には置かない。
    #[test]
    fn a_blank_dblclick_takes_the_filter_aware_go_up() {
        let (mut state, _requested) = setup_blank_dblclick(true);
        state.ui.ui_components.filter_clear_on_go_up = true;
        let list_view = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_deref()
            .expect("一覧ビューは据えてある");
        list_view.set_filter(Some("child"));
        assert!(list_view.filter_active(), "前提: 絞り込みが掛かっている");

        send(&mut state, ILVN_BLANK_DBLCLK);

        assert!(
            !listing_in_flight(&state),
            "絞り込み中の 1 回目はフィルター解除に充てる（移動しない）"
        );
        assert!(
            !state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_deref()
                .expect("一覧ビューは据えてある")
                .filter_active(),
            "解除には充てる"
        );
    }

    // ===== ←/→ で親フォルダーへ・ルートの Backspace でドライブ一覧（#1482）=====

    /// ←/→ が親へ行くのは左ペインの ← と右ペインの → だけ（反転すると落ちる）。
    #[test]
    fn side_arrow_goes_up_only_left_arrow_on_left_pane_and_right_arrow_on_right_pane() {
        assert!(side_arrow_goes_up(0, true));
        assert!(!side_arrow_goes_up(0, false));
        assert!(side_arrow_goes_up(1, false));
        assert!(!side_arrow_goes_up(1, true));
    }

    /// `ctrl_id` のペインへ通知を送る（`send` は左ペイン固定）。
    fn send_to(state: &mut WindowState, ctrl_id: i32, code: u32) {
        let nmhdr = NMHDR {
            hwndFrom: HWND(std::ptr::null_mut()),
            idFrom: ctrl_id as usize,
            code,
        };
        let lparam = LPARAM(&nmhdr as *const NMHDR as isize);
        unsafe {
            handle(state, HWND(std::ptr::null_mut()), lparam, &nmhdr, code);
        }
    }

    fn in_flight(state: &WindowState, pane: usize) -> bool {
        state.ui.pane_manager.panes[pane]
            .active_tab()
            .in_flight_listing
            .is_some()
    }

    /// 両ペインに `C:\Work\Sub` / `D:\Work\Sub` を据え、列挙ジョブ受け口を繋ぐ。
    fn setup_two_panes(
        side_arrow: bool,
        root_backspace: bool,
        left_path: VirtualPath,
    ) -> (WindowState, std::sync::mpsc::Receiver<VirtualPath>) {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = create_test_state();
        crate::presentation::windows::window_state::pane_test_support::push_second_pane(&mut state);
        state.ui.ui_components.side_arrow_go_up = side_arrow;
        state.ui.ui_components.root_backspace_drives = root_backspace;
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(left_path);
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"D:\Work\Sub")));
        attach_list(&mut state, vec![item("child", FileType::Directory)]);
        let requested = attach_listing_job_manager(&mut state);
        (state, requested)
    }

    fn work_sub() -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(r"C:\Work\Sub"))
    }

    /// 設定 on の左ペインで ← は親へ、→ は何もしない。
    #[test]
    fn left_arrow_goes_up_in_the_left_pane_when_enabled() {
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::ILVN_LEFT_ARROW;

        let (mut state, requested) = setup_two_panes(true, false, work_sub());
        send_to(&mut state, id::LIST_VIEW, ILVN_LEFT_ARROW);
        assert!(in_flight(&state, 0), "左ペインの ← は移動を始めるべき");
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("親フォルダーへの列挙要求が投入されるべき");
        assert_eq!(path, VirtualPath::from_physical(PathBuf::from(r"C:\Work")));
    }

    #[test]
    fn right_arrow_does_nothing_in_the_left_pane() {
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::ILVN_RIGHT_ARROW;

        let (mut state, _requested) = setup_two_panes(true, false, work_sub());
        send_to(&mut state, id::LIST_VIEW, ILVN_RIGHT_ARROW);
        assert!(!in_flight(&state, 0), "左ペインの → は移動しない");
        assert!(!in_flight(&state, 1));
    }

    /// 右ペインでは → が親へ、← は何もしない。
    #[test]
    fn right_arrow_goes_up_in_the_right_pane_and_left_arrow_does_not() {
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::{ILVN_LEFT_ARROW, ILVN_RIGHT_ARROW};

        let (mut state, _requested) = setup_two_panes(true, false, work_sub());
        send_to(&mut state, id::LIST_VIEW_2, ILVN_LEFT_ARROW);
        assert!(!in_flight(&state, 1), "右ペインの ← は移動しない");
        send_to(&mut state, id::LIST_VIEW_2, ILVN_RIGHT_ARROW);
        assert!(in_flight(&state, 1), "右ペインの → は移動を始めるべき");
        assert!(!in_flight(&state, 0), "左ペインは動かさない");
    }

    /// 既定（設定 off）では ← も何もしない。
    #[test]
    fn side_arrows_do_nothing_when_disabled() {
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::ILVN_LEFT_ARROW;

        let (mut state, _requested) = setup_two_panes(false, false, work_sub());
        send_to(&mut state, id::LIST_VIEW, ILVN_LEFT_ARROW);
        assert!(!in_flight(&state, 0), "設定 off では移動しない");
    }

    /// 設定 on でも、親の無い場所の ← は何もしない（「上へ」の読み直しへ落とさない）。
    /// 落とすと矢印の押しっぱなしでルートを打鍵の数だけ再列挙する。
    #[test]
    fn side_arrow_does_nothing_at_a_location_without_parent() {
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::ILVN_LEFT_ARROW;

        let (mut state, _requested) =
            setup_two_panes(true, false, VirtualPath::from_string("cloud://"));
        send_to(&mut state, id::LIST_VIEW, ILVN_LEFT_ARROW);
        assert!(!in_flight(&state, 0), "親の無い場所では読み直しも始めない");
    }

    /// 設定 on なら、親の無い場所の Backspace は `drives://` へ移動する。
    #[test]
    fn backspace_at_a_root_opens_the_drive_list_when_enabled() {
        let (mut state, requested) =
            setup_two_panes(false, true, VirtualPath::from_string("cloud://"));
        send(&mut state, ILVN_BACKSPACE);
        assert!(in_flight(&state, 0), "移動を始めるべき");
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("drives:// への列挙要求が投入されるべき");
        assert_eq!(path, VirtualPath::from_string("drives://"));
    }

    /// 設定 off（既定）では、ルートの Backspace は今までどおり（親が無いので現在地の再読み込み）で、
    /// `drives://` へは移動しない。
    #[test]
    fn backspace_at_a_root_does_not_open_the_drive_list_when_disabled() {
        let root = VirtualPath::from_string("cloud://");
        let (mut state, requested) = setup_two_panes(false, false, root.clone());
        send(&mut state, ILVN_BACKSPACE);
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("再読み込みの列挙要求が投入されるべき");
        assert_eq!(
            path, root,
            "設定 off では行き先が drives:// になってはならない"
        );
    }

    /// 設定 on でも、親のある場所の Backspace は通常どおり親へ移動する。
    #[test]
    fn backspace_below_a_root_still_goes_up_when_enabled() {
        let (mut state, requested) = setup_two_panes(false, true, work_sub());
        send(&mut state, ILVN_BACKSPACE);
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("親フォルダーへの列挙要求が投入されるべき");
        assert_eq!(path, VirtualPath::from_physical(PathBuf::from(r"C:\Work")));
    }

    /// 一覧の現在地と、`path` を持つフォルダー行 1 件を据える（検索結果の検証用）。
    fn attach_listing_at(
        state: &mut WindowState,
        current: VirtualPath,
        name: &str,
        path: &str,
    ) -> Arc<Mutex<Option<usize>>> {
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(current);
        let hit = FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        );
        attach_list(state, vec![hit])
    }

    /// **クラウド基底の検索結果（#652）では行の実体パスをそのまま使う**（PR#1710 レビュー P2）。
    ///
    /// `child_for_listing_item` の「絶対パスならそのまま」は `Path::is_absolute()` 判定なので、
    /// URL 形式の行は相対名として扱われ `Search::join` → `base.join(表示名)` へ落ちる。基点
    /// `/Work` の検索で `/Work/Sub/Hit` を見つけたのに `/Work/Hit` を開いてしまう型の取り違え。
    #[test]
    fn middle_clicking_a_cloud_search_hit_opens_the_row_location() {
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        let base = VirtualPath::from_string("https://www.dropbox.com/home/Work");
        let pending = attach_listing_at(
            &mut state,
            VirtualPath::Search {
                base: Box::new(base.clone()),
                query: Box::new(SearchQuery::new("Hit")),
            },
            "Hit",
            "https://www.dropbox.com/home/Work/Sub/Hit",
        );
        *pending.lock().unwrap() = Some(0);

        send(&mut state, ILVN_MIDDLE_CLICK);

        let opened = state.ui.pane_manager.panes[0].tabs[1]
            .navigator
            .get_current_path()
            .clone();
        assert_eq!(
            opened,
            VirtualPath::from_string("https://www.dropbox.com/home/Work/Sub/Hit"),
            "検索結果の行が指す実体（サブフォルダー配下）を開くべき。base への連結へ落ちると \
             `.../Work/Hit` になる"
        );
        assert_ne!(
            opened,
            base.join("Hit").expect("配下を持つ場所"),
            "基点への連結（`Search::join`）に落ちている"
        );
    }

    /// ローカル基底の検索も同じ 1 本の規則で通る（従来は `Path::is_absolute()` 側で通っていた）。
    #[test]
    fn middle_clicking_a_local_search_hit_opens_the_row_location() {
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        let pending = attach_listing_at(
            &mut state,
            VirtualPath::Search {
                base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\Work"))),
                query: Box::new(SearchQuery::new("Hit")),
            },
            "Hit",
            r"C:\Work\Sub\Hit",
        );
        *pending.lock().unwrap() = Some(0);

        send(&mut state, ILVN_MIDDLE_CLICK);

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .get_current_path(),
            &VirtualPath::from_physical(PathBuf::from(r"C:\Work\Sub\Hit"))
        );
    }

    /// 検索結果の 1 行を据え、その行を活性化（`ILVN_ITEM_ACTIVATED`）したときに投入された
    /// 列挙要求のパスを返す。`base` の FS はクラウドなら呼び出し側が据える。
    fn activate_search_hit(state: &mut WindowState, base: VirtualPath, path: &str) -> VirtualPath {
        use crate::domain::virtual_path::SearchQuery;

        let requested = crate::presentation::windows::window_state::pane_test_support::
            attach_listing_job_manager(state);
        attach_listing_at(
            state,
            VirtualPath::Search {
                base: Box::new(base),
                query: Box::new(SearchQuery::new("Hit")),
            },
            "Hit",
            path,
        );
        // 活性化の対象はフォーカス行（`get_focused_item_index`）。
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_deref()
            .expect("一覧ビューは据えてある")
            .set_selected_item(0);

        send(state, ILVN_ITEM_ACTIVATED);

        requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("活性化した行の列挙要求が投入されるべき")
    }

    // ===== ドライブ記憶（#1350）の入口 =====

    /// ドライブ記憶に `D:\Projects` を載せ、`drives://` に `D:` の 1 行を据える。戻り値は投入された
    /// 列挙要求の受け口。
    fn setup_drives_listing(state: &mut WindowState) -> std::sync::mpsc::Receiver<VirtualPath> {
        state
            .services
            .history_manager
            .record_drive_dir('D', r"D:\Projects".to_string())
            .unwrap();
        let requested =
            crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(
                state,
            );
        attach_listing_at(
            state,
            VirtualPath::from_physical(PathBuf::from(
                crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            )),
            "D:",
            r"D:\",
        );
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_deref()
            .expect("一覧ビューは据えてある")
            .set_selected_item(0);
        requested
    }

    /// **ドライブ一覧（`drives://`）の行を活性化すると記憶先へ入る**（#1350）。
    ///
    /// 振り分け（行がドライブのルートなら `navigate_to_drive`）が外れて `navigate_to_path` へ
    /// 戻ると、ルートへ入る従来動作のまま他のテストはすべて緑になる。
    #[test]
    fn activating_a_drive_row_enters_the_remembered_folder() {
        let mut state = create_test_state();
        let requested = setup_drives_listing(&mut state);

        send(&mut state, ILVN_ITEM_ACTIVATED);

        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("記憶先への列挙要求が投入されるべき");
        assert_eq!(
            path,
            VirtualPath::from_physical(PathBuf::from(r"D:\Projects"))
        );
    }

    /// **スプリング遷移（#902）では記憶を使わずルートへ入る**（#1350）。ドラッグ中の滞留は
    /// ドロップ先を探す操作で、行が指す場所と別のフォルダーが開くとドロップ先を取り違える。
    ///
    /// `ILVN_SPRING_NAVIGATE` は実ビューの滞留状態（`take_pending_spring`）が要るので、同じ
    /// 経路の合流点を `drive_entry = false` で直接呼ぶ。
    #[test]
    fn spring_navigation_onto_a_drive_row_enters_the_root() {
        let mut state = create_test_state();
        let requested = setup_drives_listing(&mut state);
        let row = FileItem::new(
            "D:".to_string(),
            PathBuf::from(r"D:\"),
            FileType::Directory,
            0,
            None,
            0,
        );

        navigate_into_directory_item(&mut state, HWND(std::ptr::null_mut()), 0, &row, false);

        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("ルートへの列挙要求が投入されるべき");
        assert_eq!(path, VirtualPath::from_physical(PathBuf::from(r"D:\")));
    }

    /// **ピン留め・ホームのドライブカード（ドライブのルート）も記憶先へ入る**（#1350）。
    /// ルート以外のピン項目は従来どおりその場所へ入る。
    #[test]
    fn opening_a_pinned_drive_root_enters_the_remembered_folder() {
        for (pinned, expected) in [(r"D:\", r"D:\Projects"), (r"D:\Music", r"D:\Music")] {
            let mut state = create_test_state();
            state
                .services
                .history_manager
                .record_drive_dir('D', r"D:\Projects".to_string())
                .unwrap();
            let requested =
                crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(
                    &mut state,
                );

            open_pinned_listing_item(&mut state, HWND(std::ptr::null_mut()), 0, pinned);

            let path = requested
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("列挙要求が投入されるべき");
            assert_eq!(
                path,
                VirtualPath::from_physical(PathBuf::from(expected)),
                "{pinned}"
            );
        }
    }

    /// **クラウド基底の検索結果（#652）を活性化すると行の実体を開く**（#1715）。
    ///
    /// 導出は中クリック（`new_tab_target_at`）と同じ `child_for_listing_item` の 1 か所。
    /// そこが検索結果を引き受けていないと `Search::join` → `base.join(表示名)` へ落ち、基点
    /// `/Work` の検索で `/Work/Sub/Hit` を見つけたのに `/Work/Hit` を開く。
    #[test]
    fn activating_a_cloud_search_hit_navigates_to_the_row_location() {
        let mut state = create_test_state();
        // ログイン済み相当（`dropbox://` の解決先を据えないと FS 解決で落ちて要求が飛ばない）。
        state.services.cloud_fs.set_dropbox(Some(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        )));
        let base = VirtualPath::from_string("https://www.dropbox.com/home/Work");

        let requested = activate_search_hit(
            &mut state,
            base.clone(),
            "https://www.dropbox.com/home/Work/Sub/Hit",
        );

        assert_eq!(
            requested,
            VirtualPath::from_string("https://www.dropbox.com/home/Work/Sub/Hit"),
            "検索結果の行が指す実体（サブフォルダー配下）を開くべき"
        );
        assert_ne!(
            requested,
            base.join("Hit").expect("配下を持つ場所"),
            "基点への連結（`Search::join`）に落ちている"
        );
    }

    /// ローカル基底の検索も同じ 1 本の規則で通る（従来は `Path::is_absolute()` 側で通っていた）。
    #[test]
    fn activating_a_local_search_hit_navigates_to_the_row_location() {
        let mut state = create_test_state();

        let requested = activate_search_hit(
            &mut state,
            VirtualPath::from_physical(PathBuf::from(r"C:\Work")),
            r"C:\Work\Sub\Hit",
        );

        assert_eq!(
            requested,
            VirtualPath::from_physical(PathBuf::from(r"C:\Work\Sub\Hit"))
        );
    }

    /// 行に当たらなかった中クリック（保留値が無い）では何も起きない。
    #[test]
    fn middle_click_without_a_target_row_opens_nothing() {
        let mut state = create_test_state();
        attach_list(&mut state, vec![item("docs", FileType::Directory)]);

        send(&mut state, ILVN_MIDDLE_CLICK);

        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1);
    }

    /// `Tab` での確定（#1453）は、改名を投入したうえで**隣の行の名前をタブの保留へ積む**。
    ///
    /// その場で開かないのが要点。投入した改名が着地すると再列挙・監視差分がモデルを作り直し、
    /// 先に開いた編集はその経路の `cancel` で畳まれる。開くのは一覧が落ち着いた時点の
    /// [`FileOperationController::try_begin_pending_inline_rename`]（新規作成 #884 と同じ経路）。
    ///
    /// `Enter` / フォーカス喪失の確定はビューが隣の行を添えないので、保留は積まれない。改名の
    /// 投入自体が空振りした場合も積まない——再列挙が起きないので保留が消費されず、後から
    /// 無関係な理由で走った再列挙で不意にその場編集が始まる。
    #[test]
    fn tab_commit_hands_the_next_row_to_the_pending_slot() {
        // (改名する行, ビューが添える隣の行の表示 index, 期待する保留の名前, 改名を投入したか, 説明)
        type Case = (
            usize,
            Option<usize>,
            Option<&'static str>,
            bool,
            &'static str,
        );
        let cases: &[Case] = &[
            (
                0,
                Some(1),
                Some("next.txt"),
                true,
                "`Tab` の確定は隣の行を保留へ積む",
            ),
            (
                0,
                None,
                None,
                true,
                "`Enter` / フォーカス喪失の確定は何も積まない",
            ),
            (
                // 行が引けない index＝改名は投入されない。保留を積むと後で暴発する。
                99,
                Some(1),
                None,
                false,
                "改名が空振りしたら続行先も積まない",
            ),
        ];
        for (rename_at, advance, expected, submitted, why) in cases {
            let mut state = create_test_state();
            let mock = MockListView::new();
            *mock.item_count.lock().unwrap() = 2;
            *mock.model_items.lock().unwrap() = vec![
                item("old.txt", FileType::File),
                item("next.txt", FileType::File),
            ];
            *mock.pending_rename.lock().unwrap() = Some((*rename_at, "renamed.txt".to_string()));
            *mock.pending_advance.lock().unwrap() = *advance;
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

            send(&mut state, ILVN_RENAME_COMMIT);

            let tab = state.ui.pane_manager.panes[0].active_tab();
            let pending = tab.pending_inline_rename.as_ref();
            assert_eq!(pending.map(|p| p.name.as_str()), *expected, "{why}");
            // 表示 index ではなく**実体パス**まで解決して積む（同名の行が並ぶ横断集約の一覧で
            // 別のファイルを編集させないため）。
            assert_eq!(
                pending.and_then(|p| p.path.clone()),
                expected.map(|name| PathBuf::from(format!("C:\\{name}"))),
                "続行先はパスまで控える: {why}"
            );
            assert_eq!(
                tab.select_after_op.is_some(),
                *submitted,
                "改名の投入有無: {why}"
            );
        }
    }
}
