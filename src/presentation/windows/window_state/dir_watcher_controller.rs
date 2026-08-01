use super::WindowState;
use super::{NavigationController, RolesController, StatusUiController};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::ListDiff;
use windows::Win32::Foundation::HWND;

pub struct DirWatcherController;

impl DirWatcherController {
    /// 指定ペインの現在パスに合わせてローカルフォルダー監視 (#536) を張り替える。
    ///
    /// `Physical` フォルダーなら（未監視 or 監視先が異なるとき）`DirectoryWatcher` を生成し、
    /// 監視中だった旧フォルダーは `Drop` で停止させる。非ローカル（クラウド/アーカイブ/Shell）
    /// なら監視を解除する。同一パスへの再装着は no-op（refresh での無駄な張り替えを防ぐ）。
    pub fn reattach_watcher(state: &mut WindowState, window: HWND, pane_index: usize) {
        // 監視は FileSystem のケイパビリティ経由で張る (#693)。Win32 watcher へ直接依存せず、
        // `as_watchable()` が返す実装（ローカルは ReadDirectoryChangesW ラッパー）に委ねる。
        let fs = state.services.file_system.clone();
        let new_path = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| {
                p.active_tab()
                    .navigator
                    .get_current_path()
                    .as_physical_path()
                    // 疑似 Physical パス（onedrive-root:// 等）は is_absolute=false。実ローカル
                    // ディレクトリではなく ReadDirectoryChangesW で監視できないため非ローカル
                    // 扱いにする（ツリー監視 reconcile_tree_watchers と同じガード）。
                    .filter(|p| p.is_absolute())
            })
            .cloned();

        // `dir_watchers` をペイン数に追従させる（縮小時に消えた要素は Drop で停止）。
        let pane_count = state.ui.pane_manager.panes.len();
        state.ui.dir_watchers.resize_with(pane_count, || None);
        let Some(slot) = state.ui.dir_watchers.get_mut(pane_index) else {
            return;
        };

