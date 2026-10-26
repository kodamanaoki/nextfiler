use super::WindowState;
use super::omnibar_controller::OmnibarController;
use super::popup_host::{self, PopupRequest};
use super::{
    disk_space, file_operation_controller::FileOperationController, state::FocusedPane,
    tree_controller::TreeController, view_settings_controller::ViewSettingsController,
};
use crate::domain::config::SidePaneTab;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::BreadcrumbBarOperation;
use crate::presentation::components::toolbar::CommandContext;
use crate::presentation::itemviews::item_list_view::ViewMode;
use crate::presentation::utils::{
    SelectionSummary, format_disk_free_total, format_size, local_disk_query_path,
    spawn_disk_free_total,
};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use windows::Win32::Foundation::HWND;

/// ステータスバー Part 0 のセグメント間の区切り（#680）。ネイティブのくぼみ枠を持つ
/// マルチパートではなく 1 パートへフラットに合成するため（#670 Fluent 方針）、視覚的な
/// 間隔で区切る。
const STATUS_SEGMENT_SEP: &str = "    ";

/// ステータスバー Part 0 に並べる情報セグメント（#680）。
///
/// 表示テキストへの変換は [`render_segment`] が `fl!` で行い、ここでは「どのセグメントを
/// 出すか」だけを純粋に決める。`fl!` はローダー未初期化時に message-id をそのまま返すため、
/// セグメントの取捨選択ロジックはこの型の上でテストする（合成後の文字列では検証できない）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum StatusSegment {
    Items {
        visible: usize,
    },
    ItemsFiltered {
        visible: usize,
        total: usize,
    },
    Selection {
        count: usize,
        size: u64,
    },
    SelectionSimple {
        count: usize,
    },
    /// フォルダーサイズ計算（#39）の途中経過・結果。`computing` が真なら走査中。
    /// `partial` は読めなかった枝や辿らなかったリンクがあったことの但し書き。
    /// `mask` は保持フィルター（#1347・#2229）のマスク付きで測ったなら、その照合語。
    FolderSize {
        size: u64,
        computing: bool,
        partial: bool,
        mask: Option<String>,
        /// ディスク占有（#1481）も求めた計算のときだけ `Some((占有の合計, 重複除外したハードリンク数))`。
        allocated: Option<(u64, usize)>,
    },
    Disk {
        free: u64,
        total: u64,
    },
    /// 自動更新を一時停止中（#1375）。停止中だけ出す。
    AutoUpdatePaused,
    /// 継続的パス同期（#1432）がオン。オンのときだけ出す。
    NavSync,
    /// ツリー選択のロック中（#1898）。ロック中だけ出す。
    TreeLocked,
    /// 即時フィルターの照合語を保持中（#1347）。保持中だけ、件数の直後に出す。
    HeldFilter {
        query: String,
        /// 保持フィルターを操作にも適用する設定がオンか（#2229）。オンなら別の文言
        /// （`status-held-filter-scoped`）で表示し、コピー/移動の対象を絞っていることを示す。
        scoped: bool,
    },
}

/// Part 0 に出すセグメント列を決める（#680・純粋）。件数は常に先頭、選択は 1 件以上で追加、
/// フォルダーサイズは計算したときのみ、ディスクは取得できたときのみ追加する。
///
/// 引数は各セグメントの材料を並べただけの純粋関数で、束ねる構造体を作っても呼び出し 1 か所と
/// テストの組み立てが増えるだけなので `too_many_arguments` を許す。
#[allow(clippy::too_many_arguments)]
fn build_status_segments(
    visible: usize,
    filtered: bool,
    total: usize,
    sel: SelectionSummary,
    folder_size: Option<FolderSizeSegment>,
    disk: Option<(u64, u64)>,
    auto_update_paused: bool,
    held: Option<(&str, bool)>,
) -> Vec<StatusSegment> {
    let mut segments = vec![if filtered {
        StatusSegment::ItemsFiltered { visible, total }
    } else {
        StatusSegment::Items { visible }
    }];
    // 保持フィルター（#1347）は件数の直後に置く。保持中だけ出す。
    if let Some((query, scoped)) = held {
        segments.push(StatusSegment::HeldFilter {
            query: query.to_string(),
            scoped,
        });
    }
    if sel.count > 0 {
        segments.push(if sel.has_file {
            StatusSegment::Selection {
                count: sel.count,
                size: sel.size,
            }
        } else {
            StatusSegment::SelectionSimple { count: sel.count }
        });
    }
    // フォルダーサイズ（#39）は選択セグメントの隣に置く。選択の「合計サイズ」がファイルぶん
    // しか数えていないのに対し、こちらは配下まで数えた値なので、並べて見えるほうが違いが分かる。
    if let Some((size, computing, partial, mask, allocated)) = folder_size {
        segments.push(StatusSegment::FolderSize {
            size,
            computing,
            partial,
            mask,
            allocated,
        });
    }
    if let Some((free, total)) = disk {
        segments.push(StatusSegment::Disk { free, total });
    }
    // 自動更新の一時停止（#1375）は末尾に置く。件数・選択・空き容量と違って「今の場所の話」では
    // なくウィンドウ全体の状態なので、場所にまつわるセグメントの列を割らない。停止中だけ出す
    // ——常設して「実行中」を出すと、既定で何も起きていないことの表示に幅を割き続ける。
    if auto_update_paused {
        segments.push(StatusSegment::AutoUpdatePaused);
    }
    segments
}

/// 継続的パス同期（#1432）がオンのときだけ、末尾に [`StatusSegment::NavSync`] を足す。
/// 自動更新の一時停止と同じくウィンドウ全体の状態なので、場所にまつわる区画の列を割らない。
fn push_nav_sync_segment(segments: &mut Vec<StatusSegment>, nav_sync_on: bool) {
    if nav_sync_on {
        segments.push(StatusSegment::NavSync);
    }
}

/// ツリー選択のロック（#1898）中だけ、末尾に [`StatusSegment::TreeLocked`] を足す。
/// 継続的パス同期と同じくウィンドウ全体の状態なので、場所にまつわる区画の列を割らない。
fn push_tree_lock_segment(segments: &mut Vec<StatusSegment>, on: bool) {
    if on {
        segments.push(StatusSegment::TreeLocked);
    }
}

/// [`StatusSegment::FolderSize`] の材料（サイズ・計算中か・但し書きか・マスク・占有）。
type FolderSizeSegment = (u64, bool, bool, Option<String>, Option<(u64, usize)>);

/// フォルダーサイズ（#39）のセグメントに出す値を決める。出さないなら `None`。
///
/// **投入元のペインとタブを見ているときだけ出す。** Part 0 の他のセグメント（件数・選択・
/// 空き容量）はすべて**アクティブペインのアクティブタブ**の話なので、そこへ別の場所の合計を
/// 混ぜると、右ペインの件数の隣に左ペインのフォルダーサイズが並ぶ。移動時に消すのと同じ理由
/// （別の場所の値を現在地の値に見せない）で、ペイン切替・タブ切替でも出さない。
///
/// 破棄ではなく**非表示**にするのは、戻ってくれば同じ場所の話に戻るため。対象ごとの値は
/// そのタブのサイズ列に残っており、合計だけ消えると辻褄が合わない。タブ切替は
/// `active_tab_index` を変えて `refresh_pane`（`NavKind::Replace`）するだけなので、
/// ナビゲーション側の破棄（`moves_elsewhere`）には掛からない。
fn folder_size_segment(state: &WindowState) -> Option<FolderSizeSegment> {
    let f = state.ui.folder_size.as_ref()?;
    if f.pane_index != state.ui.pane_manager.active_pane_index() {
        return None;
    }
    let pane = state.ui.pane_manager.panes.get(f.pane_index)?;
    if pane.active_tab().view_id != f.view_id {
        return None;
    }
    // 占有を求めた計算では、占有を取れず論理サイズで代用した分も但し書きの理由になる（#1481）。
    // 通常の計算は従来どおり `is_partial` だけ。
    let partial = if f.on_disk {
        f.totals.is_partial() || f.totals.alloc_unknown > 0
    } else {
        f.totals.is_partial()
    };
    let allocated = f
        .on_disk
        .then_some((f.totals.allocated, f.totals.deduped_links));
    Some((
        f.totals.bytes,
        f.running,
        partial,
        f.mask.clone(),
        allocated,
    ))
}

/// セグメント 1 個をローカライズ文字列へ変換する（#680）。
fn render_segment(segment: &StatusSegment) -> String {
    match *segment {
        StatusSegment::Items { visible } => crate::fl!("status-items", count = visible),
        StatusSegment::ItemsFiltered { visible, total } => {
            crate::fl!("status-items-filtered", visible = visible, total = total)
        }
        StatusSegment::Selection { count, size } => {
            crate::fl!("status-selection", count = count, size = format_size(size))
        }
        StatusSegment::SelectionSimple { count } => {
            crate::fl!("status-selection-simple", count = count)
        }
        // 走査中は「計算中」を出しつつ、その時点までの合計も見せる（大きいフォルダーで
        // 進んでいることが分かる唯一の手掛かり）。不完全な結果は必ずその旨を添える——
        // 但し書き無しで小さい数字を出すと、読めなかった枝ごと数えた値に見える。
        StatusSegment::FolderSize {
            size,
            computing,
            partial,
            ref mask,
            allocated,
        } => {
            let size = match allocated {
                None => format_size(size),
                // 占有（#1481）は論理サイズの文字列へ括って添え、下の出し分け（マスク・計算中・
                // 但し書き）はそのまま使う。キーの組み合わせを増やさない。
                Some((allocated, 0)) => crate::fl!(
                    "folder-size-with-allocated",
                    size = format_size(size),
                    allocated = format_size(allocated)
                ),
                Some((allocated, links)) => crate::fl!(
                    "folder-size-with-allocated-dedup",
                    size = format_size(size),
                    allocated = format_size(allocated),
                    links = links
                ),
            };
            match (mask, computing, partial) {
                // マスク付きは但し書きより優先する専用文言（#2229）。「一部読み取れず」は
                // マスク付きの文言のほうへ添える——両方成立するとき、マスクの事実を落として
                // はならない（一部読み取れなかった分もマスクの絞り込みを通した上での話）。
                (Some(mask), true, _) => crate::fl!(
                    "status-folder-size-masked-computing",
                    size = size,
                    mask = crate::domain::suspicious_name::display_safe(mask).into_owned()
                ),
                (Some(mask), false, true) => crate::fl!(
                    "status-folder-size-masked-partial",
                    size = size,
                    mask = crate::domain::suspicious_name::display_safe(mask).into_owned()
                ),
                (Some(mask), false, false) => crate::fl!(
                    "status-folder-size-masked",
                    size = size,
                    mask = crate::domain::suspicious_name::display_safe(mask).into_owned()
                ),
                (None, true, _) => crate::fl!("status-folder-size-computing", size = size),
                (None, false, true) => crate::fl!("status-folder-size-partial", size = size),
                (None, false, false) => crate::fl!("status-folder-size", size = size),
            }
        }
        // 文言はドライブバー（#881）と共有する単一ソースから作る。
        StatusSegment::Disk { free, total } => format_disk_free_total(free, total),
        StatusSegment::AutoUpdatePaused => crate::fl!("status-auto-update-paused"),
        StatusSegment::NavSync => crate::fl!("status-nav-sync"),
        StatusSegment::TreeLocked => crate::fl!("status-tree-locked"),
        StatusSegment::HeldFilter { ref query, scoped } => {
            if scoped {
                crate::fl!("status-held-filter-scoped", query = query.clone())
            } else {
                crate::fl!("status-held-filter", query = query.clone())
            }
        }
    }
}

/// セグメント列を区切り付きで 1 本の文字列へ合成する（#680）。
fn compose_status_text(segments: &[StatusSegment]) -> String {
    segments
        .iter()
        .map(render_segment)
        .collect::<Vec<_>>()
        .join(STATUS_SEGMENT_SEP)
}

pub struct StatusUiController;

