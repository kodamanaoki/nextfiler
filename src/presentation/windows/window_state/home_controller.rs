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
use super::roles_controller::resolves_as_virtual;
use crate::application::home_model::build_home_model;
use crate::domain::file_system::FileType;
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
    /// 収集中に届いた更新要求。完了後に**もう一度だけ**読み直す。
    ///
    /// ドライブのホットプラグ（#661）やピンの増減は収集中にも起こる。要求を捨てると、
    /// ちょうど読み込み中だった一回だけ更新が落ちて、離脱して戻るまで古いカードが残る。
    /// 何回要求が来ても再ロードは 1 回で足りる（毎回その時点の全体を集め直すため）。
    pending: bool,
}

impl HomeLoadState {
    /// 収集を始めてよいか。始められるなら印を立てて `true`。
    ///
    /// **既に走っていれば要求を覚えて `false`**（[`Self::take_resume`] が完了後に返す）。
    fn begin(&mut self) -> bool {
        if self.in_flight.swap(true, Ordering::SeqCst) {
            self.pending = true;
            return false;
        }
        self.pending = false;
        true
    }

    /// スレッドを起こせなかったときに印を下ろす。残すと二度と読み込めなくなる。
    fn cancel(&mut self) {
        self.in_flight.store(false, Ordering::SeqCst);
    }

    /// 収集が終わっていて、かつ収集中に要求が来ていたか。`true` なら読み直す（1 回だけ）。
    ///
    /// **収集中（＝これが 1 通目の通知）には `true` を返さない。** 返すと、2 通目を待たずに
    /// もう 1 本走らせてしまう。
    fn take_resume(&mut self) -> bool {
        let resume = self.pending && !self.in_flight.load(Ordering::SeqCst);
        if resume {
            self.pending = false;
        }
        resume
    }
}

pub struct HomeController;

