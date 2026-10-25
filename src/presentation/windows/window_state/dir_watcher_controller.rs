use super::WindowState;
use super::{
    MetadataSortController, NavigationController, RolesController, StatusUiController,
    TreeController,
};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::ListDiff;
use windows::Win32::Foundation::HWND;

/// フォルダーサイズの永続キャッシュ（#1415）を、監視イベントの対象へ無効化する。
///
/// `dir` 自身と祖先は常に無効化する（配下の変更は祖先の合計にも効く）。イベントが指す子は
/// 配下ごと無効化する——リネームは旧名・新名の両方（旧名側は既に存在しないが、キーが残って
/// いると二度と上書きされない）。`overflow`（情報欠落）のときはどの子が変わったか分からない
/// ので、`dir` の配下すべてを無効化する。
fn invalidate_folder_size_cache_for_events(
    cache: &crate::application::folder_size_cache::FolderSizeCache,
    dir: &std::path::Path,
    events: &[crate::domain::watcher::FsEvent],
    overflow: bool,
) {
    use crate::domain::watcher::FsEvent;
    cache.invalidate_with_ancestors(&VirtualPath::from_physical(dir.to_path_buf()));
    if overflow {
        cache.invalidate_subtree(&VirtualPath::from_physical(dir.to_path_buf()));
        return;
    }
    for event in events {
        match event {
            FsEvent::Added(name) | FsEvent::Removed(name) | FsEvent::Modified(name) => {
                cache.invalidate_subtree(&VirtualPath::from_physical(dir.join(name)));
            }
            FsEvent::Renamed { old_name, new_name } => {
                cache.invalidate_subtree(&VirtualPath::from_physical(dir.join(old_name)));
                cache.invalidate_subtree(&VirtualPath::from_physical(dir.join(new_name)));
            }
            FsEvent::Overflow => {}
        }
    }
}

pub struct DirWatcherController;

impl DirWatcherController {
    /// 指定ペインの現在パスに合わせてローカルフォルダー監視 (#536) を張り替える。
    ///
    /// `Physical` フォルダーなら（未監視 or 監視先が異なるとき）`DirectoryWatcher` を生成し、
    /// 監視中だった旧フォルダーは `Drop` で停止させる。非ローカル（クラウド/アーカイブ/Shell）
    /// なら監視を解除する。同一パスへの再装着は no-op（refresh での無駄な張り替えを防ぐ）。
    ///
    /// ここは UI スレッド（ナビ完了・タブ切替・ペイン増減）から呼ばれるが、`watch()` の装着も
    /// 旧監視の `Drop` もブロックしない (#1214)。ハンドルのオープン/クローズはワーカー側で行われ、
    /// オープン失敗（実体のないパス・一時的なネットワーク断等）はワーカー自身がリトライで回復する
    /// （ここからは観測できず、同一パスガードで再装着もされないため）。
    ///
    /// **自動更新のチューニング (#1375) は「監視したいパス」を潰す形で効かせる。** 一時停止中・
    /// 除外パターン該当・項目数が閾値以上のときは `None` に倒れ、非ローカル表示と同じ経路で
    /// 監視が外れる。同一パスガードの**手前**で潰れるので、既に張ってある監視も方針が変わった
    /// 時点で落ちる（閾値を超えるまで増えたフォルダーがそのまま監視され続ける、という穴が
    /// 構造的に生じない）。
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
        // 自動更新のチューニング (#1375)。項目数は**このペインが今そのフォルダーを表示している
        // ときだけ**分かるので、判定材料も同じ組から取る。
        let new_path = new_path.filter(|path| {
            state
                .ui
                .watch
                .allows(path, Self::watched_item_count(state, pane_index))
        });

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
                // デバウンス窓は監視ごとに渡し切り (#1375)。設定変更で変わったときは
                // `on_settings_changed` が全監視を張り直す。
                let debounce = state.ui.watch.debounce();
                let watch_result = fs.as_watchable().map(|w| {
                    w.watch(
                        &path,
                        Box::new(on_fs_changed),
                        Some(events.clone()),
                        debounce,
                    )
                });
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
                                    debounce,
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