        match new_path {
            Some(path) => {
                // 同一パスを既に監視中なら何もしない。
                if let Some(active) = slot
                    && active.path == path
                {
                    return;
                }
                // 旧監視を停止してから新規装着する（生成失敗時は監視なしへフォールバック）。
                *slot = None;
                // HWND は Send でないため isize でキャプチャし、コールバック内で復元して
                // AppMessage::FsChanged を post する（infra 層は WM_APP を知らない, #685）。
                let hwnd_raw = window.0 as isize;
                let on_fs_changed = move || {
                    crate::presentation::windows::main_window::app_message::post_app_message(
                        windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                        crate::presentation::windows::main_window::app_message::AppMessage::FsChanged {
                            pane_index,
                        },
                    );
                };
                // リスト差分更新 (#548): 監視スレッドが FsEvent を蓄積する共有列を渡す。
                let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
                // 監視非対応 FS（`as_watchable()==None`）はここに到達しない（表示は常にローカル
                // Physical）。到達しても監視なしへフォールバックする。
                let watch_result = fs
                    .as_watchable()
                    .map(|w| w.watch(&path, Box::new(on_fs_changed), Some(events.clone())));
                match watch_result {
                    Some(Ok(watcher)) => {
                        // 親ディレクトリにも監視を張り、表示フォルダー自身の削除/リネームでも通知が
                        // 飛ぶようにする (#552)。`events=None` で「変化あり」通知のみ。生成失敗（親が
                        // 無いドライブルート等）は親監視なしへフォールバックする。
                        let parent_watcher = path.parent().and_then(|parent| {
                            fs.as_watchable().and_then(|w| {
                                w.watch(
                                    parent,
                                    Box::new(move || {
                                        crate::presentation::windows::main_window::app_message::post_app_message(
                                            windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                                            crate::presentation::windows::main_window::app_message::AppMessage::FsChanged {
                                                pane_index,
                                            },
                                        );
                                    }),
                                    None,
                                )
                                .ok()
                            })
                        });
                        *slot = Some(
                            crate::presentation::windows::window_state::state::ActiveDirWatcher {
                                path,
                                watcher,
                                events,
                                parent_watcher,
                            },
                        );
                    }
                    Some(Err(e)) => {
                        log::warn!("Failed to watch directory {:?}: {}", path, e);
                    }
                    None => {
                        log::warn!("File system is not watchable for {:?}", path);
                    }
                }
            }
            None => {
                // 非ローカル表示: このペインの監視は解除する。
                *slot = None;
            }
        }
    }

    /// 全ペインの監視を現在の表示フォルダーへ張り替える (#536)。ペインの追加・削除や
    /// 左ペイン削除による index ずれ（pane 1 → 0 昇格）が起きたときに呼び、各 index の
    /// 監視先を正しく対応させ直す。余剰スロットは `resize_with` で切り詰められ Drop で停止する。
    pub fn reattach_all_watchers(state: &mut WindowState, window: HWND) {
        let pane_count = state.ui.pane_manager.panes.len();
        state.ui.dir_watchers.resize_with(pane_count, || None);
        for pane_index in 0..pane_count {
            DirWatcherController::reattach_watcher(state, window, pane_index);
        }
    }

    /// ペインが表示中の**実ローカルディレクトリ**（存在確認・監視の対象になるパス）。
    ///
    /// 疑似 Physical パス（`onedrive-root://` 等）は `is_absolute=false` で、実ローカル
    /// ディレクトリではなく `ReadDirectoryChangesW` でも監視できないため非ローカル扱いにする
    /// （ツリー監視 `reconcile_tree_watchers` と同じガード）。クラウド/アーカイブ/Shell も `None`。
    fn watched_local_path(state: &WindowState, pane_index: usize) -> Option<std::path::PathBuf> {
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| {
                p.active_tab()
                    .navigator
                    .get_current_path()
                    .as_physical_path()
                    .filter(|p| p.is_absolute())
            })
            .cloned()
    }

    /// 表示中ローカルフォルダー自身が外部で削除/リネームされていないか確認し、消えていれば
    /// 最寄りの存在する祖先へナビゲートする (#552)。フォールバックした場合は `true` を返し、
    /// 呼び出し側（`AppMessage::FsChanged` ハンドラ）は差分適用をスキップする。
    ///
    /// 親ディレクトリ監視 (#552) は self-watcher が報告できない自身の削除/リネームでも通知を
    /// 飛ばすが、通知はあくまで「再確認のきっかけ」であり、存在確認が真の判定。これにより親通知の
    /// 取りこぼし（深い階層の一括削除等）にも頑健になる。非ローカル表示やフォルダーが健在な場合は
    /// `false`（従来の差分適用へ進む）。
    ///
    /// **判定は [`path_presence`] を使い、`Path::exists()` は使わない (#1198)。** 後者は
    /// `CreateFileW` でハンドルを開くため、ネットワークドライブでは数十秒返らないことがある。
    /// ここは差分適用の可否をその場で決める同期経路なので、判定自体が軽くなければならない。
    /// 周期タイマーからの確認は同期では呼ばず [`Self::check_panes_self_deletion`] を通す。
    ///
    /// [`path_presence`]: crate::presentation::utils::path_presence
    pub fn handle_self_deletion(state: &mut WindowState, window: HWND, pane_index: usize) -> bool {
        // 非ローカル表示は対象外（クラウド/アーカイブ/Shell）。
        let Some(current) = DirWatcherController::watched_local_path(state, pane_index) else {
            return false;
        };
        // 「確かに消えている」ときだけ畳む。ネットワーク断など判定不能は健在扱い（#1198）。
        if !crate::presentation::utils::path_presence(&current).is_missing() {
            return false;
        }
        // 最寄りの存在する祖先へフォールバックする。祖先探索はここで初めて走る（消えていると
        // 分かったときだけの経路なので、健在時のコストはゼロ）。
        DirWatcherController::apply_fallback(state, window, pane_index, || {
            nearest_existing_ancestor(&current, |p| {
                !crate::presentation::utils::path_presence(p).is_missing()
            })
        });
        true
    }

    /// 「消えている」と判定されたペインを祖先へ移す (#552)。同期経路
    /// （[`Self::handle_self_deletion`]）と背景確認の完了（[`Self::handle_existence_probed`]）で
    /// **判定後の振る舞いを 1 か所に揃える**ための共有点。
    ///
    /// `ancestor` を遅延で受けるのは、下の in-flight ガードに掛かるときに祖先探索の
    /// ファイルシステム問い合わせごと省くため。
    fn apply_fallback(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        ancestor: impl FnOnce() -> Option<std::path::PathBuf>,
    ) {
        // 消えているが、既にこのペインで列挙が進行中ならフォールバックを再投入しない
        // (#552 PR #555 P1)。削除済みフォルダーは列挙完了まで `current_path` が更新されない
        // ため、存在確認タイマーが毎秒 `request_navigation` を再実行すると in-flight の祖先列挙を
        // キャンセルし続け、低速 FS（ネットワーク/巨大ディレクトリ）でフォールバックが完了しない。
        if state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .is_some_and(|p| p.active_tab().in_flight_listing.is_some())
        {
            return;
        }
        // 祖先が全滅（理論上ドライブ消失）なら何もしない（残骸は残るが無理に遷移先を作らない）。
        let Some(ancestor) = ancestor() else {
            return;
        };
        NavigationController::navigate_to_path(
            state,
            window,
            pane_index,
            VirtualPath::from_physical(ancestor),
            None,
        );
    }

    /// 全ペインの表示中フォルダーが健在かを**背景スレッドで**確かめ始める (#552 / #1198)。
    /// 親より上の階層の外部削除は監視で検知できないため、存在確認タイマー (`WM_TIMER`) から
    /// 毎秒呼ばれる。
    ///
    /// **UI スレッドはここでファイルシステム API を一切呼ばない。** 判定を軽い
    /// `GetFileAttributesW` へ移してもなお、ネットワーク越しの問い合わせを毎秒 UI スレッドで
    /// 回すのは #1192 で踏んだのと同じ賭けになる。結果は
    /// `AppMessage::FolderExistenceProbed` として戻り、[`Self::handle_existence_probed`] が
    /// 受ける。ワーカーはペインごとに 1 本だけ（`folder_existence` の引換券）。
    pub fn check_panes_self_deletion(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        let hwnd_raw = window.0 as isize;
        let pane_count = state.ui.pane_manager.panes.len();
        for pane_index in 0..pane_count {
            // 非ローカル表示は対象外。列挙が進行中のペインもフォールバックできない
            // （PR #555 P1）ので確認ごと省く。
            let Some(path) = DirWatcherController::watched_local_path(state, pane_index) else {
                continue;
            };
            if state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .is_some_and(|p| p.active_tab().in_flight_listing.is_some())
            {
                continue;
            }
            crate::presentation::windows::window_state::folder_existence::begin_probe(
                &state.ui.folder_existence,
                pane_index,
                |ticket| {
                    let probe_path = path.clone();
                    let spawned = std::thread::Builder::new()
                        .name("nf-folder-exists".to_string())
                        .spawn(move || {
                            // 祖先探索も含めてワーカー側で済ませる。祖先を辿る分だけ
                            // ファイルシステムを叩くので、UI スレッドへ戻してからでは遅い。
                            let fallback = DirWatcherController::probe_fallback(&probe_path);
                            // 先に印を下ろす。UI が結果を受けて次の確認を起こせるようにしてから通知する。
                            drop(ticket);
                            if hwnd_raw != 0 {
                                post_app_message(
                                    HWND(hwnd_raw as *mut _),
                                    AppMessage::FolderExistenceProbed {
                                        pane_index,
                                        path: probe_path,
                                        fallback,
                                    },
                                );
                            }
                        });
                    // `thread::spawn` は生成失敗で panic する（UI スレッドからの経路なので
                    // プロセスごと落ちる）。`Builder` で受けて次のタイマーに委ねる。
                    if let Err(e) = spawned {
                        log::warn!("Failed to spawn folder existence probe: {e}");
                    }
                },
            );
        }
    }

    /// 背景スレッドで走る存在確認の本体 (#1198)。`path` が確かに消えていれば遡るべき祖先を返し、
    /// 健在・判定不能・祖先も全滅なら `None`（何もしない）。
    fn probe_fallback(path: &std::path::Path) -> Option<std::path::PathBuf> {
        use crate::presentation::utils::path_presence;
        if !path_presence(path).is_missing() {
            return None;
        }
        nearest_existing_ancestor(path, |p| !path_presence(p).is_missing())
    }

    /// 背景の存在確認（#1198）の結果を受け取る。
    ///
    /// 確認中にそのペインが別の場所へ移っていれば捨てる（今いる場所と無関係な祖先へ飛ばさない）。
    /// `fallback` が `None` なのは健在・判定不能・祖先全滅のいずれかで、どれも何もしないのが正しい。
    pub fn handle_existence_probed(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: std::path::PathBuf,
        fallback: Option<std::path::PathBuf>,
    ) {
        if fallback.is_none() {
            return;
        }
        if DirWatcherController::watched_local_path(state, pane_index).as_deref()
            != Some(path.as_path())
        {
            return;
        }
        DirWatcherController::apply_fallback(state, window, pane_index, || fallback);
    }

    /// `AppMessage::FsChanged` 受信時にペインの監視イベントをドレインし、リストへ差分適用する (#548)。
    ///
    /// Overflow（バッファ溢れ）や監視先とアクティブタブの不一致、stat 不能な場合はフル再列挙
    /// （[`refresh_pane`](Self::refresh_pane)）へフォールバックして #536 の経路を温存する。
    pub fn apply_fs_events(state: &mut WindowState, pane_index: usize) {
        use crate::domain::watcher::FsEvent;

        // 列挙ジョブが in-flight の間（ストリーミング表示中・refresh 中）は差分を適用しない (#533)。
        // この間の表示 model は遷移先の部分列挙で `append_items` により未ソート（到着順）であり、
        // ソート済みを前提とする `apply_diff`/`insert_item` を適用すると不変条件を破って panic /
        // モデル破損を招く。また commit 前は `current_path`/watcher が旧フォルダーを指す。
        //
        // ここではイベントを**ドレインせず watcher のバッファに残す**。`handle_list_dir_complete`
        // が列挙完了後（in-flight クリア・モデル再構築・watcher 張り替え後）に本関数を再度呼んで
        // 保留分を処理する。別フォルダーへ遷移した場合は完了時の `reattach_watcher` が watcher ごと
        // 差し替えて旧イベントを破棄し、同一フォルダー refresh（Replace）の場合は watcher 据え置きの
        // ため保留イベントが取りこぼしなく反映される（PR #556 再レビュー P2）。
        if state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .is_some_and(|p| p.active_tab().in_flight_listing.is_some())
        {
            return;
        }

        // 監視スレッドが蓄積したイベントをドレインする。
        let events = {
            let Some(Some(w)) = state.ui.dir_watchers.get(pane_index) else {
                return;
            };
            let Ok(mut g) = w.events.lock() else {
                return;
            };
            std::mem::take(&mut *g)
        };
        if events.is_empty() {
            return;
        }

        // アクティブタブの表示フォルダーと監視先パス。非ローカルや不一致ならフル再列挙。
        let dir = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| {
                p.active_tab()
                    .navigator
                    .get_current_path()
                    .as_physical_path()
                    // 疑似 Physical パス（onedrive-root:// 等）は is_absolute=false。実ローカル
                    // ディレクトリではなく ReadDirectoryChangesW で監視できないため非ローカル
                    // 扱いにする（ツリー監視 reconcile_tree_watchers と同じガード）。
                    .filter(|p| p.is_absolute())
            })
            .cloned();
        let watch_path = state
            .ui
            .dir_watchers
            .get(pane_index)
            .and_then(|s| s.as_ref())
            .map(|w| w.path.clone());
        let overflow = events.iter().any(|e| matches!(e, FsEvent::Overflow));

        // 非ローカル / 監視先不一致は「イベントの監視元」と「現在表示中ディレクトリ」が異なる
        // 防御経路。別ディレクトリに溜まった rename target を現在側へ適用すると誤選択になるため、
        // ここではリネーム追従名を使わず None でフル再列挙する。
        let (Some(dir), Some(watch_path)) = (dir, watch_path) else {
            let _ = NavigationController::refresh_pane(state, pane_index, None);
            return;
        };
        if dir != watch_path {
            let _ = NavigationController::refresh_pane(state, pane_index, None);
            return;
        }

        // ここから先は dir == watch_path 確定。overflow / stat 失敗でフル再列挙へフォールバック
        // する際の選択追従名 (#546)。フル再列挙は既定で選択を index 復元するため、リネームで
        // 名前が動くと同じ index が別ファイルを指してしまう。フォーカス中アイテムがこのバッチで
        // リネームされていれば、その新名を載せて追従する（非リネーム時は None で従来動作を温存）。
        let focused_name =
            NavigationController::get_focused_item(state, pane_index).map(|i| i.name.clone());
        let fallback_target = rename_follow_target(focused_name.as_deref(), &events);

        if overflow {
            let _ =
                NavigationController::refresh_pane(state, pane_index, fallback_target.as_deref());
            return;
        }

        let view_id = state.ui.pane_manager.panes[pane_index].active_tab().view_id;
        let fs = state.services.file_system.clone();

        for ev in events {
            // FsEvent を ListDiff + roles_updater 用 FileItem へ変換する。追加/更新/リネームは
            // 1 件だけ stat してメタデータを得る（全件再 stat を避ける）。stat 失敗（リネーム直後
            // の削除/移動などで対象が既に消えた等）は差分適用不能なので、このバッチを中断して
            // フル再列挙へフォールバックする（古いエントリが残らないよう #536 経路に委ねる）。
            let (diff, item) = match ev {
                FsEvent::Overflow => continue, // 直上で除外済みだが防御的に。
                FsEvent::Removed(name) => (ListDiff::Remove(name), None),
                FsEvent::Added(name) => match fs.get_item(&dir.join(&name)) {
                    Ok(item) => (ListDiff::Insert(item.clone()), Some(item)),
                    Err(_) => {
                        let _ = NavigationController::refresh_pane(
                            state,
                            pane_index,
                            fallback_target.as_deref(),
                        );
                        return;
                    }
                },
                FsEvent::Modified(name) => match fs.get_item(&dir.join(&name)) {
                    Ok(item) => (
                        ListDiff::Update {
                            name: name.clone(),
                            item: item.clone(),
                        },
                        Some(item),
                    ),
                    Err(_) => {
                        let _ = NavigationController::refresh_pane(
                            state,
                            pane_index,
                            fallback_target.as_deref(),
                        );
                        return;
                    }
                },
                FsEvent::Renamed { old_name, new_name } => {
                    match fs.get_item(&dir.join(&new_name)) {
                        Ok(item) => (
                            ListDiff::Rename {
                                old_name,
                                item: item.clone(),
                            },
                            Some(item),
                        ),
                        Err(_) => {
                            let _ = NavigationController::refresh_pane(
                                state,
                                pane_index,
                                fallback_target.as_deref(),
                            );
                            return;
                        }
                    }
                }
            };
            DirWatcherController::apply_one_list_diff(state, pane_index, view_id, diff, item);
        }

        // 新規に可視となったアイテムのロール解決を投入する（既存の解決済みは安定キーで保持）。
        let viewport = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        RolesController::submit_role_jobs(state, view_id, None, viewport);

        if pane_index == state.ui.pane_manager.active_pane_index {
            StatusUiController::update_ui_state(state);
            StatusUiController::update_status_bar(state);
        }
    }

    /// 1 件の [`ListDiff`] を View（モデル）と `roles_updater` へ整合的に適用する。
    fn apply_one_list_diff(
        state: &mut WindowState,
        pane_index: usize,
        view_id: crate::application::roles_updater::ViewId,
        diff: ListDiff,
        item: Option<crate::domain::FileItem>,
    ) {
        // View（モデル）へ適用。表示位置・安定 ID を得る。対象不在等で None ならスキップ。
        let applied = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return;
            };
            let Some(lv) = pane.active_tab().list_view.as_ref() else {
                return;
            };
            lv.apply_diff(diff)
        };
        let Some(applied) = applied else {
            return;
        };

        // モデルが変化したので世代を進める（#540 経路B）。実行中の背景ソートがあれば、その snapshot は
        // この差分を含まないため完了時に陳腐化として破棄され、同期で再ソートされる。
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.active_tab_mut().bump_sort_generation();
        }

        // 単一ソース化 (#625): 一覧はモデルが唯一の保持先。差分は上の apply_diff でモデルへ
        // 適用済みのため、ここで別途の更新は不要（旧 current_items への二重 remove/insert を廃止）。

        // roles_updater をモデルと同じ位置で増分更新する（resolved/in_flight は安定キーで不変）。
        if let Some(old) = applied.old_pos {
            if let Some(jm) = state.services.job_manager.as_ref() {
                state
                    .ui
                    .roles_updater
                    .remove_role_item(view_id, old, |id| jm.request_cancel(id));
            } else {
                state
                    .ui
                    .roles_updater
                    .remove_role_item(view_id, old, |_| {});
            }
        }
        if let (Some(new), Some(it)) = (applied.new_pos, item.as_ref()) {
            let role_item = crate::application::roles_updater::RoleItem {
                index: applied.source_id,
                path: it.path.clone(),
                file_type: it.file_type,
                name: it.name.clone(),
                is_virtual: false, // ローカル監視のみ（#548 スコープ）。
            };
            state
                .ui
                .roles_updater
                .insert_role_item(view_id, new, role_item);
        }
    }
}

