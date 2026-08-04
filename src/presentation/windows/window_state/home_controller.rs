//! ホーム画面（`home://`, #681）の表示切り替えと中身の読み込み。
//!
//! # UI スレッドで集めないこと
//!
//! ホームの中身はドライブ列挙・ピンの表示名解決・Recent の `.lnk` 解決・アイコン解決・
//! ディスク容量とすべて**ファイルシステムとシェルへ触る**もので、切断済みマップドライブや
//! 応答しないネットワーク共有では秒単位でブロックする（`Path::exists()` が SMB で最大 47 秒
//! 待った実測がある #1198、`GetDiskFreeSpaceExW` はコールドの NAS で 5.8 秒 #881）。
//! そこで収集は丸ごと背景スレッドで行い、結果を [`AppMessage::HomeContentLoaded`] で
//! UI スレッドへ戻す。UI スレッドは受け取った内容をビューへ渡すだけ。
//!
//! 読み込み中はビューが前回の内容（初回は空のプレースホルダー）を出したままにする。空へ
//! 潰してから入れ直すと、ホームを開くたびに一瞬ちらつく。
//!
//! # 同時 1 本
//!
//! ホームへの遷移・タブ切り替え・再表示は連続して起きうるので、ペインごとに**進行中の読み
//! 込みは 1 本**に絞る（[`HomeLoadState`]）。絞らないと遅い環境でワーカーが積み上がる
//! （ステータスバーのディスク容量 #1192 と同じ作法）。

use super::WindowState;
use crate::application::home_model::build_home_model;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;
use crate::presentation::components::home_view::HomeContent;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::HWND;

/// 「最近のファイル」に出すカードの上限。Recent フォルダーには数百件たまるので、表示しない
/// ぶんまで `.lnk` を解決しないための足切り。2 行ぶん（幅の広い画面で 4 枚 × 2 行）が目安。
const MAX_RECENT_CARDS: usize = 8;

/// ペインごとの読み込み状態。進行中の 1 本を印で表す。
#[derive(Default)]
pub struct HomeLoadState {
    /// 読み込み中なら `true`。ワーカーの完了通知（成功・失敗どちらでも）で落ちる。
    in_flight: Arc<AtomicBool>,
}

pub struct HomeController;