// テストから Part 0 への書き込みを観測する口（#2315）。状態バーは具象型 `StatusBar` で差し替え
// られないため、`update_status_info` が組み立てて書こうとした最後の文字列をここへ残す。合成
// （`status_part0_text`）だけを見るテストでは「書き直しを呼んだか」が検出できない。
#[cfg(test)]
thread_local! {
    static LAST_PART0_WRITE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// [`LAST_PART0_WRITE`] を取り出して空にする。
#[cfg(test)]
pub(crate) fn take_last_part0_write() -> Option<String> {
    LAST_PART0_WRITE.with(|w| w.borrow_mut().take())
}

impl StatusUiController {
    pub fn update_ui_state(state: &mut WindowState) {
        // 汎用 UI 更新経路。バックグラウンドのファイル操作完了等で走る自動 refresh も
        // ここを通るため、アドレスバー編集中は上書きしない (force=false) (#531)。
        StatusUiController::refresh_address_drive_bar(state, false);
        StatusUiController::update_status_bar(state);
    }

    /// アドレスバー文字列とドライブバー選択をアクティブペインの現在パスへ同期する。
    /// URL 追従要素として [`AddressBarPanel`] からも呼ばれる。
    ///
    /// `force` が `false` のときは、ユーザーがアドレスバーに別パスを入力中
    /// （コンボボックスのエディット部にフォーカス）なら更新をスキップする。これは
    /// バックグラウンドのファイル操作完了等で走る自動 refresh が入力を上書きするのを
    /// 防ぐためで、汎用経路 [`Self::update_ui_state`] から `false` で呼ばれる (#531)。
    /// URL が実際に変わったときだけ発火する [`AddressBarPanel`]（Push/Back/Forward の
    /// ナビゲーション完了）からは `true` で呼ばれ、入力中フォーカスでも表示名・ドライブバーを
    /// 確実に同期する。
    ///
    /// [`AddressBarPanel`]: crate::presentation::panels::AddressBarPanel
    pub fn refresh_address_drive_bar(state: &mut WindowState, force: bool) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        // フィルター/コマンド/検索モード（Omnibar #644 / #42 / #649）中は COMBOBOX が照合語入力を
        // 保持している。現在パスを書き込むと照合語を上書きしてしまうため（#531 と同型）、force に
        // 関わらず抑止する。Command も force=true の同期経路（streaming 初回バッチ等）でクエリが
        // 上書きされ得る。判定は OmnibarMode 側の単一定義へ寄せる（#676）。
        if !state.ui.ui_components.omnibar_mode.allows_path_refresh() {
            return;
        }

        // パンくずのセグメント列と COMBOBOX の文字は同じ 1 か所で決める（#2415）。別々に
        // 組むと Shell の場所で COMBOBOX だけが表示名になり、見えているパンくずは解析名の
        // まま食い違った。タグ名（#1318）・Shell の表示名・既知フォルダー名（#2429。タブ名と
        // 同じ表で、I/O しない）の載せ直しもこの中。
        let shell_fs = &state.services.shell_fs;
        let crate::presentation::breadcrumb::AddressBarView {
            segments,
            text: display_name,
        } = crate::presentation::breadcrumb::address_bar_view(
            pane.get_current_path(),
            state.ui.tags.store().map(|s| s.as_ref()),
            |parsing_name| shell_fs.get_display_name(std::path::Path::new(parsing_name)),
            crate::infrastructure::known_folder_names::localized_name,
        );
        // パンくずは入力を持たないため、編集中フォーカスによるスキップ（下の force 判定）の
        // 対象外で、常に現在パスへ追従させる（#676）。
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.set_segments(segments);
        }
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };

        // Update Address Bar
        if let Some(ab) = &state.ui.ui_components.address_bar {
            if !force {
                let ab_hwnd = ab.get_handle();
                let is_editing = unsafe {
                    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
                    use windows::Win32::UI::WindowsAndMessaging::IsChild;
                    let focus = GetFocus();
                    ab_hwnd == focus || IsChild(ab_hwnd, focus).as_bool()
                };
                if is_editing {
                    return;
                }
            }

            let path = pane.get_current_path();

            ab.set_path(&display_name);
            // 書いた文字と場所を対で控える（#2420）。表示名は from_string で戻らないため、
            // 文字を変えない Enter はこの控えで場所へ戻す。
            let origin = (display_name.clone(), path.clone());

            // Synch drive bar
            // canonical URL ではなくネイティブパス（C:\...）を渡す。
            // select_drive_from_path は Path::components() の Prefix::Disk から
            // ドライブを判定するため、file:///C:/ ではドライブを検出できない。
            if let Some(tb) = &state.ui.ui_components.toolbar
                && let Some(db) = tb.get_drive_bar()
            {
                db.select_drive_from_path(&path.address_bar_path());
            }
            state.ui.ui_components.address_text_origin = Some(origin);
        }
    }

    /// ドライブバー（コンボ）の項目を現在の `list_drives()` で作り直し、現在パスのドライブを
    /// 選択し直す。`build_tree_roots` と同様にドライブバーも起動時静的投入のため、デバイス
    /// ホットプラグ（#661）で `WM_DEVICECHANGE` を受けたときにここで再構築する。項目差し替え
    /// 後の選択は `select_drive_from_path` に委ねる（`refresh_address_drive_bar` と同じ経路）。
    pub fn refresh_drive_bar_items(state: &mut WindowState) {
        let Ok(drives) = state.services.file_system.list_drives() else {
            return;
        };
        let path = state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
            .active_tab()
            .navigator
            .get_current_path()
            .address_bar_path();
        if let Some(tb) = &state.ui.ui_components.toolbar
            && let Some(db) = tb.get_drive_bar()
        {
            db.clear_drives();
            for d in &drives {
                db.add_drive(d);
            }
            // 現在パスのドライブを選択し直す。
            db.select_drive_from_path(&path);
            // 現在パスがディスク配下でない（ホーム/セクション/クラウド等）場合や、選択中だった
            // ドライブが取り外された場合、CB_RESETCONTENT で外れた選択が空表示のまま残る。
            // 既定として C:（無ければ先頭）へ戻す（#661）。
            if db.get_selected_drive().is_none() {
                db.select_drive_from_path("C:\\");
                if db.get_selected_drive().is_none() && !drives.is_empty() {
                    db.set_cur_sel(0);
                }
            }
        }
    }

    pub fn update_status_bar(state: &mut WindowState) {
        // ディスク空き容量の問い合わせはここでだけ起こす（#680）。選択が動くたびではなく、
        // ナビゲーション・ファイル操作完了などこの経路を通る節目に限る。問い合わせ自体は
        // 背景スレッドで走り（#1192）、`update_status_info` はその時点の値を読むだけ。
        StatusUiController::refresh_disk_space(state);

        // Part 0: 件数 / 選択 / ディスク空き容量（または処理中）。
        StatusUiController::update_status_info(state);

        // Part 1: クラウドサービス接続アイコン（オーナードロー）
        if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
            icons.update_state(&state.services);
        }

        // コマンドバーのボタン可否（#677）。ナビゲーション・ファイル操作の完了など、
        // 状態が動いた後の再描画点は事実上ここへ集まっているため、可否もここで追随させる。
        // 選択の変化とツリーへのフォーカス移動だけはこの経路を通らないので、リストから
        // `ILVN_COMMAND_TARGET_CHANGED`、ツリーから `ILVN_GOT_FOCUS` を受けた側でも
        // `update_command_states` を直接呼ぶ。
        StatusUiController::update_command_states(state);
    }

    /// アクティブペインの現在パスのディスク空き容量を**背景スレッドで**取り直す（#680 / #1192）。
    /// ローカルドライブ配下でなければ表示ごと捨てる（UNC/クラウド/疑似 FS では容量を出さない）。
    ///
    /// **UI スレッドはここで一切待たない。** `GetDiskFreeSpaceExW` はコールドなマップネット
    /// ワークドライブで実測 5.8 秒かかり、同期で呼ぶとその間アプリが固まる（#1192）。結果は
    /// [`AppMessage::DiskSpaceProbed`] として戻り、[`Self::handle_disk_space_probed`] が表示へ載せる。
    fn refresh_disk_space(state: &mut WindowState) {
        let query = StatusUiController::disk_query_path(state);
        let hwnd_raw = state.ui.main_window.map(|h| h.0 as isize).unwrap_or(0);
        disk_space::refresh_with(&mut state.ui.disk_space, query, move |ticket| {
            let path = ticket.query().to_path_buf();
            let notify_path = path.clone();
            spawn_disk_free_total(path, move |value| {
                // 先に印を下ろす。UI が結果を受けて次の問い合わせを起こせるようにしてから通知する。
                drop(ticket);
                if hwnd_raw != 0 {
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::DiskSpaceProbed {
                            query: notify_path,
                            value,
                        },
                    );
                }
            });
        });
    }

    /// アクティブペインの現在パスに対するディスク容量の問い合わせ先（#1192）。
    /// 結果を採用してよいかの照合にも使うため、取得と照合で同じ 1 か所から引く。
    fn disk_query_path(state: &WindowState) -> Option<std::path::PathBuf> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| local_disk_query_path(pane.get_current_path()))
    }

    /// 背景問い合わせ（#1192）の結果を受け取る。
    ///
    /// **ここから [`Self::refresh_disk_space`] を呼んではならない。** 呼ぶと新しい問い合わせが
    /// 起きて再びここへ戻り、問い合わせが止まらなくなる。表示の更新は Part 0 の再合成だけで足りる。
    ///
    /// インクリメンタルサーチ中に届いても描き直してよい。Part 0 は検索中なら検索表示を合成する
    /// ので（[`Self::status_part0_text`]、#2315）、入力中のクエリ表示は消えない。
    pub fn handle_disk_space_probed(
        state: &mut WindowState,
        query: std::path::PathBuf,
        value: Option<(u64, u64)>,
    ) {
        let current = StatusUiController::disk_query_path(state);
        if disk_space::apply(&mut state.ui.disk_space, &query, value, current.as_deref()) {
            StatusUiController::update_status_info(state);
        }
    }

    /// ステータスバー Part 0（件数 / 選択 / ディスク空き容量）だけを更新する（#680）。
    ///
    /// **項目総数に依存しない処理だけで構成すること。** この関数は選択変更
    /// （`ILVN_COMMAND_TARGET_CHANGED`）から呼ばれ、その通知は矢印キー移動のような
    /// フォーカス移動ごとにも同期送信される。10 万件フォルダーで一覧を全走査したり
    /// `FileItem` を複製したりすると、キー操作のたびに固まる。したがって:
    /// - 件数は `..` の有無を先頭 1 件だけ見て総数から引く（O(1)）。
    /// - 選択集計はビュー側の [`selection_summary`] に委ね、複製せず選択件数ぶんだけ走る。
    /// - ディスク容量は問い合わせず、[`Self::refresh_disk_space`] が更新した値を読むだけ。
    ///
    /// クラウドアイコン（Part 1）の更新も認証状態の問い合わせ（I/O を伴い得る）を含むため
    /// ここには置かず、フル更新 [`Self::update_status_bar`] 側に残す。
    ///
    /// インクリメンタルサーチ中は検索表示を、二段ストロークの 2 打目待ち（#1351）はその表示を、
    /// 処理中（バックグラウンドジョブ）は処理件数を、
    /// 件数より優先して出す（[`Self::status_part0_text`]）。**Part 0 を書くのはここだけ**
    /// （#2315）——サーチ側も直接は書かず、ここを呼ぶ。
    ///
    /// [`selection_summary`]: crate::presentation::components::specs::ItemListViewOperation::selection_summary
    pub fn update_status_info(state: &WindowState) {
        let Some(text) = StatusUiController::status_part0_text(state) else {
            return;
        };
        #[cfg(test)]
        LAST_PART0_WRITE.with(|w| *w.borrow_mut() = Some(text.clone()));
        if let Some(sb) = &state.ui.ui_components.status_bar {
            sb.set_text(&text);
        }
    }

    /// Part 0 に出す文字列を**現在のロケールで**組み立てる（#680 / #1667）。表示先が無ければ
    /// 何も書かないが、組み立て自体はここで完結する——書き込みと合成を分けてあるので、
    /// 実 Win32 のステータスバーを持てないテストからも合成の経路を通せる。
    ///
    /// 戻り値の `None` は「出す対象が無い」（アクティブペインが取れない）ことだけを意味する。
    ///
    /// **書き込み先の有無で合成を飛ばさない。** 飛ばすとテストからは常に素通りになり、合成を
    /// 呼んでいるかどうかを外から確かめられなくなる（#1667 の門番が効かなくなる）。実行時に
    /// ステータスバーが無いのはその生成に失敗したときだけで、合成の走査量は選択件数ぶん。
    fn status_part0_text(state: &WindowState) -> Option<String> {
        let pane = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())?;

        // インクリメンタルサーチ中は検索表示が最優先（#2315）。Part 0 は選択変更通知・非同期の
        // 完了・言語変更など打鍵と無関係な経路からも書き直されるので、検索中かどうかは書き手
        // ごとに遠慮させず、ここで一度だけ見る。打鍵中の利用者が見たいのはクエリで、処理件数は
        // 検索の終了（最後の検索操作からリセットタイマーの 3 秒）で戻る。
        if state.ui.search_state.is_searching {
            return Some(super::SearchController::search_status_text(state));
        }

        // 二段ストロークの 2 打目待ち（#1351）。タイムアウトを持たないので、待っていることは
        // ここで見せ続ける。検索とは同時に成り立たない（検索中の英字は照合語へ入り、非英字は
        // 検索を終えてからプレフィックスとして受ける）ので、上の分岐との順は結果に影響しない。
        if let Some(pending) = state.ui.pending_prefix.get() {
            return Some(crate::fl!(
                "status-key-prefix-pending",
                keys = crate::presentation::keyboard::binding::parse::display_sequence(
                    pending.chord,
                    None
                )
            ));
        }

        if state.ui.processing_tasks_count > 0 {
            return Some(crate::fl!(
                "status-processing",
                count = state.ui.processing_tasks_count
            ));
        }
        // 自動更新の一時停止（#1375）はウィンドウ全体の状態なので、ペインやタブに依らず出す。
        let auto_update_paused = state.ui.watch.is_paused();

        let mut visible = 0usize;
        let mut filtered = false;
        let mut total = 0usize;
        let mut sel = SelectionSummary::default();
        if let Some(lv) = &pane.active_tab().list_view {
            // 単一ソース化 (#625): 件数はモデルから引く（`..` を除く）。`..` があれば必ず先頭
            // なので、総数から先頭分だけ差し引けば全走査は要らない（O(1)）。
            let n = lv.get_item_count().max(0) as usize;
            let has_parent = lv
                .item_at(0)
                .map(|it| it.file_type == FileType::ParentDir)
                .unwrap_or(false);
            visible = n.saturating_sub(has_parent as usize);
            // 即時フィルター有効時は「N / M 件」を出す（#642）。N=可視, M=全件（`..` 除く）。
            filtered = lv.filter_active();
            total = lv.total_item_count();
            sel = lv.selection_summary();
        }

        let folder_size = folder_size_segment(state);
        // 保持フィルター（#1347）はタブ単位。アクティブタブが保持していれば件数の直後に出す。
        // 「操作にも適用」（#2229）は**実際に操作へ渡るマスクがあるか**で出す——設定値だけで
        // 判定すると、`content:` だけのように条件が残らない保持語（`held_scope_mask` が `None`
        // へ落とす）でも印が出て、マスク無しで動く操作の範囲を誤認させる。判定は転送・フォルダー
        // サイズと同じ `held_scope_mask` を共有する。保持中のときだけ読む（設定の load を払う）。
        let held = OmnibarController::active_held_filter(state)
            .map(|query| (query, OmnibarController::held_scope_mask(state).is_some()));

        let mut segments = build_status_segments(
            visible,
            filtered,
            total,
            sel,
            folder_size,
            state.ui.disk_space.value,
            auto_update_paused,
            held,
        );
        push_nav_sync_segment(&mut segments, state.ui.nav_sync.is_some());
        push_tree_lock_segment(
            &mut segments,
            TreeController::is_locked(state) && state.ui.layout_state.show_tree_view,
        );
        Some(compose_status_text(&segments))
    }

    /// アクティブペインの状態からコマンドバーのボタン可否を更新する（#677）。
    pub fn update_command_states(state: &mut WindowState) {
        let context = StatusUiController::command_context(state);
        if let Some(tb) = &mut state.ui.ui_components.toolbar {
            tb.set_command_context(context);
        }
    }

    /// コマンドの実行可否の判定材料を集める。
    ///
    /// 「操作対象があるか」は `FileOperationController::get_selected_items` と**同じ規則**で数える。
    /// あれはフォーカスがツリーにあるときツリーのノードを対象にするので、ここでリストだけを
    /// 見るとボタンが「押せないのにメニューからは実行できる」状態になる。パスや名前は要らない
    /// ため、有無の判定だけで済ませる。`..` にフォーカスがあるときだけは意図的にずらす
    /// （真のまま。理由は [`CommandContext`] のドキュメント、#1274）。
    ///
    /// トグル項目の現在状態（#1266）は**埋めない**（`false` のまま）。この関数は選択行が動く
    /// たびに呼ばれる（`update_command_states`）ので、config 読み取りを伴う解決をここへ入れる
    /// と矢印キー 1 打ごとに UI スレッドでファイル I/O が走る。チェック表示が要るメニューは
    /// [`menu_command_context`](Self::menu_command_context) を使う。
    pub(crate) fn command_context(state: &WindowState) -> CommandContext {
        let Some(pane) = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
        else {
            return CommandContext::default();
        };
        let list_view = pane.active_tab().list_view.as_ref();

        let has_target = match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                TreeController::get_tree_selected_path_with_name(state).is_some()
            }
            // チェック集合が空ならフォーカス行が対象になる（`Pane::get_selected_items`）。
            FocusedPane::ListView => list_view
                .is_some_and(|lv| lv.has_any_checked() || lv.get_focused_item_index().is_some()),
        };
        let writable = pane.get_current_fs().as_writable().is_some();

        CommandContext {
            has_target,
            has_items: list_view.is_some_and(|lv| lv.get_item_count() > 0),
            // 一覧の選択でしか意味を持たないコマンド（#1412）の材料。
            list_focused: state.ui.layout_state.last_focused_pane == FocusedPane::ListView,
            // 宛先が 1 つに定まるときだけ意味を持つコマンド（選択フォルダーへ貼り付け, #1501）
            // の材料。フォーカスの所在は見ない（`list_focused` と併せて判定するのは述語の側）。
            single_folder_target: pane.single_selected_folder().is_some(),
            // 新規フォルダーはアクティブペインのカレントへ作るため、その FS の書き込み可否で決まる
            // （アーカイブ等の読み取り専用 FS では作れない）。
            writable,
            // 対象そのものを書き換えるコマンド（削除 / 名前の変更 …）の可否（#1328）。対象の FS は
            // **フォーカスがどちらにあるか**で決まるため、カレントと一致すると言い切れるときだけ
            // `writable` を流す。
            //
            // - コンテンツペイン: 対象は今表示している一覧の項目なので、その FS はカレントの FS。
            // - ツリー: 対象はツリーのノードで、アクティブペインとは別の場所を指しうる（ローカルを
            //   開いたままクラウドのノードを消す等）。ノードの FS は `Navigator::resolve_fs` でしか
            //   引けず、`&mut` を要するうえアーカイブなら実体を開きにいく——ここは選択が動くたびに
            //   通るホットパス（#1266）なので入れられない。真のまま通し、実際に書く FS での判定は
            //   実行側の最後の砦（`FileOperationController::writable_or_warn`）に任せる。
            target_writable: match state.ui.layout_state.last_focused_pane {
                FocusedPane::ListView => writable,
                FocusedPane::TreeView => true,
            },
            // 横断集約一覧（#1644）と Shell 一覧（#2408）。項目の FS はカレント（読み取り専用の
            // セクション疑似 FS／`ShellFileSystem`）ではないので、`target_writable` が偽でも
            // 移動・削除できる。ツリーと同じ「一致が確定しないときは真のまま通す」扱いにする
            // ための材料で、判定はパスの形だけを見る。述語は転送の出所解決と同じ 1 か所。
            rows_resolve_own_fs: FileOperationController::rows_resolve_own_fs(
                pane.get_current_path(),
            ),
            // そのうち Shell 一覧だけ（#2414）。改名・引き上げを開く材料。述語は実行側の分岐と同じ。
            shell_listing: FileOperationController::is_shell_listing(pane.get_current_path()),
            // 同期フォルダーのルート（#2449）。門番と同じ述語を呼び、規則を 2 か所に持たない。
            // 構造とパスの形だけを見るので FS は引かない（ホットパス, #1266）。
            synced_root_target: FileOperationController::synced_root_selection(state),
            // ツリーの改名できない疑似ノード（#2461）。改名の合流点の拒否と同じ述語を呼ぶ。
            // 構造とパスの形だけを見るので FS は引かない（ホットパス, #1266）。
            unrenamable_tree_target: FileOperationController::unrenamable_tree_selection(state),
            has_parent: pane.get_current_path().parent().is_some(),
            // 貼り付け（#873）の可否。クリップボードを開かない軽量な形式問い合わせなので、
            // メニューを開くたび・`WM_CLIPBOARDUPDATE` のたびに取り直してよい。
            clipboard_has_files: crate::presentation::itemviews::clipboard::clipboard_has_files(),
            // スマートペースト（#1367）の材料。同じく開かない形式問い合わせ。
            clipboard_has_content:
                crate::presentation::itemviews::clipboard::clipboard_has_pastable_content(),
            // クリップボード履歴（#1433）に 1 世代以上ある。
            clipboard_history_nonempty: !state.ui.clipboard.history().is_empty(),
            // 実体を持たない合成ビュー（検索 #482 / タグ集約 #1318）は宛先を持たない。検索は
            // 書き込み可否が base FS 由来で `writable == true` になるため、これが無いと
            // 素通しする。`handle_clipboard_paste` の拒否条件と同じ述語を見る。
            has_real_dest: !pane.get_current_path().is_synthetic_view(),
            // 復元・全復元（#1326）はごみ箱を開いているときだけ意味を持つ。パスの形だけを
            // 見る判定なので、選択が動くたびに通るここへ入れても FS には触らない。
            in_recycle_bin: pane.get_current_path().is_recycle_bin(),
            // 検索結果からの複製（#2261）。ごみ箱を基点にした検索は除く——複製先が導けず
            // （`search_hit_parent` が `None`）、有効にしても実行側のトースト止まりになる。
            // 判定はパスの形だけを見る（`VirtualPath::Search` / `is_recycle_bin`）ので、
            // 選択が動くたびに通るここへ入れても FS には触らない。
            in_search_view: matches!(pane.get_current_path(), VirtualPath::Search { .. })
                && !pane.get_current_path().is_recycle_bin(),
            // ショートカット作成（#882）の生成先になれるのはローカルの実体フォルダーだけ。
            // 判定は実行時・コンテキストメニューと同じ 1 か所（`local_physical_dest_ok`）へ委ねる。
            local_dest: FileOperationController::local_physical_dest_ok(
                state,
                state.ui.pane_manager.active_pane_index(),
            ),
            // ドライブの安全な取り外し（#1495）。ローカルの物理パスのドライブ文字が、背景で
            // 取り外し可能と判定済みか。判定の I/O はここでは走らず、キャッシュを読むだけ。
            drive_ejectable: match pane.get_current_path() {
                VirtualPath::Physical(p) => {
                    crate::application::removable_drives::drive_letter_of_path(p)
                        .is_some_and(crate::application::removable_drives::is_ejectable_drive)
                }
                _ => false,
            },
            // マウント解除（#1414）。カレントのドライブ文字が `subst` で張られたものか。
            // `QueryDosDeviceW` は I/O をしない（カーネルの名前空間を引くだけ）ので UI スレッドで払える。
            drive_is_subst: match pane.get_current_path() {
                VirtualPath::Physical(p) => {
                    crate::application::removable_drives::drive_letter_of_path(p).is_some_and(|c| {
                        crate::infrastructure::dos_device::subst_target(c).is_some()
                    })
                }
                _ => false,
            },
            // ネットワークドライブの切断（#1378）。カレントのドライブ文字が接続中、または永続割り当ての
            // 未接続か。`WNetGetConnectionW` は接続情報を引くだけ（実測は `network_drive::drive_connection` の doc）。
            drive_is_network: match pane.get_current_path() {
                VirtualPath::Physical(p) => {
                    crate::application::removable_drives::drive_letter_of_path(p).is_some_and(|c| {
                        crate::infrastructure::network_drive::drive_connection(c).is_network()
                    })
                }
                _ => false,
            },
            // 履歴の戻る / 進む（#900）はタブごとの Navigator が持つ。ペインではなく
            // アクティブタブを見る（タブを切り替えれば履歴も切り替わる）。
            can_go_back: pane.active_tab().navigator.can_go_back(),
            can_go_forward: pane.active_tab().navigator.can_go_forward(),
            // ツリー表示中（#1468）。**トグルの現在状態だが、ここで埋める。** 他のトグルと
            // 違って `enabled` の述語（`is_tree_visible`）としても使われており、既定の `false`
            // を残すと `tree-reveal-current` / `tree-collapse-all` / `tree-collapse-others` が
            // コマンドパレットの候補から丸ごと消える（パレットは `palette_candidates` で
            // `(c.enabled)(ctx)` を見る）。**ツリーが行で埋まって余白メニューが開けないときは
            // パレットが唯一の到達経路**なので、消えると届く道が 1 つも無くなる。
            // ホットパスへ入れて安全なのは `LayoutState` の bool を 1 つ読むだけだからで、
            // config も FS も触らない。
            tree_visible: state.ui.layout_state.show_tree_view,
            // ツリー選択のロック（#1898）。余白メニューのチェック表示を `command_context` から
            // 引くのでここで埋める。bool を 1 つ読むだけで I/O は無い。
            tree_locked: TreeController::is_locked(state),
            // サイドペインが開いている（#2611）。`tree_visible` と同じく `enabled` の述語
            // （`switch-side-pane-tab`）が見るので、ここで埋めないとパレットに一度も出ない。
            side_pane_open: state.ui.layout_state.preview_visible,
            // ここから下は純粋にチェック表示だけのトグル（#1266）。`enabled` の述語が見ないので
            // 既定のまま残す（上のコメントの理由）。アイコンサイズ段（#883）とグループ表示の
            // 基準（#880）も同じ扱い。
            toolbar_visible: false,
            folder_bar_visible: false,
            status_bar_visible: false,
            dual_pane: false,
            grid_view: false,
            icon_size: Default::default(),
            group_role: None,
            sort: None,
            show_hidden: false,
            flattened: false,
            preview_visible: false,
            info_pane_visible: false,
            preview_floating: false,
            preview_window_topmost: false,
            auto_update_paused: false,
            nav_sync_on: false,
            global_hide_suspended: false,
            filter_held: false,
            held_filter_scoped: false,
        }
    }

    /// メニュー用の文脈。[`command_context`](Self::command_context) に、トグル項目の現在状態
    /// （#1266）を足して返す。`WM_INITMENUPOPUP` から呼ぶ。
    ///
    /// 状態は**それぞれの持ち主から毎回引き直す**（ツリー / プレビューはウィンドウ、表示モードは
    /// アクティブペインのビュー、隠しファイルはカレントフォルダーの解決値）。メニューを開くたびに
    /// ここを通るので、ペイン / タブ / フォルダーを切り替えてもチェック表示が取り残されない。
    /// 隠しファイルの解決は config 読み取りを伴うが、メニューを開く頻度なら払ってよい。
    pub(crate) fn menu_command_context(state: &WindowState) -> CommandContext {
        let list_view = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|p| p.active_tab().list_view.as_ref());
        CommandContext {
            // ツリー表示中は土台の `command_context` が既に埋めている（#1468）。ここで
            // 書き直すと、有効条件として使われる値の出どころが 2 か所へ割れる。
            // ツールバー / ステータスバー（#1505）。ツリーと同じウィンドウ全体の状態で、
            // 読み取りに FS も config も触らない。
            toolbar_visible: state.ui.layout_state.show_toolbar,
            folder_bar_visible: state.ui.layout_state.show_folder_bar,
            status_bar_visible: state.ui.layout_state.show_status_bar,
            // 表示モードはアクティブペインのアクティブタブのビューが持つ（#535）。ビュー未初期化
            // （タブ生成直後）は詳細扱い＝チェック無しにする。
            grid_view: list_view.and_then(|lv| lv.view_mode()) == Some(ViewMode::Grid),
            // アイコンサイズ段（#883）もアクティブペインのビューが持つ。表示モードと独立に保持
            // されるので、詳細表示中でも「次にグリッドにしたときのサイズ」にチェックが付く。
            icon_size: ViewSettingsController::current_icon_size(state),
            // グループ表示の基準（#880）もアクティブペインのビューが持つ。config ではなくビューの
            // 実状態から引く（切替直後にチェックが付かない、を防ぐ）。
            group_role: ViewSettingsController::current_group_role(state),
            sort: ViewSettingsController::current_sort(state),
            // 隠しファイル表示はフォルダー単位（#835）。トグルの反転元と同じ読み取りを使う。
            show_hidden: ViewSettingsController::current_show_hidden(state),
            // サブフォルダー平坦化（#1424）。アクティブペインの現在パスが flatten 検索かを
            // パスの形だけで判定する（I/O なし）。
            flattened: state
                .ui
                .pane_manager
                .panes
                .get(state.ui.pane_manager.active_pane_index())
                .is_some_and(|p| p.get_current_path().is_flattened_search()),
            // サイドペインは一つの器を二つのコマンドが開閉する（#1507）。チェックは「開いていて、
            // かつそのタブを映している」側だけに付ける。
            preview_visible: state.ui.layout_state.preview_visible
                && state.ui.layout_state.side_pane_tab == SidePaneTab::Preview,
            info_pane_visible: state.ui.layout_state.preview_visible
                && state.ui.layout_state.side_pane_tab == SidePaneTab::Details,
            preview_floating: state.ui.layout_state.preview_floating,
            preview_window_topmost: state.ui.layout_state.preview_window_topmost,
            // 自動更新の一時停止（#1375）。ウィンドウ全体の状態で、読み取りに FS も config も
            // 触らない（ホットパスの `command_context` へ入れても安全ではあるが、他のトグルと
            // 同じくメニューを開くときだけ埋める）。
            auto_update_paused: state.ui.watch.is_paused(),
            // 継続的パス同期（#1432）。ウィンドウ全体の状態で、読み取りに FS も config も触らない。
            nav_sync_on: state.ui.nav_sync.is_some(),
            // 常時非表示パターンの一時解除（#1457）。自動更新の一時停止と同じくウィンドウ全体の
            // 状態で、読み取りに FS も config も触らない。
            global_hide_suspended: state.ui.global_hide.is_suspended(),
            // 即時フィルターの保持（#1347）。アクティブタブが持つ照合語の有無だけを見るので、
            // config も FS も触らない。
            filter_held: OmnibarController::active_held_filter(state).is_some(),
            // 保持フィルターを操作にも適用する設定（#2229）。config から読む
            // （隠しファイル表示と同じく、メニューを開く頻度なら読み取りコストを払ってよい）。
            held_filter_scoped: state
                .services
                .config_repository
                .as_ref()
                .is_some_and(|repo| repo.load().held_filter_scopes_operations()),
            // ペイン分割（#1496）。ツリー / ツールバーと同じウィンドウ全体の状態で、実体
            // （`PaneManager::panes` の枚数）から引く。`LayoutState` には持たせていないので、
            // 保存値ではなく今のペインそのものを数える。
            dual_pane: state.ui.pane_manager.panes.len() >= 2,
            ..Self::command_context(state)
        }
    }

    /// コマンドバーの「…」オーバーフローメニューを `(x, y)`（画面座標）へ出す（#677）。
    ///
    /// 選ばれた項目は `WM_COMMAND` としてメインウィンドウへ送り、メニューバーやコマンド
    /// パレットと同じディスパッチへ合流させる（`TPM_RETURNCMD` は自動送出しないため）。
    ///
    /// `WindowState` を引数に取らないのは、ポップアップのモーダルループを跨いで排他参照を
    /// 生かせないため（#1725）。借用の区間割りは [`popup_host::with_state`] が持つ。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn show_command_overflow(window: HWND, x: i32, y: i32) {
        use crate::presentation::components::menu_builder::MenuBuilder;
        use crate::presentation::components::toolbar::commands;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let items = state.ui.ui_components.toolbar.as_ref()?.overflow_items();
                    // ユーザー定義コマンド（名指し帯、#2604）は**開いた時点の表で**エイリアスへ
                    // 解決して持ち越す。メニューのモーダルループは別窓のメッセージも回すので、
                    // 開いている間に別窓の設定変更が実効表を作り直すと、同じ slot が別の
                    // エイリアスを指しうる（ジェスチャの `posted_form` と同じ理由、#1409）。
                    let aliases: Vec<(usize, String)> = items
                        .iter()
                        .filter_map(|item| match *item {
                            commands::OverflowItem::Command { id, .. } => {
                                crate::presentation::keyboard::binding::user_command_alias(id)
                                    .map(|alias| (id, alias))
                            }
                            commands::OverflowItem::Separator => None,
                        })
                        .collect();
                    let mut menu = MenuBuilder::new_popup().ok()?.with_style(
                        crate::presentation::components::popup_menu::MenuPopupStyle::from_theme(
                            &state.ui.theme_state.theme,
                        ),
                    );
                    for item in items {
                        menu = match item {
                            commands::OverflowItem::Separator => menu.add_separator(),
                            commands::OverflowItem::Command { id, enabled } => {
                                let text = commands::display_name(id);
                                if enabled {
                                    menu.add_item(id, &text)
                                } else {
                                    menu.add_disabled_item(id, &text)
                                }
                            }
                        };
                    }
                    Some(PopupRequest::new(menu, window, (x, y)).with_data(aliases))
                },
                |_state, cmd, aliases| {
                    let alias = aliases
                        .into_iter()
                        .find(|(id, _)| *id == cmd)
                        .map(|(_, alias)| alias);
                    move || match alias {
                        Some(alias) => {
                            use crate::presentation::windows::main_window::app_message::{
                                AppMessage, post_app_message,
                            };
                            post_app_message(window, AppMessage::RunUserCommandAlias { alias });
                        }
                        None => popup_host::forward_as_command(window, cmd),
                    }
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::roles_updater::ViewId;
    use crate::domain::FileItem;
    use crate::presentation::components::specs::TreeViewOperation;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, create_test_state_with_fs, push_second_pane,
    };
    use crate::tests::mocks::{
        MockAddressBar, MockDriveBar, MockFileSystem, MockToolbar, MockTreeView,
    };
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use windows::Win32::Foundation::HWND;

    /// ツリーに選択済みノードがあり、リスト側には操作対象が無い状態を作る。
    /// リストは `create_test_state` の時点で未生成（`list_view` が `None`）なので、
    /// `has_target` はフォーカスの所在だけで決まる。
    fn with_selected_tree_node(state: &mut WindowState) -> Arc<Mutex<Vec<CommandContext>>> {
        let tv = MockTreeView::new(vec![FileItem::new(
            "test".to_string(),
            PathBuf::from("C:\\test"),
            crate::domain::file_system::FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::from_physical(PathBuf::from("C:\\test")));

        let toolbar = MockToolbar::new();
        let contexts = toolbar.contexts.clone();
        state.ui.ui_components.toolbar = Some(Box::new(toolbar));
        contexts
    }

    /// サイドペインのチェックは「開いていて、そのタブを映している」側だけに付く（#1507）。
    /// 閉じていれば両方外れ、詳細タブなら詳細だけ、プレビュータブならプレビューだけが付く。
    #[test]
    fn the_side_pane_check_follows_the_tab_it_shows() {
        let mut state = create_test_state();
        let ctx = |s: &WindowState| {
            let c = StatusUiController::menu_command_context(s);
            (c.preview_visible, c.info_pane_visible)
        };

        state.ui.layout_state.preview_visible = false;
        state.ui.layout_state.side_pane_tab = SidePaneTab::Details;
        assert_eq!(ctx(&state), (false, false), "閉じていればどちらも外れる");

        state.ui.layout_state.preview_visible = true;
        assert_eq!(ctx(&state), (false, true));

        state.ui.layout_state.side_pane_tab = SidePaneTab::Preview;
        assert_eq!(ctx(&state), (true, false));
    }

    /// **チェック表示にしか使わない**トグル状態（#1266）を運ぶのはメニュー用の文脈だけで、
    /// 選択のたびに走る `command_context` は埋めないこと。
    ///
    /// 隠しファイルの解決は config 読み取りを伴うため、ホットパスへ混ざると矢印キー 1 打ごとに
    /// UI スレッドでファイル I/O が走る。「メニューでは付く」ことと「ホットパスでは取らない」
    /// ことは同時に固定しないと、どちらか一方だけの実装へ戻ってしまう。
    ///
    /// **`tree_visible` は対象外**（#1468）。あれは `enabled` の述語としても使われるため、
    /// ホットパス側でも埋める——固定していたせいでツリーのコマンドがコマンドパレットから
    /// 消えていた。境界は「config / FS を読むか」であって「トグルかどうか」ではない。
    /// ツリー側の固定は `command_context_reports_whether_the_tree_is_visible` が持つ。
    #[test]
    fn only_the_menu_context_carries_check_only_toggle_states() {
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = true;

        let hot = StatusUiController::command_context(&state);
        assert!(
            !hot.preview_visible,
            "選択のたびに走る文脈はチェック専用のトグル状態を埋めない"
        );

        let menu = StatusUiController::menu_command_context(&state);
        assert!(
            menu.preview_visible,
            "メニュー用の文脈は現在のトグル状態を運ぶ"
        );
        assert_eq!(
            menu.has_parent, hot.has_parent,
            "実行可否の判定材料は両者で同じ（menu 側は command_context を土台にする）"
        );
    }

    /// ツールバー / ステータスバーの表示状態がメニュー用の文脈へ載ること（#1505）。
    ///
    /// **両方の向きを見る。** 既定が ON なので「ON のときに true」だけを見ると、埋め忘れて
    /// `true` を書き置いた実装が緑のまま通る（`view_toggles_check_only_their_own_state` は
    /// 手で組んだ ctx を見るので、この配線は覆わない）。ホットパス側はどちらの向きでも
    /// `false` のままであることも併せて固定する。
    #[test]
    fn the_menu_context_carries_the_bar_visibility_both_ways() {
        for on in [true, false] {
            let mut state = create_test_state();
            state.ui.layout_state.show_toolbar = on;
            state.ui.layout_state.show_status_bar = on;

            let hot = StatusUiController::command_context(&state);
            assert!(
                !hot.toolbar_visible && !hot.status_bar_visible,
                "on={on}: 選択のたびに走る文脈はトグル状態を埋めない"
            );

            let menu = StatusUiController::menu_command_context(&state);
            assert_eq!(menu.toolbar_visible, on, "on={on}: ツールバーの表示状態");
            assert_eq!(
                menu.status_bar_visible, on,
                "on={on}: ステータスバーの表示状態"
            );
        }
    }

    /// ツリー表示中が文脈へ載ること（#1468）。**ホットパスの `command_context` にも要る。**
    ///
    /// ここが決め打ちの `false` だと、`enabled: is_tree_visible` のコマンドが
    /// コマンドパレットの候補から丸ごと消える——パレットは `command_context` を引き、
    /// `palette_candidates` が `(c.enabled)(ctx)` で候補を絞るため。#1752 の
    /// `tree-reveal-current` / `tree-collapse-all` は起票以来ずっと出ていなかった。
    ///
    /// トグルの現在状態をここで取らないのは config / FS の読み取りを避けるためだが
    /// （`menu_command_context` の役割分担）、これは `LayoutState` の bool を 1 つ読むだけで、
    /// かつ**チェック表示ではなく有効条件**として使われている。
    #[test]
    fn command_context_reports_whether_the_tree_is_visible() {
        let mut state = create_test_state();

        state.ui.layout_state.show_tree_view = true;
        assert!(
            StatusUiController::command_context(&state).tree_visible,
            "ツリー表示中なのに文脈が非表示と言っている"
        );
        assert!(
            StatusUiController::menu_command_context(&state).tree_visible,
            "メニュー用の文脈も同じ（`command_context` を土台にする）"
        );

        state.ui.layout_state.show_tree_view = false;
        assert!(
            !StatusUiController::command_context(&state).tree_visible,
            "ツリー非表示なのに文脈が表示中と言っている"
        );
    }

    /// ツリー表示中なら、ツリーのコマンドがコマンドパレットの候補に出ること（#1468）。
    ///
    /// これが利用者に見えていた症状そのもの——余白メニューは「ツリーが行で埋まると余白が
    /// 無くなる」ため、パレットが唯一の到達経路になる場面がある（#1530 と同型の理由で
    /// レジストリへ登録してある）。**登録しただけでは届かない**ことを見張る。
    ///
    /// 名前で 1 つずつ引かずレジストリを走査するのは、`enabled: is_tree_visible` を持つ
    /// コマンドが増えたときに自動で対象へ入るようにするため。
    #[test]
    fn tree_commands_reach_the_command_palette_while_the_tree_is_shown() {
        use crate::presentation::command_registry::{self, PaletteTarget};

        let mut state = create_test_state();
        state.ui.layout_state.show_tree_view = true;
        let ctx = StatusUiController::command_context(&state);

        // 「ツリー表示中だけ有効」なコマンドを、`tree_visible` **だけ**が違う 2 つの文脈で
        // 選び分ける。実際の文脈（`ctx`）で絞ると、その `tree_visible` が壊れているときに
        // 対象が 0 件になり、検査が空回りしたまま緑になる。
        let mut on = ctx;
        on.tree_visible = true;
        let mut off = ctx;
        off.tree_visible = false;
        let tree_only: Vec<&command_registry::Command> = command_registry::COMMANDS
            .iter()
            .filter(|c| c.in_palette && (c.enabled)(&on) && !(c.enabled)(&off))
            .collect();
        assert!(
            tree_only.len() >= 3,
            "ツリー表示中だけ有効なパレット掲載コマンドを {} 件しか拾えていない",
            tree_only.len()
        );

        for command in tree_only {
            let hits = command_registry::palette_candidates(command.name, &ctx, &[]);
            assert!(
                hits.iter()
                    .any(|e| e.target == PaletteTarget::Builtin(command.id)),
                "'{}' がコマンドパレットの候補に出ない（候補 {} 件）",
                command.name,
                hits.len()
            );
        }
    }

    /// `switch-side-pane-tab`（#2611）は、サイドペインを開いているときホットパスの文脈で
    /// コマンドパレットの候補に出る（閉じていれば出ない）。`side_pane_open` を `command_context`
    /// で埋め忘れると、既定キーの無いこのコマンドは `[keybindings]` 以外から届かなくなる。
    #[test]
    fn switch_side_pane_tab_reaches_the_palette_only_while_the_pane_is_open() {
        use crate::presentation::command_registry::{self, PaletteTarget};
        use crate::presentation::components::menu::IDM_VIEW_SWITCH_SIDE_PANE_TAB;

        let listed = |state: &WindowState| {
            let ctx = StatusUiController::command_context(state);
            command_registry::palette_candidates("switch-side-pane-tab", &ctx, &[])
                .iter()
                .any(|e| e.target == PaletteTarget::Builtin(IDM_VIEW_SWITCH_SIDE_PANE_TAB))
        };
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = false;
        assert!(!listed(&state), "閉じているときは候補に出ない");
        for tab in [SidePaneTab::Preview, SidePaneTab::Details] {
            state.ui.layout_state.preview_visible = true;
            state.ui.layout_state.side_pane_tab = tab;
            assert!(listed(&state), "開いているとき（{tab:?}）は候補に出る");
        }
    }

    /// ごみ箱を開いているかが文脈へ載ること（#1326）。復元系コマンドの有効条件はこの 1 つに
    /// 乗るので、埋め忘れると「ごみ箱の中でも復元がグレー」になる（直す前と別の意味で
    /// 到達不能になる）。ホットパスの `command_context` とメニュー用の両方で見る。
    #[test]
    fn command_context_reports_whether_the_recycle_bin_is_open() {
        let mut state = create_test_state();
        assert!(
            !StatusUiController::command_context(&state).in_recycle_bin,
            "ローカルフォルダーを開いている状態でごみ箱と判定されている"
        );

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ));

        assert!(StatusUiController::command_context(&state).in_recycle_bin);
        assert!(
            StatusUiController::menu_command_context(&state).in_recycle_bin,
            "メニュー用の文脈もごみ箱を運ぶ（`command_context` を土台にする）"
        );
    }

    /// ペイン分割の状態が**メニュー用の文脈へ**載ること（#1496）。
    ///
    /// 「1 ペイン表示 / 2 ペイン表示」のチェックはこの 1 フィールドから引く。埋め忘れると
    /// 述語は常に `dual_pane == false` を読み、**2 ペインにしてもメニューは 1 ペイン側に
    /// チェックを付け続ける**——コマンドは動くのでビルドもディスパッチ検査も緑のまま、
    /// メニューを開いたときだけ現れる（#1266 と同じ形の穴）。
    ///
    /// ホットパスの `command_context` 側は他のトグルと同じく偽のまま。あちらの値はチェック
    /// 表示に使われないので、選択が動くたびにペインを数える理由が無い。
    #[test]
    fn menu_context_reports_the_pane_split() {
        let mut state = create_test_state();
        assert_eq!(state.ui.pane_manager.panes.len(), 1, "前提は単一ペイン");
        assert!(
            !StatusUiController::menu_command_context(&state).dual_pane,
            "単一ペインでは 2 ペイン側にチェックが付かないこと"
        );

        push_second_pane(&mut state);

        assert!(
            StatusUiController::menu_command_context(&state).dual_pane,
            "2 ペインになったらメニュー用の文脈も 2 ペインを報せること"
        );
        assert!(
            !StatusUiController::command_context(&state).dual_pane,
            "ホットパス側は他のトグルと同じく既定のまま（チェック表示に使わない）"
        );
    }

    /// ごみ箱を基点にした検索結果でも文脈がごみ箱であること（#1586）。
    ///
    /// 検索結果のカレントは `VirtualPath::Search` で、**項目の実体パスは
    /// `C:\$Recycle.Bin\…\$R…`**（#1564 の実測）。項目側からはごみ箱と判定できないため、
    /// ここが偽に戻ると「ごみ箱の中を検索して見つけた項目を戻せない」に逆戻りする。
    #[test]
    fn command_context_reports_the_recycle_bin_for_a_search_over_it() {
        let mut state = create_test_state();
        let bin = VirtualPath::from_shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
        );

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(bin),
                query: Box::new(crate::domain::virtual_path::SearchQuery::new("report")),
            });

        assert!(StatusUiController::command_context(&state).in_recycle_bin);
        assert!(StatusUiController::menu_command_context(&state).in_recycle_bin);

        // 通常フォルダーを基点にした検索結果では偽のまま（緩めすぎていない）。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(VirtualPath::from_physical(std::path::PathBuf::from(
                    r"C:\work",
                ))),
                query: Box::new(crate::domain::virtual_path::SearchQuery::new("report")),
            });
        assert!(!StatusUiController::command_context(&state).in_recycle_bin);
    }

    /// 検索結果（`VirtualPath::Search`）では複製を有効化する材料が立つが、ごみ箱を基点に
    /// した検索では立たない（#2261）——複製先が導けない（`search_hit_parent` が `None`）ため。
    #[test]
    fn command_context_reports_in_search_view_except_over_the_recycle_bin() {
        let mut state = create_test_state();

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(VirtualPath::from_physical(std::path::PathBuf::from(
                    r"C:\work",
                ))),
                query: Box::new(crate::domain::virtual_path::SearchQuery::new("report")),
            });
        assert!(StatusUiController::command_context(&state).in_search_view);

        let bin = VirtualPath::from_shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
        );
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(bin),
                query: Box::new(crate::domain::virtual_path::SearchQuery::new("report")),
            });
        assert!(!StatusUiController::command_context(&state).in_search_view);

        // 検索結果でない普通のフォルダーでは偽のまま。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(std::path::PathBuf::from(
                r"C:\work",
            )));
        assert!(!StatusUiController::command_context(&state).in_search_view);
    }

    /// 読み取り専用 FS（アーカイブ等）を開いているとき、対象を書き換えるコマンドの可否は
    /// **フォーカスの所在で変わる**こと（#1328）。
    ///
    /// リストにフォーカスがあれば対象はその一覧の項目なので、対象の FS ＝ カレントの FS と
    /// 言い切れる（＝塞ぐ）。ツリーにあるときの対象はアクティブペインとは別の場所を指しうる
    /// ので真のまま通す。両側を固定しないと、「塞ぎすぎ」と「塞がない」のどちらか一方だけの
    /// 実装へ戻ってしまう。
    #[test]
    fn target_writable_follows_the_focused_pane_on_a_read_only_fs() {
        use crate::tests::mocks::MockReadOnlyFs;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let list = StatusUiController::command_context(&state);
        assert!(!list.writable, "読み取り専用 FS ではカレントへ書けない");
        assert!(
            !list.target_writable,
            "リストフォーカスの対象はカレントの FS なので、対象も書けない"
        );

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        let tree = StatusUiController::command_context(&state);
        assert!(!tree.writable, "カレントの可否はフォーカスで変わらない");
        assert!(
            tree.target_writable,
            "ツリーの対象は別 FS を指しうるので、ここでは塞がない"
        );
    }

    /// Shell 一覧（`shell:Desktop` 等）の行はローカル FS で運ぶので、カレントの FS
    /// （`ShellFileSystem`、書き込み不可）に引きずられず移動・削除が有効になる（#2408）。
    /// 改名・一括リネームも開く（#2414）。複製等の per-item 経路の無いコマンドは淡色のまま。
    /// ごみ箱は対象外。
    ///
    /// 文脈の材料が `is_cross_fs_listing` だけを見る旧形だと `rows_resolve_own_fs` が偽で、
    /// 実行すれば成立する移動・削除がメニュー・パレット・右クリックで押せないまま落ちる。
    #[test]
    fn move_and_delete_open_up_inside_a_shell_listing() {
        use crate::presentation::command_registry::enabled;
        use crate::presentation::components::menu;
        use crate::tests::mocks::MockReadOnlyFs;

        let mut state = create_test_state();
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();
        tab.navigator
            .set_current_path_for_test(VirtualPath::from_shell(
                "::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string(),
            ));
        tab.navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));

        let ctx = StatusUiController::command_context(&state);
        assert!(!ctx.target_writable, "前提: カレントの FS は書き込み不可");
        assert!(ctx.rows_resolve_own_fs, "Shell 一覧の行は実 FS を引く");
        assert!(ctx.shell_listing, "改名・引き上げを開く材料（#2414）");
        // 対象の有無は一覧ビューの選択で決まる（テスト状態には一覧が無い）ので、ここで立てる。
        let ctx = crate::presentation::command_registry::CommandContext {
            has_target: true,
            ..ctx
        };
        for id in [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
        ] {
            assert!(enabled(id, &ctx), "Shell 一覧で id={id} が淡色のまま");
        }
        // 改名・一括リネームも実行側がローカル FS へ解くので開く（#2414）。per-item 経路の無い
        // 複製・タイムスタンプは淡色のまま。
        for id in [menu::IDM_EDIT_RENAME, menu::IDM_BATCH_RENAME] {
            assert!(enabled(id, &ctx), "Shell 一覧で id={id} が淡色のまま");
        }
        for id in [menu::IDM_FILE_DUPLICATE, menu::IDM_FILE_TIMESTAMP] {
            assert!(!enabled(id, &ctx), "Shell 一覧で id={id} まで開いている");
        }

        // ごみ箱は含めない（削除は `in_recycle_bin` 側の専用経路、移動は出所にならない）。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ));
        assert!(!StatusUiController::command_context(&state).rows_resolve_own_fs);
        assert!(!StatusUiController::command_context(&state).shell_listing);
    }

    /// 同期フォルダー一覧（`sync://`, #2440）は転送の出所こそ行ごとに解く
    /// （`is_cross_fs_listing`）が、コマンド可否の材料 `rows_resolve_own_fs` は**偽のまま**で、
    /// 読み取り専用のカレントでは移動・削除が淡色になる。ピン留め（`pinned://`）は対照で真。
    ///
    /// **落ちる条件**: `rows_resolve_own_fs` が `is_cross_fs_listing` をそのまま返す（メニューでは
    /// 押せるのに、実行側の門番が断る状態になる）。
    #[test]
    fn move_and_delete_stay_closed_inside_the_synced_listing() {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
        use crate::presentation::command_registry::{CommandContext, enabled};
        use crate::presentation::components::menu;
        use crate::tests::mocks::MockReadOnlyFs;

        let mut state = create_test_state();
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();
        tab.navigator
            .set_current_path_for_test(VirtualPath::Physical(std::path::PathBuf::from(
                SYNCED_ROOT_PATH,
            )));
        tab.navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));

        let ctx = StatusUiController::command_context(&state);
        assert!(!ctx.target_writable, "前提: カレントの FS は書き込み不可");
        assert!(
            !ctx.rows_resolve_own_fs,
            "同期フォルダー一覧は行ごと解決に含めない"
        );
        let ctx = CommandContext {
            has_target: true,
            ..ctx
        };
        for id in [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
        ] {
            assert!(
                !enabled(id, &ctx),
                "同期フォルダー一覧で id={id} が開いている"
            );
        }

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Physical(std::path::PathBuf::from(
                PINNED_ROOT_PATH,
            )));
        assert!(
            StatusUiController::command_context(&state).rows_resolve_own_fs,
            "対照: ピン留め一覧は行ごと解決（移動・削除が開く）"
        );
    }

    /// ツリーへフォーカスが移っただけ（選択は動かない）でも、コマンド可否が
    /// 「対象はツリーのノード」へ追随すること（#677）。
    #[test]
    fn tree_focus_gain_refreshes_command_states() {
        let mut state = create_test_state();
        let contexts = with_selected_tree_node(&mut state);

        // 前提: リストにフォーカスがある間は対象なし（リスト未生成）。
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        StatusUiController::update_command_states(&mut state);
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(false),
            "list focus with no list target means nothing to operate on"
        );

        // ツリーがフォーカスを得た通知だけを流す（選択は動かさない）。
        let result = unsafe {
            crate::presentation::windows::treeview_notify_handler::handle(
                &mut state,
                HWND(std::ptr::null_mut()),
                windows::Win32::Foundation::LPARAM(0),
                std::ptr::null(),
                crate::presentation::itemviews::item_list_view::ILVN_GOT_FOCUS,
            )
        };
        assert!(
            result.is_some(),
            "the tree handler must consume ILVN_GOT_FOCUS"
        );

        assert_eq!(
            state.ui.layout_state.last_focused_pane,
            FocusedPane::TreeView
        );
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(true),
            "the target is now the selected tree node, so the buttons must come back"
        );
    }

    /// ツリーからリストへフォーカスが戻ったら、対象もリスト側の規則へ戻ること（#677）。
    #[test]
    fn list_focus_gain_refreshes_command_states() {
        let mut state = create_test_state();
        let contexts = with_selected_tree_node(&mut state);

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        StatusUiController::update_command_states(&mut state);
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(true)
        );

        // リストがフォーカスを得た通知。ツリーの選択は残ったままでも、対象はリストへ移る。
        let mut nmhdr = windows::Win32::UI::Controls::NMHDR {
            hwndFrom: HWND(std::ptr::null_mut()),
            idFrom: crate::presentation::constants::id::LIST_VIEW as usize,
            code: crate::presentation::itemviews::item_list_view::ILVN_GOT_FOCUS,
        };
        let lparam = windows::Win32::Foundation::LPARAM(&mut nmhdr as *mut _ as isize);
        let result = unsafe {
            crate::presentation::windows::listview_notify_handler::handle(
                &mut state,
                HWND(std::ptr::null_mut()),
                lparam,
                &nmhdr,
                crate::presentation::itemviews::item_list_view::ILVN_GOT_FOCUS,
            )
        };
        assert!(
            result.is_some(),
            "the list handler must consume ILVN_GOT_FOCUS"
        );

        assert_eq!(
            state.ui.layout_state.last_focused_pane,
            FocusedPane::ListView
        );
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(false),
            "the target follows the focus back to the (empty) list"
        );
    }

    // ─── refresh_drive_bar_items（ホットプラグ再構築 #661 / 経路の結線 #976） ─────────

    /// `drives` を返す FS と DriveBar 付き `MockToolbar` を据え、現在パスを `current` にした
    /// state を作る。返す `MockDriveBar` は `Box` 化した後も中身を共有する観測用ハンドル。
    fn state_with_drive_bar(
        drives: Vec<&str>,
        current: VirtualPath,
    ) -> (WindowState, MockDriveBar) {
        let fs = Arc::new(MockFileSystem::new(vec![]).with_drives(drives));
        let mut state = create_test_state_with_fs(fs);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(current);

        let toolbar = MockToolbar::new();
        let drive_bar = toolbar.drive_bar.clone();
        state.ui.ui_components.toolbar = Some(Box::new(toolbar));
        (state, drive_bar)
    }

    /// 再構築後、現在パスのドライブが選択されること。あわせて項目が `list_drives()` の文字列
    /// **そのまま**（末尾 `\` 付き）であることを固定する。ここに正規化を挟むと、表示文字列も
    /// `select_drive_from_path` の照合対象も変わる（#972 はこの供給形式の取り違えで起きた）。
    #[test]
    fn refresh_drive_bar_items_selects_current_drive() {
        let (mut state, drive_bar) = state_with_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from("D:\\work")),
        );

        StatusUiController::refresh_drive_bar_items(&mut state);

        assert_eq!(
            drive_bar.added_drives(),
            vec!["C:\\".to_string(), "D:\\".to_string()],
            "items must be the strings list_drives() returned, verbatim"
        );
        assert_eq!(
            drive_bar.selected_drive(),
            Some("D:\\".to_string()),
            "the current path is on D:, so D: must be the selected item"
        );
    }

    /// 再構築を繰り返しても項目が積み上がらないこと（`clear_drives` が `add_drive` ループの
    /// **前**にあること）。ホットプラグは `WM_DEVICECHANGE` ごとに何度でも走る。
    #[test]
    fn refresh_drive_bar_items_rebuilds_without_duplicating() {
        let (mut state, drive_bar) = state_with_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from("D:\\work")),
        );

        StatusUiController::refresh_drive_bar_items(&mut state);
        StatusUiController::refresh_drive_bar_items(&mut state);

        assert_eq!(
            drive_bar.added_drives(),
            vec!["C:\\".to_string(), "D:\\".to_string()],
            "a rebuild must clear the old items instead of appending"
        );
        assert_eq!(drive_bar.selected_drive(), Some("D:\\".to_string()));
    }

    /// 現在パスがディスク配下でない（セクション/ホーム/クラウド）ときは `C:` へフォールバック
    /// すること。`clear_drives` で選択が外れたまま空表示になるのを防ぐ既定（#661）。
    #[test]
    fn refresh_drive_bar_items_falls_back_to_c_for_non_disk_path() {
        let (mut state, drive_bar) = state_with_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from(
                crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            )),
        );

        StatusUiController::refresh_drive_bar_items(&mut state);

        assert_eq!(
            drive_bar.selected_drive(),
            Some("C:\\".to_string()),
            "a non-disk path must fall back to C:"
        );
    }

    /// `C:` が一覧に無い構成では先頭ドライブへフォールバックすること（`set_cur_sel(0)`）。
    #[test]
    fn refresh_drive_bar_items_falls_back_to_first_drive_without_c() {
        let (mut state, drive_bar) = state_with_drive_bar(
            vec!["D:\\", "E:\\"],
            VirtualPath::from_physical(PathBuf::from(
                crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH,
            )),
        );

        StatusUiController::refresh_drive_bar_items(&mut state);

        assert_eq!(drive_bar.selected_index(), Some(0));
        assert_eq!(
            drive_bar.selected_drive(),
            Some("D:\\".to_string()),
            "without C: the first drive is the default"
        );
    }

    // ─── refresh_address_drive_bar（ナビゲーション時のドライブ追随 #983） ───────────────
    //
    // ここの DriveBar 同期はアドレスバー更新の**内側**にあるため、`address_bar` が無いと
    // 一度も走らない。本物の `AddressBar` は `CreateWindowExW` で実 HWND を要求するので、
    // `MockAddressBar` を差し込める形（trait object）にしたうえで検証する。
    //
    // どのテストも `force = true` で呼ぶ。`force = false` の「編集中はスキップ」は、
    // テストスレッドでは `GetFocus()` が NULL を返し `MockAddressBar::get_handle()` も NULL の
    // ため常に「編集中」と判定され、意図どおり止まったのかモックの都合で止まったのかを
    // 区別できない。ここでは検証対象にしない。

    /// `state_with_drive_bar` に `MockAddressBar` を足し、ドライブバーへ項目を投入した state を
    /// 作る。`refresh_address_drive_bar` は項目を作らず選択し直すだけなので、起動時の静的投入
    /// （`refresh_drive_bar_items` 相当）をここで済ませておく。
    fn state_with_address_and_drive_bar(
        drives: Vec<&str>,
        current: VirtualPath,
    ) -> (WindowState, MockAddressBar, MockDriveBar) {
        use crate::presentation::components::specs::DriveBarOperation;

        let (mut state, drive_bar) = state_with_drive_bar(drives.clone(), current);
        for d in &drives {
            drive_bar.add_drive(d);
        }
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
        (state, address_bar, drive_bar)
    }

    /// アクティブペインのパスを差し替える（ナビゲーション完了後の状態を作る）。
    fn navigate_to(state: &mut WindowState, path: VirtualPath) {
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(path);
    }

    /// 別ドライブへ移動したら、アドレスバーの表示だけでなくドライブバーの選択も追随すること。
    /// #972（DriveBar が現在ドライブに追随しない）の症状がそのまま出る主経路。
    ///
    /// `select_drive_from_path` へ渡すのは canonical URL ではなく**ネイティブパス**である必要が
    /// ある。`&path.to_canonical_url()` へ差し替えると `file:///D:/work` にディスク接頭辞が
    /// 無いため選択が動かず、このテストが落ちる。
    #[test]
    fn refresh_address_drive_bar_follows_navigation_to_another_drive() {
        let (mut state, address_bar, drive_bar) = state_with_address_and_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        StatusUiController::refresh_address_drive_bar(&mut state, true);
        assert_eq!(drive_bar.selected_drive(), Some("C:\\".to_string()));

        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("D:\\work")),
        );
        StatusUiController::refresh_address_drive_bar(&mut state, true);

        assert_eq!(
            address_bar.path(),
            "D:\\work",
            "the address bar shows the native path of the new location"
        );
        assert_eq!(
            drive_bar.selected_drive(),
            Some("D:\\".to_string()),
            "the drive bar must follow the current path onto D:"
        );
    }

    /// 非ディスクパス（`drives://` 等）では選択を**変えない**こと。項目を消さないこの経路では
    /// 選択が外れて空表示になることが無いため、`refresh_drive_bar_items` のような `C:` への
    /// フォールバックは行わない（本番 `DriveBar::select_drive_from_path` の「ディスク配下でない
    /// パスでは選択を変えない」に対応）。
    #[test]
    fn refresh_address_drive_bar_keeps_selection_for_non_disk_path() {
        let (mut state, _address_bar, drive_bar) = state_with_address_and_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from("D:\\work")),
        );

        StatusUiController::refresh_address_drive_bar(&mut state, true);
        assert_eq!(drive_bar.selected_drive(), Some("D:\\".to_string()));

        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from(
                crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            )),
        );
        StatusUiController::refresh_address_drive_bar(&mut state, true);

        assert_eq!(
            drive_bar.selected_drive(),
            Some("D:\\".to_string()),
            "a non-disk path leaves the previous selection in place (no C: fallback here)"
        );
    }

    /// #2415: Shell の現在地では `services.shell_fs` の表示名がアドレス欄へ届くこと。
    ///
    /// パンくずと COMBOBOX は同じ `breadcrumb::address_bar_view` の結果から配るので、両者の
    /// 一致と Shell セグメントの載せ直しはそちらのテストが見る。ここが見るのは**本番側の結線**
    /// ——`shell_fs.get_display_name` を渡しているか（`|_| None` へ化けると「デスクトップ」が
    /// 消えて `shell:Desktop` に落ちる）。パンくず自体は実 HWND を要る具象型
    /// （`BreadcrumbBar`）で差し替えられないため、同じ結果を受け取る COMBOBOX で観測する。
    #[test]
    fn refresh_address_drive_bar_shows_the_shell_display_name() {
        let fs = Arc::new(
            MockFileSystem::new(vec![]).with_display_name("shell:Desktop", "デスクトップ"),
        );
        let mut state = create_test_state_with_fs(fs);
        navigate_to(&mut state, VirtualPath::from_string("shell:Desktop"));
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));

        StatusUiController::refresh_address_drive_bar(&mut state, true);

        assert_eq!(address_bar.path(), "デスクトップ");
    }

    /// COMBOBOX へ書いた文字と、それが指す場所が対で控えられること（#2420）。
    /// Shell の表示名・セクションのローカライズ名は `from_string` で元の場所へ戻らないため、
    /// 控えが無い（または書いた文字と食い違う）と、未変更の Enter が「パスが見つかりません」になる。
    /// 控えの記録が外れると `address_text_origin` が `None` のままになり落ちる。
    #[test]
    fn refresh_address_drive_bar_records_the_origin_of_the_text() {
        let (mut state, address_bar, _drive_bar) = state_with_address_and_drive_bar(
            vec!["C:\\"],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        let shell = VirtualPath::from_string("shell:Desktop");
        let pinned = VirtualPath::from_physical(PathBuf::from("pinned://"));
        for current in [shell, pinned] {
            navigate_to(&mut state, current.clone());
            StatusUiController::refresh_address_drive_bar(&mut state, true);

            assert_eq!(
                state.ui.ui_components.address_text_origin,
                Some((address_bar.path(), current.clone())),
                "{current:?}"
            );
        }
    }

    /// フィルターモード中は `force` に関わらず全体が抑止され、DriveBar 同期も走らないこと。
    /// COMBOBOX が保持している照合語を現在パスで上書きしないための抑止（#531 と同型）に
    /// ドライブバーも巻き込まれる、という現仕様の固定。
    #[test]
    fn refresh_address_drive_bar_suppressed_in_filter_mode() {
        use crate::presentation::components::omnibar::OmnibarMode;

        let (mut state, address_bar, drive_bar) = state_with_address_and_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        StatusUiController::refresh_address_drive_bar(&mut state, true);
        assert_eq!(address_bar.path(), "C:\\");
        assert_eq!(drive_bar.selected_drive(), Some("C:\\".to_string()));

        state.ui.ui_components.omnibar_mode = OmnibarMode::Filter;
        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("D:\\work")),
        );
        StatusUiController::refresh_address_drive_bar(&mut state, true);

        assert_eq!(
            address_bar.path(),
            "C:\\",
            "the filter query must not be overwritten by the current path"
        );
        assert_eq!(
            drive_bar.selected_drive(),
            Some("C:\\".to_string()),
            "the drive bar sync sits behind the same guard, so it stays put too"
        );
    }

    // ─── ステータスバー情報セグメント（#680） ───────────────────────────────────
    //
    // 選択集計そのもの（`summarize_selection`）は `presentation::utils` 側でテストする。
    // ここではセグメントの取捨選択だけを固定する。

    /// 非選択・非フィルター・非ディスクなら件数セグメントのみ。
    #[test]
    fn build_segments_items_only_when_nothing_else() {
        let segs = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            None,
        );
        assert_eq!(segs, vec![StatusSegment::Items { visible: 5 }]);
    }

    /// 保持フィルター中（#1347）は件数セグメントの直後に `HeldFilter` を出す。
    #[test]
    fn build_segments_adds_held_filter_right_after_items() {
        let segs = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            Some(("*.txt", false)),
        );
        assert_eq!(
            segs[1],
            StatusSegment::HeldFilter {
                query: "*.txt".to_string(),
                scoped: false,
            }
        );
    }

    /// 設定がオンでも、保持語が操作へ渡るマスクにならない（`content:` だけで条件が残らない）
    /// なら「操作にも適用」を出さない（PR#2232 レビュー P2）。転送・フォルダーサイズは
    /// `held_scope_mask` が `None` を返してマスク無しで動くので、印だけ出ると範囲を誤認させる。
    ///
    /// 落ちる条件: 状態バーが設定値だけで `scoped` を立てる。
    #[test]
    fn the_scoped_mark_follows_the_mask_actually_applied_to_operations() {
        use crate::domain::config::{AppConfig, FilterConfig};
        use crate::presentation::windows::window_state::pane_test_support::FixedConfigStore;

        crate::tests::i18n::init_i18n();
        let scoped_on = || {
            Some(Arc::new(FixedConfigStore(AppConfig {
                filter: Some(FilterConfig {
                    clear_on_go_up: None,
                    hide_patterns: None,
                    held_scopes_operations: Some(true),
                }),
                ..Default::default()
            }))
                as Arc<dyn crate::domain::config::ConfigStore>)
        };

        let mut state = create_test_state();
        state.services.config_repository = scoped_on();
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter =
            Some("content:foo".to_string());
        let text = StatusUiController::status_part0_text(&state).unwrap_or_default();
        assert!(
            !text.contains(&crate::fl!(
                "status-held-filter-scoped",
                query = "content:foo".to_string()
            )),
            "マスクにならない保持語で「操作にも適用」を出してはならない: {text}"
        );
        assert!(
            text.contains(&crate::fl!(
                "status-held-filter",
                query = "content:foo".to_string()
            )),
            "保持そのものは出す: {text}"
        );

        // 対照: マスクになる保持語なら印を出す。
        let mut state = create_test_state();
        state.services.config_repository = scoped_on();
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = Some("*.jpg".to_string());
        let text = StatusUiController::status_part0_text(&state).unwrap_or_default();
        assert!(
            text.contains(&crate::fl!(
                "status-held-filter-scoped",
                query = "*.jpg".to_string()
            )),
            "マスクになる保持語では「操作にも適用」を出す: {text}"
        );
    }

    /// 操作にも適用する設定がオンなら `scoped: true` を運び、専用文言のキーへ回る
    /// （`status-held-filter-scoped`）。
    #[test]
    fn build_segments_held_filter_carries_the_scoped_flag() {
        let segs = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            Some(("*.txt", true)),
        );
        assert_eq!(
            segs[1],
            StatusSegment::HeldFilter {
                query: "*.txt".to_string(),
                scoped: true,
            }
        );
    }

    /// 保持していないときは `HeldFilter` を出さない。
    #[test]
    fn build_segments_omits_held_filter_when_none() {
        let segs = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            None,
        );
        assert!(
            !segs
                .iter()
                .any(|s| matches!(s, StatusSegment::HeldFilter { .. }))
        );
    }

    /// フィルター中は件数セグメントが「N / M」になる。
    #[test]
    fn build_segments_uses_filtered_count() {
        let segs = build_status_segments(
            2,
            true,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            None,
        );
        assert_eq!(
            segs[0],
            StatusSegment::ItemsFiltered {
                visible: 2,
                total: 5
            }
        );
    }

    /// ファイルを含む選択はサイズ付きセグメントを追加する。
    #[test]
    fn build_segments_adds_selection_with_size() {
        let sel = SelectionSummary {
            count: 2,
            size: 2048,
            has_file: true,
        };
        let segs = build_status_segments(5, false, 5, sel, None, None, false, None);
        assert_eq!(
            segs[1],
            StatusSegment::Selection {
                count: 2,
                size: 2048
            }
        );
    }

    /// フォルダーのみの選択はサイズ無しセグメントを追加する。
    #[test]
    fn build_segments_adds_simple_selection_for_folders_only() {
        let sel = SelectionSummary {
            count: 3,
            size: 0,
            has_file: false,
        };
        let segs = build_status_segments(5, false, 5, sel, None, None, false, None);
        assert_eq!(segs[1], StatusSegment::SelectionSimple { count: 3 });
    }

    // ─── フォルダーサイズの表示所属（#39・レビュー指摘 P2） ─────────────────────────
    //
    // Part 0 の他のセグメントはすべて「アクティブペインのアクティブタブ」の話なので、そこへ
    // 別の場所の合計を混ぜてはいけない。移動では捨てるのに切替では残る、という穴を塞ぐ。

    /// 走査中／計算済みの状態を、指定のペイン・タブ所属で据える。
    fn with_measurement(state: &mut WindowState, pane_index: usize, view_id: ViewId) {
        use crate::presentation::windows::window_state::FolderSizeState;
        state.ui.folder_size = Some(FolderSizeState {
            job_id: crate::application::job_manager::JobId::from_raw(1),
            pane_index,
            view_id,
            collected: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            totals: crate::application::folder_size::FolderSizeTotals {
                bytes: 4_096,
                ..Default::default()
            },
            running: false,
            mask: None,
            on_disk: false,
        });
    }

    /// 投入元のペイン・タブを見ているときは出る（基準となる正常系）。
    #[test]
    fn folder_size_segment_shows_for_the_originating_pane_and_tab() {
        let mut state = create_test_state();
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        with_measurement(&mut state, 0, view_id);

        assert_eq!(
            folder_size_segment(&state),
            Some((4_096, false, false, None, None))
        );
    }

    /// 別ペインをアクティブにしたら出さない。件数・選択・空き容量は右ペインの値なのに
    /// フォルダーサイズだけ左ペインの値、という混在を作らないため。別ペインの移動では
    /// 意図的に破棄しない（#1106 と同じ扱い）ので、ここで止めないと実際に混ざる。
    #[test]
    fn folder_size_segment_is_hidden_while_another_pane_is_active() {
        let mut state = create_test_state();
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        with_measurement(&mut state, 0, view_id);
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(1);

        assert_eq!(folder_size_segment(&state), None);
    }

    /// 同じペインでも別タブへ切り替えたら出さない。タブ切替は `active_tab_index` を変えて
    /// `refresh_pane`（`NavKind::Replace`）するだけなので、ナビゲーション側の破棄には掛からない。
    #[test]
    fn folder_size_segment_is_hidden_after_a_tab_switch() {
        let mut state = create_test_state();
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        with_measurement(&mut state, 0, view_id);

        let switched = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\")));
        state.ui.pane_manager.panes[0].set_active_tab_index(switched);
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab().view_id,
            view_id,
            "切替後は別タブを指しているべき"
        );

        assert_eq!(folder_size_segment(&state), None);

        // 戻れば同じ場所の話に戻るので、また出る（破棄ではなく非表示であることの担保）。
        state.ui.pane_manager.panes[0].set_active_tab_index(0);
        assert_eq!(
            folder_size_segment(&state),
            Some((4_096, false, false, None, None))
        );
    }

    /// フォルダーサイズ（#39）は計算したときだけ出る。走査中と結果、そして但し書きの要否が
    /// セグメントの値として区別されること——文言の出し分けはここが単一の判断点で、
    /// 潰すと中断・不完全な結果が確定値と同じ見た目になる。
    #[test]
    fn build_segments_distinguishes_folder_size_states() {
        let none = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            None,
        );
        assert!(
            !none
                .iter()
                .any(|s| matches!(s, StatusSegment::FolderSize { .. })),
            "計算していないうちは出さない"
        );

        let computing = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            Some((1024, true, false, None, None)),
            None,
            false,
            None,
        );
        assert_eq!(
            computing[1],
            StatusSegment::FolderSize {
                size: 1024,
                computing: true,
                partial: false,
                mask: None,
                allocated: None,
            }
        );

        let partial = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            Some((1024, false, true, None, None)),
            None,
            false,
            None,
        );
        assert_eq!(
            partial[1],
            StatusSegment::FolderSize {
                size: 1024,
                computing: false,
                partial: true,
                mask: None,
                allocated: None,
            }
        );
    }

    /// マスク付き（保持フィルターの照合語で絞った）計算は、通常の文言ではなくマスクを含む
    /// 専用の文言になる（#2229）。マスク無しと取り違えると、絞った値が「フォルダー全体の
    /// サイズ」の顔で出てしまう。
    #[test]
    fn build_segments_uses_the_masked_wording_when_a_mask_was_applied() {
        crate::tests::i18n::init_i18n();
        let masked = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            Some((1024, false, false, Some("*.jpg".to_string()), None)),
            None,
            false,
            None,
        );
        assert_eq!(
            masked[1],
            StatusSegment::FolderSize {
                size: 1024,
                computing: false,
                partial: false,
                mask: Some("*.jpg".to_string()),
                allocated: None,
            }
        );

        // 期待値も `fl!` で組む（ローダーの初期化有無に関わらず同じ値になる）。
        let rendered = render_segment(&masked[1]);
        assert_eq!(
            rendered,
            crate::fl!(
                "status-folder-size-masked",
                size = format_size(1024),
                mask = "*.jpg".to_string()
            )
        );
        assert_ne!(
            rendered,
            render_segment(&StatusSegment::FolderSize {
                size: 1024,
                computing: false,
                partial: false,
                mask: None,
                allocated: None,
            }),
            "マスク付きは通常の文言（status-folder-size）と区別されるべき"
        );
    }

    /// 占有つきで測った状態を据える（#1481）。
    fn with_on_disk_measurement(
        state: &mut WindowState,
        on_disk: bool,
        allocated: u64,
        deduped_links: usize,
        alloc_unknown: usize,
    ) {
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        with_measurement(state, 0, view_id);
        let f = state.ui.folder_size.as_mut().unwrap();
        f.on_disk = on_disk;
        f.totals.allocated = allocated;
        f.totals.deduped_links = deduped_links;
        f.totals.alloc_unknown = alloc_unknown;
    }

    /// 通常の計算（on_disk=false）は、占有の値が totals に入っていても文言が従来と一致する。
    #[test]
    fn plain_folder_size_ignores_allocation_fields() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        with_on_disk_measurement(&mut state, false, 1_000, 2, 3);
        let seg = folder_size_segment(&state).unwrap();
        assert_eq!(seg, (4_096, false, false, None, None));
        let (size, computing, partial, mask, allocated) = seg;
        assert_eq!(
            render_segment(&StatusSegment::FolderSize {
                size,
                computing,
                partial,
                mask,
                allocated
            }),
            crate::fl!("status-folder-size", size = format_size(4_096))
        );
    }

    /// 占有モードは占有を添える。ハードリンク除外が 0 件なら件数なしの文言、あれば件数つき。
    #[test]
    fn on_disk_folder_size_shows_allocated_and_dedup_count() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        with_on_disk_measurement(&mut state, true, 2_048, 0, 0);
        let (size, computing, partial, mask, allocated) = folder_size_segment(&state).unwrap();
        assert_eq!(allocated, Some((2_048, 0)));
        let text = render_segment(&StatusSegment::FolderSize {
            size,
            computing,
            partial,
            mask,
            allocated,
        });
        let combined = crate::fl!(
            "folder-size-with-allocated",
            size = format_size(4_096),
            allocated = format_size(2_048)
        );
        assert_eq!(text, crate::fl!("status-folder-size", size = combined));

        with_on_disk_measurement(&mut state, true, 2_048, 5, 0);
        let (size, computing, partial, mask, allocated) = folder_size_segment(&state).unwrap();
        assert_eq!(allocated, Some((2_048, 5)));
        let text = render_segment(&StatusSegment::FolderSize {
            size,
            computing,
            partial,
            mask,
            allocated,
        });
        let combined = crate::fl!(
            "folder-size-with-allocated-dedup",
            size = format_size(4_096),
            allocated = format_size(2_048),
            links = 5usize
        );
        assert_eq!(text, crate::fl!("status-folder-size", size = combined));
    }

    /// 占有を取れず代用した分（alloc_unknown）は、占有モードでだけ但し書きの理由になる。
    #[test]
    fn alloc_unknown_makes_only_the_on_disk_result_partial() {
        let mut state = create_test_state();
        with_on_disk_measurement(&mut state, true, 2_048, 0, 1);
        assert!(!state.ui.folder_size.as_ref().unwrap().totals.is_partial());
        assert!(folder_size_segment(&state).unwrap().2);

        with_on_disk_measurement(&mut state, false, 2_048, 0, 1);
        assert!(!folder_size_segment(&state).unwrap().2);
    }

    /// フォルダーサイズは選択セグメントの後、ディスク容量の前に並ぶ（#39）。並び順は
    /// 「件数 → 選択 → 計算結果 → 空き容量」で、選択の合計サイズ（ファイルのみ）と
    /// 隣り合うことに意味がある。
    #[test]
    fn build_segments_places_folder_size_between_selection_and_disk() {
        let sel = SelectionSummary {
            count: 2,
            size: 2048,
            has_file: true,
        };
        let segs = build_status_segments(
            5,
            false,
            5,
            sel,
            Some((4096, false, false, None, None)),
            Some((1, 2)),
            false,
            None,
        );

        assert!(matches!(segs[0], StatusSegment::Items { .. }));
        assert!(matches!(segs[1], StatusSegment::Selection { .. }));
        assert!(matches!(segs[2], StatusSegment::FolderSize { .. }));
        assert!(matches!(segs[3], StatusSegment::Disk { .. }));
    }

    /// 継続的パス同期（#1432）の区画は、オンのときだけ出る。
    #[test]
    fn nav_sync_segment_only_when_on() {
        let mut on = vec![StatusSegment::AutoUpdatePaused];
        push_nav_sync_segment(&mut on, true);
        assert_eq!(on.last(), Some(&StatusSegment::NavSync));

        let mut off = vec![StatusSegment::AutoUpdatePaused];
        push_nav_sync_segment(&mut off, false);
        assert!(!off.contains(&StatusSegment::NavSync));
    }

    /// ツリー選択のロック（#1898）の区画は、ロック中だけ出る。
    #[test]
    fn tree_lock_segment_only_when_locked() {
        let mut on = vec![StatusSegment::AutoUpdatePaused];
        push_tree_lock_segment(&mut on, true);
        assert_eq!(on.last(), Some(&StatusSegment::TreeLocked));

        let mut off = vec![StatusSegment::AutoUpdatePaused];
        push_tree_lock_segment(&mut off, false);
        assert!(!off.contains(&StatusSegment::TreeLocked));
    }

    /// ディスク容量は取得できたときだけ末尾に付き、None なら出ない（非対応FSで非表示）。
    #[test]
    fn build_segments_disk_only_when_available() {
        let with = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            Some((100, 200)),
            false,
            None,
        );
        assert_eq!(
            with.last(),
            Some(&StatusSegment::Disk {
                free: 100,
                total: 200
            })
        );

        let without = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            None,
        );
        assert!(
            !without
                .iter()
                .any(|s| matches!(s, StatusSegment::Disk { .. }))
        );
    }

    // ─── ディスク空き容量の非同期化（#1192） ─────────────────────────────────────

    /// ローカルドライブ上でも `refresh_disk_space` が**その場では値を埋めない**こと。
    ///
    /// これが本 Issue の核心。同期に `GetDiskFreeSpaceExW` を呼ぶ実装だと、ローカル固定ディスク
    /// （実測 0ms）では戻った時点で値が入っているため、ここが `Some` になる。逆に言えばこの
    /// アサーションは「UI スレッドで問い合わせていない」ことを直接固定する（コールドなマップ
    /// ネットワークドライブで 5.8 秒固まる経路を、速いドライブでも検出できる形にしたもの）。
    #[test]
    fn refresh_disk_space_does_not_query_on_the_ui_thread() {
        let mut state = create_test_state();
        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        StatusUiController::refresh_disk_space(&mut state);

        assert_eq!(
            state.ui.disk_space.value, None,
            "UI スレッド上で容量を問い合わせている（結果が同期に入っている）"
        );
    }

    /// 背景問い合わせの結果は、現在パスと一致するときだけ表示へ載ること。
    #[test]
    fn probe_result_lands_on_the_status_bar_when_we_are_still_there() {
        let mut state = create_test_state();
        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );
        StatusUiController::refresh_disk_space(&mut state);

        StatusUiController::handle_disk_space_probed(
            &mut state,
            PathBuf::from("C:\\"),
            Some((100, 200)),
        );

        assert_eq!(state.ui.disk_space.value, Some((100, 200)));
    }

    /// 問い合わせ中に別ドライブへ移っていたら、遅れて返った結果は捨てること。
    /// 5.8 秒級のドライブでは「返ってきた頃には別の場所にいる」が普通に起きる。
    #[test]
    fn probe_result_is_discarded_after_moving_to_another_drive() {
        let mut state = create_test_state();
        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("L:\\work")),
        );
        StatusUiController::refresh_disk_space(&mut state);

        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );
        StatusUiController::handle_disk_space_probed(
            &mut state,
            PathBuf::from("L:\\work"),
            Some((100, 200)),
        );

        assert_eq!(
            state.ui.disk_space.value, None,
            "今いない場所の容量を表示している"
        );
    }

    /// インクリメンタルサーチ中に遅れて届いた結果が、Part 0 のクエリ表示を消さないこと。
    ///
    /// `is_searching` はリセットタイマーか終了キーまで真のまま。5.8 秒級のドライブでは
    /// 「ナビゲーションの数秒後に結果が届く」＝ちょうどユーザーが打鍵している最中に割り込む。
    /// 値は取り込み、描き直しても Part 0 の合成が検索表示を返す（#2315 で「描き直さない」遠慮を
    /// 合成側の優先順位へ置き換えた）。
    #[test]
    fn a_late_probe_does_not_overwrite_the_incremental_search_query() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );
        StatusUiController::refresh_disk_space(&mut state);
        start_searching(&mut state, "a");

        StatusUiController::handle_disk_space_probed(
            &mut state,
            PathBuf::from("C:\\"),
            Some((100, 200)),
        );
        assert_eq!(
            state.ui.disk_space.value,
            Some((100, 200)),
            "サーチ中でも値は取り込む"
        );
        assert_eq!(
            StatusUiController::status_part0_text(&state),
            Some(crate::fl!("status-search", query = "a".to_string())),
            "遅れて届いた結果の再合成でクエリ表示が消えている"
        );
    }

    /// 検索中の状態にする（`start_search` と同じ状態の置き方。タイマーは張らない）。
    fn start_searching(state: &mut WindowState, query: &str) {
        state.ui.search_state.is_searching = true;
        state.ui.search_state.set_query(query, None);
    }

    /// 検索中の Part 0 は検索表示になること（#2315）。
    ///
    /// Part 0 は選択変更通知（`ILVN_COMMAND_TARGET_CHANGED`。一覧ビューは選択の変化を次の
    /// `WM_PAINT` の出口でまとめて送るので、サーチが `検索: a` を書いた**後**に届く）・非同期の
    /// 完了・言語変更からも `update_status_info` で書き直される。合成が検索中かどうかを見て
    /// いなければ、一致項目へカーソルが動いた検索だけクエリ表示が件数表示に消える。
    #[test]
    fn part0_shows_the_search_query_while_searching() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        start_searching(&mut state, "a");
        assert_eq!(
            StatusUiController::status_part0_text(&state),
            Some(crate::fl!("status-search", query = "a".to_string())),
            "検索中なのに Part 0 の合成が件数表示を返す"
        );
    }

    /// 一致方式・マークサーチの一時切り替え中は、その旨のタグを添えること（#2293 の表示を
    /// 合成へ移した後も保つ）。
    #[test]
    fn part0_search_display_carries_mode_tags() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        start_searching(&mut state, "kes");
        state.ui.search_state.toggle_match_mode();
        state.ui.search_state.set_marked_only(true);

        let tags = [
            crate::fl!("status-search-tag-substring"),
            crate::fl!("status-search-tag-marked"),
        ]
        .join(&crate::fl!("status-search-tag-separator"));
        assert_eq!(
            StatusUiController::status_part0_text(&state),
            Some(crate::fl!(
                "status-search-tagged",
                tags = tags,
                query = "kes".to_string()
            )),
        );
    }

    /// 検索中は処理中の件数より検索表示を優先すること。バックグラウンドジョブの完了も
    /// `update_status_bar` で Part 0 を書き直すので、ここで処理件数が勝つと打鍵中のクエリが消える。
    #[test]
    fn part0_search_display_wins_over_processing() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        state.ui.processing_tasks_count = 2;
        start_searching(&mut state, "a");
        assert_eq!(
            StatusUiController::status_part0_text(&state),
            Some(crate::fl!("status-search", query = "a".to_string())),
        );
    }

    /// `end_search` が自分で Part 0 を件数表示へ書き直すこと（#2315）。
    ///
    /// 見るのは合成結果ではなく**書き込み**（`take_last_part0_write`）。合成は `is_searching`
    /// しか見ないので、`end_search` から `update_status_info` を外しても合成だけのテストは緑の
    /// まま、Omnibar の起動（`/`・`:`）など自分で書き直さない終了経路でクエリ表示が残る。
    #[test]
    fn end_search_rewrites_part0_back_to_counts() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        start_searching(&mut state, "a");
        let _ = super::take_last_part0_write();
        super::super::SearchController::end_search(
            &mut state,
            windows::Win32::Foundation::HWND::default(),
        );
        let written = super::take_last_part0_write()
            .expect("end_search が Part 0 を書き直していない（検索表示が残る）");
        assert!(
            !written.is_empty() && written != crate::fl!("status-search", query = "a".to_string()),
            "検索を終えたのに検索表示を書いている: {written:?}"
        );
    }

    /// 二段ストロークの 2 打目待ち（#1351）は Part 0 に出し、処理件数より優先すること。
    /// タイムアウトを持たないので、待っていることが見えないと次の打鍵が何をするか分からない。
    #[test]
    fn part0_shows_the_pending_prefix_over_processing() {
        use crate::presentation::keyboard::binding::{Chord, Scope};
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        state.ui.processing_tasks_count = 2;
        let x = Chord {
            key: b'X' as u16,
            ctrl: false,
            shift: false,
            alt: false,
        };
        super::super::KeyPrefixController::begin(&state, x, Scope::List);
        let expected = crate::fl!("status-key-prefix-pending", keys = "X".to_string());
        assert_eq!(
            StatusUiController::status_part0_text(&state),
            Some(expected.clone())
        );
        assert_eq!(
            super::take_last_part0_write(),
            Some(expected),
            "begin が Part 0 を書いていない"
        );
    }

    /// 解除が自分で Part 0 を書き直すこと（#1351）。解除は `WM_ACTIVATE` やフォーカス獲得など
    /// Part 0 を書き直さない経路からも呼ばれるので、呼び出し元の後始末に任せると表示が残る。
    #[test]
    fn cancelling_the_prefix_rewrites_part0() {
        use crate::presentation::keyboard::binding::{Chord, Scope};
        crate::tests::i18n::init_i18n();
        let state = create_test_state();
        let x = Chord {
            key: b'X' as u16,
            ctrl: false,
            shift: false,
            alt: false,
        };
        super::super::KeyPrefixController::begin(&state, x, Scope::List);
        let _ = super::take_last_part0_write();
        super::super::KeyPrefixController::cancel(&state);
        let written = super::take_last_part0_write().expect("cancel が Part 0 を書き直していない");
        assert_ne!(
            written,
            crate::fl!("status-key-prefix-pending", keys = "X".to_string())
        );
        // 待っていないときの解除は書かない（毎打鍵の解除確認で Part 0 を書き直さない）。
        super::super::KeyPrefixController::cancel(&state);
        assert_eq!(super::take_last_part0_write(), None);
    }
}
