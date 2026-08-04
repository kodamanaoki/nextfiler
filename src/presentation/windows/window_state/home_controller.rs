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
                let post = |content: HomeContent| {
                    if hwnd_raw != 0 {
                        post_app_message(
                            HWND(hwnd_raw as *mut _),
                            AppMessage::HomeContentLoaded {
                                pane_index,
                                content: Box::new(content),
                            },
                        );
                    }
                };

                // 1 通目: 容量抜きのカード。**容量を待たない。**
                // `GetDiskFreeSpaceExW` はコールドの NAS で実測 5.8 秒（#881）かかり、
                // 揃うまで出さないとその間ホームが「読み込み中…」のままになる（実機で 9 秒
                // 待っても出ないことがあった）。カードは先に出し、バーだけ遅れて載せる。
                let sources = collect_sources(&local_fs, &pinned);
                post(sources.to_content(&HashMap::new()));

                // 2 通目: 容量入り。並びは変わらないので、ビューはスクロール位置を保つ。
                let capacities = probe_capacities(&sources.drives);
                in_flight.store(false, Ordering::SeqCst);
                if !capacities.is_empty() {
                    post(sources.to_content(&capacities));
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

/// 3 つの供給元から集めた素材（**背景スレッドで実行される**）。
///
/// 容量の有無だけが違う内容を 2 度組み立てるため、素材は 1 度だけ集めて持ち回る。
struct HomeSources {
    drives: Vec<crate::domain::FileItem>,
    pinned: Vec<crate::domain::FileItem>,
    recent: Vec<crate::domain::FileItem>,
    /// カードの通し番号順（レイアウトのフラット順と同じ）のアイコン索引。
    icons: Vec<i32>,
}

impl HomeSources {
    /// 与えた容量表で表示内容を組み立てる。
    fn to_content(&self, capacities: &HashMap<String, (u64, u64)>) -> HomeContent {
        HomeContent {
            loaded: true,
            model: build_home_model(&self.drives, capacities, &self.pinned, &self.recent),
            icons: self.icons.clone(),
        }
    }
}

/// 3 つの供給元とアイコンを集める（**背景スレッドで実行される**）。容量は含まない。
fn collect_sources(
    local_fs: &Arc<dyn crate::domain::FileSystem>,
    pinned: &Option<Arc<crate::application::pinned_folder_manager::PinnedFolderManager>>,
) -> HomeSources {
    use crate::infrastructure::drives_root_filesystem::build_drives_children;
    use crate::infrastructure::pinned_root_filesystem::build_pinned_children;
    use crate::infrastructure::recent_files::list_recent_files;

    let drives = build_drives_children(local_fs);
    let pinned_items = build_pinned_children(pinned);
    let recent = list_recent_files(MAX_RECENT_CARDS);

    // アイコンは容量に依らないので 1 度だけ解決する。順序はカードの通し番号順
    // （＝ `build_home_model` が並べる順）でなければならない。
    let icons = build_home_model(&drives, &HashMap::new(), &pinned_items, &recent)
        .sections
        .iter()
        .flat_map(|section| section.cards.iter())
        .map(|card| crate::infrastructure::system_icon::get_file_icon(&card.target).index)
        .collect();

    HomeSources {
        drives,
        pinned: pinned_items,
        recent,
        icons,
    }
}

/// ドライブごとの `(空き, 総容量)` を取る（**背景スレッドで実行される**）。
///
/// 取れなかったドライブは載せない（＝バーも数値も出さない）。未準備メディア・切断済み
/// マップドライブでのダイアログ／長い待ちは `with_fail_critical_errors` が抑える。
fn probe_capacities(drives: &[crate::domain::FileItem]) -> HashMap<String, (u64, u64)> {
    crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
        drives
            .iter()
            .filter_map(|item| {
                crate::presentation::utils::disk_free_total(&item.path)
                    .map(|value| (item.path.to_string_lossy().to_string(), value))
            })
            .collect()
    })
}