impl HomeController {
    /// `path` がホーム（`home://`）か。
    pub fn is_home(path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if p.to_string_lossy() == HOME_ROOT_PATH)
    }

    /// アクティブタブの現在地に合わせて、ペインのホームビューと一覧ビューの可視を入れ替える。
    ///
    /// ホームなら中身の読み込みも起こす。**ナビゲーション完了・タブ切り替え・ペイン再構築の
    /// あとに必ず通る場所から呼ぶ**こと（片方だけだと、タブを切り替えたときに前のタブの
    /// 表示が残る）。
    pub fn sync(state: &mut WindowState, window: HWND, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let home = Self::is_home(pane.get_current_path());
        if let Some(hv) = &pane.home_view {
            hv.set_visible(home);
        }
        if let Some(lv) = &pane.active_tab().list_view {
            lv.set_visible(!home);
        }
        if home {
            Self::load(state, window, pane_index);
        }
    }

    /// ホームの中身を背景スレッドで集める。進行中なら何もしない。
    fn load(state: &mut WindowState, window: HWND, pane_index: usize) {
        let in_flight = state
            .ui
            .home_load
            .entry(pane_index)
            .or_default()
            .in_flight
            .clone();
        if in_flight.swap(true, Ordering::SeqCst) {
            return; // 既に 1 本走っている。
        }

        let local_fs = state.services.file_system.clone();
        let pinned = state.services.cloud_fs.pinned_folder_manager();
        let hwnd_raw = window.0 as isize;

        let spawned = std::thread::Builder::new()
            .name("nf-home-load".to_string())
            .spawn(move || {
                // `.lnk` の解決（`IShellLinkW`）とシェル表示名の取得に COM が要る。
                let _com = crate::infrastructure::com_scope::ComScope::new();
                let content = collect_content(&local_fs, &pinned);
                in_flight.store(false, Ordering::SeqCst);
                if hwnd_raw != 0 {
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::HomeContentLoaded {
                            pane_index,
                            content: Box::new(content),
                        },
                    );
                }
            })
            .is_ok();
        if !spawned {
            // スレッドを起こせなかったら印を下ろす。残すと二度と読み込めなくなる。
            state
                .ui
                .home_load
                .entry(pane_index)
                .or_default()
                .in_flight
                .store(false, Ordering::SeqCst);
        }
    }

    /// 背景で集めた中身をビューへ載せる（[`AppMessage::HomeContentLoaded`]）。
    ///
    /// 読み込み中にホーム以外へ移動していたら**捨てる**。今いる場所と無関係な中身を
    /// 裏で差し替えても意味が無く、次にホームへ戻ったときに読み直される。
    pub fn handle_loaded(state: &mut WindowState, pane_index: usize, content: HomeContent) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        if !Self::is_home(pane.get_current_path()) {
            return;
        }
        if let Some(hv) = &pane.home_view {
            hv.set_content(content);
        }
    }

    /// カードが活性化された（`HVN_ITEM_ACTIVATED`）。行き先を開く。
    ///
    /// **開き方は一覧の既存経路をそのまま使う。**
    ///
    /// - ドライブ／ピン留め（フォルダー）は `pinned://` 一覧の項目起動と同じ
    ///   [`open_pinned_listing_item`] へ。実体ロケーション文字列（ローカルは絶対パス、
    ///   クラウドは正規 URL）を復元して遷移し、未ログインのクラウドサービスなら
    ///   ログイン確認を出すところまで共通になる。
    /// - 最近のファイルは Enter／ダブルクリックと同じ
    ///   [`FileExecuteController::open_file_item`](super::FileExecuteController::open_file_item) へ。
    ///
    /// ここに独自の分岐を書くと、ショートカット解決やクラウドの外部オープン（#857 / #1055）の
    /// 判断がもう 1 か所できてしまう。
    ///
    /// [`open_pinned_listing_item`]: crate::presentation::windows::listview_notify_handler::open_pinned_listing_item
    pub fn handle_activation(state: &mut WindowState, window: HWND, pane_index: usize) {
        let Some(card) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.home_view.as_ref())
            .and_then(|hv| hv.take_activated())
        else {
            return;
        };
        // 起動元のペインを操作対象にする（既存経路はアクティブペインを見るため）。
        state.ui.pane_manager.active_pane_index = pane_index;
        if card.is_file {
            super::FileExecuteController::open_file_item(
                state,
                pane_index,
                &card.target,
                &card.name,
                window,
            );
        } else {
            crate::presentation::windows::listview_notify_handler::open_pinned_listing_item(
                state,
                window,
                &card.target.to_string_lossy(),
            );
        }
    }
}

/// 3 つの供給元から中身を集める（**背景スレッドで実行される**）。
fn collect_content(
    local_fs: &Arc<dyn crate::domain::FileSystem>,
    pinned: &Option<Arc<crate::application::pinned_folder_manager::PinnedFolderManager>>,
) -> HomeContent {
    use crate::infrastructure::drives_root_filesystem::build_drives_children;
    use crate::infrastructure::pinned_root_filesystem::build_pinned_children;
    use crate::infrastructure::recent_files::list_recent_files;

    let drives = build_drives_children(local_fs);
    let pinned_items = build_pinned_children(pinned);
    let recent = list_recent_files(MAX_RECENT_CARDS);

    // 容量はここで**同期に**取る。UI スレッドではないので待ってよく、カードは容量が
    // 揃った状態で一度に出るほうが良い（遅れて数字だけ現れると読み直しに見える）。
    // 未準備メディア・切断済みドライブでのブロックは `with_fail_critical_errors` が抑える。
    let capacities: HashMap<String, (u64, u64)> =
        crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
            drives
                .iter()
                .filter_map(|item| {
                    let path = item.path.clone();
                    crate::presentation::utils::disk_free_total(&path)
                        .map(|value| (path.to_string_lossy().to_string(), value))
                })
                .collect()
        });

    let model = build_home_model(&drives, &capacities, &pinned_items, &recent);
    // アイコンはカードの通し番号順（レイアウトのフラット順と同じ）に解決する。
    let icons = model
        .sections
        .iter()
        .flat_map(|section| section.cards.iter())
        .map(|card| crate::infrastructure::system_icon::get_file_icon(&card.target).index)
        .collect();

    HomeContent { model, icons }
}
