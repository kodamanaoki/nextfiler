use super::WindowState;
use super::{state::FocusedPane, tree_controller::TreeController};
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::BreadcrumbBarOperation;
use crate::presentation::components::toolbar::CommandContext;
use crate::presentation::utils::{format_size, local_disk_query_path};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

/// ステータスバー Part 0 のセグメント間の区切り（#680）。ネイティブのくぼみ枠を持つ
/// マルチパートではなく 1 パートへフラットに合成するため（#670 Fluent 方針）、視覚的な
/// 間隔で区切る。
const STATUS_SEGMENT_SEP: &str = "    ";

/// ハイライト選択（`is_selected`）の要約（#680）。`..` を除く選択件数、ファイルのみのサイズ
/// 合計、ファイルを 1 つ以上含むか。フォルダーはサイズに含めない（Explorer 準拠・再帰計算
/// しない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct SelectionSummary {
    count: usize,
    size: u64,
    has_file: bool,
}

/// ステータスバー Part 0 に並べる情報セグメント（#680）。
///
/// 表示テキストへの変換は [`render_segment`] が `fl!` で行い、ここでは「どのセグメントを
/// 出すか」だけを純粋に決める。`fl!` はローダー未初期化時に message-id をそのまま返すため、
/// セグメントの取捨選択ロジックはこの型の上でテストする（合成後の文字列では検証できない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusSegment {
    Items { visible: usize },
    ItemsFiltered { visible: usize, total: usize },
    Selection { count: usize, size: u64 },
    SelectionSimple { count: usize },
    Disk { free: u64, total: u64 },
}

/// 選択された `FileItem` 群から要約を作る（#680）。`..`（ParentDir）は件数にもサイズにも
/// 含めない。サイズはファイルのみ合算（フォルダーは Explorer 同様に加算しない）。
fn summarize_selection(selected: &[FileItem]) -> SelectionSummary {
    let mut s = SelectionSummary::default();
    for item in selected {
        if item.file_type == FileType::ParentDir {
            continue;
        }
        s.count += 1;
        if !item.is_dir() {
            s.size += item.size;
            s.has_file = true;
        }
    }
    s
}

/// Part 0 に出すセグメント列を決める（#680・純粋）。件数は常に先頭、選択は 1 件以上で追加、
/// ディスクは取得できたときのみ追加する。
fn build_status_segments(
    visible: usize,
    filtered: bool,
    total: usize,
    sel: SelectionSummary,
    disk: Option<(u64, u64)>,
) -> Vec<StatusSegment> {
    let mut segments = vec![if filtered {
        StatusSegment::ItemsFiltered { visible, total }
    } else {
        StatusSegment::Items { visible }
    }];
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
    if let Some((free, total)) = disk {
        segments.push(StatusSegment::Disk { free, total });
    }
    segments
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
        StatusSegment::Disk { free, total } => crate::fl!(
            "status-disk",
            free = format_size(free),
            total = format_size(total)
        ),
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

/// `GetDiskFreeSpaceExW` で `(空き, 総容量)` バイトを問い合わせる（#680）。取得失敗は `None`。
/// 空きは呼び出し元に割り当て可能な量（クォータ反映）を使う。
fn disk_free_total(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_to_caller = 0u64;
    let mut total = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_to_caller),
            Some(&mut total),
            None,
        )
        .ok()?;
    }
    Some((free_to_caller, total))
}