/// フォールバック再列挙時に選択を追従させる名前を決める純粋関数 (#546)。`focused` は
/// フォーカス中アイテムの名前、`events` はこのデバウンスバッチの `FsEvent` 列。focused が
/// このバッチでリネームされていれば、連鎖を辿った最終的な新名を返す（best-effort）。
/// リネームが無い／focused が対象でない場合は `None` を返し、既存の index 復元動作に委ねる。
fn rename_follow_target(
    focused: Option<&str>,
    events: &[crate::domain::watcher::FsEvent],
) -> Option<String> {
    use crate::domain::watcher::FsEvent;
    let mut cur = focused?.to_string();
    let mut renamed = false;
    for ev in events {
        if let FsEvent::Renamed { old_name, new_name } = ev
            && *old_name == cur
        {
            cur = new_name.clone();
            renamed = true;
        }
    }
    renamed.then_some(cur)
}

/// `path` の祖先のうち、`exists` 判定で最初に存在するものを返す (#552)。`path` 自身は除外し、
/// 親→祖父→…の順に遡る。表示フォルダーが外部削除された際のフォールバック先を求めるのに使う。
/// 存在判定を引数で受けることで I/O に依存せず単体テストできる。
fn nearest_existing_ancestor(
    path: &std::path::Path,
    exists: impl Fn(&std::path::Path) -> bool,
) -> Option<std::path::PathBuf> {
    path.ancestors()
        .skip(1)
        .find(|p| exists(p))
        .map(|p| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::watcher::FsEvent;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, enable_role_resolve_jobs,
    };
    use std::path::PathBuf;

    /// 表示中フォルダーが消えていても、周期タイマーの経路は **UI スレッドでは畳まない** (#1198)。
    ///
    /// 存在確認は背景スレッドへ出すので、`check_panes_self_deletion` から戻った直後には
    /// まだ何も起きていないのが正しい。同期実装ならローカル FS は 0ms で「無い」と答えるため
    /// **必ずその場でフォールバックの列挙が投入される**＝速いドライブでも非同期性を検出できる
    /// （#1192 の「直後に値が `None`」と同じ型のテスト）。
    ///
    /// 対照として、差分適用の可否をその場で決める同期経路（`AppMessage::FsChanged` 由来）は
    /// 従来どおりその場で畳むことも見る。両者が同じ判定に基づいて別の起こし方をしている、という
    /// のがこの修正の要なので、片方だけでは配線の取り違えを捕まえられない。
    #[test]
    fn periodic_existence_check_does_not_fall_back_synchronously() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());

        // 実在しないローカルパスを表示中にする。祖先の `C:\` は実在するのでフォールバック先はある。
        let gone = PathBuf::from("C:\\nextfiler-1198-does-not-exist");
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(gone));

        DirWatcherController::check_panes_self_deletion(&mut state, window);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "周期タイマーの存在確認は背景で走るべきで、その場ではフォールバックしない"
        );

        assert!(
            DirWatcherController::handle_self_deletion(&mut state, window, 0),
            "同期経路は「消えている」と判定すべき"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "同期経路はその場で祖先への列挙を投入する"
        );
    }

    /// 背景確認の結果は、**確認中に移動していれば捨てる** (#1198)。
    ///
    /// 数十秒かかりうる確認なので、戻ってきた頃には別の場所を見ていることがある。照合しないと
    /// 「今いる場所と無関係な祖先へ勝手に飛ぶ」ことになる。
    #[test]
    fn existence_probe_result_is_dropped_when_pane_moved_away() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());

        // 確認したのは `C:\gone` だが、今は `C:\` を見ている（= create_test_state の初期パス）。
        DirWatcherController::handle_existence_probed(
            &mut state,
            window,
            0,
            PathBuf::from("C:\\gone"),
            Some(PathBuf::from("C:\\")),
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "確認中に移動していれば結果は捨てるべき"
        );
    }

    fn renamed(old: &str, new: &str) -> FsEvent {
        FsEvent::Renamed {
            old_name: old.to_string(),
            new_name: new.to_string(),
        }
    }

    #[test]
    fn rename_follow_target_follows_focused_rename() {
        let events = vec![FsEvent::Added("x.txt".into()), renamed("a.txt", "b.txt")];
        assert_eq!(
            rename_follow_target(Some("a.txt"), &events),
            Some("b.txt".to_string())
        );
    }

    #[test]
    fn rename_follow_target_ignores_unrelated_rename() {
        let events = vec![renamed("other.txt", "renamed.txt")];
        // フォーカス中アイテムが対象でなければ None（index 復元動作を温存）。
        assert_eq!(rename_follow_target(Some("a.txt"), &events), None);
    }

    #[test]
    fn rename_follow_target_follows_chain() {
        // デバウンス窓内で連鎖した場合は最終新名まで辿る。
        let events = vec![renamed("a.txt", "b.txt"), renamed("b.txt", "c.txt")];
        assert_eq!(
            rename_follow_target(Some("a.txt"), &events),
            Some("c.txt".to_string())
        );
    }

    #[test]
    fn rename_follow_target_none_without_rename() {
        let events = vec![
            FsEvent::Added("x.txt".into()),
            FsEvent::Removed("y.txt".into()),
        ];
        assert_eq!(rename_follow_target(Some("a.txt"), &events), None);
        // focused 自体が無い場合も None。
        assert_eq!(
            rename_follow_target(None, &[renamed("a.txt", "b.txt")]),
            None
        );
    }

    #[test]
    fn nearest_existing_ancestor_skips_self_and_missing_parents() {
        // C:\a\b\c が表示中で a だけが残っている（b, c は削除済み）→ C:\a へ遡る。
        let existing: std::collections::HashSet<PathBuf> =
            [PathBuf::from("C:\\a"), PathBuf::from("C:\\")]
                .into_iter()
                .collect();
        let path = PathBuf::from("C:\\a\\b\\c");
        assert_eq!(
            nearest_existing_ancestor(&path, |p| existing.contains(p)),
            Some(PathBuf::from("C:\\a"))
        );
    }

    #[test]
    fn nearest_existing_ancestor_returns_immediate_parent_when_present() {
        let path = PathBuf::from("C:\\foo\\bar");
        // 親 C:\foo が健在ならそれを返す（自身 bar は除外）。
        assert_eq!(
            nearest_existing_ancestor(&path, |p| p == std::path::Path::new("C:\\foo")),
            Some(PathBuf::from("C:\\foo"))
        );
    }

    #[test]
    fn nearest_existing_ancestor_none_when_all_gone() {
        let path = PathBuf::from("C:\\foo\\bar");
        assert_eq!(nearest_existing_ancestor(&path, |_| false), None);
    }
}
