//! 無効化されたファイルシステムを掴んでいるタブの掃き出し（#1593）。
//!
//! 接続の切断・削除（#1329）とクラウドのログアウトは、どちらも「アプリが持っていた
//! [`FileSystem`](crate::domain::FileSystem) を手放す」操作だが、**手放すのはホルダーの
//! キャッシュ／スロットだけ**で、既に配った `Arc` までは無効化できない。タブは 1 枚ごとに
//! [`Navigator`](crate::application::navigator::Navigator) を持ち、その `current_fs` を
//! 保持し続けるため、放っておくと手放したはずの場所に居座る。
//!
//! ここはその**唯一の掃き出し口**で、全ペイン × 全タブを走査して該当タブをホームへ退避させる。
//! 接続とクラウドが同じ入口を通ることで、片方だけ直して同じ穴が残る事態を配線で防ぐ
//! （#1593 の受け入れ条件）。
//!
//! # 二段構えのうちの UI 側
//!
//! 無効化そのものは [`FileSystem::retire`](crate::domain::FileSystem::retire)（接続型 FS）と
//! `AuthService::logout`（クラウド）が担い、**掴んだままの `Arc` からの操作を失敗させる**。
//! こちらはその上で「操作できない場所に画面を残さない」ぶんを受け持つ。どちらか片方では
//! 足りない: retire だけだと壊れた場所に居座り続け、掃き出しだけだと実行中ジョブが握った
//! `Arc` と、転送が返す接続セッションに届かない。

use super::tab::Tab;
use super::{NavigationController, WindowState};
use crate::application::removable_drives::drive_letter_of_path;
use crate::domain::auth::ServiceType;
use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::dialogs::connect_flow;
use std::path::{Component, Path, PathBuf};
use windows::Win32::Foundation::HWND;

/// 何を無効化したか。
pub enum FsInvalidation {
    /// 接続型 FS のエンドポイント（切断・削除・編集での置き換え。#1329）。
    ///
    /// 一度の操作で複数件が無効化されうる（ダイアログを開いている間に切断と削除を続けて
    /// 行える）ため、まとめて受け取る。
    Endpoints(Vec<ConnectionProfile>),
    /// クラウドサービス（ログアウト）。
    ///
    /// Microsoft 365 のログアウトのように **1 回の操作で 2 種別を落とす**場合は、種別ごとに
    /// 呼ぶ（SharePoint と OneDrive for Business は別の場所として開かれている）。
    CloudService(ServiceType),
    /// `subst` で張ったドライブ文字の解除（#1414）。`target` は解除前の実体のフォルダー。
    ///
    /// 他の種別と違い、**場所そのものは消えていない**（同じフォルダーが実体のパスで残る）ので、
    /// 退避先はホームではなく実体のパスへ読み替えた同じ場所にする（[`destination`](Self::destination)）。
    UnmountedDrive { letter: char, target: PathBuf },
}

impl FsInvalidation {
    /// `path` がこの無効化の対象を指しているか。
    ///
    /// 検索結果（`search://`）は**基底で判定する**。基底が無効化された接続なら、その検索結果を
    /// 開いたタブも操作できない場所を映していることになる（走査は基底の FS が行う）。
    fn matches(&self, path: &VirtualPath) -> bool {
        let target = path.search_base().unwrap_or(path);
        match self {
            // identity の組み立ては各ホルダーの `endpoint_profile` に委ねる（#1329）。
            // ここで規則を書き写すと、S3 のようにアクセスキー ID まで含む identity でずれる。
            Self::Endpoints(gone) => connect_flow::endpoint_profile_of(target)
                .is_some_and(|open| gone.iter().any(|g| opened_on(g, &open))),
            // クラウドは `VirtualPath` 側の純粋判別子で引く（#777）。OneDrive の
            // Personal / Business は URL で分かれるため、ここも自動で分かれる。
            Self::CloudService(service) => target.service_type() == Some(*service),
            // 書庫の中も、書庫ファイルがそのドライブ上にあれば対象（多段ネストは外側まで辿る）。
            Self::UnmountedDrive { letter, .. } => {
                outermost_physical(target).and_then(drive_letter_of_path) == Some(*letter)
            }
        }
    }

    /// 対象だったタブの退避先。
    ///
    /// 解除したドライブ（#1414）は、ドライブ上のパスを実体のフォルダーへ読み替えた**同じ場所**。
    /// 書庫の中はその書庫ファイルを読み替える。読み替えられない形（検索結果）はホームへ倒す
    /// ——検索の基底を差し替えても、走査済みの結果は旧パスのまま残る。
    fn destination(&self, path: &VirtualPath) -> VirtualPath {
        match self {
            Self::UnmountedDrive { letter, target } => rebase_onto_target(path, *letter, target)
                .unwrap_or_else(FsInvalidationController::home),
            Self::Endpoints(_) | Self::CloudService(_) => FsInvalidationController::home(),
        }
    }
}

/// 開いている場所 `open` が、手放した／接続し直したエンドポイント `gone` のものか。
///
/// 基本は identity の一致（[`ConnectionProfile::same_endpoint`]）。例外は**アカウントを省いた
/// パス**——アクセスキー ID を省いた S3（`s3://host/bucket`、#2877）、ユーザーを省いた Seafile
/// （`seafile://host/…`）、ログイン名を省いた MEGA（`mega:///…`、#2885）——で、ホルダーはそれを
/// 「そのエンドポイントに登録が 1 つなら、それ」と読む（各 `resolve`）。ここで identity だけを
/// 比べるとアカウントの有無で一致せず、そのタブだけが退避からも付け替えからも漏れる。登録が
/// 複数あってどれか決まらない場所も、解決できない場所なので巻き込んでよい。
fn opened_on(gone: &ConnectionProfile, open: &ConnectionProfile) -> bool {
    use crate::infrastructure::{mega_filesystem, s3_filesystem, seafile_filesystem};
    if gone.same_endpoint(open) {
        return true;
    }
    let account_optional = [
        s3_filesystem::scheme_str(true),
        s3_filesystem::scheme_str(false),
        seafile_filesystem::scheme_str(true),
        seafile_filesystem::scheme_str(false),
        mega_filesystem::MEGA_SCHEME,
    ]
    .contains(&open.scheme.as_str());
    account_optional
        && open.path.is_none()
        && gone.scheme == open.scheme
        && gone.host == open.host
        && gone.port == open.port
}

/// `path` が接続し直したエンドポイントの場所なら、ユーザーをその登録のユーザーへ書き換えた形を
/// 返す（#2886）。書き換えるものが無ければ `None`。
///
/// 同一性は [`ConnectionProfile::same_endpoint`]（ユーザーを含まない）で照合する。ユーザーを
/// 書き換えられるのは identity にユーザーを含まない SFTP / FTP / WebDAV だけで、その判断は
/// [`VirtualPath::with_connection_user`] が持つ。検索結果は基底で照合し、基底を書き換える。
fn with_reconnected_user(
    path: &VirtualPath,
    reconnected: &[ConnectionProfile],
) -> Option<VirtualPath> {
    let open = connect_flow::endpoint_profile_of(path.search_base().unwrap_or(path))?;
    let now = reconnected.iter().find(|r| r.same_endpoint(&open))?;
    path.with_connection_user(now.username.as_deref().unwrap_or(""))
}

/// 場所ごとの設定のキー（canonical URL）を、[`with_reconnected_user`] で書き換えた URL にする
/// （#2886）。書き換えるものが無ければ `None`。
///
/// 解析（`VirtualPath::from_string`）は接続し直したスキームの URL と、検索結果（`search://`）の
/// URL だけに絞る。設定は全フォルダー分あり、無関係なキーまで解析し直す理由が無い。検索結果は
/// 基底がその接続ならタブの装飾を持ちうる（キーは `search://` で始まり、基底のスキームは
/// 先頭に現れない）ので、解析して基底で判定する。
fn reconnected_location_key(key: &str, reconnected: &[ConnectionProfile]) -> Option<String> {
    let scheme = key.split_once("://")?.0;
    if scheme != "search" && !reconnected.iter().any(|r| r.scheme == scheme) {
        return None;
    }
    with_reconnected_user(&VirtualPath::from_string(key), reconnected).map(|p| p.to_canonical_url())
}

/// 書庫を外側まで辿った、いちばん外の物理パス。物理パスでも書庫でもなければ `None`。
fn outermost_physical(path: &VirtualPath) -> Option<&Path> {
    match path {
        VirtualPath::Physical(p) => Some(p),
        VirtualPath::Archive { archive_path, .. } => outermost_physical(archive_path),
        _ => None,
    }
}

/// `letter:` 上のパスを `target` 配下へ読み替える（#1414）。書庫の中は書庫ファイルの場所を
/// 読み替えて内部パスはそのまま。`letter:` 上でない・読み替えられない形は `None`。
fn rebase_onto_target(path: &VirtualPath, letter: char, target: &Path) -> Option<VirtualPath> {
    match path {
        VirtualPath::Physical(p) => {
            if drive_letter_of_path(p) != Some(letter) {
                return None;
            }
            // `E:\a\b` → `target\a\b`。ドライブ直下（`E:\`）なら実体そのもの。
            let mut rebased = target.to_path_buf();
            rebased.extend(
                p.components()
                    .skip_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir)),
            );
            Some(VirtualPath::Physical(rebased))
        }
        VirtualPath::Archive {
            archive_path,
            internal_path,
        } => Some(VirtualPath::Archive {
            archive_path: Box::new(rebase_onto_target(archive_path, letter, target)?),
            internal_path: internal_path.clone(),
        }),
        _ => None,
    }
}