        // 検索結果一覧（`search://`）の追従 (#2250)。監視を張る入口はここ 1 か所に閉じる。
        DirWatcherController::reattach_search_watcher(state, window, pane_index);
    }

    /// 検索結果一覧（`search://`）の起点ごとの再帰監視を張り替える (#2250)。
    ///
    /// 張る条件は次のすべて:
    /// - ペインのカレントが `VirtualPath::Search { .. }`
    /// - 自動更新が一時停止中でない
    /// - `navigator.get_current_fs().as_live_search()` が `Some`（Walk/Index 戦略のローカル
    ///   検索のみ。空フォルダー条件・サーバーサイド検索は対象外）
    ///
    /// 起点は [`LiveSearchFileSystem::watch_roots`] のうち `state.ui.watch.allows` が真のものだけ。
    /// **項目数の閾値は適用しない**——再帰監視の負荷は結果件数ではなく起点配下の規模で決まり、
    /// それは走査しないと分からない。分からなければ張る側へ倒す
    /// （`docs/dev/architecture/directory_watcher.md` と同じ非対称）。起点が 1 つも残らなければ
    /// 張らない。
    ///
    /// 監視は `state.services.file_system.as_watchable()`（ローカル FS。ペインの
    /// `navigator.get_current_fs()` は `SearchFileSystem` そのもので `as_watchable()` は持たない）
    /// を通す——ローカルフォルダー監視 (#536) と同じ経路。
    ///
    /// [`LiveSearchFileSystem::watch_roots`]: crate::domain::live_search::LiveSearchFileSystem::watch_roots
    fn reattach_search_watcher(state: &mut WindowState, window: HWND, pane_index: usize) {
        let pane_count = state.ui.pane_manager.panes.len();
        state.ui.search_watchers.resize_with(pane_count, || None);

        fn clear(state: &mut WindowState, pane_index: usize) {
            if let Some(slot) = state.ui.search_watchers.get_mut(pane_index) {
                *slot = None;
            }
        }

        let Some((listing, fs)) = state.ui.pane_manager.panes.get(pane_index).map(|p| {
            (
                p.active_tab().navigator.get_current_path().clone(),
                p.active_tab().navigator.get_current_fs(),
            )
        }) else {
            clear(state, pane_index);
            return;
        };
        // 自動更新の一時停止中は張らない（`allows` の中でも見られるが、起点解決や FS ケイパビリティ
        // 問い合わせ自体を省くためここでも明示的に見る）。
        if !matches!(listing, VirtualPath::Search { .. }) || state.ui.watch.is_paused() {
            clear(state, pane_index);
            return;
        }

        let Some(live) = fs.as_live_search() else {
            clear(state, pane_index);
            return;
        };
        let roots: Vec<std::path::PathBuf> = live
            .watch_roots()
            .into_iter()
            .filter(|root| state.ui.watch.allows(root, None))
            .collect();
        if roots.is_empty() {
            clear(state, pane_index);
            return;
        }

        // 同一 listing かつ同一起点列で、どの監視もまだ動いているなら何もしない。起点フォルダーが
        // 消えると監視は黙って終わる（#572）ので、生死まで見ないと F5 でも張り直されない
        // （セルフレビュー medium）。張り直した監視は起点が戻るまでオープンを再試行する（#1214）。
        if let Some(Some(active)) = state.ui.search_watchers.get(pane_index)
            && active.listing == listing
            && active.roots.len() == roots.len()
            && active
                .roots
                .iter()
                .zip(roots.iter())
                .all(|(rw, r)| &rw.root == r && rw.watcher.is_alive())
        {
            return;
        }

        // 旧監視を停止してから新規装着する。
        clear(state, pane_index);

        let watch_fs = state.services.file_system.clone();
        let hwnd_raw = window.0 as isize;
        let debounce = state.ui.watch.debounce();
        let mut root_watches = Vec::new();
        for root in roots {
            let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let on_fs_changed = move || {
                crate::presentation::windows::main_window::app_message::post_app_message(
                    windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                    crate::presentation::windows::main_window::app_message::AppMessage::FsChanged {
                        pane_index,
                    },
                );
            };
            let watch_result = watch_fs.as_watchable().map(|w| {
                w.watch_subtree(
                    &root,
                    Box::new(on_fs_changed),
                    Some(events.clone()),
                    debounce,
                )
            });
            match watch_result {
                Some(Ok(watcher)) => {
                    root_watches.push(
                        crate::presentation::windows::window_state::state::SearchRootWatch {
                            root,
                            watcher,
                            events,
                        },
                    );
                }
                Some(Err(e)) => {
                    log::warn!("Failed to watch search root {:?}: {}", root, e);
                }
                None => {
                    log::warn!("File system is not watchable for search root {:?}", root);
                }
            }
        }
        if root_watches.is_empty() {
            return;
        }
        if let Some(slot) = state.ui.search_watchers.get_mut(pane_index) {
            *slot = Some(
                crate::presentation::windows::window_state::state::ActiveSearchWatch {
                    listing,
                    roots: root_watches,
                    cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                },
            );
        }
    }

    /// 自動更新（ディレクトリ監視）の一時停止をトグルする (#1375)。切り替え**後**に停止中なら
    /// `true` を返す。
    ///
    /// 停止では一覧・親・ツリーの監視をすべて落とし、存在確認タイマーも空回りさせる
    /// （[`Self::check_panes_self_deletion`]）。再開では監視を張り直したうえで、
    /// **止めていた間に起きた変更を取り込み直す**——張り直すだけでは、停止中の作成/削除は
    /// イベントが二度と来ないため一覧もツリーも古いまま残る。
    pub fn toggle_auto_update(state: &mut WindowState, window: HWND) -> bool {
        let paused = state.ui.watch.toggle_paused();
        Self::reapply_watch_policy(state, window);
        if !paused {
            Self::resync_after_resume(state, window);
        }
        StatusUiController::update_status_info(state);
        paused
    }

    /// 今の方針（一時停止・除外・閾値・デバウンス窓）へ全監視を合わせ直す (#1375)。
    ///
    /// **いったん全部落としてから張り直す。** 張り替えは「同一パスなら何もしない」ガードを
    /// 持つため、パスが変わらない変更（デバウンス窓・除外の追加・閾値の変更）は落とさないと
    /// 反映されない。ここを通るのは一時停止のトグル・設定変更・ドライブの取り外し
    /// （#1495）・ネットワークドライブの切断（#1378）の 4 経路（後の 2 本は
    /// `EjectController::reapply_everywhere` と `AppMessage::ReapplyWatchPolicy` 経由）で、
    /// どれも利用者の明示的な操作なので、張り直しのコストは問題にならない。
    pub fn reapply_watch_policy(state: &mut WindowState, window: HWND) {
        state.ui.dir_watchers.clear();
        state.ui.search_watchers.clear();
        state.ui.tree_watch.watchers.clear();
        Self::reattach_all_watchers(state, window);
        TreeController::reconcile_tree_watchers(state, window);
    }

    /// 自動更新を再開したときに、止めていた間の変更を取り込み直す (#1375)。
    ///
    /// 一覧は全ペインを再列挙し（アクティブでないペインも止まっていたので同じだけ古い）、
    /// ツリーは監視対象と同じノードの子を取り直す。どちらも既存の非同期経路
    /// （列挙ジョブ / 展開ジョブ）に乗せるので UI スレッドは止まらない。
    pub(crate) fn resync_after_resume(state: &mut WindowState, window: HWND) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let _ = NavigationController::refresh_pane(state, pane_index, None);
        }
        TreeController::reload_watched_nodes(state, window);
    }

    /// 全ペインの監視を現在の表示フォルダーへ張り替える (#536)。ペインの追加・削除や
    /// 左ペイン削除による index ずれ（pane 1 → 0 昇格）が起きたときに呼び、各 index の
    /// 監視先を正しく対応させ直す。余剰スロットは `resize_with` で切り詰められ Drop で停止する。
    pub fn reattach_all_watchers(state: &mut WindowState, window: HWND) {
        let pane_count = state.ui.pane_manager.panes.len();
        state.ui.dir_watchers.resize_with(pane_count, || None);
        state.ui.search_watchers.resize_with(pane_count, || None);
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

    /// 項目数の閾値 (#1375) に渡す「このペインが表示中のフォルダーの項目数」。
    ///
    /// 列挙が進行中の間は `None`（＝分からない）を返す。ストリーミング中のモデルは途中までしか
    /// 積まれておらず、その件数で判定すると**大きいフォルダーほど「まだ少ない」と見えて**
    /// 閾値を素通りする。列挙完了時に `handle_list_dir_complete` が本関数の呼び出し元
    /// （`reattach_watcher`）を通るので、確定した件数での判定はそこで必ず行われる。
    ///
    /// 件数はステータスバーの表示と同じ「モデルが唯一の保持先」(#625) から引く。フィルターで
    /// 隠れている行も監視イベントは飛んでくるので、可視件数ではなく**全件**を使う。
    fn watched_item_count(state: &WindowState, pane_index: usize) -> Option<usize> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let tab = pane.active_tab();
        if tab.in_flight_listing.is_some() {
            return None;
        }
        tab.list_view.as_ref().map(|lv| lv.total_item_count())
    }

    /// 表示中ローカルフォルダー自身が外部で削除/リネームされていないか確認し、消えていれば
    /// 最寄りの存在する祖先へナビゲートする (#552)。フォールバックした場合は `true` を返し、
    /// 呼び出し側（`AppMessage::FsChanged` ハンドラー）は差分適用をスキップする。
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
        // 自動更新の一時停止中は畳まない (#1375、PR#1640 レビュー P2)。**停止した瞬間に監視を
        // 落としても、直前に投函された `FsChanged` はキューに残っている。** それをそのまま
        // 処理すると、「停止中」と出したあとでペインが祖先へ勝手に移動する。取りこぼした変更は
        // 再開時の resync が拾う。
        if state.ui.watch.is_paused() {
            return false;
        }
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
            .map(VirtualPath::from_physical)
        });
        true
    }

    /// ペインが表示中の場所（ローカル・非ローカルを問わない）。
    fn current_pane_path(state: &WindowState, pane_index: usize) -> Option<VirtualPath> {
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.get_current_path().clone())
    }

    /// 「消えている」と判定されたペインを畳む (#552)。同期経路
    /// （[`Self::handle_self_deletion`]）と背景確認の完了（[`Self::handle_existence_probed`]）で
    /// **判定後の振る舞いを 1 か所に揃える**ための共有点。ローカルと非ローカル、監視あり
    /// （周期タイマー）と監視なし（列挙後の 1 回）の 4 経路がすべてここへ入る。
    ///
    /// `ancestor` を遅延で受けるのは、下の in-flight ガードに掛かるときに祖先探索の
    /// ファイルシステム問い合わせごと省くため。
    ///
    /// **畳み方は 2 つあり、選ぶのは設定だけ (#1991)。** 既定は従来どおり祖先へ移り、
    /// `watch.on_folder_gone = "close-tab"` ならそのタブを閉じる。**どちらを選んでも「いつ
    /// 畳むか」は変わらない**——判定（`Missing` だけを消滅とみなす・一時停止中は動かない・
    /// 列挙中は見送る・祖先が全滅なら何もしない）はここより上のまま共有で、設定が差し替えるのは
    /// 動詞だけ。とくに**祖先が求まったときにしか閉じない**ので、リムーバブルの取り外しや
    /// マップ解除（#661）はフォールバック先ごと消えて「何もしない」に落ち、閉じるための条件を
    /// 別に設けずに済んでいる。
    fn apply_fallback(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        ancestor: impl FnOnce() -> Option<VirtualPath>,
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
        // 設定は畳むたびに読む（`tab_ops` の新規タブ経路と同じ規約で、設定ダイアログで変えた
        // 直後の 1 回目から効かせるため）。ここは「確かに消えている」と分かったときにしか通らない
        // 稀な経路なので、TOML の解析を挟んでも体感に出ない。
        let closes_tab = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
            .closes_tab_when_folder_gone();
        if closes_tab && DirWatcherController::close_gone_tab(state, window, pane_index) {
            return;
        }
        NavigationController::navigate_to_path_as_fallback(
            state, window, pane_index, ancestor, None,
        );
    }

    /// 消えたフォルダーを表示していたタブを閉じる (#1991)。実際に閉じたら `true`。
    ///
    /// 閉じるのは [`tab_ops::close_tabs`] へ委譲する——タブを閉じる後始末（ホームとの入れ替え・
    /// 再列挙・監視の張り替え・Panel 通知・フォーカス復元・レイアウト）は #1428 でそこへ 1 本化
    /// してあり、ここで書き直すと片方だけ落とす。
    ///
    /// **最後の 1 枚は閉じない**（`close_tabs` の規則）。そのとき `false` を返して呼び出し元の
    /// 祖先への移動へ落ちるのが「落とし先」で、枚数によってペインを畳んだり `home://` へ飛ばしたり
    /// はしない——落とし先が枚数で変わると、同じ設定なのに起きることが説明できなくなる。
    ///
    /// 閉じたことはトーストで知らせる。祖先へ移った場合はアドレスバーとツリーに移動の痕跡が残るが、
    /// タブが消えると画面に何も残らない。名前は [`display_safe`] を通す (#1987)——消えたのが
    /// `photo\u{202E}gnp.exe` のような名前でも、綴りをそのまま出さない。
    ///
    /// **閉じたタブの記録（#1343）には残さない。** `close_tabs` は 1 枚ぶんを積むが、ここで閉じる
    /// のは「確かに消えている」と判定した場所——記録に残すと、「閉じたタブを開き直す」がその場所を
    /// 開いて列挙に失敗し、同じ判定でまた閉じて**同じ記録が先頭へ戻り続ける**（セルフレビュー
    /// high）。その下にある、利用者が自分で閉じたタブへは二度と届かない。閉じた直後に積まれた
    /// 1 件を取り出して捨てる。
    ///
    /// [`tab_ops::close_tabs`]: crate::presentation::keyboard::tab_ops::close_tabs
    /// [`display_safe`]: crate::domain::suspicious_name::display_safe
    fn close_gone_tab(state: &mut WindowState, window: HWND, pane_index: usize) -> bool {
        use crate::presentation::components::toast_notification::ToastOptions;

        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let active = pane.active_tab_index();
        // 名前は閉じる前に採る（閉じたあとの `pane` は別のタブを指している）。
        let name = gone_display_name(pane.get_current_path());

        if !unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs(state, window, pane_index, &[active])
        } {
            return false;
        }
        // 消えた場所は開き直せない（上の解説）。`close_tabs` が `&[active]` で積むのは
        // ちょうど 1 件なので、その 1 件を捨てる。
        let _ = state.ui.pane_manager.pop_closed_tab();

        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(crate::fl!(
                "toast-tab-closed-folder-gone",
                name = name
            )));
        }
        true
    }

    /// 全ペインの表示中**ローカル**フォルダーが健在かを**背景スレッドで**確かめ始める
    /// (#552 / #1198)。親より上の階層の外部削除は監視で検知できないため、存在確認タイマー
    /// (`WM_TIMER`) から毎秒呼ばれる。
    ///
    /// **UI スレッドはここでファイルシステム API を一切呼ばない。** 判定を軽い
    /// `GetFileAttributesW` へ移してもなお、ネットワーク越しの問い合わせを毎秒 UI スレッドで
    /// 回すのは #1192 で踏んだのと同じ賭けになる。結果は
    /// `AppMessage::FolderExistenceProbed` として戻り、[`Self::handle_existence_probed`] が
    /// 受ける。ワーカーはペインごとに 1 本だけ（`folder_existence` の引換券）。
    ///
    /// **非ローカル表示（クラウド・接続型 FS・アーカイブ）はここでは見ない (#1310)。** 判定手段が
    /// `GetFileAttributesW` ではなくサービスへの 1 往復になるため、毎秒回すとペインの数だけ
    /// API を叩き続けることになる（クォータ・課金・レート制限）。監視を持たない FS は代わりに
    /// **列挙が終わった直後**に一度だけ確かめる（[`Self::begin_existence_probe`]）。監視の有無で
    /// 起こし方だけが違い、判定と祖先探索は同じ経路を通る。
    pub fn check_panes_self_deletion(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        let hwnd_raw = window.0 as isize;
        for (pane_index, path) in Self::panes_to_probe(state) {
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
                            let fallback = DirWatcherController::probe_fallback(&probe_path)
                                .map(VirtualPath::from_physical);
                            // 先に印を下ろす。UI が結果を受けて次の確認を起こせるようにしてから通知する。
                            drop(ticket);
                            if hwnd_raw != 0 {
                                post_app_message(
                                    HWND(hwnd_raw as *mut _),
                                    AppMessage::FolderExistenceProbed {
                                        pane_index,
                                        path: VirtualPath::from_physical(probe_path),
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

    /// 周期タイマーで存在確認を起こすペインと、その確認先パス。
    ///
    /// [`Self::check_panes_self_deletion`] の判定部を分けてあるのは、**起こさない条件を
    /// テストから確かめられるようにする**ため。確認は背景スレッドへ出て即座に終わりうるので、
    /// 「ワーカーが起きたか」を後から観測すると速いマシンでだけ緑になる（起きた痕跡が消える）。
    /// 判定だけを純粋関数にしておけば、条件は状態から決定的に確かめられる。
    ///
    /// 除くのは 3 つ:
    ///
    /// - **自動更新の一時停止中**（#1375）。監視だけ止めてここを回し続けると、止めているつもりの
    ///   ペインが**勝手に祖先へ移動する**（この確認は消えていれば遷移まで行う）。毎秒ペインの数だけ
    ///   背景スレッドを起こすコストも止まる。
    /// - **非ローカル表示**（クラウド・接続型 FS・アーカイブ）。#1310 の別経路が受け持つ。
    /// - **列挙が進行中のペイン**。フォールバックできない（PR #555 P1）ので確認ごと省く。
    fn panes_to_probe(state: &WindowState) -> Vec<(usize, std::path::PathBuf)> {
        if state.ui.watch.is_paused() {
            return Vec::new();
        }
        (0..state.ui.pane_manager.panes.len())
            .filter(|pane_index| {
                !state
                    .ui
                    .pane_manager
                    .panes
                    .get(*pane_index)
                    .is_some_and(|p| p.active_tab().in_flight_listing.is_some())
            })
            .filter_map(|pane_index| {
                Some((
                    pane_index,
                    DirWatcherController::watched_local_path(state, pane_index)?,
                ))
            })
            .collect()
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

    /// 監視を持たない FS（クラウド・接続型・アーカイブ）のペインについて、表示中フォルダーが
    /// 健在かを**背景スレッドで**一度だけ確かめ始める (#1310)。
    ///
    /// ローカルとの違いは 2 点だけで、判定後の振る舞い（[`Self::apply_fallback`]）も結果の受け口
    /// （[`Self::handle_existence_probed`]）も共有する:
    ///
    /// - **判定手段**: `GetFileAttributesW` ではなく `FileSystem::try_exists`（#2164。それ以前は
    ///   `get_item` の失敗を振り分けていた）。「確かに無い」（`Ok(false)`）は各 FS が
    ///   [`AppError::PathNotFound`] から写しており、通信断・認証切れは `Err` のまま上がって
    ///   [`presence_from_app_error`] が `Unknown` ＝在る側に倒すので、ネットワークが切れただけで
    ///   表示中フォルダーから飛ばされることはない。
    /// - **起こす頻度**: 周期タイマーではなく、**列挙が終わった直後に 1 回だけ**
    ///   （呼び出し元は [`DirectoryListingController::handle_list_dir_complete`]）。1 秒周期で
    ///   サービスを叩き続けないための制約であると同時に、`in_flight_listing` が下りた後に
    ///   起こすことで [`Self::apply_fallback`] の in-flight ガードと競合しない。
    ///
    /// 対象外にするものが 2 つある:
    ///
    /// - **ルート**（サービスのトップ・セクション見出し）。中身は config とデバイス列挙から決まる
    ///   もので、ファイル操作では消えない。
    /// - **シェル名前空間に根ざす場所**（`shell://` のごみ箱等と、それを基底にした検索結果、
    ///   [`is_rooted_in_shell_namespace`]）。`ShellFileSystem` の存在確認は
    ///   `SHCreateItemFromParsingName`＝**COM を初期化したスレッドでしか成功しない**呼び出しで、
    ///   ここで起こすワーカーは初期化していない。しかも `try_exists` を上書きしておらず既定の
    ///   `Ok(exists())` が失敗を `false` に畳むため、そのまま通すと**健在の名前空間を「確かに
    ///   無い」と読んで**しまう。ごみ箱基点の検索（#1586）は `search://` 自身が基底の
    ///   `try_exists` へ委譲する（#2164）ので、基底まで見て除外する。
    ///
    /// 残るアーカイブと検索結果・タグ集約は通す。`try_exists` が測るのは書庫内のエントリ・検索の
    /// 基底フォルダー・タグ定義の実在で（#2164）、どれも消えていれば祖先へ移ってよい場所であり、
    /// 読めなかった失敗は `Err`（`ArchiveError` / 基底 FS の理由）のまま `Unknown` に倒れる。
    /// 祖先探索は書庫ルートで打ち切る（[`nearest_existing_ancestor_vpath`]、#2174）——その上は
    /// 書庫 FS では確かめられない。
    ///
    /// 確認を起こしたら `true`。ローカル表示・ルート・列挙が進行中・確認が既に走っている、の
    /// いずれかで起こさなかったときは `false`。列挙失敗の経路はこの戻り値でエラー通知を伏せるか
    /// 決めるので、**起こさなかったのに黙る**ということが構造的に起きない。
    ///
    /// [`presence_from_app_error`]: crate::presentation::utils::presence_from_app_error
    /// [`AppError::PathNotFound`]: crate::domain::error::AppError::PathNotFound
    /// [`DirectoryListingController::handle_list_dir_complete`]:
    ///     crate::presentation::windows::window_state::DirectoryListingController::handle_list_dir_complete
    pub fn begin_existence_probe(state: &mut WindowState, window: HWND, pane_index: usize) -> bool {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        use crate::presentation::windows::window_state::folder_existence;

        // ローカル表示は周期タイマー（`check_panes_self_deletion`）の担当。二重に確かめない。
        if DirWatcherController::watched_local_path(state, pane_index).is_some() {
            return false;
        }
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        // 列挙が進行中のペインはフォールバックできない（PR #555 P1）ので確認ごと省く。
        if pane.active_tab().in_flight_listing.is_some() {
            return false;
        }
        let current = pane.get_current_path().clone();
        if current.is_root_location() || is_rooted_in_shell_namespace(&current) {
            return false;
        }
        let fs = pane.get_current_fs();

        let hwnd_raw = window.0 as isize;
        let mut started = false;
        folder_existence::begin_probe(&state.ui.folder_existence, pane_index, |ticket| {
            let spawned = std::thread::Builder::new()
                .name("nf-folder-exists".to_string())
                .spawn(move || {
                    // 祖先探索も含めてワーカー側で済ませる。祖先 1 段ごとにサービスへ 1 往復
                    // するので、UI スレッドへ戻してからでは遅い。
                    let fallback =
                        DirWatcherController::probe_fallback_vpath(fs.as_ref(), &current);
                    // 先に印を下ろす。UI が結果を受けて次の確認を起こせるようにしてから通知する。
                    drop(ticket);
                    if hwnd_raw != 0 {
                        post_app_message(
                            HWND(hwnd_raw as *mut _),
                            AppMessage::FolderExistenceProbed {
                                pane_index,
                                path: current,
                                fallback,
                            },
                        );
                    }
                });
            // `thread::spawn` は生成失敗で panic する（UI スレッドからの経路なので
            // プロセスごと落ちる）。`Builder` で受けて次の列挙完了に委ねる。
            match spawned {
                Ok(_) => started = true,
                Err(e) => log::warn!("Failed to spawn folder existence probe: {e}"),
            }
        });
        if !started {
            // ここまで来て起こせなかったのは「同じペインの確認が既に進行中」か「スレッドを
            // 起こせなかった」のどちらか。**要求を落としたままにしない**（レビュー P2）。
            // 監視を持たない FS には周期タイマーが無いので、この 1 回を逃すと二度と確かめ
            // られない。引換券が空く瞬間（[`Self::handle_existence_probed`]）に拾い直す。
            folder_existence::mark_pending(&state.ui.folder_existence, pane_index);
        }
        started
    }

    /// 監視を持たない FS 向けの存在確認本体 (#1310)。背景スレッドで走る。
    /// `path` が確かに消えていれば遡るべき祖先を返し、健在・判定不能・祖先全滅なら `None`。
    /// 祖先は `path` と同じ `fs` で確かめるので、探索はその `fs` の天井（書庫ルート）を越えない
    /// （#2174）。
    fn probe_fallback_vpath(
        fs: &dyn crate::domain::file_system::FileSystem,
        path: &VirtualPath,
    ) -> Option<VirtualPath> {
        use crate::presentation::utils::fs_path_presence;
        if !fs_path_presence(fs, path).is_missing() {
            return None;
        }
        nearest_existing_ancestor_vpath(path, |p| fs_path_presence(fs, p))
    }

    /// 背景の存在確認（#1198 / #1310）の結果を受け取る。
    ///
    /// 確認中にそのペインが別の場所へ移っていれば捨てる（今いる場所と無関係な祖先へ飛ばさない）。
    /// `fallback` が `None` なのは健在・判定不能・祖先全滅のいずれかで、どれも何もしないのが正しい。
    ///
    /// 同定は canonical URL で行う。`VirtualPath` / `PathBuf` の直接比較はドライブ相対表記や
    /// フラット ID の表記ゆれで取りこぼす（#958 / #1164）。
    ///
    /// **結果は捨てても、確認の要求は捨てない**（レビュー P2）。ここは引換券が空いた直後に呼ばれる
    /// 唯一の UI スレッド地点なので、進行中の確認に阻まれて起こせなかった要求
    /// （`folder_existence::mark_pending`）を拾い直す場所も兼ねる。監視を持たない FS には周期
    /// タイマーが無いため、ここで拾わないとその場所は二度と確かめられない — タブ切替は
    /// `NavKind::Replace` の再列挙を起こす（`tab_ops::switch_tab`）ので、確認中のタブ切替で
    /// 現実に踏む。
    pub fn handle_existence_probed(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        fallback: Option<VirtualPath>,
    ) {
        use crate::presentation::windows::window_state::folder_existence;

        // 自動更新の一時停止中は結果ごと捨てる (#1375、PR#1640 レビュー P2)。**確認は停止の前に
        // 走り出していることがある**——判定はネットワークドライブで数十秒かかりうるので
        // （#1198 の実測 47.6s）、`panes_to_probe` で新規の確認を止めても、走行中のものが
        // 停止後に着地する。そのまま処理すると「停止中」と出したあとでペインが祖先へ勝手に
        // 移動する。引換券はワーカーが投函前に落としているのでここで解放するものは無い。
        // 取りこぼした要求（`mark_pending`）は印のまま残し、再開後の確認で拾い直す。
        if state.ui.watch.is_paused() {
            return;
        }

        let probed_current = DirWatcherController::current_pane_path(state, pane_index)
            .is_some_and(|current| current.to_canonical_url() == path.to_canonical_url());

        if probed_current {
            // 今の場所を確かめた結果。取りこぼした要求はもう意味を持たないので印を落とす
            // （落とさないと、確認済みの場所へ無駄な往復をもう 1 回投げることになる）。
            folder_existence::take_pending(&state.ui.folder_existence, pane_index);
            if fallback.is_some() {
                DirWatcherController::apply_fallback(state, window, pane_index, || fallback);
            }
            return;
        }

        // 確認中に移動していた。結果は捨てるが、移動先の確認が「既に確認中」で弾かれていたなら
        // ここで起こし直す。
        if folder_existence::take_pending(&state.ui.folder_existence, pane_index) {
            DirWatcherController::begin_existence_probe(state, window, pane_index);
        }
    }

    /// `AppMessage::FsChanged` 受信時にペインの監視イベントをドレインし、リストへ差分適用する (#548)。
    ///
    /// Overflow（バッファ溢れ）や監視先とアクティブタブの不一致、stat 不能な場合はフル再列挙
    /// （[`refresh_pane`](Self::refresh_pane)）へフォールバックして #536 の経路を温存する。
    ///
    /// **per-item stat は UI スレッドで走らせない (#1206)。** 差分を組むには `get_item`
    /// （ローカルでは `FindFirstFileW`）が要るが、ネットワークドライブで実測 12〜20 秒ブロックする。
    /// ドレイン後は stat が要る名前を集めて背景スレッドへ出し、結果が `AppMessage::FsEventsStatted`
    /// で戻ってから [`Self::handle_fs_events_statted`] が判定ロジックを回す。stat が 1 件も要らない
    /// バッチ（削除のみ）はファイルシステムに触らないのでその場で適用する。
    pub fn apply_fs_events(state: &mut WindowState, window: HWND, pane_index: usize) {
        use crate::domain::watcher::FsEvent;
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        use crate::presentation::windows::window_state::fs_event_stat::{self, StatKey};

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

        // 背景 stat の結果待ちの間も**ドレインしない** (#1206)。ここで取り出すと、待っている間に
        // 届いた後続イベントが先に適用されて順序が入れ替わる（`Added(a)` の stat を待つ間に
        // `Removed(a)` が追い越すと、消えたはずの行が残る）。結果の適用後に本関数へ再入して
        // 保留分を処理するので、取りこぼしはない。
        //
        // 引換券はドレインの**前**に取る。取れなければ結果待ち、取れればこの先で背景へ出すか
        // （スコープを抜けて）落ちるかのどちらかになり、「取れないのに既にドレイン済み」という
        // 戻せない状態が構造的に起きない。
        let Some(ticket) =
            fs_event_stat::begin_stat(&state.ui.fs_event_stat, StatKey::List(pane_index))
        else {
            return;
        };

        // 検索結果一覧（`search://`）の追従 (#2250) はここで分岐する。ローカルフォルダー監視
        // （`dir_watchers`）は検索ペインでは `None`（`as_physical_path` が `None` のため）なので、
        // ここで振り分けないと下のドレインがそのまま空振りして戻ってしまい、検索側の
        // `search_watchers` のイベントが一切ドレインされない。
        if state
            .ui
            .search_watchers
            .get(pane_index)
            .is_some_and(Option::is_some)
        {
            DirWatcherController::apply_search_fs_events(state, window, pane_index, ticket);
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

        // #1415: フォルダーサイズの永続キャッシュを、このバッチの対象へ無効化する。イベントの
        // 名前は**監視先**からの相対なので、基点は表示中のフォルダーでなく `watch_path`。
        // 下の「表示中と監視先の食い違い」でフル再列挙へ倒す経路でも、変わった場所自体は
        // 分かっているので先に済ませる（ここを飛ばすと、移動前のフォルダーの祖先に古い値が残る）。
        if let (Some(cache), Some(watch_path)) = (
            state.services.folder_size_cache.as_ref(),
            watch_path.as_ref(),
        ) {
            invalidate_folder_size_cache_for_events(cache, watch_path, &events, overflow);
        }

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

        // 差分を組むのに stat が要る名前（追加/更新/リネームの新名）。削除だけのバッチなら
        // ファイルシステムに触らずに済むので、背景へ出さずその場で適用する。
        let targets = fs_event_stat::list_stat_targets(&events);
        if targets.is_empty() {
            drop(ticket);
            let stats = fs_event_stat::FsEventStats::default();
            DirWatcherController::apply_list_events(state, pane_index, &dir, events, &stats);
            return;
        }

        let (view_id, sort_generation) = {
            let tab = state.ui.pane_manager.panes[pane_index].active_tab();
            (tab.view_id, tab.sort_generation)
        };
        let fs = state.services.file_system.clone();
        let hwnd_raw = window.0 as isize;
        let probe_dir = dir.clone();
        let spawned = std::thread::Builder::new()
            .name("nf-fs-event-stat".to_string())
            .spawn(move || {
                let stats = fs_event_stat::collect(&fs, &probe_dir, &targets);
                // 印は下ろさずメッセージへ載せる。ここで下ろすと、下ろしてから投函するまでの
                // 隙間に UI スレッドが次のバッチの stat を起こせてしまい、そちらが先に完了・
                // 投函されるとイベント順序が入れ替わる。受信側が差分適用を終えてから落とす。
                if hwnd_raw != 0 {
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::FsEventsStatted(fs_event_stat::ListStatResult {
                            pane_index,
                            dir: probe_dir,
                            view_id,
                            sort_generation,
                            events,
                            stats,
                            ticket,
                        }),
                    );
                }
            });
        // `thread::spawn` は生成失敗で panic する（UI スレッドからの経路なのでプロセスごと落ちる）。
        // `Builder` で受ける。ドレイン済みのイベントはクロージャごと落ちて失われるため、
        // 取りこぼしを残さないようフル再列挙へ倒す（引換券も一緒に落ちて印は下りる）。
        if let Err(e) = spawned {
            log::warn!("Failed to spawn fs event stat worker: {e}");
            let _ =
                NavigationController::refresh_pane(state, pane_index, fallback_target.as_deref());
        }
    }

    /// 背景 stat（#1206）の完了を受けて、ドレイン済みのバッチを一覧へ差分適用する。
    ///
    /// stat 中にペインが移動・再列挙していれば結果ごと捨てる（[`Self::statted_batch_is_current`]）。
    /// 適用の可否によらず、**待っている間に溜まった保留分の処理**と**新規作成物のその場編集**
    /// （#884）へ必ず進む。
    pub fn handle_fs_events_statted(
        state: &mut WindowState,
        window: HWND,
        result: crate::presentation::windows::window_state::fs_event_stat::ListStatResult,
    ) {
        let crate::presentation::windows::window_state::fs_event_stat::ListStatResult {
            pane_index,
            dir,
            view_id,
            sort_generation,
            events,
            stats,
            ticket,
        } = result;
        if DirWatcherController::statted_batch_is_current(
            state,
            pane_index,
            &dir,
            view_id,
            sort_generation,
        ) {
            DirWatcherController::apply_list_events(state, pane_index, &dir, events, &stats);
        }
        // このバッチを当て終えてから印を下ろす。ここまでは次の stat を始めさせない。
        drop(ticket);
        // stat 中は見送っていた分をここでドレインする（新たな stat が要ればまた背景へ出る）。
        DirWatcherController::apply_fs_events(state, window, pane_index);
        // モデルが落ち着いた**最後**に、新規作成物（#884）のその場編集を始める。列挙完了時点
        // （`handle_list_dir_complete` の末尾）では stat 待ちのため見送っている。
        super::FileOperationController::try_begin_pending_inline_rename(state, pane_index);
    }

    /// 背景 stat の結果を今の表示へ当ててよいか (#1206)。
    fn statted_batch_is_current(
        state: &WindowState,
        pane_index: usize,
        dir: &std::path::Path,
        view_id: crate::application::roles_updater::ViewId,
        sort_generation: u64,
    ) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let tab = pane.active_tab();
        // 後から始まった全列挙のほうが新しい。ドレイン済みのイベントは捨ててそちらに委ねる
        // （列挙は stat より後に走ったので、これらの変更は結果に織り込まれている）。
        if tab.in_flight_listing.is_some() {
            return false;
        }
        // 別のタブがアクティブになっていれば当てない（`view_id` はタブ生成時に発行され、
        // 再列挙では変わらない＝ここが捕まえるのはタブ切替）。
        if tab.view_id != view_id {
            return false;
        }
        // stat 中に再列挙が挟まっていれば当てない（PR#1213 レビュー指摘）。場所とタブだけでは
        // `A → B → A` の往復や同一フォルダーの refresh を見逃し、権威的な一覧へ古い `FileItem`
        // を Insert して**存在しない行を復活させる**。世代は新規列挙で必ず進む。
        if tab.sort_generation != sort_generation {
            return false;
        }
        // stat 中に移動していれば、今いる場所と無関係な差分を当てない。
        if DirWatcherController::watched_local_path(state, pane_index).as_deref() != Some(dir) {
            return false;
        }
        // 監視の張り替え途中なら当てない（ドレイン元と当て先を揃える）。
        state
            .ui
            .dir_watchers
            .get(pane_index)
            .and_then(|s| s.as_ref())
            .is_some_and(|w| w.path.as_path() == dir)
    }

    /// ドレイン済みのイベント列を、先に取っておいた stat 結果で一覧へ差分適用する (#548 / #1206)。
    ///
    /// `stats` に結果が無い項目（stat 失敗＝リネーム直後の削除/移動などで対象が既に消えた等）は
    /// 差分適用不能なので、このバッチを中断してフル再列挙へフォールバックする（古いエントリが
    /// 残らないよう #536 経路に委ねる）。
    fn apply_list_events(
        state: &mut WindowState,
        pane_index: usize,
        dir: &std::path::Path,
        events: Vec<crate::domain::watcher::FsEvent>,
        stats: &crate::presentation::windows::window_state::fs_event_stat::FsEventStats,
    ) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;

        // stat 失敗でフル再列挙へ倒す際の選択追従名 (#546)。フル再列挙は既定で選択を index 復元
        // するため、リネームで名前が動くと同じ index が別ファイルを指してしまう。フォーカス中
        // アイテムがこのバッチでリネームされていれば、その新名を載せて追従する。
        let focused_name =
            NavigationController::get_focused_item(state, pane_index).map(|i| i.name.clone());
        let fallback_target = rename_follow_target(focused_name.as_deref(), &events);

        // 列挙フィルタ（#835 隠し属性 + #1457 常時非表示パターン）は差分にも掛ける。列挙
        // （`StreamingSink`）だけで落としても、監視イベントで挿入される項目は stat 結果を
        // そのまま持ち込むので、`Thumbs.db` や `~$*.docx` が作られた瞬間に一覧へ現れて次の
        // 再列挙まで居座る。解決は列挙と同じ 1 本（`resolve_visibility`）をバッチにつき 1 回。
        let visibility = super::DirectoryListingController::resolve_visibility(
            state,
            &VirtualPath::from_string(&dir.to_string_lossy()),
        );

        for ev in events {
            let (diff, item) = match list_diff_for_event(ev, dir, stats, &visibility) {
                EventDiff::Apply(diff, item) => (diff, item),
                EventDiff::Skip => continue,
                EventDiff::Fallback => {
                    let _ = NavigationController::refresh_pane(
                        state,
                        pane_index,
                        fallback_target.as_deref(),
                    );
                    return;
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

        // 差分で増えた・更新されたファイルは未走査として入る。メタデータで並べているなら、バッチの
        // 後に 1 回だけ走査を起こす（1 件ごとには起こさない, #1385）。
        if let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        {
            MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        }

        if pane_index == state.ui.pane_manager.active_pane_index() {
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
                // ローカル監視 (#548) と検索結果一覧の追従 (#2250) のみ。どちらも実ローカル
                // パスなので常に偽（`resolves_as_virtual` はクラウド URL 等のみ真）。
                is_virtual: false,
                // 差分で増えた行にも既存行と同じ要求サイズを載せる（#883）。ここを既定のままに
                // すると、大/特大表示中に追加されたファイルだけ低解像度のサムネイルになる。
                thumb_size: super::roles_controller::thumb_size_for_pane(state, pane_index),
                entry_fs: None,
            };
            state
                .ui
                .roles_updater
                .insert_role_item(view_id, new, role_item);
        }
    }

    /// `AppMessage::FsChanged` 受信時、このペインが検索結果一覧（`search://`）の追従 (#2250) を
    /// 持つ場合にドレイン・背景再照合へ回す。[`Self::apply_fs_events`] からのみ呼ぶ
    /// （in-flight ガードと引換券の取得は呼び出し元と共用する）。
    ///
    /// `get_item` の代わりに
    /// [`LiveSearchFileSystem::rematch`](crate::domain::live_search::LiveSearchFileSystem::rematch)
    /// を背景スレッドで回す点以外は [`Self::apply_fs_events`] と同じ形（ドレイン・overflow・
    /// スレッド生成失敗の扱い）。
    fn apply_search_fs_events(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        ticket: crate::presentation::windows::window_state::fs_event_stat::StatTicket,
    ) {
        use crate::domain::watcher::FsEvent;
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        let Some(Some(watch)) = state.ui.search_watchers.get(pane_index) else {
            return;
        };
        let cancel = watch.cancel.clone();
        let mut per_root: Vec<(std::path::PathBuf, Vec<FsEvent>)> = Vec::new();
        for rw in &watch.roots {
            let drained = {
                let Ok(mut g) = rw.events.lock() else {
                    continue;
                };
                std::mem::take(&mut *g)
            };
            // 監視しないフォルダー（#1375 の `[watch] excludes`）は起点だけでなく配下のイベントにも
            // 効かせる。起点を `C:\` にした検索でも、除外した騒がしい場所の変更は拾わない。
            let drained: Vec<FsEvent> = drained
                .into_iter()
                .filter(|ev| search_event_is_watched(&state.ui.watch, &rw.root, ev))
                .collect();
            if !drained.is_empty() {
                per_root.push((rw.root.clone(), drained));
            }
        }
        if per_root.is_empty() {
            return; // ticket はここで drop されて印が下りる。
        }

        // Overflow（情報欠落）と、差分で当てるには多すぎるバッチは全体の再列挙へ倒す。イベント数で
        // 先に切るのは、多すぎると分かっているバッチに再照合（stat・内容の読み取り）を払わないため。
        let overflow = per_root
            .iter()
            .any(|(_, evs)| evs.iter().any(|e| matches!(e, FsEvent::Overflow)))
            || per_root.iter().map(|(_, evs)| evs.len()).sum::<usize>()
                > MAX_SEARCH_CHANGES_PER_BATCH;
        if overflow {
            let _ = NavigationController::refresh_pane(state, pane_index, None);
            return;
        }

        let (view_id, sort_generation, listing) = {
            let tab = state.ui.pane_manager.panes[pane_index].active_tab();
            (
                tab.view_id,
                tab.sort_generation,
                tab.navigator.get_current_path().clone(),
            )
        };
        let fs = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .navigator
            .get_current_fs();
        let visibility = Self::search_rematch_visibility(state, pane_index, &listing);
        let hwnd_raw = window.0 as isize;
        let spawned = std::thread::Builder::new()
            .name("nf-search-rematch".to_string())
            .spawn(move || {
                let (changes, needs_refresh) =
                    rematch_search_roots(fs.as_ref(), per_root, &visibility, &cancel);
                if hwnd_raw != 0 {
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::SearchEventsRematched(
                            crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult {
                                pane_index,
                                listing,
                                view_id,
                                sort_generation,
                                changes,
                                needs_refresh,
                                visibility,
                                ticket,
                            },
                        ),
                    );
                }
            });
        if let Err(e) = spawned {
            log::warn!("Failed to spawn search rematch worker: {e}");
            let _ = NavigationController::refresh_pane(state, pane_index, None);
        }
    }

    /// [`AppMessage::SearchEventsRematched`] の受信ハンドラー。[`Self::handle_fs_events_statted`]
    /// と同じ形——現在性を確認できたときだけ適用し、可否によらず保留分のドレインへ進む。
    pub fn handle_search_events_rematched(
        state: &mut WindowState,
        window: HWND,
        result: crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult,
    ) {
        let crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult {
            pane_index,
            listing,
            view_id,
            sort_generation,
            changes,
            needs_refresh,
            visibility,
            ticket,
        } = result;

        if DirWatcherController::search_batch_is_current(
            state,
            pane_index,
            &listing,
            view_id,
            sort_generation,
        ) {
            if needs_refresh {
                let _ = NavigationController::refresh_pane(state, pane_index, None);
            } else {
                DirWatcherController::apply_search_changes(
                    state,
                    pane_index,
                    view_id,
                    &visibility,
                    changes,
                );
            }
        }
        // このバッチを当て終えてから印を下ろす。
        drop(ticket);
        // 結果待ちの間に溜まった保留分をここでドレインする。
        DirWatcherController::apply_fs_events(state, window, pane_index);
    }

    /// 背景再照合の結果を今の表示へ当ててよいか (#2250)。[`Self::statted_batch_is_current`] の
    /// 検索版——場所・タブ・世代の照合に加え、`search_watchers[pane]` が同じ `listing` を
    /// 監視中であることまで見る（監視の張り替え途中に届いた結果を当てない）。
    fn search_batch_is_current(
        state: &WindowState,
        pane_index: usize,
        listing: &VirtualPath,
        view_id: crate::application::roles_updater::ViewId,
        sort_generation: u64,
    ) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let tab = pane.active_tab();
        if tab.in_flight_listing.is_some() {
            return false;
        }
        if tab.view_id != view_id {
            return false;
        }
        if tab.sort_generation != sort_generation {
            return false;
        }
        if tab.navigator.get_current_path() != listing {
            return false;
        }
        state
            .ui
            .search_watchers
            .get(pane_index)
            .and_then(|s| s.as_ref())
            .is_some_and(|w| &w.listing == listing)
    }

    /// 検索結果一覧の再照合と適用に使う表示の規則（#2338）。一覧を列挙したときと同じ材料
    /// （タブの一時上書き `show_hidden_override` を含む, #2265）で解決する。上書きを見ない
    /// `resolve_visibility` だと、タブで隠しファイルを出している一覧へ差分で入る行だけが既定の
    /// 規則で弾かれ、隠しフォルダーの配下への降下も一覧と食い違う。
    fn search_rematch_visibility(
        state: &WindowState,
        pane_index: usize,
        listing: &VirtualPath,
    ) -> crate::application::visibility_filter::VisibilityFilter {
        super::DirectoryListingController::tab_visibility_source(state, pane_index).resolve(listing)
    }

    /// [`LiveSearchChange`](crate::domain::live_search::LiveSearchChange) の列を検索結果一覧へ
    /// 適用する (#2250)。[`Self::apply_list_events`] と同様、列挙フィルタ（#835 / #1457）は
    /// バッチにつき 1 つ（再照合に使った `visibility`）で、1 件ずつ [`Self::apply_one_list_diff`]
    /// を通して roles_updater の増分更新・sort_generation の更新を共有する。
    fn apply_search_changes(
        state: &mut WindowState,
        pane_index: usize,
        view_id: crate::application::roles_updater::ViewId,
        visibility: &crate::application::visibility_filter::VisibilityFilter,
        changes: Vec<crate::domain::live_search::LiveSearchChange>,
    ) {
        use crate::domain::live_search::LiveSearchChange;

        // 連続する `Remove` はまとめて 1 回の走査で配下を引く（`paths_under_any`）。フォルダーの
        // 一括削除は配下 1 件ごとに `Removed` が来るので、1 件ずつ全行を走査すると UI スレッドが
        // 「件数 × 行数」回まわる。`Upsert` が挟まったら順序を守るためそこで吐き出す。
        let mut exact: Vec<std::path::PathBuf> = Vec::new();
        let mut subtrees: std::collections::HashSet<std::path::PathBuf> =
            std::collections::HashSet::new();
        let flush =
            |state: &mut WindowState,
             exact: &mut Vec<std::path::PathBuf>,
             subtrees: &mut std::collections::HashSet<std::path::PathBuf>| {
                let mut targets = std::mem::take(exact);
                if !subtrees.is_empty() {
                    if let Some(lv) = state
                        .ui
                        .pane_manager
                        .panes
                        .get(pane_index)
                        .and_then(|p| p.active_tab().list_view.as_ref())
                    {
                        targets.extend(lv.paths_under_any(subtrees));
                    }
                    subtrees.clear();
                }
                // 同じ行を 2 度除こうとしても 2 度目は空振りするだけだが、無駄な差分を当てない。
                let mut seen = std::collections::HashSet::new();
                for p in targets {
                    if seen.insert(p.clone()) {
                        DirWatcherController::apply_one_list_diff(
                            state,
                            pane_index,
                            view_id,
                            ListDiff::RemovePath(p),
                            None,
                        );
                    }
                }
            };

        for change in changes {
            match change {
                LiveSearchChange::Remove { path, subtree } => {
                    if subtree {
                        subtrees.insert(path);
                    } else {
                        exact.push(path);
                    }
                }
                LiveSearchChange::Upsert(item) => {
                    flush(state, &mut exact, &mut subtrees);
                    if visibility.admits(&item) {
                        DirWatcherController::apply_one_list_diff(
                            state,
                            pane_index,
                            view_id,
                            ListDiff::UpsertPath(item.clone()),
                            Some(item),
                        );
                    } else {
                        DirWatcherController::apply_one_list_diff(
                            state,
                            pane_index,
                            view_id,
                            ListDiff::RemovePath(item.path.clone()),
                            None,
                        );
                    }
                }
            }
        }
        flush(state, &mut exact, &mut subtrees);

        // 新規に可視となったアイテムのロール解決を投入する（既存の解決済みは安定キーで保持）。
        let viewport = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        RolesController::submit_role_jobs(state, view_id, None, viewport);

        // 差分で増えた・更新されたファイルは未走査として入る。メタデータで並べているなら、バッチの
        // 後に 1 回だけ走査を起こす（1 件ごとには起こさない, #1385）。
        if let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        {
            MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        }

        if pane_index == state.ui.pane_manager.active_pane_index() {
            StatusUiController::update_ui_state(state);
            StatusUiController::update_status_bar(state);
        }
    }
}

/// 検索結果一覧の追従（#2250）で、1 バッチを差分として当てる上限。これを超える変更は全体の
/// 再列挙へ倒す（[`DirWatcherController::apply_search_fs_events`] の注記）。
const MAX_SEARCH_CHANGES_PER_BATCH: usize = 512;

/// 検索結果一覧の起点ごとのイベント列を背景で再照合する（#2250）。戻り値は（一覧へ当てる変更、
/// 全体を再列挙すべきか）。
///
/// `visibility` は一覧を列挙したときと同じ表示の規則（#2338）。渡さないと、隠しフォルダーの
/// 中で起きた変更だけが行として一覧へ入る。
///
/// 1 件ずつの差分適用は UI スレッドで件数に比例する固定費（選択の退避・再配置・レイアウト同期）を
/// 払う。大きなバッチ（大きなフォルダーの持ち込み・一括削除）は全体の再列挙のほうが速く、UI も
/// 止めない（列挙は背景で逐次表示される）。
fn rematch_search_roots(
    fs: &dyn crate::domain::file_system::FileSystem,
    per_root: Vec<(std::path::PathBuf, Vec<crate::domain::watcher::FsEvent>)>,
    visibility: &crate::application::visibility_filter::VisibilityFilter,
    cancel: &std::sync::atomic::AtomicBool,
) -> (Vec<crate::domain::live_search::LiveSearchChange>, bool) {
    let mut changes = Vec::new();
    let mut needs_refresh = false;
    for (root, events) in per_root {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            needs_refresh = true;
            break;
        }
        match fs.as_live_search() {
            Some(live) => match live.rematch(&root, &events, Some(visibility), Some(cancel)) {
                Ok(mut cs) => changes.append(&mut cs),
                Err(e) => {
                    log::warn!("Failed to rematch search root {:?}: {}", root, e);
                    needs_refresh = true;
                }
            },
            None => needs_refresh = true,
        }
    }
    if changes.len() > MAX_SEARCH_CHANGES_PER_BATCH {
        needs_refresh = true;
        changes.clear();
    }
    (changes, needs_refresh)
}

/// 検索の起点 `root` で観測したイベントのうち、監視しないフォルダー（#1375 の除外）の外にある
/// パスを 1 つでも含むか（#2250）。改名は旧名・新名のどちらかが外にあれば残す——除外の内側から
/// 外へ出たファイルは追う必要がある。
fn search_event_is_watched(
    watch: &super::watch_state::WatchState,
    root: &std::path::Path,
    ev: &crate::domain::watcher::FsEvent,
) -> bool {
    use crate::domain::watcher::FsEvent;
    let allows = |rel: &str| watch.allows(&root.join(rel), None);
    match ev {
        FsEvent::Overflow => true,
        FsEvent::Added(rel) | FsEvent::Removed(rel) | FsEvent::Modified(rel) => allows(rel),
        FsEvent::Renamed { old_name, new_name } => allows(old_name) || allows(new_name),
    }
}

/// 監視イベント 1 件を一覧へ当てる差分に変換した結果（[`list_diff_for_event`]）。
///
/// イベントごとに作ってその場で消費する一時値なので、`Apply` の中身を `Box` へ逃がして
/// 大きさを揃える意味は無い（割り当てが 1 件ごとに増えるだけ）。
#[allow(clippy::large_enum_variant)]
enum EventDiff {
    /// この差分を当てる。`FileItem` は roles_updater の増分更新用（削除は `None`）。
    Apply(ListDiff, Option<crate::domain::FileItem>),
    /// 列挙フィルタで見せない項目なので何もしない。
    Skip,
    /// stat 結果が無い（対象が既に消えた等）ので、このバッチを中断してフル再列挙へ倒す。
    Fallback,
}

/// 監視イベント 1 件を、列挙フィルタ（#835 / #1457）を通した一覧の差分へ変換する。
///
/// 列挙で落とす項目は差分でも落とす——`Added` は挿入しない、`Modified` / `Renamed` で
/// フィルタに掛かるようになった項目は削除にする（一覧に無ければ削除は素通りする）。逆向き
/// （フィルタに掛かっていた名前からの改名）は `Rename` のまま渡し、旧名が一覧に無ければ
/// ビュー側が挿入として扱う（`ItemListView::apply_diff`）。
fn list_diff_for_event(
    ev: crate::domain::watcher::FsEvent,
    dir: &std::path::Path,
    stats: &crate::presentation::windows::window_state::fs_event_stat::FsEventStats,
    visibility: &crate::application::visibility_filter::VisibilityFilter,
) -> EventDiff {
    use crate::domain::watcher::FsEvent;
    match ev {
        FsEvent::Overflow => EventDiff::Skip, // 呼び出し側で除外済みだが防御的に。
        FsEvent::Removed(name) => EventDiff::Apply(ListDiff::Remove(name), None),
        FsEvent::Added(name) => match stats.get(&dir.join(&name)) {
            Some(item) if !visibility.admits(item) => EventDiff::Skip,
            Some(item) => EventDiff::Apply(ListDiff::Insert(item.clone()), Some(item.clone())),
            None => EventDiff::Fallback,
        },
        FsEvent::Modified(name) => match stats.get(&dir.join(&name)) {
            Some(item) if !visibility.admits(item) => {
                EventDiff::Apply(ListDiff::Remove(name), None)
            }
            Some(item) => EventDiff::Apply(
                ListDiff::Update {
                    name: name.clone(),
                    item: item.clone(),
                },
                Some(item.clone()),
            ),
            None => EventDiff::Fallback,
        },
        FsEvent::Renamed { old_name, new_name } => match stats.get(&dir.join(&new_name)) {
            Some(item) if !visibility.admits(item) => {
                EventDiff::Apply(ListDiff::Remove(old_name), None)
            }
            Some(item) => EventDiff::Apply(
                ListDiff::Rename {
                    old_name,
                    item: item.clone(),
                },
                Some(item.clone()),
            ),
            None => EventDiff::Fallback,
        },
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

/// その場所の存在確認がシェル名前空間（`ShellFileSystem`）へ届くか（#1310 / #2164）。
///
/// [`DirWatcherController::begin_existence_probe`] が確認ワーカーを起こさない条件。シェル
/// 自身（ごみ箱等）に加えて、**シェルを基底にした検索結果**も真——`search://` の `try_exists`
/// は基底の `try_exists` へ委譲する（#2164 で消滅判定がそちらを見るようになった）ので、
/// `is_shell()` だけで弾くと、ごみ箱基点の検索（#1586）の列挙完了で COM を初期化していない
/// ワーカーが `SHCreateItemFromParsingName` を叩き、失敗を `false`＝「確かに無い」と読む。
///
/// 基底の判定は再帰にしない。検索結果を基底にした検索は `RecycleBinSearchBackend` が引き
/// 受けず（`recycle_bin_backend_does_not_claim_a_nested_search_over_the_bin`）、ここで
/// 見るべき入れ子は 1 段だけ。`is_recycle_bin()` を使わないのは、ごみ箱に限らず
/// シェル名前空間全体が同じ理由（COM 初期化）で対象外だから。
fn is_rooted_in_shell_namespace(path: &VirtualPath) -> bool {
    match path {
        VirtualPath::Shell(_) => true,
        VirtualPath::Search { base, .. } => base.is_shell(),
        _ => false,
    }
}

/// [`nearest_existing_ancestor`] の `VirtualPath` 版 (#1310)。監視を持たない FS
/// （クラウド・接続型・アーカイブ）でフォールバック先を求めるのに使う。
///
/// ローカル版と違って **1 段ごとにサービスへ 1 往復する**ため、`ancestors()` を全部舐めて
/// 述語を当てる形にはできない。段ごとに 3 値で受けて早く打ち切る:
///
/// - `Present` … そこへ移る。
/// - `Missing` … さらに上へ遡る。
/// - `Unknown`（通信断・認証切れ）… **`None` を返して動かさない。** 判定不能なまま遡り続けると、
///   一時的な障害で階層をいくつも駆け上がることになる。
///
/// ルート（サービスのトップ・セクション見出し）に達したら**確かめずにそこを行き先にする**。
/// ルートより上は別の FS が持つ場所で、この FS では確かめようがない。ルート自身は config と
/// デバイス列挙から決まるのでファイル操作では消えない。
///
/// **書庫ルート（[`VirtualPath::is_archive_root`]）も天井だが、確かめずには行かない**（#2174）。
/// `VirtualPath::parent()` が FS 境界を跨ぐのはここだけで、書庫ルートの親は書庫ファイルの
/// 置き場所（物理フォルダー、ネストなら親書庫内のフォルダー）——`presence` の `fs` は書庫 FS
/// なので、そのパスを渡すと provider が**書庫内の内部パス**として探して `Missing` を返し、
/// 探索がドライブルートまで駆け上がる。一方でサービスのルートと違い、書庫ファイル自身は
/// ファイル操作で消えるので「確かめずに行き先にする」わけにもいかない。書庫ルートは他の祖先と
/// 同じく確かめ、`Present` ならそこへ、`Missing` ならその上は確かめようがないので `Unknown` と
/// 同じ側に倒して `None`。provider の `exists("")` が `Ok(true)` を返す契約（#1397 / #2127）に
/// 「到達しない」根拠を預けない。他の境界（`C:\` → `drives://`、GD ルート → `cloud://`、
/// `tag://{id}` → `tag://`）は `is_root_location` が手前で止め、`search://` の親＝基底は
/// `SearchFileSystem::try_exists` が基底へ委譲するので同じ `fs` から正しく届く。
///
/// 存在判定を引数で受けることで I/O に依存せず単体テストできる（ローカル版と同じ形）。
fn nearest_existing_ancestor_vpath(
    path: &VirtualPath,
    presence: impl Fn(&VirtualPath) -> crate::presentation::utils::PathPresence,
) -> Option<VirtualPath> {
    use crate::presentation::utils::PathPresence;
    let mut current = path.clone();
    loop {
        // この `fs` の天井。上は別の FS の管轄で `presence` では確かめられない。
        if current.is_archive_root() {
            return None;
        }
        current = current.parent()?;
        if current.is_root_location() {
            return Some(current);
        }
        match presence(&current) {
            PathPresence::Present => return Some(current),
            PathPresence::Unknown => return None,
            PathPresence::Missing => {}
        }
    }
}

/// 消えたフォルダーをトーストで名指すときの綴り (#1991)。
///
/// トーストは本物のウィンドウを作るのでテストの足場から回せず、`fl!` もロケールの読み込みが
/// 済んでいない単体テストではキーをそのまま返す。**知らせる材料を組むところだけ**を純関数に
/// しておけば、綴りの規則は決定的に固定できる（#1987 の `display_items` と同じ形）。
///
/// 名前は [`display_safe`] を通す (#1987)。消えたのが `photo\u{202E}gnp.exe` のような名前でも、
/// 綴りをそのままトーストへ出さない——ここは「何が消えたか」を伝える唯一の場所なので、
/// 見た目が実体と違ってはいけない。
///
/// 末端の名前が取れない場所（ドライブ直下・疑似ルート）はアドレスバーと同じ綴りへ落とす。
/// `C:\` を「名前なし」と出しても何が閉じたのか分からない。
///
/// [`display_safe`]: crate::domain::suspicious_name::display_safe
fn gone_display_name(gone: &VirtualPath) -> String {
    let name = gone.file_name().unwrap_or_else(|| gone.address_bar_path());
    crate::domain::suspicious_name::display_safe(&name).into_owned()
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
            VirtualPath::from_physical(PathBuf::from("C:\\gone")),
            Some(VirtualPath::from_physical(PathBuf::from("C:\\"))),
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "確認中に移動していれば結果は捨てるべき"
        );
    }

    // ---- 表示中フォルダーが消えたときの動作 (#1991) -----------------------------
    //
    // 判定（`Missing` だけを消滅とみなす・一時停止中は動かない・列挙中は見送る）は上の #552 /
    // #1198 の経路が持っており、ここで見るのは **`apply_fallback` が選ぶ動詞**だけ。祖先は
    // クロージャで渡せるので、ファイルシステムに触らず決定的に回せる。

    /// `[watch] on_folder_gone` を据えたテスト状態。タブは `C:\`（`Pane::new` の初期タブ）に
    /// `D:\one` を足した 2 枚で、アクティブは 2 枚目。
    ///
    /// 帯（`MockTabControl`）を挿すのは、挿すまで UI 追随の行が 1 度も実行されないため
    /// （#1428 のレビュー指摘）。
    fn state_with_action(action: Option<&str>) -> WindowState {
        use crate::presentation::windows::window_state::pane_test_support::{
            FixedConfigStore, create_test_state,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        state.ui.pane_manager.panes[0].tab_control =
            Some(Box::new(crate::tests::mocks::ui_mock::MockTabControl::new()));
        state.ui.pane_manager.panes[0].sync_tabs();
        state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("D:\\one")));
        state.ui.pane_manager.panes[0].switch_tab(1);

        let config = crate::domain::config::AppConfig {
            watch: Some(crate::domain::config::WatchConfig {
                on_folder_gone: action.map(str::to_string),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(config)));
        state
    }

    fn tab_paths(state: &WindowState) -> Vec<VirtualPath> {
        state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect()
    }

    fn ancestor() -> Option<VirtualPath> {
        Some(VirtualPath::from_physical(PathBuf::from("C:\\")))
    }

    /// 既定（設定なし）は従来どおり**祖先へ移る**。タブは 1 枚も減らない。
    ///
    /// `close-tab` 側の対照。これが無いと「閉じた」ことだけを見て、既定まで閉じるように
    /// なっていても緑になる。
    #[test]
    fn the_default_moves_to_the_ancestor_without_closing_the_tab() {
        let mut state = state_with_action(None);
        let window = HWND(std::ptr::null_mut());

        DirWatcherController::apply_fallback(&mut state, window, 0, ancestor);

        assert_eq!(tab_paths(&state).len(), 2, "既定ではタブを閉じない");
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "既定では祖先への列挙が投入される"
        );
    }

    /// `"close-tab"` なら**そのタブが閉じ**、祖先への移動は起きない。
    ///
    /// 残った 1 枚をパスで確かめる。枚数だけ見ると、閉じたのが別のタブでも通ってしまう。
    #[test]
    fn close_tab_closes_the_gone_tab_instead_of_moving_to_the_ancestor() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_CLOSE_TAB;

        let mut state = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        let window = HWND(std::ptr::null_mut());

        DirWatcherController::apply_fallback(&mut state, window, 0, ancestor);

        let paths = tab_paths(&state);
        assert_eq!(paths.len(), 1, "消えたフォルダーのタブが閉じる");
        assert_eq!(
            paths[0],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            "残るのは消えていない側のタブ（閉じたのは `D:\\one` の 1 枚）"
        );
    }

    /// **ロック中のタブ（#1395）は自動でも閉じない。** `close_tabs` がロック中の対象を除外して
    /// 空になり `false` を返すので、`close_gone_tab` も `false` を返し、呼び出し元
    /// （`apply_fallback`）は「閉じられなかった」場合の分岐——祖先への移動——へ流れる。
    #[test]
    fn gone_folder_on_locked_tab_falls_back_to_ancestor() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_CLOSE_TAB;

        let mut state = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        // アクティブタブ（消えた `D:\one`）をロックする。
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = true;

        DirWatcherController::apply_fallback(&mut state, HWND(std::ptr::null_mut()), 0, ancestor);

        assert_eq!(
            tab_paths(&state).len(),
            2,
            "ロック中のタブは閉じられないので枚数は変わらない"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "閉じられないぶん、祖先への列挙が投入される"
        );
    }

    /// 自動で閉じたタブは**閉じたタブの記録（#1343）に残らない**。
    ///
    /// 残すと「開き直す」→ 列挙失敗 → 同じ判定でまた閉じる → 同じ記録が先頭へ戻る、の空転に
    /// なり、その下の記録へ届かない。対照として、同じ足場で利用者が閉じたときは記録される
    /// ことを先に見る——これが無いと「そもそも記録されない」変異と区別できない。
    #[test]
    fn a_tab_closed_because_its_folder_is_gone_is_not_recorded_for_reopening() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_CLOSE_TAB;

        let mut by_user = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        unsafe {
            crate::presentation::keyboard::tab_ops::close_active_tab(
                &mut by_user,
                HWND(std::ptr::null_mut()),
            )
        };
        assert_eq!(
            by_user.ui.pane_manager.closed_tabs().len(),
            1,
            "対照: 利用者が閉じれば記録される"
        );

        let mut state = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        DirWatcherController::apply_fallback(&mut state, HWND(std::ptr::null_mut()), 0, ancestor);

        assert_eq!(tab_paths(&state).len(), 1, "前提: 自動で閉じている");
        assert!(
            state.ui.pane_manager.closed_tabs().is_empty(),
            "消えた場所は開き直せないので記録に残さない"
        );
    }

    /// 未知の綴りは既定へ倒す。`"ancestor"` を明示した場合も同じ。
    #[test]
    fn unknown_and_explicit_ancestor_both_keep_the_tab() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_ANCESTOR;

        for action in [WATCH_ON_FOLDER_GONE_ANCESTOR, "close_tab", "1"] {
            let mut state = state_with_action(Some(action));
            DirWatcherController::apply_fallback(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                ancestor,
            );
            assert_eq!(
                tab_paths(&state).len(),
                2,
                "`{action}` はタブを閉じないべき"
            );
            // 枚数だけでは「何もしなくなった」変異と区別できない。既定は**祖先へ移る**まで見る。
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "`{action}` は既定（祖先へ移る）として読むべき"
            );
        }
    }

    /// **最後の 1 枚は閉じられない**（`close_tabs` の規則）ので、そのときは祖先へ移る。
    ///
    /// 落とし先が枚数で変わる（ペインを畳む・`home://` へ飛ばす）形にしていないことの固定。
    #[test]
    fn close_tab_falls_back_to_the_ancestor_for_the_last_tab() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_CLOSE_TAB;

        let mut state = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        // 2 枚目を捨てて 1 枚だけにする。
        state.ui.pane_manager.panes[0].remove_tab(0);
        assert_eq!(tab_paths(&state).len(), 1, "前提: タブは 1 枚");

        DirWatcherController::apply_fallback(&mut state, HWND(std::ptr::null_mut()), 0, ancestor);

        assert_eq!(tab_paths(&state).len(), 1, "最後の 1 枚は閉じない");
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "閉じられないぶん、従来どおり祖先への列挙が投入される"
        );
    }

    /// **祖先が全滅なら `"close-tab"` でも何もしない** (#661)。
    ///
    /// リムーバブルの取り外し・ネットワークドライブのマップ解除では、表示中フォルダーも
    /// その祖先も一緒に `Missing` になる。閉じる条件をフォールバック先の有無に相乗りさせて
    /// あるので、ここは「動かさない」に落ちる——閉じるための条件を別に設けると、抜いただけで
    /// タブが消える。
    #[test]
    fn nothing_happens_when_no_ancestor_survives() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_CLOSE_TAB;

        let mut state = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        let window = HWND(std::ptr::null_mut());

        DirWatcherController::apply_fallback(&mut state, window, 0, || None);

        assert_eq!(tab_paths(&state).len(), 2, "祖先が無ければタブは閉じない");
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "祖先が無ければ移動もしない"
        );
    }

    /// トーストで名指す綴りは [`display_safe`] を通す (#1987)。末端の名前が取れない場所は
    /// アドレスバーと同じ綴りへ落とす。
    ///
    /// [`display_safe`]: crate::domain::suspicious_name::display_safe
    #[test]
    fn the_name_shown_when_closing_opens_bidi_controls() {
        assert_eq!(
            gone_display_name(&VirtualPath::from_physical(PathBuf::from(
                "C:\\work\\photo\u{202E}gnp"
            ))),
            "photo<U+202E>gnp",
            "双方向制御文字は綴りへ開くべき"
        );
        assert_eq!(
            gone_display_name(&VirtualPath::from_physical(PathBuf::from("C:\\work\\docs"))),
            "docs",
            "普通の名前はそのまま"
        );
        assert!(
            gone_display_name(&VirtualPath::from_physical(PathBuf::from("C:\\"))).contains("C:"),
            "名前の取れない場所はアドレスバーの綴りへ落とすべき"
        );
    }

    // ---- 自動更新のチューニング (#1375) ----------------------------------------
    //
    // 装着の可否は `reattach_watcher` に閉じている。**張らなかったときもスロットは `None`**
    // なので、「張らなかった」ことは呼び出し側の状態だけでは「そもそも監視非対応の FS だった」と
    // 区別できない。監視能力を持つモック（`MockFileSystem::watchable`）を据え、要求そのものを
    // 数えて確かめる。

    /// 監視能力を持つ FS を据えたテスト状態と、その FS（要求の観測用）。
    fn watchable_state() -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockFileSystem>,
    ) {
        let fs =
            std::sync::Arc::new(crate::tests::mocks::MockFileSystem::new(vec!["C:\\"]).watchable());
        let state =
            crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs(
                fs.clone(),
            );
        (state, fs)
    }

    /// ペイン 0 に監視が張られているか。
    fn has_watcher(state: &WindowState) -> bool {
        state.ui.dir_watchers.first().is_some_and(Option::is_some)
    }

    /// ペイン 0 の一覧へ `count` 件の項目を据える（項目数閾値の判定材料）。
    fn show_items(state: &mut WindowState, count: usize) {
        let mock = crate::tests::mocks::MockListView::new();
        let unfiltered = mock.unfiltered_items.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        let mut items = unfiltered.lock().unwrap();
        for i in 0..count {
            items.push(
                crate::presentation::windows::window_state::pane_test_support::mk_item(&format!(
                    "f{i}.txt"
                )),
            );
        }
    }

    /// `[watch]` を差し替えて監視を張り直す。
    fn apply_watch_config(
        state: &mut WindowState,
        window: HWND,
        watch: crate::domain::config::WatchConfig,
    ) {
        let config = crate::domain::config::AppConfig {
            watch: Some(watch),
            ..Default::default()
        };
        assert!(
            state.ui.watch.apply_config(&config),
            "前提: この設定はチューニングを変える"
        );
        DirWatcherController::reapply_watch_policy(state, window);
    }

    /// 監視は設定されたデバウンス窓で張られ、設定変更では**張り直される** (#1375)。
    ///
    /// デバウンス窓は監視スレッド生成時に渡し切りなので、張り直さないと次のナビゲーションまで
    /// 古い窓のまま効き続ける（設定ダイアログで変えても何も起きないように見える）。
    #[test]
    fn watch_uses_the_configured_debounce_and_is_reattached_on_change() {
        use crate::application::watch_tuning::DEFAULT_DEBOUNCE_MS;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());

        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(has_watcher(&state));
        assert_eq!(
            fs.watch_requests(),
            vec![(
                PathBuf::from("C:\\"),
                std::time::Duration::from_millis(DEFAULT_DEBOUNCE_MS as u64)
            )],
            "既定は現行挙動（150ms）のまま"
        );

        apply_watch_config(
            &mut state,
            window,
            crate::domain::config::WatchConfig {
                debounce_ms: Some(400),
                ..Default::default()
            },
        );
        assert_eq!(
            fs.watch_requests().last().map(|(_, d)| *d),
            Some(std::time::Duration::from_millis(400)),
            "設定変更では張り直して新しい窓を渡す"
        );
    }

    /// 一時停止で監視が外れ、再開で戻る (#1375)。
    #[test]
    fn pausing_detaches_the_watcher_and_resuming_reattaches_it() {
        let (mut state, _fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(has_watcher(&state), "前提: 監視が張られている");

        assert!(DirWatcherController::toggle_auto_update(&mut state, window));
        assert!(!has_watcher(&state), "一時停止では監視を落とす");

        assert!(!DirWatcherController::toggle_auto_update(
            &mut state, window
        ));
        assert!(has_watcher(&state), "再開で張り直す");
    }

    /// 除外パターンに掛かるフォルダーには監視を張らない (#1375)。
    #[test]
    fn an_excluded_folder_is_not_watched() {
        let (mut state, _fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        apply_watch_config(
            &mut state,
            window,
            crate::domain::config::WatchConfig {
                excludes: Some(vec![r"C:\*".to_string()]),
                ..Default::default()
            },
        );

        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(!has_watcher(&state), "除外されたパスには張らない");
    }

    /// **項目数が閾値を超えたら、パスが変わっていなくても監視が外れる** (#1375)。
    ///
    /// 張り替えは「同一パスなら何もしない」ガードを持つので、方針の判定がそのガードより**後ろ**に
    /// あると、開いたときは少なかったフォルダーが増え続けても監視されたままになる（閾値が
    /// 効くのは「閾値を超えた状態で開き直したとき」だけ、という穴）。判定がガードの手前にある
    /// ことをここで固定する。
    #[test]
    fn a_folder_crossing_the_threshold_loses_its_watcher_without_moving() {
        let (mut state, _fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        show_items(&mut state, 1);
        apply_watch_config(
            &mut state,
            window,
            crate::domain::config::WatchConfig {
                max_items: Some(3),
                ..Default::default()
            },
        );
        assert!(has_watcher(&state), "前提: 閾値未満なら張られている");

        // 同じフォルダーのまま項目が増えて閾値に達する（外部での大量作成に相当）。
        show_items(&mut state, 3);
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(
            !has_watcher(&state),
            "閾値に達したら、パスが同じでも監視を落とす"
        );

        // 減れば戻る（片道の判定になっていないこと）。
        show_items(&mut state, 2);
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(has_watcher(&state), "閾値を下回れば張り直す");
    }

    /// 列挙が進行中の間は項目数で判定しない (#1375)。
    ///
    /// ストリーミング中のモデルは途中までしか積まれていないので、その件数で判定すると
    /// **大きいフォルダーほど「まだ少ない」と見えて**閾値を素通りする。確定した件数での判定は
    /// 列挙完了時の張り替えが行う。
    #[test]
    fn the_threshold_is_not_judged_from_a_partial_listing() {
        let (mut state, _fs) = watchable_state();
        show_items(&mut state, 10);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(crate::application::job_manager::JobId::from_raw(1));

        assert_eq!(
            DirWatcherController::watched_item_count(&state, 0),
            None,
            "列挙中は件数を「分からない」として扱う"
        );
    }

    // ---- 一時停止の**前に**走り出した完了（PR#1640 レビュー P2）--------------------
    //
    // 停止した瞬間に監視も確認も止まるが、**それ以前に走り出したものは着地する**——投函済みの
    // `FsChanged` はキューに残り、存在確認はネットワークドライブで数十秒かかりうる（#1198 の
    // 実測 47.6s）。着地した結果をそのまま処理すると、「停止中」と出したあとでペインが祖先へ
    // 勝手に移動する。**捨てて再開時の resync に委ねる**のが正しい。
    //
    // 差分適用（`FsEventsStatted` / `TreeFsEventsStatted`）は既に落ちる。一覧は
    // `statted_batch_is_current` が「同じ監視先が張られているか」を見ており、停止で監視が
    // 落ちた時点で当たらない。ツリーは子取り付け世代が監視と一緒に落ちるため世代照合で外れる。
    // ここではペインを動かす 2 経路だけを塞ぐ。

    /// 停止中に届いた存在確認の結果でペインを動かさない (#1375)。
    ///
    /// 対照（停止していなければ祖先へ移る）と対にして見る。片方だけだと、そもそも移動しない
    /// 設定になっているだけの「何も起きないから緑」を掴む。
    #[test]
    fn a_probe_result_landing_after_the_pause_does_not_move_the_pane() {
        let ancestor = VirtualPath::from_physical(PathBuf::from("C:\\"));
        let gone = PathBuf::from("C:\\nextfiler-1375-gone");

        // 対照: 停止していなければ、消えていた場所の結果で祖先への列挙が投入される。
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(gone.clone()));
        DirWatcherController::handle_existence_probed(
            &mut state,
            window,
            0,
            VirtualPath::from_physical(gone.clone()),
            Some(ancestor.clone()),
        );
        assert!(
            in_flight_listing(&state),
            "前提: 停止していなければ祖先へ移る"
        );

        // 本題: 一時停止中は同じ結果でも動かない。
        let mut paused = create_test_state();
        enable_role_resolve_jobs(&mut paused);
        paused.ui.watch.toggle_paused();
        paused.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(gone.clone()));
        DirWatcherController::handle_existence_probed(
            &mut paused,
            window,
            0,
            VirtualPath::from_physical(gone),
            Some(ancestor),
        );
        assert!(
            !in_flight_listing(&paused),
            "停止中に着地した確認結果でペインを動かしてはいけない"
        );
    }

    /// 停止中に届いた `FsChanged` で自己削除を畳まない (#1375)。
    ///
    /// 監視は停止時に落ちるが、**その直前に投函された通知はキューに残る**。
    #[test]
    fn a_fs_changed_landing_after_the_pause_does_not_fold_the_pane() {
        let gone = PathBuf::from("C:\\nextfiler-1375-does-not-exist");

        // 対照: 停止していなければ、消えている表示フォルダーは畳まれる。
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(gone.clone()));
        assert!(
            DirWatcherController::handle_self_deletion(&mut state, window, 0),
            "前提: 停止していなければ消えた表示フォルダーは畳まれる"
        );

        // 本題: 一時停止中は畳まない（取りこぼしは再開時の resync が拾う）。
        let mut paused = create_test_state();
        enable_role_resolve_jobs(&mut paused);
        paused.ui.watch.toggle_paused();
        paused.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(gone));
        assert!(
            !DirWatcherController::handle_self_deletion(&mut paused, window, 0),
            "停止中に着地した通知でペインを動かしてはいけない"
        );
        assert!(!in_flight_listing(&paused));
    }

    /// 停止中に届いた stat 結果は一覧へ当たらない (#1375、PR#1640 レビュー P2)。
    ///
    /// これは専用のガードではなく、`statted_batch_is_current` の「同じ監視先が張られているか」が
    /// 停止（＝監視が落ちる）で外れることによる。**その性質に依存していることを固定する**ため、
    /// stat 失敗＝本来ならフル再列挙へ倒れる結果を使う（当たっていれば `in_flight_listing` が立つ）。
    #[test]
    fn a_statted_batch_landing_after_the_pause_is_dropped() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_watcher(&mut state, Vec::new());
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let result = statted_result(&state, "C:\\", view_id);

        // 停止して監視を落とす（本番と同じ経路）。
        state.ui.watch.toggle_paused();
        DirWatcherController::reapply_watch_policy(&mut state, HWND(std::ptr::null_mut()));
        assert!(
            state.ui.dir_watchers.first().is_some_and(Option::is_none),
            "前提: 停止で監視が落ちている"
        );

        DirWatcherController::handle_fs_events_statted(
            &mut state,
            HWND(std::ptr::null_mut()),
            result,
        );
        assert!(
            !in_flight_listing(&state),
            "停止中に着地した stat 結果は当てない（フォールバックの再列挙も起こさない）"
        );
        assert!(!stat_in_flight(&state), "捨てる場合も印は下ろす");
    }

    /// 一時停止中は表示中フォルダーの存在確認も起こさない (#1375)。
    ///
    /// 監視だけ止めてこの確認を回し続けると、止めているつもりのペインが**勝手に祖先へ移動する**。
    /// 判定を純粋関数として見るのは、確認が背景スレッドへ出て即座に終わりうるため——
    /// 「ワーカーが起きたか」を後から観測すると、速いマシンでだけ緑になる。
    #[test]
    fn the_periodic_existence_check_is_skipped_while_paused() {
        let (mut state, _fs) = watchable_state();
        assert_eq!(
            DirWatcherController::panes_to_probe(&state),
            vec![(0, PathBuf::from("C:\\"))],
            "前提: 通常は表示中のローカルフォルダーを確認する"
        );

        state.ui.watch.toggle_paused();
        assert!(
            DirWatcherController::panes_to_probe(&state).is_empty(),
            "一時停止中は 1 ペインも確認しない"
        );
    }

    // ---- 監視イベントも列挙フィルタを通る (#1457) ----------------------------------

    /// `dir` 直下の `names` を stat 済みにした結果を組む（`MockFileSystem` の `get_item` は
    /// 任意のパスに成功し、属性はすべて 0）。`gone.txt` だけは stat 失敗にする。
    fn stats_for(
        dir: &str,
        names: &[&str],
    ) -> crate::presentation::windows::window_state::fs_event_stat::FsEventStats {
        let fs = crate::tests::mocks::MockFileSystem::new(vec![dir]);
        fs.set_get_item_error(
            PathBuf::from(dir).join("gone.txt"),
            "stat failed".to_string(),
        );
        let fs: std::sync::Arc<dyn crate::domain::FileSystem> = std::sync::Arc::new(fs);
        let mut targets: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        targets.push("gone.txt".to_string());
        crate::presentation::windows::window_state::fs_event_stat::collect(
            &fs,
            std::path::Path::new(dir),
            &targets,
        )
    }

    fn hiding(patterns: &str) -> crate::application::visibility_filter::VisibilityFilter {
        crate::application::visibility_filter::VisibilityFilter {
            show_hidden: false,
            hide: crate::domain::name_matcher::NameMatcher::parse_masks(patterns)
                .map(std::sync::Arc::new),
        }
    }

    /// 列挙で落とす名前は、監視イベント経由でも一覧へ入らない（#1457）。
    ///
    /// `Thumbs.db` や `~$report.docx` は「作られた瞬間」にパターンへ一致するので、差分適用が
    /// フィルタを素通しすると、この機能の主用途がいちばん多い経路で破れる。
    #[test]
    fn watcher_diffs_skip_names_the_global_hide_patterns_reject() {
        let dir = std::path::Path::new("C:\\p");
        let stats = stats_for("C:\\p", &["Thumbs.db", "keep.txt", "old.txt", "a.tmp"]);
        let v = hiding("thumbs.db;*.tmp");

        // Added: 一致する名前は挿入しない。一致しない名前は従来どおり挿入。
        assert!(matches!(
            list_diff_for_event(FsEvent::Added("Thumbs.db".into()), dir, &stats, &v),
            EventDiff::Skip
        ));
        assert!(matches!(
            list_diff_for_event(FsEvent::Added("keep.txt".into()), dir, &stats, &v),
            EventDiff::Apply(ListDiff::Insert(_), Some(_))
        ));
        // Renamed: 一致する名前へ改名されたら旧名を消す（一覧に旧名が無ければ削除は素通り）。
        assert!(matches!(
            list_diff_for_event(
                FsEvent::Renamed {
                    old_name: "old.txt".into(),
                    new_name: "a.tmp".into(),
                },
                dir,
                &stats,
                &v,
            ),
            EventDiff::Apply(ListDiff::Remove(ref old), None) if old == "old.txt"
        ));
        // Modified: 一致する名前は（一覧に居れば）消す。
        assert!(matches!(
            list_diff_for_event(FsEvent::Modified("a.tmp".into()), dir, &stats, &v),
            EventDiff::Apply(ListDiff::Remove(ref n), None) if n == "a.tmp"
        ));
        // stat 失敗はフィルタに関係なくフォールバック。
        assert!(matches!(
            list_diff_for_event(FsEvent::Added("gone.txt".into()), dir, &stats, &v),
            EventDiff::Fallback
        ));
    }

    /// メタデータで並べている一覧へ監視差分で増えたファイルは、**バッチの後に 1 本だけ**走査へ
    /// 投入される（#1385）。
    ///
    /// 落ちる条件: 差分の後で走査を起こさない（増えたファイルが未走査のまま末尾に並ぶ）／1 件ごとに
    /// 起こす（最初の 1 件だけで走査が出て、残りは飛行中の判定に弾かれて次の機会まで読まれない——
    /// 走査が 1 本・対象 2 件になっていることを完了通知の件数で見る）。
    #[test]
    fn watcher_diff_triggers_rescan_of_new_files() {
        use crate::application::item_model::{SortRole, SortSpec};
        use crate::domain::item_metadata::MetadataField;
        use crate::presentation::windows::window_state::ViewSettingsController;
        use crate::presentation::windows::window_state::pane_test_support::{
            ScanProbe, attach_scan_probe, mk_item, wait_until_jobs_idle,
        };
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, _fs) = watchable_state();
        let probe = ScanProbe::new(&[("a.txt", "A"), ("b.txt", "B")], false);
        attach_scan_probe(&mut state, &probe);
        let host = attach_real_list_view(&mut state, vec![mk_item("a.txt"), mk_item("b.txt")]);
        let title = SortRole::Metadata(MetadataField::Title);

        // メタデータで並べる。最初の走査で既存の 2 件を走査済みにする。
        ViewSettingsController::request_sort(&mut state, 0, SortSpec::single(title, false));
        wait_until_jobs_idle(&state);
        let first = probe.take_done().pop().expect("最初の走査の完了");
        crate::presentation::windows::window_state::MetadataSortController::handle_scanned(
            &mut state, first,
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().metadata_scan,
            None,
            "前提: 既存の 2 件は走査済み"
        );

        // 監視差分で 2 件増える。
        let stats = stats_for("C:\\", &["c.txt", "d.txt"]);
        DirWatcherController::apply_list_events(
            &mut state,
            0,
            std::path::Path::new("C:\\"),
            vec![
                FsEvent::Added("c.txt".into()),
                FsEvent::Added("d.txt".into()),
            ],
            &stats,
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .metadata_scan
                .is_some(),
            "差分のバッチの後で走査が投入される"
        );
        wait_until_jobs_idle(&state);
        let done = probe.take_done();
        assert_eq!(done.len(), 1, "走査は 1 本だけ");
        let mut names: Vec<String> = probe.asked().into_iter().skip(2).collect();
        names.sort();
        assert_eq!(names, vec!["c.txt", "d.txt"], "増えた 2 件をまとめて読む");
        assert_eq!(done[0].results.len(), 2);

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    // ---- 監視イベントの per-item stat を UI スレッドから外す (#1206) ----------

    /// 実 watcher（`ReadDirectoryChangesW`）を張らずに `ActiveDirWatcher` を組み立てるためのスタブ。
    struct StubWatch;

    impl crate::domain::watcher::DirectoryWatch for StubWatch {
        fn wait_until_armed(&self, _timeout: std::time::Duration) -> bool {
            true
        }
    }

    /// ペイン 0 の表示フォルダー（`create_test_state` の初期パス `C:\`）へ、`events` を溜めた
    /// 監視を装着する。
    fn attach_watcher(state: &mut WindowState, events: Vec<FsEvent>) {
        state.ui.dir_watchers = vec![Some(
            crate::presentation::windows::window_state::state::ActiveDirWatcher {
                path: PathBuf::from("C:\\"),
                watcher: Box::new(StubWatch),
                events: std::sync::Arc::new(std::sync::Mutex::new(events)),
                parent_watcher: None,
            },
        )];
    }

    /// ペイン 0 の背景 stat が「`dir` の `a.txt` を stat したが取れなかった」形で戻ってきた結果。
    /// 引換券も本番と同じく握ったまま（結果の適用まで印は下りない）。
    fn statted_result(
        state: &WindowState,
        dir: &str,
        view_id: crate::application::roles_updater::ViewId,
    ) -> crate::presentation::windows::window_state::fs_event_stat::ListStatResult {
        use crate::presentation::windows::window_state::fs_event_stat::{
            self, ListStatResult, StatKey,
        };
        ListStatResult {
            pane_index: 0,
            dir: PathBuf::from(dir),
            view_id,
            sort_generation: state.ui.pane_manager.panes[0].active_tab().sort_generation,
            events: vec![FsEvent::Added("a.txt".into())],
            stats: Default::default(),
            ticket: fs_event_stat::begin_stat(&state.ui.fs_event_stat, StatKey::List(0))
                .expect("stat が進行中でない状態なら取れる"),
        }
    }

    fn stat_in_flight(state: &WindowState) -> bool {
        use crate::presentation::windows::window_state::fs_event_stat::{self, StatKey};
        fs_event_stat::is_in_flight(&state.ui.fs_event_stat, StatKey::List(0))
    }

    fn in_flight_listing(state: &WindowState) -> bool {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_some()
    }

    /// 差分適用の per-item stat は **UI スレッドで走らせない** (#1206)。
    ///
    /// FS を失敗させておくので、**同期実装ならその場で stat が失敗し必ずフル再列挙が投入される**
    /// ＝ローカルの速い FS でも非同期性を検出できる（#1192 の「直後に値が `None`」と同じ型の
    /// テスト）。背景へ出していれば、戻った直後には何も起きていないのが正しい。
    #[test]
    fn list_diff_does_not_stat_on_ui_thread() {
        let fs = std::sync::Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        fs.set_should_fail(true);
        let mut state =
            crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs(
                fs,
            );
        enable_role_resolve_jobs(&mut state);
        attach_watcher(&mut state, vec![FsEvent::Added("a.txt".into())]);

        DirWatcherController::apply_fs_events(&mut state, HWND(std::ptr::null_mut()), 0);

        assert!(
            !in_flight_listing(&state),
            "stat は背景で走るべきで、その場でフォールバック列挙は投入されない"
        );
    }

    /// stat 結果が得られなかった項目は、**結果を受けた側で**フル再列挙へ倒す (#536 経路の温存)。
    ///
    /// 背景化で「失敗時にフォールバックする」配線ごと落ちていないかを見る。上のテストだけだと
    /// 「何も起きない」実装が緑になってしまう。
    #[test]
    fn statted_batch_falls_back_to_refresh_when_stat_failed() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_watcher(&mut state, Vec::new());
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;

        // stats が空＝`C:\a.txt` の stat に失敗した、という結果。
        let result = statted_result(&state, "C:\\", view_id);
        DirWatcherController::handle_fs_events_statted(
            &mut state,
            HWND(std::ptr::null_mut()),
            result,
        );

        assert!(
            in_flight_listing(&state),
            "stat 失敗は差分適用不能なのでフル再列挙へ倒すべき"
        );
        assert!(
            !stat_in_flight(&state),
            "適用を終えたら印は下りる（下ろし損ねるとこのペインは二度と差分適用されない）"
        );
    }

    /// 背景 stat の結果は、**stat 中に移動していれば捨てる** (#1206)。
    ///
    /// 十数秒かかりうるので、戻ってきた頃には別の場所を見ていることがある。照合しないと
    /// 今いる場所と無関係な差分（やそのフォールバック再列挙）を当ててしまう。
    #[test]
    fn statted_batch_is_dropped_when_pane_moved_away() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_watcher(&mut state, Vec::new());
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;

        // stat したのは `C:\other` だが、今は `C:\` を見ている。
        let result = statted_result(&state, "C:\\other", view_id);
        DirWatcherController::handle_fs_events_statted(
            &mut state,
            HWND(std::ptr::null_mut()),
            result,
        );

        assert!(
            !in_flight_listing(&state),
            "stat 中に移動していれば結果ごと捨てるべき（フォールバックも起こさない）"
        );
        assert!(
            !stat_in_flight(&state),
            "捨てる場合も印は下ろす（下ろし損ねるとこのペインは二度と差分適用されない）"
        );
    }

    /// 背景 stat の結果は、**stat 中に再列挙が挟まっていれば捨てる**（PR#1213 レビュー指摘）。
    ///
    /// 同じタブで `A → B → A` と往復したり同一フォルダーを refresh したりすると、場所も
    /// `view_id` も監視先も元に戻るので、それらの照合だけでは間に挟まった列挙を見逃す。列挙後の
    /// 一覧は権威的（stat 後に消えたファイルも織り込み済み）なので、そこへ古い `FileItem` を
    /// Insert すると存在しない行が復活する。
    #[test]
    fn statted_batch_is_dropped_when_listing_intervened() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_watcher(&mut state, Vec::new());
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let result = statted_result(&state, "C:\\", view_id);

        // stat 中に再列挙が完了した（`apply_items_to_pane` / ストリーミングが進める世代）。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .bump_sort_generation();
        DirWatcherController::handle_fs_events_statted(
            &mut state,
            HWND(std::ptr::null_mut()),
            result,
        );

        assert!(
            !in_flight_listing(&state),
            "間に列挙が挟まっていれば結果ごと捨てるべき（フォールバックも起こさない）"
        );
        assert!(!stat_in_flight(&state), "捨てる場合も印は下ろす");
    }

    /// 新規作成物（#884）のその場編集は、**背景 stat の結果待ちの間は始めない** (#1206)。
    ///
    /// 差分適用は `apply_diff` でインライン編集を畳む。列挙完了の時点で始めてしまうと、遅れて
    /// 届く stat 結果の差分に踏み潰される。結果を受けた側が差分適用の**後**に呼び直す。
    #[test]
    fn pending_inline_rename_waits_for_background_stat() {
        use crate::presentation::windows::window_state::fs_event_stat::{self, StatKey};

        let mut state = create_test_state();
        let mock = crate::tests::mocks::MockListView::new();
        let model_items = mock.model_items.clone();
        let inline_rename_at = mock.inline_rename_at.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        model_items.lock().unwrap().push(
            crate::presentation::windows::window_state::pane_test_support::mk_item("new.txt"),
        );
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(
            crate::presentation::windows::window_state::PendingInlineEdit::by_name(
                "new.txt".to_string(),
            ),
        );

        // stat 進行中の印を立てたまま呼ぶ（引換券を持ち続ける＝ワーカーが走っている状態）。
        let ticket = fs_event_stat::begin_stat(&state.ui.fs_event_stat, StatKey::List(0));
        assert!(ticket.is_some());
        super::super::FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert!(
            inline_rename_at.lock().unwrap().is_none(),
            "stat 待ちの間はその場編集を始めない（差分に踏み潰されるため）"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_inline_rename
                .as_ref()
                .map(|p| p.name.as_str()),
            Some("new.txt"),
            "保留値は使い切らず、stat 完了後に始め直せるよう残す"
        );

        // 印が下りれば従来どおり始まる。
        drop(ticket);
        super::super::FileOperationController::try_begin_pending_inline_rename(&mut state, 0);
        assert_eq!(*inline_rename_at.lock().unwrap(), Some(0));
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

    // ---- フォルダーサイズの永続キャッシュの無効化 (#1415) ----------------------

    fn cache_url(path: &std::path::Path) -> String {
        VirtualPath::from_physical(path.to_path_buf()).to_canonical_url()
    }

    fn seed_cache_entry(
        cache: &crate::application::folder_size_cache::FolderSizeCache,
        path: &std::path::Path,
    ) {
        cache.record(
            &cache_url(path),
            crate::application::folder_size::FolderSizeTotals {
                bytes: 1,
                files: 1,
                ..Default::default()
            },
            None,
            std::time::SystemTime::UNIX_EPOCH,
        );
    }

    /// `dir` 自身・祖先・イベントが指す子（配下ごと）が消え、兄弟は残る。リネームは
    /// 旧名・新名の両方が消える。
    #[test]
    fn watcher_events_invalidate_dir_and_ancestors() {
        let cache = crate::application::folder_size_cache::FolderSizeCache::new();
        let dir = PathBuf::from(r"C:\a\b");
        let ancestor = PathBuf::from(r"C:\a");
        let root = PathBuf::from(r"C:\");
        let sibling = PathBuf::from(r"C:\a\c");
        let changed_child = dir.join("sub");
        let descendant_of_changed = changed_child.join("deep");
        let renamed_old = dir.join("old.txt");
        let renamed_new = dir.join("new.txt");

        for p in [
            &dir,
            &ancestor,
            &root,
            &sibling,
            &changed_child,
            &descendant_of_changed,
            &renamed_old,
            &renamed_new,
        ] {
            seed_cache_entry(&cache, p);
        }

        let events = vec![
            FsEvent::Added("sub".into()),
            FsEvent::Renamed {
                old_name: "old.txt".into(),
                new_name: "new.txt".into(),
            },
        ];
        invalidate_folder_size_cache_for_events(&cache, &dir, &events, false);

        assert!(
            cache.lookup(&cache_url(&dir), None).is_none(),
            "dir 自身は消えるはず"
        );
        assert!(
            cache.lookup(&cache_url(&ancestor), None).is_none(),
            "祖先は消えるはず"
        );
        assert!(
            cache.lookup(&cache_url(&root), None).is_none(),
            "ルートまで祖先は消えるはず"
        );
        assert!(
            cache.lookup(&cache_url(&sibling), None).is_some(),
            "兄弟フォルダーは残るはず"
        );
        assert!(
            cache.lookup(&cache_url(&changed_child), None).is_none(),
            "イベントが指す子は消えるはず"
        );
        assert!(
            cache
                .lookup(&cache_url(&descendant_of_changed), None)
                .is_none(),
            "イベントが指す子の配下も消えるはず"
        );
        assert!(
            cache.lookup(&cache_url(&renamed_old), None).is_none(),
            "リネーム旧名も消えるはず"
        );
        assert!(
            cache.lookup(&cache_url(&renamed_new), None).is_none(),
            "リネーム新名も消えるはず"
        );
    }

    /// overflow（情報欠落）は `dir` の配下すべてを無効化する（どの子が変わったか分からないため）。
    #[test]
    fn watcher_overflow_invalidates_the_whole_subtree() {
        let cache = crate::application::folder_size_cache::FolderSizeCache::new();
        let dir = PathBuf::from(r"C:\a\b");
        let ancestor = PathBuf::from(r"C:\a");
        let descendant = dir.join("sub");
        let sibling = PathBuf::from(r"C:\a\c");

        for p in [&dir, &ancestor, &descendant, &sibling] {
            seed_cache_entry(&cache, p);
        }

        invalidate_folder_size_cache_for_events(&cache, &dir, &[FsEvent::Overflow], true);

        assert!(cache.lookup(&cache_url(&dir), None).is_none());
        assert!(cache.lookup(&cache_url(&ancestor), None).is_none());
        assert!(
            cache.lookup(&cache_url(&descendant), None).is_none(),
            "overflow は配下も無効化するはず"
        );
        assert!(
            cache.lookup(&cache_url(&sibling), None).is_some(),
            "兄弟フォルダーは残るはず"
        );
    }

    /// `apply_fs_events` が無効化へ**配線されている**こと（上の 2 本は補助関数を直接呼ぶので、
    /// 呼び出しを消しても緑のまま）。削除だけのバッチはその場で適用される経路を通る。
    #[test]
    fn apply_fs_events_invalidates_the_folder_size_cache() {
        let fs =
            std::sync::Arc::new(crate::tests::mocks::MockFileSystem::new(vec!["C:\\"]).watchable());
        let mut state =
            crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs(
                fs,
            );
        let cache =
            std::sync::Arc::new(crate::application::folder_size_cache::FolderSizeCache::new());
        let watched = PathBuf::from(r"C:\");
        let removed = watched.join("sub");
        let untouched = watched.join("other");
        for p in [&watched, &removed, &untouched] {
            seed_cache_entry(&cache, p);
        }
        state.services.folder_size_cache = Some(cache.clone());
        attach_watcher(&mut state, vec![FsEvent::Removed("sub".into())]);

        DirWatcherController::apply_fs_events(&mut state, HWND(std::ptr::null_mut()), 0);

        assert!(
            cache.lookup(&cache_url(&watched), None).is_none(),
            "監視先の値が残っている"
        );
        assert!(
            cache.lookup(&cache_url(&removed), None).is_none(),
            "消えた子の値が残っている"
        );
        assert!(
            cache.lookup(&cache_url(&untouched), None).is_some(),
            "イベントに無い子まで消してはならない"
        );
    }

    /// 表示中と監視先が食い違ってフル再列挙へ倒す経路でも、**監視先**を基点に無効化する
    /// （イベントの名前は監視先からの相対）。
    #[test]
    fn a_watch_path_mismatch_still_invalidates_around_the_watched_folder() {
        let fs =
            std::sync::Arc::new(crate::tests::mocks::MockFileSystem::new(vec!["C:\\"]).watchable());
        let mut state =
            crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs(
                fs,
            );
        let cache =
            std::sync::Arc::new(crate::application::folder_size_cache::FolderSizeCache::new());
        let watched = PathBuf::from(r"C:\elsewhere");
        let child = watched.join("sub");
        let sibling = PathBuf::from(r"C:\other");
        for p in [&watched, &child, &sibling] {
            seed_cache_entry(&cache, p);
        }
        state.services.folder_size_cache = Some(cache.clone());
        attach_watcher(&mut state, vec![FsEvent::Modified("sub".into())]);
        state.ui.dir_watchers[0].as_mut().unwrap().path = watched.clone();

        DirWatcherController::apply_fs_events(&mut state, HWND(std::ptr::null_mut()), 0);

        assert!(cache.lookup(&cache_url(&watched), None).is_none());
        assert!(
            cache.lookup(&cache_url(&child), None).is_none(),
            "イベントの子は監視先からの相対で解決するはず"
        );
        assert!(cache.lookup(&cache_url(&sibling), None).is_some());
    }

    #[test]
    fn nearest_existing_ancestor_none_when_all_gone() {
        let path = PathBuf::from("C:\\foo\\bar");
        assert_eq!(nearest_existing_ancestor(&path, |_| false), None);
    }

    // ---- 監視を持たない FS（クラウド・接続型）の自己削除フォールバック (#1310) ----------

    use crate::presentation::utils::PathPresence;
    use crate::presentation::windows::window_state::pane_test_support::{
        existence_probe_in_flight, gd_path, next_probe, probing_fs, show_gdrive_folder,
    };

    /// `Folder1/Folder3` を開いている状態の 3 段。`Folder3` が削除される側。
    const FOLDER3: &[(&str, &str)] = &[
        ("root", "Google Drive"),
        ("id1", "Folder1"),
        ("id3", "Folder3"),
    ];

    fn gd_folder3() -> VirtualPath {
        gd_path(FOLDER3)
    }

    fn gd_folder1() -> VirtualPath {
        gd_path(&[("root", "Google Drive"), ("id1", "Folder1")])
    }

    fn presence_of(missing: &[&str], present: &[&str]) -> impl Fn(&VirtualPath) -> PathPresence {
        let missing: Vec<String> = missing.iter().map(|s| s.to_string()).collect();
        let present: Vec<String> = present.iter().map(|s| s.to_string()).collect();
        move |p: &VirtualPath| {
            let id = p.fs_boundary_path().to_string_lossy().to_string();
            if missing.contains(&id) {
                PathPresence::Missing
            } else if present.contains(&id) {
                PathPresence::Present
            } else {
                PathPresence::Unknown
            }
        }
    }

    /// 親が健在ならそこへ。自身は除外する（ローカル版と同じ規約）。
    #[test]
    fn ancestor_walk_stops_at_the_first_living_parent() {
        assert_eq!(
            nearest_existing_ancestor_vpath(&gd_folder3(), presence_of(&["id3"], &["id1"])),
            Some(gd_folder1())
        );
    }

    /// 親も消えていれば祖父まで遡る。祖父がサービスのルートなら**確かめずに**そこへ。
    /// ルートは config とデバイス列挙から決まり、ファイル操作では消えない。
    #[test]
    fn ancestor_walk_climbs_past_missing_parents_to_the_service_root() {
        assert_eq!(
            nearest_existing_ancestor_vpath(&gd_folder3(), presence_of(&["id3", "id1"], &[])),
            Some(gd_path(&[("root", "Google Drive")]))
        );
    }

    /// **判定不能（通信断・認証切れ）では動かさない。** ここを「無い側」に倒すと、ネットワークが
    /// 一瞬切れただけで階層を駆け上がることになる。
    #[test]
    fn ancestor_walk_gives_up_when_a_step_is_unknown() {
        // id1 はどちらの一覧にも無い＝ Unknown。
        assert_eq!(
            nearest_existing_ancestor_vpath(&gd_folder3(), presence_of(&["id3"], &[])),
            None
        );
    }

    /// 親を 1 段も持たない場所（`parent()` が `None`）では何も返さない。
    #[test]
    fn ancestor_walk_returns_none_without_a_parent() {
        let orphan = VirtualPath::Shell("no-separator".to_string());
        assert!(orphan.parent().is_none(), "前提: 親を持たない");
        assert_eq!(
            nearest_existing_ancestor_vpath(&orphan, |_| PathPresence::Missing),
            None
        );
    }

    // ---- 書庫ルート＝書庫 FS の天井 (#2174) --------------------------------------------

    fn zip_path(archive: VirtualPath, internal: &str) -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(archive),
            internal_path: PathBuf::from(internal),
        }
    }

    fn physical_zip(internal: &str) -> VirtualPath {
        zip_path(
            VirtualPath::from_physical(PathBuf::from(r"C:\d\a.zip")),
            internal,
        )
    }

    /// `C:\o.zip` の中の `x/in.zip` を開いた、内側の書庫のパス。
    fn nested_zip(internal: &str) -> VirtualPath {
        zip_path(inner_zip_as_outer_item(), internal)
    }

    /// 外側の書庫 `C:\o.zip` の中の項目 `x/in.zip`（＝内側の書庫を項目として指す外側のパス）。
    fn inner_zip_as_outer_item() -> VirtualPath {
        zip_path(
            VirtualPath::from_physical(PathBuf::from(r"C:\o.zip")),
            "x/in.zip",
        )
    }

    /// 書庫内のサブフォルダーが消えていれば書庫ルートへ。書庫ルートは他の祖先と同じく**確かめて**
    /// 行き先にする（サービスのルートと違い、書庫ファイル自身はファイル操作で消える）。
    /// 書庫ルートを確かめずに `None` へ倒す変異で落ちる。
    #[test]
    fn ancestor_walk_stops_at_the_archive_root_when_it_is_present() {
        assert_eq!(
            nearest_existing_ancestor_vpath(&physical_zip("sub"), presence_of(&["sub"], &[""])),
            Some(physical_zip(""))
        );
    }

    /// 書庫ルートも `Missing` なら **`None`**。その上（書庫ファイルの置き場所）は別の FS の管轄で、
    /// 書庫 FS の `presence` に物理フォルダーや親書庫内のフォルダーを渡してはいけない——provider は
    /// それを書庫内の内部パスとして探して `Missing` を返し、探索がドライブルートへ駆け上がる。
    ///
    /// `presence` に渡ったパスを記録し、**書庫の外のパスが 1 件も無い**ことまで見る。
    /// `parent()` をそのまま辿る形へ戻す変異は、物理書庫では `Some(C:\)` を返し、ネスト書庫では
    /// 親書庫内のフォルダー `Archive{o.zip, "x"}` を内側の書庫 FS で測るので、どちらも落ちる。
    #[test]
    fn ancestor_walk_does_not_leave_the_archive_when_its_root_is_missing() {
        let asked = std::cell::RefCell::new(Vec::new());
        let record_all_missing = |p: &VirtualPath| {
            asked.borrow_mut().push(p.clone());
            PathPresence::Missing
        };

        // 物理書庫: sub → ルート("") まで確かめ、C:\d へは出ない。
        assert_eq!(
            nearest_existing_ancestor_vpath(&physical_zip("sub"), record_all_missing),
            None
        );
        assert_eq!(asked.borrow().as_slice(), &[physical_zip("")]);

        // ネスト書庫: 内側のルートで止まり、外側の書庫内フォルダー `x` を内側の FS で測らない。
        asked.borrow_mut().clear();
        assert_eq!(
            nearest_existing_ancestor_vpath(&nested_zip("sub"), record_all_missing),
            None
        );
        assert_eq!(asked.borrow().as_slice(), &[nested_zip("")]);

        // 表示中の場所が書庫ルート自身なら、1 段も確かめずに `None`。
        asked.borrow_mut().clear();
        assert_eq!(
            nearest_existing_ancestor_vpath(&physical_zip(""), record_all_missing),
            None
        );
        assert!(
            asked.borrow().is_empty(),
            "書庫ルートの親は別 FS。確かめない"
        );
    }

    /// 本体経由でも同じ（helper を迂回して `parent()` を辿る変異を本体で捕まえる。#2164 SR low の型）。
    /// `try_exists` に渡された内部パスは `sub` と `""`（書庫ルート）だけで、書庫ファイルの
    /// 置き場所 `C:\d` を書庫 FS に尋ねない。
    #[test]
    fn fallback_probe_never_asks_the_archive_fs_about_the_archive_file_location() {
        let (fs, rx, _gate) = probing_fs(&["sub", ""]);
        let fallback =
            DirWatcherController::probe_fallback_vpath(fs.as_ref(), &physical_zip("sub"));
        assert_eq!(fallback, None);
        let asked: Vec<PathBuf> = rx.try_iter().map(|probe| probe.path).collect();
        assert_eq!(asked, vec![PathBuf::from("sub"), PathBuf::new()]);
    }

    /// 確認ワーカーを起こさないのはシェル自身と**シェルを基底にした検索結果**（#2164）。
    /// `ShellFileSystem` は `try_exists` を上書きしておらず、COM を初期化していないワーカーでは
    /// `SHCreateItemFromParsingName` の失敗が `Ok(false)`＝「確かに無い」に化ける。
    /// `search://` の `try_exists` は基底へ委譲するので、`is_shell()` だけで弾く形へ戻す変異は
    /// ごみ箱基点の検索の行で落ちる。ローカル基点の検索・書庫・クラウドは通す（消えていれば
    /// 祖先へ移ってよい場所）。
    #[test]
    fn existence_probe_skips_places_rooted_in_the_shell_namespace() {
        use crate::domain::virtual_path::SearchQuery;
        let recycle_bin = VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".into());
        assert!(recycle_bin.is_shell(), "前提: ごみ箱はシェル名前空間");
        assert!(is_rooted_in_shell_namespace(&recycle_bin));

        let search_over_bin = VirtualPath::Search {
            base: Box::new(recycle_bin),
            query: Box::new(SearchQuery::new("report")),
        };
        assert!(
            is_rooted_in_shell_namespace(&search_over_bin),
            "ごみ箱基点の検索の存在確認は ShellFileSystem へ届く"
        );

        let search_over_local = VirtualPath::Search {
            base: Box::new(VirtualPath::from_string("C:\\work")),
            query: Box::new(SearchQuery::new("report")),
        };
        assert!(!is_rooted_in_shell_namespace(&search_over_local));

        let archive = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_string("C:\\work\\a.zip")),
            internal_path: PathBuf::from("sub"),
        };
        assert!(!is_rooted_in_shell_namespace(&archive));
        assert!(!is_rooted_in_shell_namespace(&gd_folder3()));
    }

    /// クラウドの存在確認は **UI スレッドで走らせない**（#1198 / #1206 と同じ禁じ手）。
    ///
    /// 判定も祖先探索もワーカー側で終える。**問い合わせを実行したスレッドを直接見る。**
    /// `in_flight_listing` の空だけを見ていても足りない——結果の適用は `post_app_message` 越しで、
    /// テストの `HWND` は null なので、同期に走らせる実装でも状態の差として現れない（実測）。
    ///
    /// あわせて **消えた自分 → 親 の順に問い合わせて打ち切る**ことも見る（「何も起きない」実装や
    /// 祖先探索を UI スレッドへ戻す実装が緑になるのを防ぐ）。
    #[test]
    fn cloud_existence_probe_walks_ancestors_on_a_worker() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        let (fs, rx, _gate) = probing_fs(&["id3"]);
        show_gdrive_folder(&mut state, FOLDER3, fs);

        assert!(
            DirWatcherController::begin_existence_probe(&mut state, window, 0),
            "非ローカル表示では確認を起こす"
        );
        assert!(
            !in_flight_listing(&state),
            "その場でフォールバック列挙は投入されない"
        );

        let ui_thread = std::thread::current().id();
        let own = next_probe(&rx);
        assert_eq!(own.path, PathBuf::from("id3"), "まず自分を確かめる");
        assert_ne!(own.thread, ui_thread, "判定を UI スレッドで走らせない");

        let parent = next_probe(&rx);
        assert_eq!(
            parent.path,
            PathBuf::from("id1"),
            "消えていたら祖先探索も続ける"
        );
        assert_ne!(
            parent.thread, ui_thread,
            "祖先探索も UI スレッドへ戻さない（1 段ごとにサービスへ往復する）"
        );
    }

    /// ローカル表示では起こさない。周期タイマー（`check_panes_self_deletion`）の担当で、
    /// 二重に確かめる意味がない。
    #[test]
    fn cloud_existence_probe_is_not_started_for_local_panes() {
        let mut state = create_test_state();
        let (fs, _rx, gate) = probing_fs(&[]);
        let held = gate.lock().unwrap();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(fs);
        // 表示中パスは `create_test_state` の初期値 `C:\`（ローカル）。

        assert!(!DirWatcherController::begin_existence_probe(
            &mut state,
            HWND(std::ptr::null_mut()),
            0
        ));
        assert!(
            !existence_probe_in_flight(&state, 0),
            "ローカルは Win32 の軽い判定に任せる（FS へは問い合わせない）"
        );
        drop(held);
    }

    /// サービスのルートやセクション見出しは確かめない。中身は config とデバイス列挙から決まり、
    /// ファイル操作では消えないので、毎回の再列挙ごとに 1 往復増やす意味がない。
    #[test]
    fn cloud_existence_probe_is_not_started_for_roots() {
        let mut state = create_test_state();
        let (fs, _rx, gate) = probing_fs(&[]);
        let held = gate.lock().unwrap();
        show_gdrive_folder(&mut state, &[("root", "Google Drive")], fs);

        assert!(!DirWatcherController::begin_existence_probe(
            &mut state,
            HWND(std::ptr::null_mut()),
            0
        ));
        assert!(!existence_probe_in_flight(&state, 0));
        drop(held);
    }

    /// シェル名前空間（ごみ箱等）と、それを基底にした検索結果は確かめない（#2164）。
    ///
    /// `ShellFileSystem` の存在確認は `SHCreateItemFromParsingName`＝COM を初期化したスレッドで
    /// しか成功しない呼び出しで、確認ワーカーは初期化していない。しかも `try_exists` を上書き
    /// しておらず既定の `Ok(exists())` が失敗を `false` に畳むので、通すと**健在のごみ箱を
    /// 「確かに無い」と読んで**しまう。`search://` の `try_exists` は基底へ委譲するので、
    /// ごみ箱基点の検索（#1586）も同じ理由で入口から外す——ガードを `is_shell()` に戻す変異は
    /// 2 つ目の場所で落ちる。
    #[test]
    fn cloud_existence_probe_is_not_started_for_shell_namespaces() {
        use crate::domain::virtual_path::SearchQuery;
        // ごみ箱の parsing name。
        let recycle_bin =
            VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string());
        let search_over_bin = VirtualPath::Search {
            base: Box::new(recycle_bin.clone()),
            query: Box::new(SearchQuery::new("report")),
        };
        for place in [recycle_bin, search_over_bin] {
            let mut state = create_test_state();
            let (fs, _rx, gate) = probing_fs(&[]);
            let held = gate.lock().unwrap();
            {
                let nav = &mut state.ui.pane_manager.panes[0].active_tab_mut().navigator;
                nav.set_current_path_for_test(place.clone());
                nav.set_current_fs_for_test(fs);
            }

            assert!(
                !DirWatcherController::begin_existence_probe(
                    &mut state,
                    HWND(std::ptr::null_mut()),
                    0
                ),
                "{place:?}"
            );
            assert!(!existence_probe_in_flight(&state, 0), "{place:?}");
            drop(held);
        }
    }

    /// 確認結果が届いたら、クラウドのペインが**実際に**祖先へ移ること（Issue #1310 の完了条件）。
    ///
    /// 判定と祖先探索が正しくても、結果を受けて遷移が投入されなければ実機では何も起きない
    /// （#708 の教訓: 実装のテストと配線のテストは別物）。
    #[test]
    fn cloud_existence_probe_result_moves_the_pane_to_the_ancestor() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let (fs, _rx, _gate) = probing_fs(&["id3"]);
        show_gdrive_folder(&mut state, FOLDER3, fs);

        DirWatcherController::handle_existence_probed(
            &mut state,
            HWND(std::ptr::null_mut()),
            0,
            gd_folder3(),
            Some(gd_folder1()),
        );

        assert!(
            in_flight_listing(&state),
            "確かに消えていたら最寄りの祖先への列挙を投入する"
        );
    }

    /// 確認中にそのペインが別のクラウド階層へ移っていれば結果は捨てる。同定は canonical URL で
    /// 行うので、末尾 ID しか返さない `to_path_buf()` で比べて取りこぼすことがない（#1164）。
    #[test]
    fn cloud_existence_probe_result_is_dropped_when_pane_moved_away() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let (fs, _rx, _gate) = probing_fs(&[]);
        show_gdrive_folder(&mut state, FOLDER3, fs);

        // 確認したのは別階層の `id9`。今見ているのは `Folder3`。
        let elsewhere = gd_path(&[
            ("root", "Google Drive"),
            ("id9", "Other"),
            ("id3", "Folder3"),
        ]);
        DirWatcherController::handle_existence_probed(
            &mut state,
            HWND(std::ptr::null_mut()),
            0,
            elsewhere,
            Some(gd_folder1()),
        );

        assert!(
            !in_flight_listing(&state),
            "確認中に移動していれば結果は捨てるべき（末尾 ID だけを見ると取り違える）"
        );
    }

    /// **進行中の確認に阻まれて起こせなかった要求を落とさない**（レビュー P2）。
    ///
    /// 引換券は `pane_index` だけをキーにしているので、タブ A の確認中に同じペインでタブ B へ
    /// 切り替わると、B の `Replace` 列挙が完了しても確認が起動されない。そのあと A の結果は
    /// パス不一致で捨てられ、非ローカルには周期タイマーも無いため **B は二度と確かめられない**
    /// ——Google Drive なら削除済みフォルダーが空のまま居座る。
    ///
    /// 引換券が空く瞬間（結果の受け取り）に拾い直すこと、そのとき確かめるのが**移動先**の場所で
    /// あることを見る。
    #[test]
    fn a_probe_request_refused_while_another_is_in_flight_is_re_armed() {
        use crate::presentation::windows::window_state::pane_test_support::{
            existence_probe_pending, hold_existence_ticket,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        // 移動先（タブ B 相当）の場所。`id9` が消えている＝確かめれば祖先へ移るべき場所。
        let elsewhere = gd_path(&[
            ("root", "Google Drive"),
            ("id1", "Folder1"),
            ("id9", "Gone"),
        ]);
        let (fs, rx, _gate) = probing_fs(&["id9"]);
        show_gdrive_folder(&mut state, FOLDER3, fs);

        // タブ A の確認が進行中（ワーカーは起こさず引換券だけ握る＝競合なしに再現できる）。
        let ticket = hold_existence_ticket(&state, 0);

        // ペインが B の場所へ移り、その `Replace` 完了が確認を起こそうとして弾かれる。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(elsewhere.clone());
        assert!(
            !DirWatcherController::begin_existence_probe(&mut state, window, 0),
            "前提: 進行中の確認に阻まれて起こせない"
        );
        assert!(
            existence_probe_pending(&state, 0),
            "起こせなかった要求を覚えておくこと（ここで落とすと二度と確かめられない）"
        );

        // A の確認が終わり（引換券が空き）、その結果が届く。今の場所とは一致しないので捨てられる。
        drop(ticket);
        DirWatcherController::handle_existence_probed(
            &mut state,
            window,
            0,
            gd_folder3(),
            Some(gd_folder1()),
        );

        assert_eq!(
            next_probe(&rx).path,
            PathBuf::from("id9"),
            "捨てた要求を拾い直し、**移動先**の場所を確かめること"
        );
        assert!(
            !existence_probe_pending(&state, 0),
            "拾い直した印は使い切る（溜め込まない）"
        );
    }

    /// 逆向き: 今の場所を確かめた結果が届いたら、覚えていた要求は**用済みとして捨てる**。
    /// 残すと、確認済みの場所へ無駄な往復をもう 1 回投げることになる。
    #[test]
    fn a_pending_request_is_dropped_once_the_current_place_was_probed() {
        use crate::presentation::windows::window_state::pane_test_support::{
            existence_probe_pending, hold_existence_ticket,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        // ゲートを握っておく。拾い直しが起きた場合はワーカーが引換券を握ったまま止まるので、
        // 「起きていない」を引換券で競合なしに見分けられる（チャネルの空振りでは見られない）。
        let (fs, _rx, gate) = probing_fs(&[]);
        let held = gate.lock().unwrap();
        show_gdrive_folder(&mut state, FOLDER3, fs);

        let ticket = hold_existence_ticket(&state, 0);
        assert!(!DirWatcherController::begin_existence_probe(
            &mut state, window, 0
        ));
        assert!(existence_probe_pending(&state, 0), "前提: 印が立っている");

        // 移動していない（確認したのは今いる `Folder3`）。健在だったので fallback は None。
        drop(ticket);
        DirWatcherController::handle_existence_probed(&mut state, window, 0, gd_folder3(), None);

        assert!(
            !existence_probe_pending(&state, 0),
            "今の場所を確かめた結果が来たら印は落とす"
        );
        assert!(
            !existence_probe_in_flight(&state, 0),
            "拾い直しの確認を起こさない（印を落とすだけ）"
        );
        drop(held);
    }

    // ---- 検索結果一覧（`search://`）の追従 (#2250 M3) ---------------------------------

    /// ペイン 0 のカレントを検索結果一覧にする。`base_fs` を基底にした `SearchFileSystem` を
    /// 組み、`omnibar_text` の `in:` トークンを [`local_search_roots`] で解決して起点へ反映する
    /// （#1400 と同じ組み立て）。返り値は据えた `listing`（`VirtualPath::Search`）。
    fn show_search_listing(
        state: &mut WindowState,
        base_fs: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        base: PathBuf,
        omnibar_text: &str,
    ) -> VirtualPath {
        use crate::domain::virtual_path::SearchQuery;
        use crate::infrastructure::search_filesystem::{SearchFileSystem, local_search_roots};

        let base_vp = VirtualPath::Physical(base);
        let query = SearchQuery::parse_omnibar_text(omnibar_text);
        let roots =
            local_search_roots(&base_vp, &query).expect("ローカル起点は解決できるはず（前提）");
        let search_fs: std::sync::Arc<dyn crate::domain::FileSystem> = std::sync::Arc::new(
            SearchFileSystem::new(base_fs, base_vp.clone(), query.clone()).with_roots(roots),
        );
        let listing = VirtualPath::Search {
            base: Box::new(base_vp),
            query: Box::new(query),
        };
        let nav = &mut state.ui.pane_manager.panes[0].active_tab_mut().navigator;
        nav.set_current_path_for_test(listing.clone());
        nav.set_current_fs_for_test(search_fs);
        listing
    }

    /// `in:` で 2 起点を持つ検索結果一覧を張ると、起点ごとに 1 回ずつ `watch_subtree` が
    /// 要求される（#2250）。
    #[test]
    fn search_listing_gets_one_subtree_watch_per_root() {
        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());

        show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1 in:C:\root2",
        );

        DirWatcherController::reattach_watcher(&mut state, window, 0);

        let mut requested: Vec<PathBuf> = fs
            .watch_subtree_requests()
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        requested.sort();
        let mut expected = vec![PathBuf::from(r"C:\root1"), PathBuf::from(r"C:\root2")];
        expected.sort();
        assert_eq!(
            requested, expected,
            "in: の 2 起点それぞれへ再帰監視が要求されるべき"
        );
        assert!(
            state.ui.search_watchers[0].is_some(),
            "スロットへ検索監視が据わるべき"
        );
    }

    /// 一時停止中は張らない。除外パターンに掛かる起点も同じ扱い（#2250）。
    #[test]
    fn search_watch_is_not_attached_while_paused_or_for_excluded_root() {
        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());

        show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1 in:C:\root2",
        );

        // 一時停止中は張らない。
        state.ui.watch.toggle_paused();
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(
            state.ui.search_watchers[0].is_none(),
            "一時停止中は検索監視も張らないべき"
        );
        assert!(fs.watch_subtree_requests().is_empty());
        state.ui.watch.toggle_paused();

        // 除外パターンに掛かる起点は除いた残りだけへ張る。
        let config = crate::domain::config::AppConfig {
            watch: Some(crate::domain::config::WatchConfig {
                excludes: Some(vec![r"C:\root1".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(state.ui.watch.apply_config(&config));
        DirWatcherController::reattach_watcher(&mut state, window, 0);

        let requested: Vec<PathBuf> = fs
            .watch_subtree_requests()
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        assert!(
            requested.iter().all(|p| p != &PathBuf::from(r"C:\root1")),
            "除外された起点は監視要求に現れないべき: {requested:?}"
        );
        assert!(
            requested.iter().any(|p| p == &PathBuf::from(r"C:\root2")),
            "除外されていない起点は監視されるべき: {requested:?}"
        );
    }

    /// 検索結果から離れる（別の場所へ移る）と監視は落ちる（#2250）。
    #[test]
    fn search_watch_is_dropped_when_leaving_the_search() {
        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());

        show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1",
        );
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(
            state.ui.search_watchers[0].is_some(),
            "前提: 検索監視が張られている"
        );

        // 通常のローカルフォルダーへ戻る。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\")));
        DirWatcherController::reattach_watcher(&mut state, window, 0);

        assert!(
            state.ui.search_watchers[0].is_none(),
            "検索結果を離れたら検索監視は落ちるべき"
        );
    }

    /// ペイン 0 へ実 `ItemListView`（ホスト窓つき）を据え、`items` を初期モデルとして載せる。
    /// `MockListView` は `apply_diff` / `paths_under` が既定 no-op で反映を観測できないため、
    /// 実際にモデルへ反映されるかを見るテストではこちらを使う。返り値のホスト窓は
    /// テスト終端で `DestroyWindow` すること。
    fn attach_real_list_view(state: &mut WindowState, items: Vec<crate::domain::FileItem>) -> HWND {
        use crate::presentation::itemviews::item_list_view::ItemListView;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let view =
            ItemListView::new(host, 1, &state.ui.theme_state.theme).expect("一覧ビューを作れない");
        view.set_model(Box::new(
            crate::application::item_model::FileItemModel::with_location(items, true),
        ));
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(view));
        host
    }

    /// ペイン 0 へ `changes` を再照合結果として届ける [`SearchRematchResult`] を組む。
    fn search_rematch_result(
        state: &WindowState,
        listing: VirtualPath,
        changes: Vec<crate::domain::live_search::LiveSearchChange>,
    ) -> crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult {
        use crate::presentation::windows::window_state::fs_event_stat::{self, StatKey};
        let tab = state.ui.pane_manager.panes[0].active_tab();
        let visibility = DirWatcherController::search_rematch_visibility(state, 0, &listing);
        crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult {
            pane_index: 0,
            listing,
            view_id: tab.view_id,
            sort_generation: tab.sort_generation,
            changes,
            needs_refresh: false,
            visibility,
            ticket: fs_event_stat::begin_stat(&state.ui.fs_event_stat, StatKey::List(0))
                .expect("stat が進行中でない状態なら取れる"),
        }
    }

    /// 間に列挙が挟まった（`sort_generation` 不一致）バッチは捨てる（#2250）。
    ///
    /// 空モデルへ `Upsert` を当てるので、適用されれば件数が 1 へ増える——「常に適用する」
    /// mutant はこの増加で赤くなる。
    #[test]
    fn rematched_batch_is_dropped_when_listing_intervened() {
        use crate::domain::live_search::LiveSearchChange;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let listing = show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1",
        );
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let host = attach_real_list_view(&mut state, Vec::new());
        let item =
            crate::presentation::windows::window_state::pane_test_support::mk_item("new.txt");

        let mut result =
            search_rematch_result(&state, listing, vec![LiveSearchChange::Upsert(item)]);
        // 間に列挙が挟まった体で世代をずらす。
        result.sort_generation = result.sort_generation.wrapping_add(1);

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap();
        assert_eq!(
            lv.total_item_count(),
            0,
            "世代が食い違うバッチは適用されないべき"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// stat 中にペインが別の場所へ移っていればバッチは捨てる（#2250）。
    #[test]
    fn rematched_batch_is_dropped_when_pane_moved_away() {
        use crate::domain::live_search::LiveSearchChange;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let listing = show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1",
        );
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let host = attach_real_list_view(&mut state, Vec::new());
        let item =
            crate::presentation::windows::window_state::pane_test_support::mk_item("new.txt");

        let result = search_rematch_result(&state, listing, vec![LiveSearchChange::Upsert(item)]);

        // stat 中に別の場所（`C:\`）へ移った。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\")));

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap();
        assert_eq!(
            lv.total_item_count(),
            0,
            "移動後に届いたバッチは適用されないべき"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// `Remove { subtree: false }` と `Upsert` を、同名の 2 行があるモデルに当てると、
    /// **path で指した方だけ**が変わる（#2250）。名前キーだと落ちるテスト。
    ///
    /// 実際に一覧モデルへ反映されることまで見るため、`MockListView`（`apply_diff` は既定 no-op）
    /// ではなく実 `ItemListView`（ホスト窓つき）を据える。
    #[test]
    fn rematched_changes_upsert_and_remove_by_path() {
        use crate::domain::FileItem;
        use crate::domain::file_system::FileType;
        use crate::domain::live_search::LiveSearchChange;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let listing = show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1",
        );
        DirWatcherController::reattach_watcher(&mut state, window, 0);

        // 同名 "a.txt" が別フォルダーに 2 行。
        let path1 = PathBuf::from(r"C:\root1\dir1\a.txt");
        let path2 = PathBuf::from(r"C:\root1\dir2\a.txt");
        let item1 = FileItem::new(
            "a.txt".to_string(),
            path1.clone(),
            FileType::File,
            1,
            None,
            0,
        );
        let item2 = FileItem::new(
            "a.txt".to_string(),
            path2.clone(),
            FileType::File,
            2,
            None,
            0,
        );
        let host = attach_real_list_view(&mut state, vec![item1, item2]);

        // path1 を消し、path2 を更新する。
        let updated2 = FileItem::new(
            "a.txt".to_string(),
            path2.clone(),
            FileType::File,
            999,
            None,
            0,
        );
        let changes = vec![
            LiveSearchChange::Remove {
                path: path1.clone(),
                subtree: false,
            },
            LiveSearchChange::Upsert(updated2),
        ];
        let result = search_rematch_result(&state, listing, changes);

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap();
        assert_eq!(
            lv.total_item_count(),
            1,
            "path1 の行は除かれ、path2 の行だけが残るべき"
        );
        let remaining = lv.item_at(0).expect("残った 1 行が読めるはず");
        assert_eq!(remaining.path, path2, "残る行は path2 であるべき");
        assert_eq!(
            remaining.size, 999,
            "path2 の行は Upsert の内容で更新されるべき"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 起点ごとの監視に溜まったイベントを、`FsChanged` の受け口（`apply_fs_events`）が
    /// 検索側へ振り分けてドレインする（#2250）。振り分けが無いと、検索ペインでは通常の
    /// フォルダー監視が `None` なのでドレインされずに溜まり続ける。
    #[test]
    fn fs_changed_on_a_search_pane_drains_the_root_events() {
        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let events = state.ui.search_watchers[0].as_ref().unwrap().roots[0]
            .events
            .clone();
        events
            .lock()
            .unwrap()
            .push(FsEvent::Removed("a.txt".into()));

        DirWatcherController::apply_fs_events(&mut state, window, 0);

        assert!(
            events.lock().unwrap().is_empty(),
            "検索ペインのイベントは FsChanged の受け口でドレインされるべき"
        );
    }

    /// 起点の監視が情報を落とした（Overflow）バッチ、および差分で当てるには大きすぎるバッチは
    /// 全体の再列挙へ倒す（#2250）。
    #[test]
    fn search_overflow_and_oversized_batches_fall_back_to_a_full_relisting() {
        for events in [
            vec![FsEvent::Overflow],
            (0..=MAX_SEARCH_CHANGES_PER_BATCH)
                .map(|i| FsEvent::Added(format!("f{i}.txt")))
                .collect(),
        ] {
            let (mut state, fs) = watchable_state();
            enable_role_resolve_jobs(&mut state);
            let window = HWND(std::ptr::null_mut());
            show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
            DirWatcherController::reattach_watcher(&mut state, window, 0);
            let len = events.len();
            state.ui.search_watchers[0].as_ref().unwrap().roots[0]
                .events
                .lock()
                .unwrap()
                .extend(events);

            DirWatcherController::apply_fs_events(&mut state, window, 0);

            assert!(
                in_flight_listing(&state),
                "{len} 件のバッチ（Overflow を含む／上限超え）はフル再列挙へ倒すべき"
            );
        }
    }

    /// 再照合が失敗した（`needs_refresh`）結果は全体の再列挙へ倒す（#2250）。
    #[test]
    fn a_rematch_that_needs_refresh_relists_the_search() {
        let (mut state, fs) = watchable_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        let listing =
            show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let mut result = search_rematch_result(&state, listing, Vec::new());
        result.needs_refresh = true;

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        assert!(
            in_flight_listing(&state),
            "needs_refresh はフル再列挙へ倒すべき"
        );
        assert!(!stat_in_flight(&state), "適用を終えたら印は下りるべき");
    }

    /// `Remove { subtree: true }` はそのフォルダーの配下の行をすべて除き、区切り境界の無い
    /// 兄弟（`d` に対する `dx`）は残す（#2250）。
    #[test]
    fn a_subtree_removal_drops_descendants_and_keeps_siblings() {
        use crate::domain::FileItem;
        use crate::domain::file_system::FileType;
        use crate::domain::live_search::LiveSearchChange;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let listing =
            show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let file = |p: &str| {
            let path = PathBuf::from(p);
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            FileItem::new(name, path, FileType::File, 0, None, 0)
        };
        let host = attach_real_list_view(
            &mut state,
            vec![
                file(r"C:\root1\d\x.txt"),
                file(r"C:\root1\d\e\x2.txt"),
                file(r"C:\root1\dx\x3.txt"),
            ],
        );
        let changes = vec![LiveSearchChange::Remove {
            path: PathBuf::from(r"C:\root1\d"),
            subtree: true,
        }];
        let result = search_rematch_result(&state, listing, changes);

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap();
        assert_eq!(lv.total_item_count(), 1, "d の配下 2 行が除かれるべき");
        assert_eq!(
            lv.item_at(0).unwrap().path,
            PathBuf::from(r"C:\root1\dx\x3.txt"),
            "兄弟 dx の行は残るべき"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 列挙で見せない項目（隠し属性）になった行は、`Upsert` でも挿入・更新せず一覧から除く
    /// （#2250。列挙フィルタ #835 と同じ規則）。
    #[test]
    fn an_upsert_the_listing_would_hide_removes_the_row() {
        use crate::domain::FileItem;
        use crate::domain::file_system::FileType;
        use crate::domain::live_search::LiveSearchChange;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let listing =
            show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let path = PathBuf::from(r"C:\root1\x.txt");
        let host = attach_real_list_view(
            &mut state,
            vec![FileItem::new(
                "x.txt".into(),
                path.clone(),
                FileType::File,
                0,
                None,
                0,
            )],
        );
        let hidden = FileItem::new(
            "x.txt".into(),
            path,
            FileType::File,
            0,
            None,
            FILE_ATTRIBUTE_HIDDEN.0,
        );
        let result = search_rematch_result(&state, listing, vec![LiveSearchChange::Upsert(hidden)]);

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap();
        assert_eq!(
            lv.total_item_count(),
            0,
            "隠し属性になった行は一覧から除かれるべき"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 止まった監視（起点フォルダーが消えると監視は終わる, #572）は、同じ検索・同じ起点でも
    /// 張り直す（#2250）。生死を見ないと F5 でも二度と追従しない。
    #[test]
    fn a_dead_search_watch_is_attached_again() {
        struct DeadWatch;
        impl crate::domain::watcher::DirectoryWatch for DeadWatch {
            fn wait_until_armed(&self, _timeout: std::time::Duration) -> bool {
                false
            }
            fn is_alive(&self) -> bool {
                false
            }
        }

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1",
        );
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert_eq!(fs.watch_subtree_requests().len(), 1);

        // 生きている間は張り替えない。
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert_eq!(
            fs.watch_subtree_requests().len(),
            1,
            "同じ検索・同じ起点で監視が生きていれば張り替えないべき"
        );

        state.ui.search_watchers[0].as_mut().unwrap().roots[0].watcher = Box::new(DeadWatch);
        DirWatcherController::reattach_watcher(&mut state, window, 0);

        assert_eq!(
            fs.watch_subtree_requests().len(),
            2,
            "止まった監視は張り直されるべき"
        );
    }

    /// 検索を離れると、走っている再照合へ取り消しが届く（#2250）。再照合は同じペインの差分適用の
    /// 引換券を握っているので、取り消さないと移動先の自動更新が再照合の終わりまで止まる。
    #[test]
    fn leaving_the_search_cancels_its_rematch() {
        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let cancel = state.ui.search_watchers[0].as_ref().unwrap().cancel.clone();
        assert!(!cancel.load(std::sync::atomic::Ordering::Relaxed));

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\")));
        DirWatcherController::reattach_watcher(&mut state, window, 0);

        assert!(
            cancel.load(std::sync::atomic::Ordering::Relaxed),
            "検索監視が外れたら再照合の取り消し印が立つべき"
        );
    }

    /// 監視しないフォルダー（`[watch] excludes`）の配下のイベントは、起点が除外されていなくても
    /// 再照合へ回さない（#2250）。改名は外へ出た側を追うため残す。
    #[test]
    fn search_events_under_an_excluded_folder_are_ignored() {
        let (mut state, _fs) = watchable_state();
        let config = crate::domain::config::AppConfig {
            watch: Some(crate::domain::config::WatchConfig {
                excludes: Some(vec![r"C:\root1\noisy".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(state.ui.watch.apply_config(&config));
        let root = std::path::Path::new(r"C:\root1");
        let w = &state.ui.watch;

        assert!(!search_event_is_watched(
            w,
            root,
            &FsEvent::Added(r"noisy\a.txt".into())
        ));
        assert!(search_event_is_watched(
            w,
            root,
            &FsEvent::Added(r"quiet\a.txt".into())
        ));
        assert!(search_event_is_watched(
            w,
            root,
            &FsEvent::Renamed {
                old_name: r"noisy\a.txt".into(),
                new_name: r"quiet\a.txt".into(),
            }
        ));
    }

    /// 背景の再照合は、受け取った表示の規則を検索 FS の `rematch` へ渡す（#2338）。
    ///
    /// 落ちる条件: 規則を渡さずに（`None` で）再照合し、隠しフォルダーの中で起きた変更が
    /// `Upsert` として一覧へ入る。
    #[test]
    fn rematch_search_roots_hands_the_visibility_to_the_rematch() {
        use crate::application::visibility_filter::VisibilityFilter;
        use crate::domain::live_search::LiveSearchChange;
        use crate::domain::virtual_path::SearchQuery;
        use crate::infrastructure::local_filesystem::LocalFileSystem;
        use crate::infrastructure::search_filesystem::SearchFileSystem;
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().to_path_buf();
        let hid = base.join("hid");
        std::fs::create_dir(&hid).unwrap();
        std::fs::write(hid.join("x.txt"), b"x").unwrap();
        let wide: Vec<u16> = hid
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SetFileAttributesW(windows::core::PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_HIDDEN)
                .unwrap();
        }
        let search_fs = SearchFileSystem::new(
            std::sync::Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.clone()),
            SearchQuery::new("x"),
        );
        let events = || vec![(base.clone(), vec![FsEvent::Added(r"hid\x.txt".into())])];
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let upserts = |changes: &[LiveSearchChange]| {
            changes
                .iter()
                .filter(|c| matches!(c, LiveSearchChange::Upsert(_)))
                .count()
        };

        let hiding = VisibilityFilter {
            show_hidden: false,
            hide: None,
        };
        let (changes, needs_refresh) = rematch_search_roots(&search_fs, events(), &hiding, &cancel);
        assert!(!needs_refresh);
        assert_eq!(
            upserts(&changes),
            0,
            "隠しフォルダーの中の変更を入れた: {changes:?}"
        );

        let showing = VisibilityFilter {
            show_hidden: true,
            hide: None,
        };
        let (changes, _) = rematch_search_roots(&search_fs, events(), &showing, &cancel);
        assert_eq!(
            upserts(&changes),
            1,
            "隠しを表示する規則なら入る: {changes:?}"
        );
    }

    /// 再照合の規則はタブの一時上書き（検索結果の隠しファイル表示トグル）を見る（#2338）。
    ///
    /// 落ちる条件: 上書きを見ない `resolve_visibility` で引き、トグルで隠しを出している
    /// 検索一覧でも再照合だけが隠しフォルダーの配下を落とす。
    #[test]
    fn search_rematch_visibility_follows_the_tab_override() {
        let (mut state, fs) = watchable_state();
        let listing = show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), "x");
        assert!(
            !DirWatcherController::search_rematch_visibility(&state, 0, &listing).show_hidden,
            "前提: 上書きが無ければ既定（隠しを出さない）"
        );

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some((listing.to_canonical_url(), true));
        assert!(
            DirWatcherController::search_rematch_visibility(&state, 0, &listing).show_hidden,
            "タブの一時上書きを見ていない"
        );
    }
}