impl HomeController {
    /// `path` がホーム（`home://`）か。
    pub fn is_home(path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if p.to_string_lossy() == HOME_ROOT_PATH)
    }

    /// ホーム（`home://`）の [`VirtualPath`]。[`Self::is_home`] が `true` を返す唯一の形。
    pub fn home_path() -> VirtualPath {
        VirtualPath::Physical(std::path::PathBuf::from(HOME_ROOT_PATH))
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

    /// **ホームを表示中のペインに、中身の読み直しを要求する。**
    ///
    /// ホームの中身（ドライブ構成・ピン）は、ホームの外の出来事で変わる:
    ///
    /// - ドライブのホットプラグ（`WM_DEVICECHANGE` #661）。既存経路はツリーの
    ///   「ドライブ」セクションと DriveBar しか更新しない。
    /// - ピンの追加／解除。既存の `refresh_pinned_listings` は `pinned://` を表示中の
    ///   ペインしか再列挙しない。
    ///
    /// どちらもホームのカードには届かないため、両方からここを呼ぶ。ホームを表示していない
    /// ペインには何もしない（次に開いたときに [`sync`](Self::sync) が読む）。
    pub fn request_reload(state: &mut WindowState, window: HWND) {
        let targets: Vec<usize> = (0..state.ui.pane_manager.panes.len())
            .filter(|&i| Self::is_home(state.ui.pane_manager.panes[i].get_current_path()))
            .collect();
        for pane_index in targets {
            Self::load(state, window, pane_index);
        }
    }

    /// ホームの中身を背景スレッドで集める。
    ///
    /// 進行中なら**要求を覚えておくだけ**にして戻る（[`HomeLoadState::pending`]）。覚えずに
    /// 捨てると、収集中に起きたドライブ/ピンの変化がその 1 回だけ反映されない。
    fn load(state: &mut WindowState, window: HWND, pane_index: usize) {
        let entry = state.ui.home_load.entry(pane_index).or_default();
        if !entry.begin() {
            return; // 既に 1 本走っている。完了後に読み直す。
        }
        let in_flight = entry.in_flight.clone();

        let local_fs = state.services.file_system.clone();
        let pinned = state.services.cloud_fs.pinned_folder_manager();
        // カードのアイコンも取得チューニング（#1374）を通す。ここは背景スレッドだが、
        // 判定と学習（タイムアウト由来の簡易化）を UI スレッド側と共有するために複製を渡す。
        let icon_tuning = state.ui.icons.clone();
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
                let sources = collect_sources(&local_fs, &pinned, &icon_tuning);
                post(sources.to_content(&HashMap::new()));

                // 2 通目: 容量入り。並びは変わらないので、ビューはスクロール位置を保つ。
                //
                // **容量が 1 件も取れなくても必ず送る。** UI スレッドは 2 通目の受信で
                // 「収集が終わった」と判断し、収集中に来た更新要求（`pending`）を処理する。
                // 省くと、容量を取れない構成でその要求が置き去りになる。
                let capacities = probe_capacities(&sources.drives);
                in_flight.store(false, Ordering::SeqCst);
                post(sources.to_content(&capacities));
            })
            .is_ok();
        if !spawned {
            state.ui.home_load.entry(pane_index).or_default().cancel();
        }
    }

    /// 背景で集めた中身をビューへ載せる（[`AppMessage::HomeContentLoaded`]）。
    ///
    /// 読み込み中にホーム以外へ移動していたら**捨てる**。今いる場所と無関係な中身を
    /// 裏で差し替えても意味が無く、次にホームへ戻ったときに読み直される。
    ///
    /// 収集が終わっている（＝これが 2 通目）ときは、収集中に届いた更新要求を処理する。
    pub fn handle_loaded(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        content: HomeContent,
    ) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            // 収集中にペインごと消えた（2 ペイン → 1 ペイン、左ペインを閉じての昇格）。
            // ワーカーは投入時のペイン番号を握ったままなので、この通知は宛先を失っている。
            // 読み込み状態も一緒に片付ける（`entry().or_default()` で作り直すと、消えた
            // ペインのゴミが残り続ける）。昇格側は `sync` が改めて読み直している。
            state.ui.home_load.remove(&pane_index);
            return;
        };
        let is_home = Self::is_home(pane.get_current_path());
        if is_home && let Some(hv) = &pane.home_view {
            hv.set_content(content);
        }

        // 収集中に来た更新要求（ホットプラグ・ピン増減）を、収集が終わってから 1 度だけ拾う。
        // 途中で移動していた（`is_home == false`）なら次にホームを開いたときに読むので捨てる。
        let resume = state
            .ui
            .home_load
            .entry(pane_index)
            .or_default()
            .take_resume();
        if resume && is_home {
            Self::load(state, window, pane_index);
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
        state.ui.pane_manager.set_active_pane_index(pane_index);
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
                pane_index,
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

/// カード 1 枚のアイコン解決へ渡す `(種別, 表示名)`（#1374 レビュー指摘）。
///
/// **「最近」のカードは実ファイル**なので、種別と名前をそのまま渡す。全カードを
/// `FileType::Directory` と空名で解決すると、簡易アイコンへ落ちる経路
/// （`simple` モード・タイムアウト由来の簡易化）で**ファイルがフォルダーのアイコンになり**、
/// 拡張子指定（`simple_extensions`）もディレクトリ判定で常に外れる。通常モードでは
/// `SHGetFileInfoW` が実体を見るため差が出ず、簡易側だけが壊れる形だった。
///
/// ドライブとピン留めはフォルダーとして解決する（ドライブの簡易アイコンはドライブ絵ではなく
/// フォルダーになるが、これは簡易アイコン全般の代償と同じ）。
fn card_icon_input(card: &crate::application::home_model::HomeCard) -> (FileType, &str) {
    match card.kind {
        crate::application::home_model::HomeCardKind::File { .. } => {
            (FileType::File, card.title.as_str())
        }
        _ => (FileType::Directory, ""),
    }
}

/// 3 つの供給元とアイコンを集める（**背景スレッドで実行される**）。容量は含まない。
fn collect_sources(
    local_fs: &Arc<dyn crate::domain::FileSystem>,
    pinned: &Option<Arc<crate::application::pinned_folder_manager::PinnedFolderManager>>,
    icon_tuning: &crate::application::icon_tuning::IconTuning,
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
        .map(|card| {
            let (file_type, name) = card_icon_input(card);
            crate::infrastructure::system_icon::resolve_icon(
                &card.target,
                file_type,
                name,
                resolves_as_virtual(&card.target),
                icon_tuning,
            )
            .index
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    /// ワーカーの完了（2 通目の直前に `in_flight` が落ちる）を模す。
    fn finish(load: &HomeLoadState) {
        load.in_flight.store(false, Ordering::SeqCst);
    }

    /// 「最近」のカードはファイルとして解決する（#1374 レビュー指摘）。
    ///
    /// 全カードをフォルダー扱いにすると、簡易アイコンへ落ちる経路でだけ**ファイルが
    /// フォルダーのアイコンになり**、拡張子指定もディレクトリ判定で常に外れる。通常モードは
    /// `SHGetFileInfoW` が実体を見るため差が出ないので、**種別と名前をここで固定する**。
    #[test]
    fn recent_cards_resolve_as_files_with_their_name() {
        use crate::application::home_model::{HomeCard, HomeCardKind};
        use std::path::PathBuf;

        let recent = HomeCard {
            title: "report.xlsx".to_string(),
            target: PathBuf::from(r"C:\Users\foo\Documents\report.xlsx"),
            kind: HomeCardKind::File {
                location: "Documents".to_string(),
            },
        };
        assert_eq!(card_icon_input(&recent), (FileType::File, "report.xlsx"));

        // ドライブとピン留めはフォルダーとして解決する（名前は使わない）。
        let drive = HomeCard {
            title: "Windows (C:)".to_string(),
            target: PathBuf::from(r"C:\"),
            kind: HomeCardKind::Drive { capacity: None },
        };
        assert_eq!(card_icon_input(&drive), (FileType::Directory, ""));
        let pinned = HomeCard {
            title: "Documents".to_string(),
            target: PathBuf::from(r"C:\Users\foo\Documents"),
            kind: HomeCardKind::Folder,
        };
        assert_eq!(card_icon_input(&pinned), (FileType::Directory, ""));
    }

    /// クラウドのピンは実パスをシェルへ渡さない。判定は一覧と同じ
    /// [`resolves_as_virtual`] に委ね、ここに 2 つ目の規則を作らない。
    #[test]
    fn cloud_pins_are_resolved_as_virtual() {
        use std::path::Path;
        for target in [
            "gdrive://abc123",
            "https://contoso.sharepoint.com/sites/Team",
        ] {
            assert!(resolves_as_virtual(Path::new(target)), "{target}");
        }
        assert!(!resolves_as_virtual(Path::new(r"C:\Users\foo\Documents")));
    }

    /// 収集は同時 1 本。ホームへの遷移・タブ切り替え・再表示は連続して起きるため、
    /// 絞らないと遅い環境でワーカーが積み上がる。
    #[test]
    fn only_one_collection_runs_at_a_time() {
        let mut load = HomeLoadState::default();
        assert!(load.begin(), "1 本目は開始できる");
        assert!(!load.begin(), "進行中に 2 本目を開始している");

        finish(&load);
        assert!(load.begin(), "完了後は再び開始できる");
    }

    /// **収集中に来た更新要求は捨てず、完了後に 1 度だけ読み直す。**
    ///
    /// ドライブのホットプラグ（#661）やピンの増減は収集中にも起こる。捨てると、ちょうど
    /// 読み込み中だった一回だけ更新が落ちて、離脱して戻るまで古いカードが残る。
    #[test]
    fn a_request_during_collection_is_replayed_once() {
        let mut load = HomeLoadState::default();
        assert!(load.begin());

        // 収集中の更新要求（複数回来ても再ロードは 1 回で足りる）。
        assert!(!load.begin());
        assert!(!load.begin());

        // 1 通目の通知の時点ではまだ収集中。ここで読み直すと 2 通目を待たず 2 本目が走る。
        assert!(!load.take_resume(), "収集中に読み直しを始めようとしている");

        finish(&load);
        assert!(load.take_resume(), "完了後の読み直しが起きていない");
        assert!(!load.take_resume(), "1 回の要求で 2 度読み直そうとしている");
    }

    /// 更新要求が無ければ読み直さない（完了通知のたびに読み直すと止まらなくなる）。
    #[test]
    fn no_request_means_no_reload() {
        let mut load = HomeLoadState::default();
        assert!(load.begin());
        finish(&load);
        assert!(!load.take_resume());
    }

    /// スレッドを起こせなかったときは印が残らない。残るとそのペインは二度と読み込めない。
    #[test]
    fn a_cancelled_start_releases_the_mark() {
        let mut load = HomeLoadState::default();
        assert!(load.begin());
        load.cancel();
        assert!(load.begin(), "起こせなかった収集の印が残っている");
    }
}