pub struct FsInvalidationController;

impl FsInvalidationController {
    /// 無効化されたファイルシステムを開いている**全タブ**を退避させる（行き先は
    /// [`FsInvalidation::destination`]。解除したドライブ以外はホーム）。
    ///
    /// アクティブタブは通常のナビゲーション（列挙あり）、背面タブは列挙せずに現在地だけを
    /// 据え直す（[`Navigator::relocate_without_listing`]）。背面タブは表示されていないので
    /// 列挙しても捨てるだけで、切り替えたときに `refresh_pane` が改めて列挙する。
    ///
    /// ペインごとに背面タブを先に処理してからアクティブタブを動かす。逆にすると、
    /// アクティブタブのナビゲーション（非同期の列挙投入）を挟んでから背面タブを触ることになり、
    /// 「どのタブがアクティブか」を前提にした状態同期（ホームビューの出し入れ・監視の張り替え）と
    /// 交差する。
    ///
    /// **現在地は別の場所で、無効化した対象へ移動中のタブ**も（要求先 `in_flight_listing_path`
    /// で拾い）列挙を捨てて移動を取り消し、**種別を問わず移動元に留める**（#2889）。移動元は
    /// まだ有効な場所なので退避はしない。解除したドライブ（#1414）でも移動先を実体のパスへ
    /// 読み替えて続けはしない——留めるだけで、手放した場所に着地する穴は塞がる。
    ///
    /// 実害が確かめられているのは接続（切断・削除）で、その列挙は手放した FS で走っており、
    /// `retire` は貸出中のセッションを奪わないので完走しうる——後着の完了が retire 済みの FS を
    /// 現在の FS に据える。接続管理ダイアログはモーダルだが、ダイアログを開く前に始まった大きな
    /// フォルダーの列挙は閉じた後まで走る（SFTP の 6 万件で実測）。
    ///
    /// 取り消したタブがアクティブなら現在地を列挙し直す。現在地が検索結果（`search://`）なら
    /// 検索の走査をやり直すことになる（「読み込み中」を出したまま列挙を失っており、残った
    /// モデルを据え直す経路は無い）。
    ///
    /// [`Navigator::relocate_without_listing`]:
    ///     crate::application::navigator::Navigator::relocate_without_listing
    pub fn invalidate(state: &mut WindowState, window: HWND, invalidation: &FsInvalidation) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let active_index = state.ui.pane_manager.panes[pane_index].active_tab_index();
            let hits: Vec<usize> = state.ui.pane_manager.panes[pane_index]
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| invalidation.matches(tab.navigator.get_current_path()))
                .map(|(index, _)| index)
                .collect();
            // 別の場所からこの対象へ移動中のタブ。後着の完了が `commit_navigation` で手放した
            // 場所と FS を据える（接続なら retire 済みで、以後の操作はすべて `FileSystemRetired`）。
            // 移動は取り消して現在地に留める——移動元はまだ有効な場所。
            let moving_in = Self::tabs_moving_into(state, pane_index, invalidation, &hits);
            for &tab_index in &moving_in {
                log::info!(
                    "tab {tab_index} of pane {pane_index} was moving into an invalidated file \
                     system; the move is cancelled"
                );
                Self::discard_listing_on_old_fs(state, pane_index, tab_index);
            }

            for tab_index in hits.iter().copied().filter(|&i| i != active_index) {
                let dest = invalidation.destination(
                    state.ui.pane_manager.panes[pane_index].tabs[tab_index]
                        .navigator
                        .get_current_path(),
                );
                Self::relocate_background_tab(
                    state,
                    pane_index,
                    tab_index,
                    dest,
                    "was open on an invalidated file system",
                );
            }

            if hits.contains(&active_index) {
                let dest = invalidation.destination(
                    state.ui.pane_manager.panes[pane_index].tabs[active_index]
                        .navigator
                        .get_current_path(),
                );
                log::info!(
                    "pane {pane_index} was open on an invalidated file system; going to {}",
                    dest.to_string_lossy()
                );
                NavigationController::navigate_to_path_as_fallback(
                    state, window, pane_index, dest, None,
                );
            } else if moving_in.contains(&active_index) {
                // 「読み込み中」を出したまま列挙を失ったので、留まった現在地を列挙し直す。
                // 背面タブは切り替えたときに `refresh_pane` が列挙する。
                NavigationController::navigate_refresh(state, pane_index, None);
            }
        }
    }

    /// ログアウトしたサービスを開いているタブを退避させる（[`invalidate`](Self::invalidate) の
    /// クラウド向け入口）。
    ///
    /// `SharePoint` は **OneDrive for Business ぶんもまとめて掃く**。1 つの認証で両方が開ける
    /// ため、ログアウトは 2 種別を同時に落とす（クラウド FS ハンドルのクリアも同じ畳み方を
    /// している）。開かれている「場所」としては別物なので判定は種別ごとに走らせる。
    ///
    /// 畳み込みをここ 1 か所に置くのは、ログアウトの経路がメニューと設定変更の 2 つあるため。
    /// 呼び出し側それぞれで畳むと、片方だけ OneDrive を掃き忘れる形で食い違う。
    pub fn invalidate_logged_out(state: &mut WindowState, window: HWND, service: ServiceType) {
        Self::invalidate(state, window, &FsInvalidation::CloudService(service));
        if service == ServiceType::SharePoint {
            Self::invalidate(
                state,
                window,
                &FsInvalidation::CloudService(ServiceType::OneDriveBusiness),
            );
        }
    }

    /// 背面タブ 1 枚を `dest` へ据え直す（列挙はしない）。
    ///
    /// **退避の後始末はここ 1 か所**。行き先が違うだけの掃き出し（書庫のエンコーディング指定
    /// による書庫ルートへの据え直し、#1502）も同じ入口を通す——下の「進行中の列挙を捨てる」は
    /// 抜けると後着完了が現在地を巻き戻す種類の穴（#1593 レビュー P1）で、写すと必ずどちらかで
    /// 落ちる。`reason` はログにだけ出る退避の理由。
    pub(in crate::presentation::windows::window_state) fn relocate_background_tab(
        state: &mut WindowState,
        pane_index: usize,
        tab_index: usize,
        dest: VirtualPath,
        reason: &str,
    ) {
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let Some(tab) = pane.tabs.get_mut(tab_index) else {
            return;
        };
        log::info!(
            "background tab {tab_index} of pane {pane_index} {reason}; relocating to {}",
            dest.to_string_lossy()
        );
        tab.navigator.relocate_without_listing(dest);
        // 進行中の列挙は据え直した直後に捨てる（理由は `discard_listing_on_old_fs`）。
        Self::discard_listing_on_old_fs(state, pane_index, tab_index);

        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let Some(tab) = pane.tabs.get_mut(tab_index) else {
            return;
        };
        // 積んである復帰・追従ヒントは退避前の場所のもの。残すと、切り替えたあとのホームの
        // 列挙がそれを拾って無関係な項目を選んだり、その場編集を始めたりする（#884 / #1049）。
        tab.select_after_op = None;
        tab.pending_selection = None;
        tab.pending_inline_rename = None;
        // 見出しは列挙完了時に更新されるが、背面タブは列挙しないのでここで作り直す。
        pane.refresh_tab_label(tab_index);
    }

    /// 同じエンドポイントへ接続し直した（#2877）接続を開いている**全タブ**を、同じ場所のまま
    /// 新しいインスタンスへ付け替える。
    ///
    /// ホルダーは再登録で旧インスタンスを retire する（掴んだままの `Arc` からの操作は
    /// `FileSystemRetired` になる）。接続し直しただけで場所は消えていないので、切断・削除の
    /// [`invalidate`](Self::invalidate) のようにホームへ退避させず、引き直した FS を掴ませる。
    /// 掴んでいる FS が既に現行のインスタンスなら（再登録で置き換えが起きなかった）何もしない。
    ///
    /// 背面タブは付け替えて進行中の列挙を捨てるだけ（切り替えたときに `refresh_pane` が
    /// 新しい FS で列挙する）。アクティブタブは付け替えたうえで再列挙する。どちらも進行中の
    /// 列挙を先に捨てる——旧 FS で始まった列挙の完了が後から届くと `commit_navigation` が
    /// `current_fs` を旧インスタンスへ戻す（#1593 レビュー P1 と同型）。アクティブタブでも
    /// 捨てるのは、`navigate_refresh` が進行中の列挙があると投入をスキップするため。
    ///
    /// - **検索結果（`search://`）のタブは常に付け替わる。** 基底で判定して対象になり、検索 FS は
    ///   解決のたびに作り直される（同一性の比較が成り立たない）。旧い検索 FS は retire 済みの
    ///   基底を握っているので付け替え自体は要る。アクティブなら検索をやり直すため、**同じ接続に
    ///   対して 2 回呼ばない**（接続管理の「新規」は呼び出し側の `navigate_after_connect` だけが
    ///   呼ぶ）。
    /// - 現在地がこの接続のタブで別の場所への移動が走っていた場合、その移動は取り消されて現在地の
    ///   再列挙になる。逆に**現在地は別の場所でこの接続へ移動中のタブ**も（要求先
    ///   `in_flight_listing_path` で拾い）列挙を捨てて移動を取り消す——その列挙は旧インスタンスで
    ///   走っており、後着の完了が retire 済みの FS を現在の FS に据える。接続ダイアログはモーダル
    ///   なので、どちらも起こるのはダイアログを開く前に始まった移動が閉じるまで終わらなかったときだけ。
    /// - **ユーザーを変えて接続し直した場合**（SFTP / FTP / WebDAV。#2886）は、全タブの現在地・
    ///   履歴と閉じたタブの記録のうち、この接続の場所のユーザーを新しいユーザーへ書き換える
    ///   （[`follow_reconnected_user`](Self::follow_reconnected_user)）。付け替えだけでは実体が新しい
    ///   資格情報で動くのにアドレス欄・見出し・「戻る」が旧ユーザーを出し続ける。
    pub fn rebind_reconnected(state: &mut WindowState, reconnected: &[ConnectionProfile]) {
        Self::rebind_in_place(state, reconnected, None);
    }

    /// [`rebind_reconnected`](Self::rebind_reconnected) の、直後に `pane_index` のアクティブタブを
    /// 移動させる呼び出し側（`navigate_after_connect`）向け。
    ///
    /// そのタブは付け替えて旧い列挙を捨てるところまでで、再列挙はしない。続く移動がすぐ取り消す
    /// ので、リモートの列挙（検索結果のタブなら全走査）を投げて捨てるだけになる。
    pub fn rebind_reconnected_before_navigation(
        state: &mut WindowState,
        reconnected: &[ConnectionProfile],
        pane_index: usize,
    ) {
        Self::rebind_in_place(state, reconnected, Some(pane_index));
    }

    fn rebind_in_place(
        state: &mut WindowState,
        reconnected: &[ConnectionProfile],
        navigating_pane: Option<usize>,
    ) {
        if reconnected.is_empty() {
            return;
        }
        // 場所ごとの設定はタブの見出し（装飾）と再列挙（ビュー設定）が読むので、タブより先に移す。
        Self::carry_over_location_settings(state, reconnected);
        let target = FsInvalidation::Endpoints(reconnected.to_vec());
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let active_index = state.ui.pane_manager.panes[pane_index].active_tab_index();
            // 表示上のユーザーの追従（#2886）は付け替えより先に、**全タブ**へ当てる——現在地が
            // 別の場所のタブも、履歴にこの接続の場所を持っていれば「戻る」で旧ユーザーが出る。
            let relabeled: Vec<usize> = state.ui.pane_manager.panes[pane_index]
                .tabs
                .iter_mut()
                .enumerate()
                .filter_map(|(index, tab)| {
                    Self::follow_reconnected_user(tab, reconnected).then_some(index)
                })
                .collect();
            for &tab_index in &relabeled {
                state.ui.pane_manager.panes[pane_index].refresh_tab_label(tab_index);
            }
            let rebound: Vec<usize> = state.ui.pane_manager.panes[pane_index]
                .tabs
                .iter_mut()
                .enumerate()
                .filter(|(_, tab)| target.matches(tab.navigator.get_current_path()))
                .filter_map(|(index, tab)| tab.navigator.rebind_current_fs().then_some(index))
                .collect();
            for &tab_index in &rebound {
                log::info!(
                    "tab {tab_index} of pane {pane_index} was open on a re-registered endpoint; \
                     rebound to the current instance"
                );
                Self::discard_listing_on_old_fs(state, pane_index, tab_index);
            }
            // 別の場所からこの接続先へ移動中のタブ。現在地では拾えないが、列挙は旧インスタンスで
            // 走っており、後着の完了が `commit_navigation` で retire 済みの FS を据えてしまう。
            let moving_in = Self::tabs_moving_into(state, pane_index, &target, &rebound);
            for &tab_index in &moving_in {
                log::info!(
                    "tab {tab_index} of pane {pane_index} was moving into a re-registered \
                     endpoint; the move is cancelled"
                );
                Self::discard_listing_on_old_fs(state, pane_index, tab_index);
            }
            // 現在地のユーザーだけが変わったアクティブタブも再列挙する（アドレス欄は列挙の完了で
            // 現在地から作り直される）。
            let touched_active = rebound.contains(&active_index)
                || moving_in.contains(&active_index)
                || relabeled.contains(&active_index);
            if touched_active && navigating_pane != Some(pane_index) {
                NavigationController::navigate_refresh(state, pane_index, None);
            }
        }
        state
            .ui
            .pane_manager
            .closed_tabs_mut()
            .rewrite_paths(|path| with_reconnected_user(path, reconnected));
    }

    /// 接続し直したエンドポイントの**場所ごとの設定**を新しいユーザーの URL へ引き継ぐ（#2886）。
    ///
    /// 対象は `location_match_key` が束ねる 3 つ——タブの色・名前（#1437）、フォルダー別ビュー
    /// （#478）、カーソル位置の記憶（#1405）。どれもユーザー入りの canonical URL をキーに持つので、
    /// 現在地を書き換えた途端に開いているタブから外れる。移し先に既に値があれば上書きしない。
    ///
    /// **タグ（付与・ルールのスコープ）は移さない。** 場所でなくファイルに付くデータで、Undo の
    /// 記録も同じキーを持つ（キーの変更は `tag_follow` の仕組みを通す必要がある）。
    fn carry_over_location_settings(state: &WindowState, reconnected: &[ConnectionProfile]) {
        let rekey = |key: &str| reconnected_location_key(key, reconnected);
        let services = &state.services;
        if services.tab_decoration_manager.rekey(rekey) {
            super::LayoutController::persist_tab_decorations(state);
        }
        // カーソル記憶はメモリ上の LRU で、終了時に開いているタブのぶんだけ保存される。
        services.history_manager.rekey_cursor_memory(rekey);
        if let Some(repo) = &services.config_repository {
            let mut config = repo.load();
            if config.rekey_folder_views(rekey)
                && let Err(e) = repo.save(&config)
            {
                log::error!("Failed to save config: {:?}", e);
            }
        }
    }

    /// タブの現在地と履歴の、接続し直したエンドポイントの場所を新しいユーザーへ書き換える
    /// （#2886）。**現在地が変わったら** `true`（見出しとアドレス欄を作り直す対象）。
    ///
    /// 検索結果の隠しファイル表示の一時オーバーライド（#835）は現在地の canonical URL を鍵に
    /// 持つので、現在地と一緒に鍵も移す——移さないと書き換えた途端に失効して表示が戻る。
    fn follow_reconnected_user(tab: &mut Tab, reconnected: &[ConnectionProfile]) -> bool {
        let before = tab.navigator.get_current_path().to_canonical_url();
        tab.navigator
            .rewrite_paths(|path| with_reconnected_user(path, reconnected));
        let after = tab.navigator.get_current_path().to_canonical_url();
        if before == after {
            return false;
        }
        if let Some((key, _)) = tab.show_hidden_override.as_mut()
            && *key == before
        {
            *key = after;
        }
        true
    }

    /// `pane_index` のタブのうち、`excluded` 以外で進行中の列挙の要求先が `target` に当たるもの
    /// （現在地は別の場所で、`target` へ移動中のタブ）。
    fn tabs_moving_into(
        state: &WindowState,
        pane_index: usize,
        target: &FsInvalidation,
        excluded: &[usize],
    ) -> Vec<usize> {
        state.ui.pane_manager.panes[pane_index]
            .tabs
            .iter()
            .enumerate()
            .filter(|(index, _)| !excluded.contains(index))
            .filter(|(_, tab)| Self::listing_heads_into(tab, target))
            .map(|(index, _)| index)
            .collect()
    }

    /// 進行中の列挙の要求先が `target` に当たるか（要求先は `JobId` と組で控えてあり、別ジョブの
    /// 古い控えは見ない）。
    fn listing_heads_into(tab: &Tab, target: &FsInvalidation) -> bool {
        match (&tab.in_flight_listing, &tab.in_flight_listing_path) {
            (Some(job), Some((id, requested))) if job == id => target.matches(requested),
            _ => false,
        }
    }

    /// タブが旧 FS で走らせていた列挙と、旧 FS を握る項目を捨てる（退避 #1593 と付け替え
    /// #2877 の共通の後始末）。
    ///
    /// **進行中の列挙を捨てる。** `handle_list_dir_complete` は全ペイン × 全タブを job_id で
    /// 探して当てるので、前に始まった列挙が後から届くと、隠れたタブでも `commit_navigation` が
    /// 走って **`current_path` / `current_fs` を旧接続へ戻してしまう**（実行中の I/O は完走して
    /// よい規約なので、この完了は現実に起こる）。`request_navigation` が新しい列挙を投入する
    /// ときと同じ後始末で、ジョブ側も止める——手放した FS を読み続ける理由が無い。
    fn discard_listing_on_old_fs(state: &mut WindowState, pane_index: usize, tab_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let Some(tab) = pane.tabs.get_mut(tab_index) else {
            return;
        };
        let view_id = tab.view_id;
        let cancelled = tab.in_flight_listing.take();
        tab.streaming_listing = None;
        // タブのスピナー（#679）を今の in-flight に合わせる（上で落としたぶんが消える）。
        pane.sync_tab_loading();

        if let Some(job) = cancelled
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(job);
        }

        // ロール項目の `entry_fs`（#1445）も旧 FS を握るので解決層からも捨てる。次の列挙が
        // seed し直す。
        match state.services.job_manager.as_ref() {
            Some(jm) => state
                .ui
                .roles_updater
                .clear(view_id, |id| jm.request_cancel(id)),
            None => state.ui.roles_updater.clear(view_id, |_| {}),
        }
    }

    fn home() -> VirtualPath {
        VirtualPath::from_string(crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileSystem;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, enable_role_resolve_jobs,
    };
    use crate::tests::mocks::MockFileSystem;
    use std::sync::Arc;

    /// `tab_index` のタブを、`path` を `fs` で開いている状態にする。
    fn open_tab_on(
        state: &mut WindowState,
        tab_index: usize,
        path: VirtualPath,
        fs: Arc<dyn FileSystem>,
    ) {
        let nav = &mut state.ui.pane_manager.panes[0].tabs[tab_index].navigator;
        nav.set_current_path_for_test(path);
        nav.set_current_fs_for_test(fs);
    }

    /// 背面タブの退避で、そのタブのロール項目が握る `entry_fs`（#1445）も解決層から捨てる。
    /// `roles_updater.clear` を呼ばないと、書庫 FS の `Arc` が項目に残り続けて落ちる。
    #[test]
    fn background_relocation_drops_role_items_holding_the_filesystem() {
        use crate::application::roles_updater::{RoleEntryFs, RoleItem};
        let mut state = create_test_state();
        let held: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(&mut state, background, sftp("nas.local", 22), held.clone());
        let view_id = state.ui.pane_manager.panes[0].tabs[background].view_id;
        state.ui.roles_updater.set_items(
            view_id,
            vec![RoleItem {
                index: 0,
                path: "a.zip/p.png".into(),
                file_type: crate::domain::file_system::FileType::File,
                name: "p.png".into(),
                is_virtual: true,
                thumb_size: 96,
                entry_fs: Some(RoleEntryFs(held.clone())),
            }],
            |_| {},
        );
        assert!(state.ui.roles_updater.has_view(view_id));
        let before = Arc::strong_count(&held);

        FsInvalidationController::relocate_background_tab(
            &mut state,
            0,
            background,
            FsInvalidationController::home(),
            "test",
        );

        assert!(!state.ui.roles_updater.has_view(view_id));
        assert!(
            Arc::strong_count(&held) < before,
            "項目が握っていた FS が解放されること"
        );
    }

    fn current_fs_of(state: &WindowState, tab_index: usize) -> Arc<dyn FileSystem> {
        state.ui.pane_manager.panes[0].tabs[tab_index]
            .navigator
            .get_current_fs()
    }

    fn current_path_of(state: &WindowState, tab_index: usize) -> VirtualPath {
        state.ui.pane_manager.panes[0].tabs[tab_index]
            .navigator
            .get_current_path()
            .clone()
    }

    /// **背面タブが握ったままの FS をその場で手放す**（#1593 の本題）。
    ///
    /// 見るのはパスだけでなく `Arc` の同一性まで。パスがホームになっていても旧 FS を掴んだまま
    /// なら、実行中ジョブや後続の操作がそれを使い続けられる——「無効化された FS が背面タブに
    /// 残り続ける」という不具合そのものが残る。
    #[test]
    fn background_tab_on_an_invalidated_endpoint_lets_go_of_its_filesystem() {
        let mut state = create_test_state();
        let released: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            background,
            sftp("nas.local", 22),
            released.clone(),
        );
        assert_ne!(background, 0, "退避対象は背面タブ（アクティブは 0 のまま）");

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        assert_eq!(
            current_path_of(&state, background),
            FsInvalidationController::home(),
            "背面タブはホームへ退避する"
        );
        assert!(
            !Arc::ptr_eq(&current_fs_of(&state, background), &released),
            "手放した接続の FS を掴んだままにしてはいけない"
        );
    }

    /// **退避の直前に始まっていた列挙の結果が、後から届いてタブを旧接続へ引き戻さない**
    /// （PR#1601 レビュー P1）。
    ///
    /// `handle_list_dir_complete` は全ペイン × 全タブを job_id で探して当てるので、隠れた
    /// タブでも `commit_navigation` が走って `current_path` / `current_fs` を結果のものへ
    /// 戻してしまう。実行中の I/O は完走してよい規約（受け入れ条件）なので、この完了は
    /// 現実に起こる。**退避で in-flight を落としていないと、ここが旧 FS を復活させる。**
    ///
    /// 見るのは「`in_flight_listing` が None であること」ではなく**完了を実際に流し込んだ
    /// 結果**。前者だけだと、照合が job_id 以外の条件に変わったときに素通りする。
    #[test]
    fn a_listing_that_finishes_after_the_sweep_cannot_pull_the_tab_back() {
        use crate::application::job_manager::ListDirCompletion;
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::presentation::windows::window_state::{
            DirectoryListingController, NavigationController,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state); // 列挙を投入するには JobManager が要る
        let released: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            background,
            sftp("nas.local", 22),
            released.clone(),
        );

        // 退避の直前に列挙が走っている状態を、実際にジョブを投入して作る（job_id を決め打ちすると
        // 照合の相手が本物でなくなる）。投入はアクティブタブに対して行われるので、いったん
        // 前面にしてから背面へ戻す。完了通知は `HWND` 越しなのでテストでは自動配送されず、
        // in-flight は立ったまま残る。
        state.ui.pane_manager.panes[0].set_active_tab_index(background);
        NavigationController::navigate_refresh(&mut state, 0, None);
        let job = state.ui.pane_manager.panes[0].tabs[background]
            .in_flight_listing
            .expect("列挙が投入されているべき");
        state.ui.pane_manager.panes[0].set_active_tab_index(0);

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        // 切断前に始まっていた列挙が、いま成功して返ってきた。
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND::default(),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: sftp("nas.local", 22),
                result: Ok(PreparedListing {
                    path: sftp("nas.local", 22),
                    fs: released.clone(),
                    items: Vec::new(),
                    kind: NavKind::Push,
                    target_name: None,
                    sorted_natural: None,
                }),
            },
        );

        assert_eq!(
            current_path_of(&state, background),
            FsInvalidationController::home(),
            "後着の列挙結果でタブを旧接続へ戻してはいけない"
        );
        assert!(
            !Arc::ptr_eq(&current_fs_of(&state, background), &released),
            "後着の列挙結果で旧 FS を掴み直してはいけない"
        );
    }

    /// 無効化と無関係なタブは触らない。全タブを走査する以上、巻き込みの有無は明示的に固定する。
    #[test]
    fn tabs_elsewhere_are_left_alone() {
        let mut state = create_test_state();
        let untouched: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let other = state.ui.pane_manager.panes[0].add_tab(sftp("other.local", 22));
        open_tab_on(
            &mut state,
            other,
            sftp("other.local", 22),
            untouched.clone(),
        );

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        assert_eq!(current_path_of(&state, other), sftp("other.local", 22));
        assert!(Arc::ptr_eq(&current_fs_of(&state, other), &untouched));
    }

    /// 接続し直したエンドポイントの現行インスタンスを `fs` にする（ホルダーの再登録の代わり）。
    fn reconnect(state: &mut WindowState, host: &str, port: u16, fs: Arc<dyn FileSystem>) {
        state.ui.pane_manager.panes[0]
            .sftp_connections
            .inject_for_test(host, port, fs);
    }

    /// **同じエンドポイントへ接続し直した背面タブは、同じ場所のまま新しいインスタンスを掴む**
    /// （#2877）。
    ///
    /// 旧インスタンスはホルダーが retire 済みなので、掴んだままだと切り替えたときの列挙が
    /// `FileSystemRetired` になる。切断と違って場所は消えていないので、ホームへは退避しない。
    #[test]
    fn background_tab_on_a_reconnected_endpoint_is_rebound_in_place() {
        let mut state = create_test_state();
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            background,
            sftp("nas.local", 22),
            retired.clone(),
        );
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected(&mut state, &[sftp_profile("nas.local", 22)]);

        assert_eq!(
            current_path_of(&state, background),
            sftp("nas.local", 22),
            "接続し直しただけなので場所は動かさない"
        );
        assert!(
            Arc::ptr_eq(&current_fs_of(&state, background), &current),
            "retire された旧インスタンスを掴んだままにしてはいけない"
        );
    }

    /// **付け替えの直前に旧インスタンスで始まっていた列挙が、後から届いてタブを旧インスタンスへ
    /// 戻さない**（#2877。退避の PR#1601 レビュー P1 と同型）。完了を実際に流し込んで確かめる。
    #[test]
    fn a_listing_on_the_old_instance_that_finishes_after_the_rebind_cannot_restore_it() {
        use crate::application::job_manager::ListDirCompletion;
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::presentation::windows::window_state::{
            DirectoryListingController, NavigationController,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state); // 列挙を投入するには JobManager が要る
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            background,
            sftp("nas.local", 22),
            retired.clone(),
        );
        // 旧インスタンスで列挙が走っている状態を、実際にジョブを投入して作る。
        state.ui.pane_manager.panes[0].set_active_tab_index(background);
        NavigationController::navigate_refresh(&mut state, 0, None);
        let job = state.ui.pane_manager.panes[0].tabs[background]
            .in_flight_listing
            .expect("列挙が投入されているべき");
        state.ui.pane_manager.panes[0].set_active_tab_index(0);
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected(&mut state, &[sftp_profile("nas.local", 22)]);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND::default(),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: sftp("nas.local", 22),
                result: Ok(PreparedListing {
                    path: sftp("nas.local", 22),
                    fs: retired.clone(),
                    items: Vec::new(),
                    kind: NavKind::Replace,
                    target_name: None,
                    sorted_natural: None,
                }),
            },
        );

        assert!(
            Arc::ptr_eq(&current_fs_of(&state, background), &current),
            "後着の列挙結果で旧インスタンスを掴み直してはいけない"
        );
    }

    /// **別の場所からこの接続先へ移動中のタブも、旧インスタンスの列挙を捨てる**（#2877 PR
    /// レビュー P2）。現在地はまだ移動元なので現在地だけで絞ると漏れ、後着の完了が
    /// `commit_navigation` で retire 済みの FS を現在の FS に据えてしまう。
    #[test]
    fn a_tab_moving_into_a_reconnected_endpoint_drops_the_listing_on_the_old_instance() {
        use crate::application::job_manager::{JobId, ListDirCompletion};
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::presentation::windows::window_state::DirectoryListingController;

        let mut state = create_test_state();
        let local = VirtualPath::from_string("C:\\work");
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(local.clone());
        open_tab_on(&mut state, background, local.clone(), local_fs.clone());
        // 旧インスタンスで SFTP への移動の列挙が走っている（要求先は JobId と組で控える）。
        let job = JobId::from_raw(4242);
        let tab = &mut state.ui.pane_manager.panes[0].tabs[background];
        tab.in_flight_listing = Some(job);
        tab.in_flight_listing_path = Some((job, sftp("nas.local", 22)));
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(
            &mut state,
            "nas.local",
            22,
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::rebind_reconnected(&mut state, &[sftp_profile("nas.local", 22)]);

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[background].in_flight_listing, None,
            "移動中の列挙は旧インスタンスで走っているので捨てる"
        );
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND::default(),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: sftp("nas.local", 22),
                result: Ok(PreparedListing {
                    path: sftp("nas.local", 22),
                    fs: retired.clone(),
                    items: Vec::new(),
                    kind: NavKind::Push,
                    target_name: None,
                    sorted_natural: None,
                }),
            },
        );
        assert_eq!(current_path_of(&state, background), local, "移動は取り消す");
        assert!(
            Arc::ptr_eq(&current_fs_of(&state, background), &local_fs),
            "後着の列挙結果で retire 済みの FS を掴んではいけない"
        );
    }

    /// **アクティブタブは付け替えたうえで再列挙する。旧インスタンスで走っていた列挙は新しい
    /// 列挙に置き換わる**（#2877）。`navigate_refresh` は進行中の列挙があると投入をスキップ
    /// するので、旧い列挙を残したままだと再列挙されず、その完了が旧インスタンスを戻す。
    #[test]
    fn active_tab_on_a_reconnected_endpoint_relists_on_the_new_instance() {
        use crate::presentation::windows::window_state::NavigationController;

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state); // 列挙を投入するには JobManager が要る
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_tab_on(&mut state, 0, sftp("nas.local", 22), retired);
        NavigationController::navigate_refresh(&mut state, 0, None);
        let old_job = state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .expect("旧インスタンスで列挙が投入されているべき");
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected(&mut state, &[sftp_profile("nas.local", 22)]);

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(Arc::ptr_eq(&tab.navigator.get_current_fs(), &current));
        assert_eq!(tab.navigator.get_current_path(), &sftp("nas.local", 22));
        let new_job = tab
            .in_flight_listing
            .expect("新しいインスタンスで再列挙が投入されるべき");
        assert_ne!(new_job, old_job, "旧インスタンスの列挙を残してはいけない");
    }

    /// **接続を基底にした検索結果の背面タブも付け替わり、列挙（検索の走査）は投入しない**
    /// （#2877）。旧い検索 FS は retire 済みの基底を握っているので掴んだままにできない。一方で
    /// 背面タブの走査は切り替えたときの `refresh_pane` に任せる——ここで走らせると、表示して
    /// いない検索のためにリモートを全走査する。
    #[test]
    fn background_search_tab_rooted_at_a_reconnected_endpoint_is_rebound_without_listing() {
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let search = VirtualPath::Search {
            base: Box::new(sftp("nas.local", 22)),
            query: Box::new(SearchQuery::new("report")),
        };
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(search.clone());
        open_tab_on(&mut state, background, search.clone(), retired.clone());
        reconnect(
            &mut state,
            "nas.local",
            22,
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::rebind_reconnected(&mut state, &[sftp_profile("nas.local", 22)]);

        assert_eq!(current_path_of(&state, background), search);
        assert!(
            !Arc::ptr_eq(&current_fs_of(&state, background), &retired),
            "retire された基底を握る旧い検索 FS を掴んだままにしてはいけない"
        );
        assert!(
            state.ui.pane_manager.panes[0].tabs[background]
                .in_flight_listing
                .is_none(),
            "背面の検索タブで走査を投入しない"
        );
    }

    /// **アクセスキー ID を省いた S3 のパスも、その host:port の登録の対象になる**（#2877）。
    /// ホルダーはそのパスを「登録が 1 つならそれ」と読むので、identity だけで比べると退避からも
    /// 付け替えからも漏れ、retire された FS を掴み続ける。別の host・別スキーム（http）は巻き込まない。
    #[test]
    fn an_s3_path_without_the_access_key_matches_the_registration_on_its_endpoint() {
        let s3 = |host: &str, user: &str, secure: bool| VirtualPath::S3 {
            host: host.to_string(),
            port: 443,
            user: user.to_string(),
            path: "/bucket".to_string(),
            secure,
        };
        let registered = FsInvalidation::Endpoints(vec![
            crate::infrastructure::s3_filesystem::endpoint_profile("s3.local", 443, "AKIA1", true),
        ]);

        assert!(registered.matches(&s3("s3.local", "AKIA1", true)));
        assert!(registered.matches(&s3("s3.local", "", true)));
        assert!(!registered.matches(&s3("s3.local", "AKIA2", true)));
        assert!(!registered.matches(&s3("other.local", "", true)));
        assert!(!registered.matches(&s3("s3.local", "", false)));
    }

    /// **ユーザーを省いた Seafile・ログイン名を省いた MEGA のパスも、そのエンドポイントの登録の
    /// 対象になる**（#2885。S3 と同じ理由）。別のアカウント・別の host・別スキームは巻き込まない。
    #[test]
    fn seafile_and_mega_paths_without_the_account_match_the_registration_on_their_endpoint() {
        use crate::infrastructure::{mega_filesystem, seafile_filesystem};
        let seafile = |host: &str, user: &str, secure: bool| VirtualPath::Seafile {
            host: host.to_string(),
            port: 443,
            user: user.to_string(),
            path: "/repo".to_string(),
            secure,
        };
        let registered = FsInvalidation::Endpoints(vec![seafile_filesystem::endpoint_profile(
            "sf.local",
            443,
            "a@example.com",
            true,
        )]);
        assert!(registered.matches(&seafile("sf.local", "a@example.com", true)));
        assert!(registered.matches(&seafile("sf.local", "", true)));
        assert!(!registered.matches(&seafile("sf.local", "b@example.com", true)));
        assert!(!registered.matches(&seafile("other.local", "", true)));
        assert!(!registered.matches(&seafile("sf.local", "", false)));

        let mega = |user: &str| VirtualPath::Mega {
            user: user.to_string(),
            path: "/AbCd1234".to_string(),
        };
        let registered =
            FsInvalidation::Endpoints(vec![mega_filesystem::endpoint_profile("a@example.com")]);
        assert!(registered.matches(&mega("a@example.com")));
        assert!(registered.matches(&mega("")));
        assert!(!registered.matches(&mega("b@example.com")));
    }

    /// **これから移動させるペインのアクティブタブは、付け替えても再列挙しない**（#2877）。
    /// `navigate_after_connect` は直後に移動を投入するので、ここで列挙を投げても取り消されるだけ
    /// （検索結果のタブならリモートの全走査を始めて捨てる）。付け替え自体は行う。
    #[test]
    fn the_tab_about_to_navigate_is_rebound_without_relisting() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_tab_on(&mut state, 0, sftp("nas.local", 22), retired);
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected_before_navigation(
            &mut state,
            &[sftp_profile("nas.local", 22)],
            0,
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(Arc::ptr_eq(&tab.navigator.get_current_fs(), &current));
        assert!(
            tab.in_flight_listing.is_none(),
            "続く移動に任せ、再列挙は投入しない"
        );
    }

    /// 付け替えは接続し直したエンドポイントのタブだけ。別のエンドポイントのタブと、既に現行の
    /// インスタンスを掴んでいるタブ（置き換えが起きなかった）は、進行中の列挙ごと触らない。
    #[test]
    fn rebinding_leaves_other_endpoints_and_current_instances_alone() {
        let mut state = create_test_state();
        let untouched: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let other = state.ui.pane_manager.panes[0].add_tab(sftp("other.local", 22));
        open_tab_on(
            &mut state,
            other,
            sftp("other.local", 22),
            untouched.clone(),
        );
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let up_to_date = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            up_to_date,
            sftp("nas.local", 22),
            current.clone(),
        );
        reconnect(&mut state, "nas.local", 22, current.clone());
        let listing = crate::application::job_manager::JobId::from_raw(4242);
        state.ui.pane_manager.panes[0].tabs[up_to_date].in_flight_listing = Some(listing);

        FsInvalidationController::rebind_reconnected(&mut state, &[sftp_profile("nas.local", 22)]);

        assert!(Arc::ptr_eq(&current_fs_of(&state, other), &untouched));
        assert_eq!(current_path_of(&state, other), sftp("other.local", 22));
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[up_to_date].in_flight_listing,
            Some(listing),
            "置き換えが起きていないタブの列挙は捨てない"
        );
    }

    /// アクティブタブは通常のナビゲーションで退避する（＝列挙を伴う）。確定は列挙完了時なので、
    /// ここで観測できるのは「移動が投入されたこと」まで。
    #[test]
    fn active_tab_on_an_invalidated_endpoint_navigates_away() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state); // 列挙を投入するには JobManager が要る
        let released: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_tab_on(&mut state, 0, sftp("nas.local", 22), released);

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "アクティブタブは移動（＝ホームの列挙）が投入されるべき"
        );
    }

    /// `tab_index` のタブに、`requested` への移動の列挙が `job` で走っている状態を作る。
    fn start_moving_into(
        state: &mut WindowState,
        tab_index: usize,
        job: crate::application::job_manager::JobId,
        requested: VirtualPath,
    ) {
        let tab = &mut state.ui.pane_manager.panes[0].tabs[tab_index];
        tab.in_flight_listing = Some(job);
        tab.in_flight_listing_path = Some((job, requested));
    }

    /// `job` の列挙が `path` を `fs` で読み終えた完了を流し込む。
    fn complete_listing(
        state: &mut WindowState,
        job: crate::application::job_manager::JobId,
        path: VirtualPath,
        fs: Arc<dyn FileSystem>,
    ) {
        use crate::application::job_manager::ListDirCompletion;
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::presentation::windows::window_state::DirectoryListingController;

        DirectoryListingController::handle_list_dir_complete(
            state,
            HWND::default(),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: path.clone(),
                result: Ok(PreparedListing {
                    path,
                    fs,
                    items: Vec::new(),
                    kind: NavKind::Push,
                    target_name: None,
                    sorted_natural: None,
                }),
            },
        );
    }

    /// **別の場所から切断した接続先へ移動中の背面タブは、列挙を捨てて移動元に留まる**（#2889）。
    /// 現在地だけで絞ると漏れ、`retire` が奪わない貸出中セッションで完走した列挙の後着完了が
    /// `commit_navigation` で retire 済みの FS を現在の FS に据える（SFTP の実機で再現）。
    #[test]
    fn a_background_tab_moving_into_an_invalidated_endpoint_stays_where_it_is() {
        use crate::application::job_manager::JobId;

        let mut state = create_test_state();
        let local = VirtualPath::from_string("C:\\work");
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(local.clone());
        open_tab_on(&mut state, background, local.clone(), local_fs.clone());
        let job = JobId::from_raw(4243);
        start_moving_into(&mut state, background, job, sftp("nas.local", 22));

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[background].in_flight_listing, None,
            "移動中の列挙は手放した FS で走っているので捨てる"
        );
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        complete_listing(&mut state, job, sftp("nas.local", 22), retired);
        assert_eq!(
            current_path_of(&state, background),
            local,
            "移動は取り消し、移動元に留まる（ホームへは退避しない）"
        );
        assert!(
            Arc::ptr_eq(&current_fs_of(&state, background), &local_fs),
            "後着の列挙結果で retire 済みの FS を掴んではいけない"
        );
    }

    /// **アクティブタブも移動を取り消し、留まった現在地を列挙し直す**（#2889）。移動の列挙を
    /// 捨てただけでは「読み込み中」が出たまま何も来ない。
    #[test]
    fn an_active_tab_moving_into_an_invalidated_endpoint_relists_where_it_is() {
        use crate::application::job_manager::JobId;

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state); // 再列挙を投入するには JobManager が要る
        let local = VirtualPath::from_string("C:\\work");
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_tab_on(&mut state, 0, local.clone(), local_fs.clone());
        let old_job = JobId::from_raw(4244);
        start_moving_into(&mut state, 0, old_job, sftp("nas.local", 22));

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        let new_job = tab
            .in_flight_listing
            .expect("留まった現在地の再列挙が投入されるべき");
        assert_ne!(new_job, old_job, "移動の列挙を残してはいけない");
        assert_eq!(
            tab.in_flight_listing_path.as_ref().map(|(_, p)| p),
            Some(&local),
            "再列挙するのは移動先ではなく現在地"
        );
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        complete_listing(&mut state, old_job, sftp("nas.local", 22), retired);
        assert_eq!(current_path_of(&state, 0), local);
        assert!(Arc::ptr_eq(&current_fs_of(&state, 0), &local_fs));
    }

    /// **ログアウトも同じ掃き出し口を通る**（#1593 の受け入れ条件）。接続の切断と別経路にすると、
    /// 片方だけ直して同じ穴が残る。
    #[test]
    fn cloud_logout_sweeps_background_tabs_the_same_way() {
        let mut state = create_test_state();
        let released: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let cloud = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/work".to_string(),
        };
        let background = state.ui.pane_manager.panes[0].add_tab(cloud.clone());
        open_tab_on(&mut state, background, cloud, released.clone());

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::CloudService(ServiceType::Dropbox),
        );

        assert_eq!(
            current_path_of(&state, background),
            FsInvalidationController::home()
        );
        assert!(!Arc::ptr_eq(&current_fs_of(&state, background), &released));
    }

    /// **Microsoft 365 のログアウトは OneDrive for Business のタブも掃く**。1 つの認証で
    /// 両方が開けるため、SharePoint だけ掃くと OneDrive のタブが操作できない場所に残る。
    /// 個人用 OneDrive は別アカウントなので巻き込まない。
    #[test]
    fn logging_out_of_microsoft_365_sweeps_both_services_it_covers() {
        let mut state = create_test_state();
        let business = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user/Documents".to_string(),
        };
        let personal = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };
        let business_tab = state.ui.pane_manager.panes[0].add_tab(business.clone());
        open_tab_on(
            &mut state,
            business_tab,
            business,
            Arc::new(MockFileSystem::new(vec![])),
        );
        let personal_tab = state.ui.pane_manager.panes[0].add_tab(personal.clone());
        open_tab_on(
            &mut state,
            personal_tab,
            personal.clone(),
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::invalidate_logged_out(
            &mut state,
            HWND::default(),
            ServiceType::SharePoint,
        );

        assert_eq!(
            current_path_of(&state, business_tab),
            FsInvalidationController::home(),
            "同じ認証で開く OneDrive for Business も退避させる"
        );
        assert_eq!(
            current_path_of(&state, personal_tab),
            personal,
            "個人用 OneDrive は別アカウントなので巻き込まない"
        );
    }

    /// 退避したタブの**見出し**も作り直す。背面タブは列挙しないので、ここで更新しないと
    /// タブバーだけが手放した接続先を指したまま残る。
    #[test]
    fn a_relocated_background_tab_reports_its_new_name() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            background,
            sftp("nas.local", 22),
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[background].get_name(),
            crate::fl!("tree-home"),
            "見出しは退避先（ホーム）を指すべき"
        );
    }

    fn sftp_as(host: &str, user: &str, path: &str) -> VirtualPath {
        VirtualPath::Sftp {
            host: host.to_string(),
            port: 22,
            user: user.to_string(),
            path: path.to_string(),
        }
    }

    fn sftp_profile_as(host: &str, user: &str) -> ConnectionProfile {
        crate::infrastructure::sftp_filesystem::endpoint_profile(host, 22, user)
    }

    /// **ユーザーを変えて接続し直したタブは、現在地と履歴のうちその接続の場所だけが新しい
    /// ユーザーになる**（#2886）。位置・場所・他の接続の場所は動かない。
    ///
    /// 付け替え（#2877）は FS だけを替えるので、放っておくとアドレス欄・見出し・「戻る」が旧
    /// ユーザーを出し続ける（実体は新しい資格情報で動いている）。
    #[test]
    fn a_tab_reconnected_as_another_user_shows_the_new_user_in_place_and_history() {
        let mut state = create_test_state();
        let here = sftp_as("nas.local", "alice", "/home/alice");
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(here.clone());
        open_tab_on(&mut state, background, here.clone(), retired);
        let elsewhere = sftp_as("other.local", "alice", "/");
        assert!(
            state.ui.pane_manager.panes[0].tabs[background]
                .navigator
                .adopt_history(
                    vec![
                        sftp_as("nas.local", "alice", "/"),
                        physical("C:\\work"),
                        elsewhere.clone(),
                        here,
                    ],
                    3,
                )
        );
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected(
            &mut state,
            &[sftp_profile_as("nas.local", "bob")],
        );

        let nav = &state.ui.pane_manager.panes[0].tabs[background].navigator;
        assert_eq!(
            nav.get_current_path(),
            &sftp_as("nas.local", "bob", "/home/alice"),
            "サーバー上のパスはそのまま、ユーザーだけが変わる"
        );
        let (stack, index) = nav.get_history();
        assert_eq!(
            stack,
            &[
                sftp_as("nas.local", "bob", "/"),
                physical("C:\\work"),
                elsewhere,
                sftp_as("nas.local", "bob", "/home/alice"),
            ],
            "別の接続とローカルの履歴は動かさない"
        );
        assert_eq!(index, 3);
        assert!(Arc::ptr_eq(&nav.get_current_fs(), &current));
    }

    /// 保存した内容をそのまま返すだけの config ストア。
    struct MemoryConfigStore(std::sync::Mutex<crate::domain::config::AppConfig>);

    impl crate::domain::config::ConfigStore for MemoryConfigStore {
        fn load(&self) -> crate::domain::config::AppConfig {
            self.0.lock().unwrap().clone()
        }
        fn save(
            &self,
            config: &crate::domain::config::AppConfig,
        ) -> Result<(), Box<dyn std::error::Error>> {
            *self.0.lock().unwrap() = config.clone();
            Ok(())
        }
    }

    /// **ユーザーを変えて接続し直すと、その接続の場所ごとの設定（タブ装飾・フォルダー別ビュー・
    /// カーソル記憶）が新しいユーザーの URL へ移り、保存もされる**（#2886）。他の接続の設定は
    /// 動かない。
    ///
    /// 移さないと、現在地を書き換えた途端に開いているタブから色・名前・並び順・カーソル位置が
    /// 外れる。パスに空白を含めて、canonical URL の往復（符号化）でもキーが一致することを見る。
    #[test]
    fn location_settings_on_the_endpoint_move_to_the_new_user() {
        use crate::domain::config::{AppConfig, ConfigStore, ViewProperties};
        use crate::domain::tag::TagColor;

        let mut state = create_test_state();
        let alice = sftp_as("nas.local", "alice", "/home/my docs").to_canonical_url();
        let bob = sftp_as("nas.local", "bob", "/home/my docs").to_canonical_url();
        let other = sftp_as("other.local", "alice", "/").to_canonical_url();
        let store = Arc::new(MemoryConfigStore(std::sync::Mutex::new(AppConfig {
            folder_views: Some(std::collections::BTreeMap::from([
                (
                    alice.clone(),
                    ViewProperties {
                        sort_role: Some("size".to_string()),
                        ..Default::default()
                    },
                ),
                (other.clone(), ViewProperties::default()),
            ])),
            ..Default::default()
        })));
        state.services.config_repository = Some(store.clone());
        let decorations = state.services.tab_decoration_manager.clone();
        decorations.set_color(&alice, Some(TagColor::Red));
        decorations.set_color(&other, Some(TagColor::Blue));
        state.services.history_manager.record_cursor(
            alice.clone(),
            crate::domain::config::SavedCursorPosition {
                name: "a.txt".to_string(),
                index: Some(3),
                scroll_offset: None,
            },
        );

        FsInvalidationController::rebind_reconnected(
            &mut state,
            &[sftp_profile_as("nas.local", "bob")],
        );

        assert_eq!(decorations.get(&alice), None, "旧ユーザーの装飾は残さない");
        assert_eq!(
            decorations.get(&bob).and_then(|d| d.color),
            Some(TagColor::Red)
        );
        assert_eq!(
            decorations.get(&other).and_then(|d| d.color),
            Some(TagColor::Blue),
            "別の接続は動かさない"
        );
        assert!(
            store
                .load()
                .tab_decorations
                .is_some_and(|entries| entries.iter().any(|e| e.path == bob)),
            "装飾の付け替えは即時保存する"
        );
        let saved = store.load();
        assert!(saved.folder_view(&alice).is_none());
        assert_eq!(
            saved.folder_view(&bob).and_then(|p| p.sort_role.as_deref()),
            Some("size")
        );
        assert!(saved.folder_view(&other).is_some());
        let history = &state.services.history_manager;
        assert_eq!(history.remembered_cursor(&alice), None);
        assert_eq!(
            history.remembered_cursor(&bob).and_then(|p| p.index),
            Some(3)
        );
    }

    /// **検索結果タブの色・名前も、基底の接続のユーザーを変えると新しい URL へ移る**（#2886・
    /// PR#2899 レビュー P2）。キーは `search://…` で始まり基底のスキームが先頭に無いので、スキームで
    /// 絞り込むと漏れる。タブ側は基底を書き換えた新しい URL で装飾を引く。
    #[test]
    fn a_search_tab_decoration_moves_to_the_new_user() {
        use crate::domain::tag::TagColor;
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        let search_on = |user: &str| {
            VirtualPath::Search {
                base: Box::new(sftp_as("nas.local", user, "/home")),
                query: Box::new(SearchQuery::new("report")),
            }
            .to_canonical_url()
        };
        let decorations = state.services.tab_decoration_manager.clone();
        decorations.set_color(&search_on("alice"), Some(TagColor::Green));
        decorations.set_label(&search_on("alice"), Some("報告書".to_string()));

        FsInvalidationController::rebind_reconnected(
            &mut state,
            &[sftp_profile_as("nas.local", "bob")],
        );

        assert_eq!(decorations.get(&search_on("alice")), None);
        let moved = decorations
            .get(&search_on("bob"))
            .expect("検索結果タブの装飾も新しいユーザーの URL へ移るべき");
        assert_eq!(moved.color, Some(TagColor::Green));
        assert_eq!(moved.label.as_deref(), Some("報告書"));
    }

    /// **現在地のユーザーだけが変わったアクティブタブも再列挙する**（#2886）。アドレス欄は列挙の
    /// 完了で現在地から作り直されるので、付け替えが起きなくても（既に現行のインスタンスを
    /// 掴んでいても）再列挙しないとアドレス欄が旧ユーザーのまま残る。
    #[test]
    fn an_active_tab_whose_user_alone_changed_is_relisted() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_tab_on(
            &mut state,
            0,
            sftp_as("nas.local", "alice", "/home"),
            current.clone(),
        );
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected(
            &mut state,
            &[sftp_profile_as("nas.local", "bob")],
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(
            Arc::ptr_eq(&tab.navigator.get_current_fs(), &current),
            "前提: 付け替えは起きていない"
        );
        assert_eq!(
            tab.navigator.get_current_path(),
            &sftp_as("nas.local", "bob", "/home")
        );
        assert!(
            tab.in_flight_listing.is_some(),
            "ユーザーが変わっただけでも再列挙を投入するべき"
        );
    }

    /// **現在地が別の場所のタブも、履歴にあるその接続の場所は新しいユーザーになる**（#2886）。
    /// 現在地も FS も動かさず、列挙もしない。
    #[test]
    fn the_history_of_a_tab_elsewhere_follows_the_new_user() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let here = physical("C:\\work");
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(here.clone());
        open_tab_on(&mut state, background, here.clone(), local.clone());
        assert!(
            state.ui.pane_manager.panes[0].tabs[background]
                .navigator
                .adopt_history(vec![sftp_as("nas.local", "alice", "/"), here.clone()], 1)
        );
        reconnect(
            &mut state,
            "nas.local",
            22,
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::rebind_reconnected(
            &mut state,
            &[sftp_profile_as("nas.local", "bob")],
        );

        let tab = &state.ui.pane_manager.panes[0].tabs[background];
        assert_eq!(
            tab.navigator.get_history(),
            (&[sftp_as("nas.local", "bob", "/"), here.clone()][..], 1)
        );
        assert_eq!(tab.navigator.get_current_path(), &here);
        assert!(Arc::ptr_eq(&tab.navigator.get_current_fs(), &local));
        assert!(tab.in_flight_listing.is_none(), "列挙は投入しない");
    }

    /// **閉じたタブの記録も新しいユーザーで復元される**（#2886）。記録は場所と履歴だけを持つので、
    /// 書き換えないと開き直したタブが旧ユーザーを出す。
    #[test]
    fn closed_tab_records_on_the_endpoint_follow_the_new_user() {
        let mut state = create_test_state();
        let here = sftp_as("nas.local", "alice", "/home/alice");
        let tab = state.ui.pane_manager.panes[0].add_tab(here.clone());
        open_tab_on(&mut state, tab, here, Arc::new(MockFileSystem::new(vec![])));
        assert!(state.ui.pane_manager.remove_tab(0, tab));

        FsInvalidationController::rebind_reconnected(
            &mut state,
            &[sftp_profile_as("nas.local", "bob")],
        );

        let (_, record) = state
            .ui
            .pane_manager
            .closed_tabs()
            .iter_recent_first()
            .next()
            .expect("閉じたタブが記録されているべき");
        assert_eq!(record.path, sftp_as("nas.local", "bob", "/home/alice"));
        assert!(
            record
                .history
                .iter()
                .all(|p| !matches!(p, VirtualPath::Sftp { user, .. } if user == "alice")),
            "履歴にも旧ユーザーを残さない: {:?}",
            record.history
        );
    }

    /// **検索結果のタブは基底のユーザーが変わり、隠しファイル表示の一時オーバーライド（#835）は
    /// 新しい現在地へ付いて行く**（#2886）。鍵が旧い URL のままだと書き換えた途端に失効する。
    #[test]
    fn a_search_tab_follows_the_new_user_with_its_hidden_override() {
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        let search_on = |user: &str| VirtualPath::Search {
            base: Box::new(sftp_as("nas.local", user, "/home")),
            query: Box::new(SearchQuery::new("report")),
        };
        let background = state.ui.pane_manager.panes[0].add_tab(search_on("alice"));
        open_tab_on(
            &mut state,
            background,
            search_on("alice"),
            Arc::new(MockFileSystem::new(vec![])),
        );
        state.ui.pane_manager.panes[0].tabs[background].show_hidden_override =
            Some((search_on("alice").to_canonical_url(), true));
        reconnect(
            &mut state,
            "nas.local",
            22,
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::rebind_reconnected(
            &mut state,
            &[sftp_profile_as("nas.local", "bob")],
        );

        let tab = &state.ui.pane_manager.panes[0].tabs[background];
        assert_eq!(tab.navigator.get_current_path(), &search_on("bob"));
        assert_eq!(
            tab.show_hidden_override,
            Some((search_on("bob").to_canonical_url(), true))
        );
    }

    /// 照合はエンドポイント（ユーザーを含まない）で行い、スキームが違えば別物（#2886）。
    /// ユーザーを identity に含む S3 は書き換えない。
    #[test]
    fn reconnected_user_matches_by_endpoint_and_skips_identities_with_the_user() {
        use crate::infrastructure::{ftp_filesystem, s3_filesystem, webdav_filesystem};

        let dav = |user: &str| VirtualPath::WebDav {
            host: "dav.local".to_string(),
            port: 443,
            user: user.to_string(),
            path: "/files".to_string(),
            secure: true,
        };
        let davs_as_bob = webdav_filesystem::endpoint_profile("dav.local", 443, "bob", true);
        assert_eq!(
            with_reconnected_user(&dav("alice"), std::slice::from_ref(&davs_as_bob)),
            Some(dav("bob"))
        );
        let plain_as_bob = webdav_filesystem::endpoint_profile("dav.local", 443, "bob", false);
        assert_eq!(
            with_reconnected_user(&dav("alice"), &[plain_as_bob]),
            None,
            "webdav:// と davs:// は別の接続"
        );
        let ftp = VirtualPath::Ftp {
            host: "ftp.local".to_string(),
            port: 21,
            user: "alice".to_string(),
            path: "/".to_string(),
            secure: false,
        };
        let anonymous = ftp_filesystem::endpoint_profile("ftp.local", 21, "", false);
        assert!(
            matches!(
                with_reconnected_user(&ftp, &[anonymous]),
                Some(VirtualPath::Ftp { ref user, .. }) if user.is_empty()
            ),
            "匿名へ変えたらユーザーを空にする"
        );
        let s3 = VirtualPath::S3 {
            host: "s3.local".to_string(),
            port: 443,
            user: "AKIAOLD".to_string(),
            path: "/bucket".to_string(),
            secure: true,
        };
        let s3_registration = s3_filesystem::endpoint_profile("s3.local", 443, "AKIAOLD", true);
        assert_eq!(with_reconnected_user(&s3, &[s3_registration]), None);
    }

    fn sftp(host: &str, port: u16) -> VirtualPath {
        VirtualPath::Sftp {
            host: host.to_string(),
            port,
            user: "alice".to_string(),
            path: "/home/alice".to_string(),
        }
    }

    fn sftp_profile(host: &str, port: u16) -> ConnectionProfile {
        crate::infrastructure::sftp_filesystem::endpoint_profile(host, port, "alice")
    }

    #[test]
    fn endpoint_invalidation_matches_only_the_same_endpoint() {
        let invalidation = FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]);
        assert!(invalidation.matches(&sftp("nas.local", 22)));
        assert!(
            !invalidation.matches(&sftp("nas.local", 2222)),
            "ポートが違えば別の接続"
        );
        assert!(!invalidation.matches(&sftp("other.local", 22)));
        assert!(
            !invalidation.matches(&VirtualPath::Physical(std::path::PathBuf::from("C:\\"))),
            "ローカルは巻き込まない"
        );
    }

    /// 検索結果は**基底**で判定する。ここを見落とすと、無効化した接続を基底にした
    /// `search://` のタブだけが退避から漏れる。
    #[test]
    fn endpoint_invalidation_matches_a_search_rooted_at_the_endpoint() {
        use crate::domain::virtual_path::SearchQuery;

        let invalidation = FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]);
        let search = VirtualPath::Search {
            base: Box::new(sftp("nas.local", 22)),
            query: Box::new(SearchQuery::new("report")),
        };
        assert!(invalidation.matches(&search));

        let elsewhere = VirtualPath::Search {
            base: Box::new(sftp("other.local", 22)),
            query: Box::new(SearchQuery::new("report")),
        };
        assert!(!invalidation.matches(&elsewhere));
    }

    /// クラウドは種別ごとに分かれる。OneDrive は Personal と Business が **URL で**分かれる
    /// ので、片方のログアウトでもう片方のタブを巻き込まない。
    #[test]
    fn cloud_invalidation_matches_only_the_logged_out_service() {
        let sharepoint = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team".to_string(),
        };
        let business = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user/Documents".to_string(),
        };
        let personal = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };

        let invalidation = FsInvalidation::CloudService(ServiceType::SharePoint);
        assert!(invalidation.matches(&sharepoint));
        assert!(!invalidation.matches(&business));

        let invalidation = FsInvalidation::CloudService(ServiceType::OneDriveBusiness);
        assert!(invalidation.matches(&business));
        assert!(
            !invalidation.matches(&personal),
            "個人用は別アカウントなので巻き込まない"
        );
        assert!(!invalidation.matches(&sharepoint));
    }

    /// 接続とクラウドは互いに巻き込まない（`service_type()` は接続型で `None`、
    /// `endpoint_profile_of` はクラウドで `None`）。
    #[test]
    fn cloud_and_endpoint_invalidations_do_not_cross() {
        let dropbox = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home".to_string(),
        };
        assert!(!FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]).matches(&dropbox));
        assert!(
            !FsInvalidation::CloudService(ServiceType::Dropbox).matches(&sftp("nas.local", 22))
        );
    }

    fn physical(s: &str) -> VirtualPath {
        VirtualPath::Physical(std::path::PathBuf::from(s))
    }

    fn unmounted_e(target: &str) -> FsInvalidation {
        FsInvalidation::UnmountedDrive {
            letter: 'E',
            target: std::path::PathBuf::from(target),
        }
    }

    /// 解除したドライブ上のパスは、実体のフォルダー配下の**同じ場所**へ読み替わる（#1414）。
    /// ドライブ直下は実体そのもの、書庫の中は書庫ファイルの場所だけを読み替える。
    /// 読み替えを落とすと、解除のたびに開いていたタブがホームへ飛ぶ（場所は残っているのに）。
    #[test]
    fn unmounted_drive_paths_are_rebased_onto_the_real_folder() {
        let inv = unmounted_e(r"C:\real\dir");
        assert_eq!(
            inv.destination(&physical(r"E:\a\b")),
            physical(r"C:\real\dir\a\b")
        );
        assert_eq!(inv.destination(&physical(r"E:\")), physical(r"C:\real\dir"));
        assert_eq!(
            inv.destination(&physical(r"e:\a")),
            physical(r"C:\real\dir\a")
        );
        let in_archive = VirtualPath::Archive {
            archive_path: Box::new(physical(r"E:\x.zip")),
            internal_path: std::path::PathBuf::from("inner"),
        };
        assert_eq!(
            inv.destination(&in_archive),
            VirtualPath::Archive {
                archive_path: Box::new(physical(r"C:\real\dir\x.zip")),
                internal_path: std::path::PathBuf::from("inner"),
            }
        );
        // 実体が UNC でも同じ形で繋がる。
        assert_eq!(
            unmounted_e(r"\\srv\share\dir").destination(&physical(r"E:\a")),
            physical(r"\\srv\share\dir\a")
        );
    }

    /// ネットワークドライブの切断（#1378）は、実体が共有ルート（`\\srv\share`）そのもの。
    /// `Z:\a\b` は共有配下の同じ場所へ、`Z:\` は共有ルートへ、書庫の中も書庫ファイルが読み替わる。
    /// ルートの扱いが崩れると、切断のたびに開いていたタブがホームへ飛ぶ。
    #[test]
    fn network_drive_paths_are_rebased_onto_the_share() {
        let inv = FsInvalidation::UnmountedDrive {
            letter: 'Z',
            target: std::path::PathBuf::from(r"\\srv\share"),
        };
        assert_eq!(
            inv.destination(&physical(r"Z:\a\b")),
            physical(r"\\srv\share\a\b")
        );
        assert_eq!(inv.destination(&physical(r"Z:\")), physical(r"\\srv\share"));
        let in_archive = VirtualPath::Archive {
            archive_path: Box::new(physical(r"Z:\x.zip")),
            internal_path: std::path::PathBuf::from("inner"),
        };
        assert_eq!(
            inv.destination(&in_archive),
            VirtualPath::Archive {
                archive_path: Box::new(physical(r"\\srv\share\x.zip")),
                internal_path: std::path::PathBuf::from("inner"),
            }
        );
    }

    /// 対象は解除した文字の上（書庫の中・検索の基底を含む）だけ。別の文字・UNC・接続型は
    /// 巻き込まない。読み替えられない形（検索結果）はホームへ倒す。
    #[test]
    fn unmounted_drive_matches_only_its_letter() {
        let inv = unmounted_e(r"C:\real");
        assert!(inv.matches(&physical(r"E:\a")));
        assert!(inv.matches(&VirtualPath::Archive {
            archive_path: Box::new(physical(r"E:\x.zip")),
            internal_path: std::path::PathBuf::from("inner"),
        }));
        assert!(!inv.matches(&physical(r"D:\a")));
        assert!(!inv.matches(&physical(r"\\srv\share\a")));
        assert!(!inv.matches(&sftp("nas.local", 22)));
        assert_eq!(
            inv.destination(&sftp("nas.local", 22)),
            FsInvalidationController::home()
        );
    }

    /// 解除したドライブを開いていた背面タブは実体のパスへ据え直り、別ドライブのタブは動かない。
    #[test]
    fn background_tab_on_an_unmounted_drive_moves_to_the_real_folder() {
        let mut state = create_test_state();
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let on_e = state.ui.pane_manager.panes[0].add_tab(physical(r"E:\a"));
        open_tab_on(&mut state, on_e, physical(r"E:\a"), fs.clone());
        let on_d = state.ui.pane_manager.panes[0].add_tab(physical(r"D:\b"));
        open_tab_on(&mut state, on_d, physical(r"D:\b"), fs);
        state.ui.pane_manager.panes[0].set_active_tab_index(0);

        FsInvalidationController::invalidate(&mut state, HWND::default(), &unmounted_e(r"C:\real"));

        assert_eq!(current_path_of(&state, on_e), physical(r"C:\real\a"));
        assert_eq!(
            current_path_of(&state, on_d),
            physical(r"D:\b"),
            "別ドライブは動かさない"
        );
    }
}