pub struct StatusUiController;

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
        let pane_index = state.ui.pane_manager.active_pane_index;
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        // フィルタ/コマンド/検索モード（Omnibar #644 / #42 / #649）中は COMBOBOX が照合語入力を
        // 保持している。現在パスを書き込むと照合語を上書きしてしまうため（#531 と同型）、force に
        // 関わらず抑止する。Command も force=true の同期経路（streaming 初回バッチ等）でクエリが
        // 上書きされ得る。判定は OmnibarMode 側の単一定義へ寄せる（#676）。
        if !state.ui.ui_components.omnibar_mode.allows_path_refresh() {
            return;
        }

        // パンくずのセグメント列を更新する（#676）。COMBOBOX と違い入力を持たないため、
        // 編集中フォーカスによるスキップ（下の force 判定）の対象外で、常に現在パスへ追従させる。
        let segments = crate::presentation::breadcrumb::build_segments(pane.get_current_path());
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

            // 表示名を取得。ホーム/セクションノード（#656）はツリーと同じ固定ローカライズ名
            // （domain の address_bar_path は英語フォールバックのためここで上書きする）。
            let display_name =
                if let Some(name) = crate::presentation::utils::section_display_name(path) {
                    name
                } else if let VirtualPath::Shell(s) = path {
                    state
                        .services
                        .shell_fs
                        .get_display_name(&std::path::PathBuf::from(s))
                        .unwrap_or_else(|| path.address_bar_path())
                } else {
                    path.address_bar_path()
                };

            ab.set_path(&display_name);

            // Synch drive bar
            // canonical URL ではなくネイティブパス（C:\...）を渡す。
            // select_drive_from_path は Path::components() の Prefix::Disk から
            // ドライブを判定するため、file:///C:/ ではドライブを検出できない。
            if let Some(tb) = &state.ui.ui_components.toolbar
                && let Some(db) = tb.get_drive_bar()
            {
                db.select_drive_from_path(&path.address_bar_path());
            }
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
        let path = state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index]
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

    /// ステータスバー Part 0（件数 / 選択 / ディスク空き容量）だけを更新する（#680）。
    ///
    /// クラウドアイコン（Part 1）の更新は認証状態の問い合わせ（I/O を伴い得る）を含むため、
    /// 選択が変わるたびに走らせたくない。選択変更（`ILVN_COMMAND_TARGET_CHANGED`）からは
    /// この軽量経路だけを呼び、フル更新 [`Self::update_status_bar`] は使わない。
    ///
    /// 処理中（バックグラウンドジョブ）は件数より優先して表示する（従来挙動）。検索・ネット
    /// ワーク系の一時メッセージも Part 0 を直接書くため、それらは次にここが走るまで残る。
    pub fn update_status_info(state: &WindowState) {
        let Some(pane) = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index)
        else {
            return;
        };
        let Some(sb) = &state.ui.ui_components.status_bar else {
            return;
        };

        if state.ui.processing_tasks_count > 0 {
            let text = crate::fl!("status-processing", count = state.ui.processing_tasks_count);
            sb.set_text(&text);
            return;
        }

        // 単一ソース化 (#625): 件数はモデルから数える（`..` を除く）。
        let mut visible = 0usize;
        let mut filtered = false;
        let mut total = 0usize;
        let mut selected: Vec<FileItem> = Vec::new();
        if let Some(lv) = &pane.active_tab().list_view {
            lv.for_each_item(&mut |_i, _id, item| {
                if item.file_type != FileType::ParentDir {
                    visible += 1;
                }
            });
            // 即時フィルタ有効時は「N / M 件」を出す（#642）。N=可視, M=全件（`..` 除く）。
            filtered = lv.filter_active();
            total = lv.total_item_count();
            // ハイライト選択（`is_selected`）の件数とサイズ。表示 index から `FileItem` を引く。
            for idx in lv.get_selected_item_indices() {
                if let Some(item) = lv.item_at(idx as usize) {
                    selected.push(item);
                }
            }
        }
        let sel = summarize_selection(&selected);

        // ディスク空き容量はローカルドライブ配下のときだけ。UNC/クラウド/疑似 FS では出さない。
        let disk = local_disk_query_path(pane.get_current_path()).and_then(|p| disk_free_total(&p));

        let segments = build_status_segments(visible, filtered, total, sel, disk);
        sb.set_text(&compose_status_text(&segments));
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
    /// ため、有無の判定だけで済ませる。
    pub(crate) fn command_context(state: &WindowState) -> CommandContext {
        let Some(pane) = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index)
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

        CommandContext {
            has_target,
            has_items: list_view.is_some_and(|lv| lv.get_item_count() > 0),
            // 新規フォルダーはアクティブペインのカレントへ作るため、その FS の書き込み可否で決まる
            // （アーカイブ等の読み取り専用 FS では作れない）。移動・削除・名前の変更は対象の
            // FS 次第でこことは一致しないことがあるため、書き込み可否では絞らない。
            writable: pane.get_current_fs().as_writable().is_some(),
            has_parent: pane.get_current_path().parent().is_some(),
        }
    }

    /// コマンドバーの「…」オーバーフローメニューを `(x, y)`（画面座標）へ出す（#677）。
    ///
    /// 選ばれた項目は `WM_COMMAND` としてメインウィンドウへ送り、メニューバーやコマンド
    /// パレットと同じディスパッチへ合流させる（`TPM_RETURNCMD` は自動送出しないため）。
    pub fn show_command_overflow(state: &mut WindowState, window: HWND, x: i32, y: i32) {
        use crate::presentation::components::menu_builder::MenuBuilder;
        use crate::presentation::components::toolbar::commands;

        let Some(tb) = &state.ui.ui_components.toolbar else {
            return;
        };
        let items = tb.overflow_items();
        let Ok(mut menu) = MenuBuilder::new_popup() else {
            return;
        };
        for (id, enabled) in items {
            let text = commands::display_name(id);
            menu = if enabled {
                menu.add_item(id, &text)
            } else {
                menu.add_disabled_item(id, &text)
            };
        }

        if let Ok(cmd) = menu.show_popup(window, x, y)
            && cmd != 0
        {
            unsafe {
                SendMessageW(
                    window,
                    windows::Win32::UI::WindowsAndMessaging::WM_COMMAND,
                    Some(WPARAM(cmd & 0xFFFF)),
                    Some(LPARAM(0)),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileItem;
    use crate::presentation::components::specs::TreeViewOperation;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, create_test_state_with_fs,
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

    /// フィルタモード中は `force` に関わらず全体が抑止され、DriveBar 同期も走らないこと。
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

    fn file_item(name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            FileType::File,
            size,
            None,
            0,
        )
    }

    fn folder_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn parent_item() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// サイズはファイルのみ合算し、フォルダーは件数には入るがサイズには効かないこと。
    #[test]
    fn summarize_selection_sums_files_only() {
        let sel = summarize_selection(&[
            file_item("a.txt", 100),
            folder_item("dir"),
            file_item("b.bin", 924),
        ]);
        assert_eq!(sel.count, 3, "folders are counted in the selection total");
        assert_eq!(
            sel.size, 1024,
            "only file sizes are summed; folders add nothing"
        );
        assert!(sel.has_file);
    }

    /// フォルダーだけの選択は `has_file=false`（サイズを出さない側へ倒す）。
    #[test]
    fn summarize_selection_folders_only_reports_no_file() {
        let sel = summarize_selection(&[folder_item("a"), folder_item("b")]);
        assert_eq!(sel.count, 2);
        assert_eq!(sel.size, 0);
        assert!(!sel.has_file);
    }

    /// `..`（ParentDir）は件数にもサイズにも含めない。
    #[test]
    fn summarize_selection_excludes_parent_dir() {
        let sel = summarize_selection(&[parent_item(), file_item("a.txt", 10)]);
        assert_eq!(sel.count, 1);
        assert_eq!(sel.size, 10);
    }

    /// 非選択・非フィルタ・非ディスクなら件数セグメントのみ。
    #[test]
    fn build_segments_items_only_when_nothing_else() {
        let segs = build_status_segments(5, false, 5, SelectionSummary::default(), None);
        assert_eq!(segs, vec![StatusSegment::Items { visible: 5 }]);
    }

    /// フィルタ中は件数セグメントが「N / M」になる。
    #[test]
    fn build_segments_uses_filtered_count() {
        let segs = build_status_segments(2, true, 5, SelectionSummary::default(), None);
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
        let segs = build_status_segments(5, false, 5, sel, None);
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
        let segs = build_status_segments(5, false, 5, sel, None);
        assert_eq!(segs[1], StatusSegment::SelectionSimple { count: 3 });
    }

    /// ディスク容量は取得できたときだけ末尾に付き、None なら出ない（非対応FSで非表示）。
    #[test]
    fn build_segments_disk_only_when_available() {
        let with =
            build_status_segments(5, false, 5, SelectionSummary::default(), Some((100, 200)));
        assert_eq!(
            with.last(),
            Some(&StatusSegment::Disk {
                free: 100,
                total: 200
            })
        );

        let without = build_status_segments(5, false, 5, SelectionSummary::default(), None);
        assert!(
            !without
                .iter()
                .any(|s| matches!(s, StatusSegment::Disk { .. }))
        );
    }
}
