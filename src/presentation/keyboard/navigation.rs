use super::KeyboardHandler;
use crate::application::smb_connection_service::SmbConnectionService;
use crate::domain::auth::ServiceType;
use crate::domain::virtual_path::{VirtualPath, trim_url_body_trailing_slashes, url_scheme};
use crate::infrastructure::smb_filesystem::SmbConnectionManager;
use crate::presentation::dialogs::smb_connect_dialog::SmbConnectInitial;
use crate::presentation::windows::main_window::app_message::ModalDialogKind;
use crate::presentation::windows::window_state::NavigationController;
use crate::presentation::windows::window_state::{
    LayoutController, OmnibarController, WindowState,
};
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, VK_BACK, VK_ESCAPE, VK_RETURN, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::IsChild;

impl KeyboardHandler {
    /// `Enter` / `Backspace` / `Tab` / `Esc` の特殊段（#878）。Omnibar 各モード連携・終了確認・
    /// D&D 中止・ペイン/アドレスバー間フォーカス移動といったフォーカス文脈カスケードを持つため、
    /// 固定 chord→command の束縛テーブル（[`binding`](super::binding)）ではなくここで扱う。
    /// これ以外のキーは `None` を返し、[`dispatch`](KeyboardHandler) が束縛テーブルへ委ねる。
    pub fn handle_navigation(
        state: &mut WindowState,
        window: HWND,
        vkey: u16,
        shift: bool,
    ) -> Option<LRESULT> {
        match vkey {
            v if v == VK_RETURN.0 => Self::handle_return_key(state, window, shift),
            // Ctrl の有無を問わず親移動。アドレスバーの Ctrl+Backspace（単語削除）は
            // `AddressBarKeyHandler` が完結させるようになったため、ここへは転送されない（#1139）。
            // ListView も `ILVN_BACKSPACE` を Ctrl 非依存で出すので、それに揃える。
            v if v == VK_BACK.0 => Self::handle_back_key(state, window),
            v if v == VK_TAB.0 => Self::handle_tab_key(state, window, shift),
            v if v == VK_ESCAPE.0 => Self::handle_escape_key(state, window),
            _ => None,
        }
    }

    /// Backspace: 親フォルダーへ移動する。物理キーは ListView が `ILVN_BACKSPACE`
    /// として処理するため、ここへは主にツールバー「↑」ボタンが送る合成キーが届く。
    fn handle_back_key(state: &mut WindowState, window: HWND) -> Option<LRESULT> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_go_up(state, window, active_idx);
        Some(LRESULT(0))
    }

    fn handle_return_key(state: &mut WindowState, window: HWND, shift: bool) -> Option<LRESULT> {
        use crate::presentation::components::omnibar::OmnibarMode;

        // Omnibar にフォーカスがあるか（全モード共通の判定。COMBOBOX の EDIT 部は子ウィンドウ）。
        let omnibar_focused = if let Some(ab) = &state.ui.ui_components.address_bar {
            let ab_hwnd = ab.get_handle();
            let focus_hwnd = unsafe { GetFocus() };
            focus_hwnd == ab_hwnd || unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() }
        } else {
            false
        };

        // 非 Path モードで Omnibar にフォーカスがある時の Enter は、モード別の確定処理を行う
        // （パスとして確定・ナビゲートしない）。
        if omnibar_focused {
            match state.ui.ui_components.omnibar_mode {
                // コマンドパレット（#42）: 選択中コマンドを実行する。
                OmnibarMode::Command => {
                    OmnibarController::execute_selected_command(state, window);
                    return Some(LRESULT(0));
                }
                // タブ一覧（#1392）: 選択中の行のタブへ切り替える。
                OmnibarMode::Tabs => {
                    OmnibarController::execute_selected_tab(state, window);
                    return Some(LRESULT(0));
                }
                // 場所へ移動（#1425）: 選択中の行の場所へ移動する。
                OmnibarMode::Go => {
                    OmnibarController::execute_selected_go(state, window);
                    return Some(LRESULT(0));
                }
                // 検索モード（#649）: 入力語で検索を実行する（search:// へナビゲート）。
                OmnibarMode::Search => {
                    OmnibarController::execute_search(state, window);
                    return Some(LRESULT(0));
                }
                // マークモード（#860）: 入力中のパターンでマークを確定する。
                OmnibarMode::Mark => {
                    OmnibarController::execute_mark(state, window);
                    return Some(LRESULT(0));
                }
                // フィルターモード（#642 / Omnibar #644）: フィルターを維持したままリストへ
                // フォーカスを移し、絞り込み結果をキー操作できるようにする（パスモードへは戻さない）。
                // Shift+Enter は代わりに今の照合語を保持フィルター（#1347）として一覧へ移す。
                OmnibarMode::Filter => {
                    if shift {
                        OmnibarController::hold_current_query(state, window);
                        return Some(LRESULT(0));
                    }
                    if let Some(pane) = state
                        .ui
                        .pane_manager
                        .panes
                        .get(state.ui.pane_manager.active_pane_index())
                        && let Some(lv) = pane.active_tab().list_view.as_ref()
                    {
                        lv.set_focus();
                    }
                    return Some(LRESULT(0));
                }
                // ツリー絞り込み（#1447）: 絞り込みを維持したままツリーへフォーカスを移す
                // （一覧の Filter の Enter と同型）。Shift+Enter も同じ（保持はしない）。
                OmnibarMode::TreeFilter => {
                    OmnibarController::focus_tree_keeping_filter(state);
                    return Some(LRESULT(0));
                }
                // パス編集で矢印で選んだスキームの行（`sftp://  —  説明`、#1493）は、移動せずに
                // `sftp://` を書いてホスト名の入力へ移る。それ以外は下の既存経路でパスとして確定。
                OmnibarMode::Edit => {
                    if OmnibarController::accept_scheme_on_enter(state) {
                        return Some(LRESULT(0));
                    }
                }
                // パンくずモードは COMBOBOX 自体が隠れておりフォーカスも持たないため、
                // ここには来ない（#676）。
                OmnibarMode::Breadcrumb => {}
            }
        }

        let mut path_to_navigate = None;

        if omnibar_focused && let Some(ab) = &state.ui.ui_components.address_bar {
            path_to_navigate = Some(ab.get_path());
        }

        if let Some(raw_path) = path_to_navigate {
            // エイリアス判定に渡す値と、場所として解決する値を分ける（#1894）。前者は**未整形**で、
            // 空白を落とすのは後者だけ。理由は [`Self::address_bar_inputs`]。
            let (alias_candidate, path_str) = Self::address_bar_inputs(&raw_path);

            // ユーザー定義コマンドのエイリアスを打鍵即実行する（#1538。TC の Alias 相当）。
            // 判定は `user_entries::address_input_command` の 1 か所に置き、ここは「そう言われたら
            // 起動する」だけにする。**打鍵即実行を許す入口はここ（Omnibar の `Edit`）だけ**で、
            // 移動先ダイアログ（[`open_goto`]）・argv / IPC・履歴ドロップダウンは通さない
            // ——「場所」を受け取る入口だからで、入口を足したときに落ちる方向（起動しない）が
            // 安全側になる。
            //
            // 正規化の**後**に判定するのが肝。1 文字の入力はドライブレター補完（`n` → `N:\`）を
            // 先に受け、語形から外れて起動対象にならない＝パス優先が構造として守られる。
            //
            //
            // 文字を変えない Enter（#2420）は対象外。いまの場所の表示名（SharePoint サイトの
            // `hr` など）が語形に合い、同名のエイリアスがあると、再読込のつもりがコマンド起動になる。
            //
            // [`open_goto`]: Self::open_goto
            let typed = state.ui.ui_components.omnibar_mode == OmnibarMode::Edit
                && !Self::is_unchanged_address_text(
                    &raw_path,
                    state.ui.ui_components.address_text_origin.as_ref(),
                );
            let alias = if typed {
                use crate::presentation::command_registry::user_entries;
                use crate::presentation::windows::window_state::UserCommandController;
                user_entries::address_input_command(&alias_candidate, || {
                    UserCommandController::config(state)
                })
                .map(|entry| entry.alias)
            } else {
                None
            };
            if let Some(alias) = alias {
                use crate::presentation::windows::window_state::UserCommandController;
                // 実行の前にモードを畳んでフォーカスを戻す（パレットの
                // `execute_selected_command` と同じ順）。起動は同期に戻らない外部プロセスで、
                // 畳むのを後にすると失敗トーストが編集中の帯の上に出る。
                OmnibarController::deactivate_edit(state, window);
                LayoutController::restore_active_pane_focus(state);
                UserCommandController::run_by_alias(state, &alias, window);
                return Some(LRESULT(0));
            }

            // フォルダーエイリアス（`/名前` `/$ラベル` `~`、#1461）を展開する。渡すのは場所として
            // 解決する側の値（空白を落とした後）で、展開結果は以降の UNC・接続先・書庫の分岐を
            // 通常の入力と同じく通る。未変更の Enter（#2420）は控えた場所で解決するので対象外。
            let path_str = if typed {
                let sources = crate::presentation::location_alias_sources::AppAliasSources::new(
                    state.services.registered_folder_manager.get(),
                );
                match Self::expand_location_alias(&path_str, &sources) {
                    Ok(expanded) => expanded,
                    Err(e) => {
                        // 入力欄は畳まない（綴りを直して打ち直せるように）。
                        NavigationController::show_navigation_error(window, &e);
                        return Some(LRESULT(0));
                    }
                }
            } else {
                path_str
            };

            // UNCパス（\\server\share）の場合は SMB 接続チェックを行う
            if path_str.starts_with(r"\\") || path_str.starts_with("//") {
                match Self::preflight_unc(window, &path_str) {
                    UncPreflight::Proceed => {}
                    UncPreflight::Failed | UncPreflight::DialogPosted => return Some(LRESULT(0)),
                }
            }

            // 接続型スキーム（sftp / ftp / webdav / s3 / seafile / mega）で未接続（プロファイル／資格情報が
            // 未保存）なら接続ダイアログへ誘導する（SMB の UNC 自動接続と同じ位置づけ）。解決できる
            // 場合はそのままナビゲートする。
            if let Some(kind) = Self::connect_dialog_for(&path_str, |path| {
                Self::endpoint_is_connected(&state.services, path)
            }) {
                Self::post_modal(window, kind);
                return Some(LRESULT(0));
            }

            let active_idx = state.ui.pane_manager.active_pane_index();
            // 未変更の Enter は、COMBOBOX へ書いた表示名ではなく控えた場所で解決する（#2420）。
            // GD/Box の表示パス変換（下）は手で打った表示パスのために残る。
            let virtual_path = Self::address_input_target(
                &raw_path,
                state.ui.ui_components.address_text_origin.as_ref(),
                &path_str,
            );

            // ID ベースのクラウド（Google Drive / Box）を実 VirtualPath（gdrive://... 等）で
            // 直接開いた場合、未ログインならログイン確認ダイアログを表示する（#780）。
            if Self::confirm_id_based_login(state, window, &virtual_path) {
                return Some(LRESULT(0));
            }

            // 表示形式 "Google Drive/..." / "Box/..." → 対応する ID クラウド VirtualPath へ変換する。
            // アドレスバーには address_bar_path() の人間可読パスが出るため、未変更 Enter でも
            // 解決できる必要がある。旧・GD/Box の near-identical 2 ブロックを、統合スキーム
            // レジストリの id_based 記述子を回す単一ループ + try_resolve_id_cloud_display へ集約
            // する（#780）。ログイン確認・無効パスエラーは Handled として即 return する。
            // 未変更 Enter は上の `address_input_target`（#2420）が控えで先に解決するため、ここへ来る
            // のは手で打った表示パス。
            let virtual_path = if matches!(virtual_path, VirtualPath::Physical(_)) {
                let mut converted = None;
                for d in crate::application::navigator::scheme_descriptors()
                    .into_iter()
                    .filter(|d| d.id_based)
                {
                    let Some(service) = d.service_type else {
                        continue;
                    };
                    if state.services.auth_services.get(service).is_none() {
                        continue;
                    }
                    let root = (d
                        .root_vpath
                        .expect("id_based cloud descriptor always has root_vpath"))(
                    );
                    match Self::try_resolve_id_cloud_display(
                        state, window, service, root, &path_str, active_idx,
                    ) {
                        IdCloudResolve::Resolved(vp) => {
                            converted = Some(vp);
                            break;
                        }
                        IdCloudResolve::Handled => return Some(LRESULT(0)),
                        IdCloudResolve::NotApplicable => {}
                    }
                }
                converted.unwrap_or(virtual_path)
            } else {
                virtual_path
            };

            // 編集モードの初期値は address_bar_path() のネイティブ表記（`C:\work\src.zip\docs`）
            // なので、Physical のままでは LocalFileSystem へ落ちてしまう（#1212）。
            let virtual_path = Self::resolve_native_archive_path(state, active_idx, virtual_path);

            // 描画・履歴登録・SharePoint 登録・ツリー同期・フォーカスは
            // handle_list_dir_complete に集約。
            NavigationController::navigate_to_path(state, window, active_idx, virtual_path, None);
            return Some(LRESULT(0));
        }
        None
    }

    /// 手入力されたネイティブ表記のアーカイブ内パス（`C:\work\src.zip\docs`）を、アーカイブ
    /// FS の [`VirtualPath::Archive`] へ解決する。`Physical` のまま流すと `FileSystemRouter` が
    /// `LocalFileSystem` へ振り分け、アーカイブファイルをディレクトリとして列挙して
    /// `ERROR_DIRECTORY_INVALID` になる。
    ///
    /// アドレスバー Enter（#1212）と移動先ダイアログ（#1217）はどちらも「その場所へ行く」入口
    /// なので、末尾がアーカイブファイル自身でもその中身ルートへ入る
    /// [`VirtualPath::from_physical_entering_archives`] を使う（一覧から 1 項目として選ぶ
    /// argv / IPC 経路とはここだけが違う）。成分の判定は拡張子ではなく実体
    /// （[`Navigator::is_archive_file`](crate::application::navigator::Navigator::is_archive_file)）
    /// なので、`foo.zip` という名前のディレクトリは昇格しない。
    ///
    /// `Physical` 以外（正規 `archive://` URL・クラウド・リモート）はそのまま返す。
    pub(crate) fn resolve_native_archive_path(
        state: &WindowState,
        active_idx: usize,
        virtual_path: VirtualPath,
    ) -> VirtualPath {
        let VirtualPath::Physical(pb) = &virtual_path else {
            return virtual_path;
        };
        let nav = &state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .navigator;
        VirtualPath::from_physical_entering_archives(pb.clone(), |vp| nav.is_archive_file(vp))
    }

    /// アドレスバーの表示形式パス（"Google Drive/Folder" 等）を、指定サービスの ID クラウド
    /// VirtualPath へ解決する。GD/Box で near-identical だった変換ブロックの共通本体（#780）。
    ///
    /// - 対象サービスのルート表示名（またはその配下）でなければ [`IdCloudResolve::NotApplicable`]。
    /// - 解決不能（無効パス）や未ログイン確認を表示した場合は [`IdCloudResolve::Handled`]
    ///   （呼び出し側は即 return）。
    /// - 解決できたら [`IdCloudResolve::Resolved`]（その VirtualPath へ navigate する）。
    fn try_resolve_id_cloud_display(
        state: &mut WindowState,
        window: HWND,
        service: ServiceType,
        root_vpath: VirtualPath,
        path_str: &str,
        active_idx: usize,
    ) -> IdCloudResolve {
        let root_display = root_vpath.address_bar_path();
        let prefix = format!("{}/", root_display);
        if path_str != root_display && !path_str.starts_with(&prefix) {
            return IdCloudResolve::NotApplicable;
        }
        let target = if path_str == root_display {
            root_vpath
        } else {
            let tab = state.ui.pane_manager.panes[active_idx].active_tab();
            match resolve_cloud_display_path(
                path_str,
                tab.navigator.get_current_path(),
                tab.list_view.as_deref(),
            ) {
                Some(vp) => vp,
                None => {
                    crate::presentation::error_notification::ErrorPresenter::post_message(
                        window,
                        &crate::fl!("error-invalid-path-title"),
                        &crate::fl!("error-invalid-path", message = path_str),
                    );
                    return IdCloudResolve::Handled;
                }
            }
        };
        if state.services.cloud_fs.fs_for_service(service).is_none() {
            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
            use crate::presentation::windows::main_window::app_message::{
                CloudLoginRequest, PendingAfterLogin,
            };
            AuthenticationOrchestrator::post_login_confirm(
                window,
                CloudLoginRequest {
                    auth_service: service,
                    login_service: service,
                    label: service.brand_name().to_string(),
                    log_name: service.brand_name(),
                    pending: PendingAfterLogin::CloudNav(target),
                },
            );
            return IdCloudResolve::Handled;
        }
        IdCloudResolve::Resolved(target)
    }

    /// UNC の場所（`input`）へ移動する前の SMB の下ごしらえ（#1489）。**利用者が明示的に UNC を
    /// 開く入口はすべてここを通す**——アドレスバー・移動先ダイアログ・一覧の行
    /// （[`open_directory_listing_item`]）。入口ごとに書くと、資格情報ダイアログへの導線が入口の
    /// 数だけ欠ける（#1489 以前は前の 2 つにしか無く、ネットワーク一覧から開いた共有は素の
    /// エラーになった）。ツリーの選択は通さない（矢印キーで通過するだけで UI を止めない。
    /// 理由は `treeview_notify_handler::handle_selection_changed`）。
    ///
    /// - サーバーだけ（`\\HOST`）は接続を要しない。共有の列挙は一覧のジョブで背景に走る。
    /// - 共有（`\\server\share` 以下）は [`Self::ensure_smb_connected`] で繋ぐ。資格情報が要れば
    ///   [`ModalDialogKind::SmbConnect`] を投函し、繋がった後は `input` の深さへ移動する。
    /// - どちらでもない（`\\` だけ等）は共有名が無い旨を通知する。
    ///
    /// [`open_directory_listing_item`]: crate::presentation::windows::listview_notify_handler::open_directory_listing_item
    /// [`ModalDialogKind::SmbConnect`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::SmbConnect
    pub(crate) fn preflight_unc(window: HWND, input: &str) -> UncPreflight {
        let (server, share) = match classify_unc(input) {
            UncTarget::Server => return UncPreflight::Proceed,
            UncTarget::Share { server, share } => (server, share),
            UncTarget::Invalid => {
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("unc-path-missing-share-title"),
                    &crate::fl!("unc-path-missing-share"),
                );
                return UncPreflight::Failed;
            }
        };
        match Self::ensure_smb_connected(window, &server, &share) {
            SmbStep::Connected => UncPreflight::Proceed,
            SmbStep::Failed => UncPreflight::Failed,
            SmbStep::NeedsDialog => {
                // 接続ダイアログは投函して開く（#1940）。繋がった後は入力どおりの深さへ移動する
                // ので、入力を連れていく。
                Self::post_modal(
                    window,
                    ModalDialogKind::SmbConnect {
                        initial: SmbConnectInitial {
                            server,
                            share,
                            ..Default::default()
                        },
                        navigate_to: Some(input.to_string()),
                    },
                );
                UncPreflight::DialogPosted
            }
        }
    }

    /// UNCパスへの接続を保証する。
    /// 未接続の場合、保存済み（DPAPI）の資格情報があればそれで、無ければ資格情報なしで自動接続を
    /// 試みる（[`SmbConnectionService::auto_connect`], #2478）。
    /// 接続済みまたは接続成功時は [`SmbStep::Connected`]、到達不可などで接続できないときは
    /// [`SmbStep::Failed`]（エラーは提示済み）。
    ///
    /// 認証エラー（ERROR_LOGON_FAILURE / ERROR_ACCESS_DENIED）や共有名の誤り（67、および Samba 系の
    /// NAS が返す 1244, #2491）、その直後の失敗の残り（31, #2497）では
    /// [`SmbStep::NeedsDialog`] を返し（分類は [`needs_connect_dialog`]）、**接続ダイアログはここで開かない**（#1940）。ここは
    /// `&mut WindowState` を握った経路の途中で、`run_modal_loop` はその借用と重なる。開くのは
    /// 呼び出し側が [`ModalDialogKind::SmbConnect`] を投函した先
    /// （[`NetworkHandler::open_smb_connect`]）で、接続後の移動もそちらが続ける。
    ///
    /// **自動接続だけで済む道はここに残す。** 投函へ倒すと、つながっている共有を開くたびに
    /// 移動が 1 メッセージ遅れる。
    ///
    /// [`ModalDialogKind::SmbConnect`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::SmbConnect
    /// [`NetworkHandler::open_smb_connect`]: crate::presentation::command_handler::network::NetworkHandler::open_smb_connect
    /// [`needs_connect_dialog`]: crate::application::smb_connection_service::needs_connect_dialog
    fn ensure_smb_connected(window: HWND, server: &str, share: &str) -> SmbStep {
        // 到達性の先読み（#1376）。ここは UI スレッドで、`WNetAddConnection2W` は到達不能な
        // サーバーに対し約 21 秒ブロックする。先読みは最大でも予算（既定 2.5 秒）で返るので、
        // 待ちは短くなる。到達不能なら接続ダイアログも出さずに通知だけして終える。
        //
        // 引き換えに、未接続で判定できない（名前解決が遅い）ホストと、445 を拒否するホスト
        // （Windows は拒否が返るまで約 2 秒 SYN を再送する）では、その待ちが接続の前に上乗せ
        // される。判定はホスト単位でキャッシュされるので、入り直すたびには繰り返さない。
        let unc = PathBuf::from(format!(r"\\{server}\{share}"));
        match smb_gate(SmbConnectionManager::is_connected(server, share), || {
            crate::infrastructure::network_reachability::check_path(&unc)
        }) {
            Some(SmbStep::Failed) => {
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window,
                    &crate::fl!("smb-connect-dialog-title"),
                    &crate::domain::error::AppError::NetworkUnreachable {
                        server: server.to_string(),
                    },
                );
                return SmbStep::Failed;
            }
            Some(step) => return step,
            None => {}
        }

        // 保存済み資格情報があればそれで、無ければ（または弾かれたら）資格情報なしで自動接続を試みる
        // （#2478。試す順と、資格情報なしへ進む失敗は `auto_connect` が決める）。
        match SmbConnectionService::auto_connect(server, share) {
            Ok(()) => {
                log::info!("SMB auto-connect succeeded: \\\\{}\\{}", server, share);
                return SmbStep::Connected;
            }
            Err(e) if crate::application::smb_connection_service::needs_connect_dialog(&e) => {
                // 認証が必要、共有名が誤っている、または直前の失敗の残り → 接続ダイアログへフォールスルー
                log::info!(
                    "SMB auto-connect requires credentials: \\\\{}\\{}",
                    server,
                    share
                );
            }
            Err(e) => {
                // ネットワーク到達不可・タイムアウト等、認証以外のエラー
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("smb-connect-dialog-title"),
                    &crate::fl!(
                        "unc-connect-failed",
                        message =
                            crate::presentation::error_notification::ErrorPresenter::localize(&e)
                    ),
                );
                return SmbStep::Failed;
            }
        }

        // 資格情報が要る。接続ダイアログは呼び出し側が投函して開く（#1940）。
        SmbStep::NeedsDialog
    }

    /// 入力を「場所」として解釈する前に、前後の空白（タブ・全角空白を含む）を落とす（#1894）。
    ///
    /// URL をコピー＆ペーストすると先頭へ空白が入ることがある（チャット・メール・引用符付きの
    /// 本文）。空白が残ったままだと「URL の形か」の判定（[`url_scheme`]）が
    /// `" https"` の先頭を英字でないと読んで **`None`** を返し、絶対 URL が現在地の子の名前として
    /// `join` される（#1892 のゲートを素通りする）。落ちる先は「無効なファイル名です」——
    /// **入力が URL だったことに一言も触れないエラー**で、#1892 と症状まで同じになる。弾く側だけ
    /// でなく `home://` のような**対応している疑似ルート**も同じ穴に落ちる。
    ///
    /// **エイリアスの打鍵即実行（#1538）の判定より後に当てること。** あの門は渡された文字列を
    /// 整えない規約で、その手前で空白を落とすと `np ` が語形に入り、**外部プロセス起動の分岐が
    /// 空白の有無で広がる**。門が見るのは未整形の正規化結果、場所として解決するのは整形後、と
    /// 段を分ける。
    ///
    /// 代わりに [`url_scheme`] を空白耐性にするのは採らない。あれは「URL の形か」の
    /// **domain の唯一の規則**（#1302）で、緩めるとアドレスバーの正規化・疑似ルート判定・
    /// 未対応スキーム判定の意味が同時に変わる。
    ///
    /// 引き換えに、**先頭または末尾に空白を持つ名前**（`" foo"`）は相対名としては入力できなく
    /// なる。絶対パス（`C:\dir\ foo`）の空白は文字列の途中なので落ちず、そちらから到達できる。
    fn trim_location_input(raw: &str) -> &str {
        raw.trim()
    }

    /// 単独のドライブレター（`C` / `c:`）を `C:\` へ補完する。それ以外は入力をそのまま返す。
    ///
    /// **戻り値は `trim` しない。** 長さを測る前に `trim` するのは「`c:` の前後に空白があっても
    /// 補完する」ためで、補完しなかった入力まで整えると、アドレスバーのエイリアス判定
    /// （#1538）が見る集合が呼び出し側の正規化と食い違う。場所として解釈する段の空白落としは
    /// [`Self::trim_location_input`] が呼び出し側で行う（#1894）。
    fn normalize_drive_letter_input(input: &str) -> String {
        let trimmed = input.trim();
        // "C" または "c" -> "C:\"
        if trimmed.len() == 1
            && trimmed
                .chars()
                .next()
                .map(|c| c.is_ascii_alphabetic())
                .unwrap_or(false)
        {
            return format!("{}:\\", trimmed.to_uppercase());
        }
        // "C:" または "c:" -> "C:\"
        if trimmed.len() == 2 {
            let mut chars = trimmed.chars();
            if let (Some(letter), Some(colon)) = (chars.next(), chars.next())
                && letter.is_ascii_alphabetic()
                && colon == ':'
            {
                return format!("{}:\\", letter.to_uppercase());
            }
        }
        input.to_string()
    }

    /// アドレスバー入力を `VirtualPath::from_string` へ渡す前に正規化する。
    ///
    /// スキーム付き入力（`box://` 等）は、末尾スラッシュ除去でスキーム区切り `://` を
    /// 壊さないよう `://` 以降のボディからのみ末尾 `/` を削る。空ボディ（`box://`）は
    /// そのまま維持し、ルート解決を `from_string` に委ねる（#773）。ボディ側の除去は
    /// [`trim_url_body_trailing_slashes`] に委ね、`archive://` の階層境界 `!/` を
    /// 壊さないようにする（#1203）。境界の扱いはスキームごとに違うため、スキーム部も渡す。
    /// それ以外（ローカル / ドライブレター / UNC）は従来どおり末尾スラッシュを全除去し、
    /// 単独ドライブレター（`C` / `C:`）を `C:\` へ補完する。
    fn normalize_address_input(raw: &str) -> String {
        if let Some(body_start) = Self::scheme_prefix_end(raw) {
            let (prefix, body) = raw.split_at(body_start);
            return format!("{}{}", prefix, trim_url_body_trailing_slashes(prefix, body));
        }
        Self::normalize_drive_letter_input(raw.trim_end_matches('/'))
    }

    /// アドレス欄の確定で解決する場所を決める（#2420）。
    ///
    /// 生の文字が `refresh_address_drive_bar` の書いた文字（`origin.0`）と完全一致なら、控えた場所
    /// （`origin.1`）を返す。Shell の「デスクトップ」やセクションのローカライズ名は
    /// `from_string` で戻らず、相対物理パスになって「パスが見つかりません」になるため。
    /// 1 文字でも違えば手で打った入力なので、従来どおり `from_string(path_str)` で解釈する。
    fn address_input_target(
        raw: &str,
        origin: Option<&(String, crate::domain::virtual_path::VirtualPath)>,
        path_str: &str,
    ) -> crate::domain::virtual_path::VirtualPath {
        match origin {
            Some((_, target)) if Self::is_unchanged_address_text(raw, origin) => target.clone(),
            _ => crate::domain::virtual_path::VirtualPath::from_string(path_str),
        }
    }

    /// アドレス欄の生の文字が、`refresh_address_drive_bar` の書いたまま（未変更）か（#2420）。
    /// 場所の解決（[`Self::address_input_target`]）とエイリアス判定の除外が同じ定義を引く。
    fn is_unchanged_address_text(
        raw: &str,
        origin: Option<&(String, crate::domain::virtual_path::VirtualPath)>,
    ) -> bool {
        origin.is_some_and(|(text, _)| text == raw)
    }

    /// アドレスバーで確定した生入力を、**エイリアス判定に渡す値**と**場所として解決する値**へ
    /// 分ける（`(語形の判定に渡す値, 場所として解決する値)`、#1894）。
    ///
    /// 前者は前後の空白を落とさない。落とすと `np ` が語形に入り、**外部プロセス起動の分岐
    /// （#1538）が空白の有無で広がる**——あの門は渡された文字列を整えない規約で、呼び出し側の
    /// 正規化と「対象外」の集合が一致していることに拠っている。後者は
    /// [`Self::trim_location_input`] を通す。落とさないと `scheme_prefix_end` がスキームを
    /// 見つけられず、`" home://"` がスキーム用の分岐を通らずに `" home:"` へ化ける。
    ///
    /// **順序ではなく戻り値で分ける**のがこの関数の役目。文の並びに委ねると、判定を正規化の
    /// どちら側へ置いたかは `WindowState` を要する `handle_return_key` の中にしか現れず、
    /// テストから測れない（#1538 は対照ビルドを実機で走らせて確かめている）。
    fn address_bar_inputs(raw: &str) -> (String, String) {
        (
            Self::normalize_address_input(raw),
            Self::normalize_address_input(Self::trim_location_input(raw)),
        )
    }

    /// ID ベースのクラウド（Google Drive / Box）の場所 `target` を開こうとしていて、そのサービスに
    /// 未ログインなら、ログイン確認を投函して `true` を返す（ログイン後に `target` へ移動する）。
    /// 旧・サービス別 2 コピーを is_id_based + fs_for_service + brand_name の単一経路へ集約した
    /// もの（#780）。アドレス欄の Enter と場所へ移動（#1425）の確定が共有する。
    pub(crate) fn confirm_id_based_login(
        state: &WindowState,
        window: HWND,
        target: &VirtualPath,
    ) -> bool {
        let Some(service) = target.service_type().filter(|_| target.is_id_based()) else {
            return false;
        };
        if state.services.cloud_fs.fs_for_service(service).is_some()
            || state.services.auth_services.get(service).is_none()
        {
            return false;
        }
        use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
        use crate::presentation::windows::main_window::app_message::{
            CloudLoginRequest, PendingAfterLogin,
        };
        AuthenticationOrchestrator::post_login_confirm(
            window,
            CloudLoginRequest {
                auth_service: service,
                login_service: service,
                label: service.brand_name().to_string(),
                log_name: service.brand_name(),
                pending: PendingAfterLogin::CloudNav(target.clone()),
            },
        );
        true
    }

    /// 移動先（Goto）ダイアログの入力を、解決へ渡す前に正規化する。
    ///
    /// 前後の空白を落とし（[`Self::trim_location_input`]、#1894）、単独のドライブレターを補完する。
    /// アドレスバー（[`Self::normalize_address_input`]）と違って末尾スラッシュは削らない——
    /// こちらは相対名の `join`（[`Self::is_relative_name_input`]）を持つ入口で、`/` 単独のような
    /// 綴りの意味が変わるため、空白の扱いだけを揃える。
    fn normalize_goto_input(raw: &str) -> String {
        Self::normalize_drive_letter_input(Self::trim_location_input(raw))
    }

    /// 正規化済みの場所入力のフォルダーエイリアス（#1461）を展開する。エイリアスでなければ
    /// 入力をそのまま返す。
    ///
    /// アドレス欄・移動先ダイアログの 2 入口が**正規化の直後**に呼ぶ。渡すのは場所として解決
    /// する側の値（[`Self::address_bar_inputs`] の 2 番目／[`Self::normalize_goto_input`] の結果）で、
    /// 前後の空白は落ちている。`/$ラベル` のときだけボリュームを列挙する（I/O）。
    fn expand_location_alias(
        input: &str,
        sources: &impl crate::application::location_alias::AliasSources,
    ) -> Result<String, crate::domain::error::AppError> {
        use crate::application::location_alias::{AliasOutcome, expand};
        Ok(match expand(input, sources)? {
            AliasOutcome::Expanded(path) => path,
            AliasOutcome::NotAlias => input.to_string(),
        })
    }

    /// 移動先（Goto）ダイアログの入力を、**現在地の子の名前**として `join` してよいか（#1892）。
    ///
    /// `Path::is_relative()` だけで決めてはいけない。Windows のそれは「ドライブレターでも
    /// UNC でもない」しか言っておらず、**`https://www.dropbox.com/login` のようなスキーム付き
    /// URL も相対と答える**。それを子の名前として `join` すると、絶対 URL が現在地の下の
    /// 項目名になり（`…/home/folder1/https%3A%2F%2F…`）、現在地の FS が「見つかりません」を
    /// 返す——**入力が URL だったことに一言も触れないエラー**で、綴りを直しても直らない。
    ///
    /// 「URL の形か」の規則は domain の [`url_scheme`] が唯一持つ（#1302）ので、そこへ寄せて
    /// 除く。除いた入力は `Physical` のままルーターへ渡り、`UnsupportedUrl` /
    /// `UnsupportedScheme`（＝アドレスバー・argv と同じ答え）で止まる。
    ///
    /// 相対名の `join` そのものは残す——`..` や子フォルダー名の直接入力がこの分岐の本来の
    /// 目的で、共有リンク配下でそれを拒む #1808 のガードもこの内側にある。
    fn is_relative_name_input(input: &str) -> bool {
        PathBuf::from(input).is_relative()
            && url_scheme(input).is_none()
            // サーバーだけの `\\HOST`（#1489）は std では相対扱いだが、それ自体が完全な場所。
            // 名前として `join` すると `C:\HOST` や現在の共有の中の `HOST` へ化ける。
            && crate::domain::virtual_path::unc_server_root(std::path::Path::new(input)).is_none()
    }

    /// 入力が `scheme://` 形式なら、`://` の直後（ボディ開始）のバイト位置を返す。
    ///
    /// 「URL の形か」の判定そのものは domain の [`url_scheme`] が唯一の規則を持つ（#1302）。
    /// ここが独自の規則を持っていると、**入力の正規化では URL 扱いなのに解決では物理パス扱い**
    /// （あるいはその逆）という食い違いが生まれる。`C://Users` がドライブレターとして
    /// 扱われる（`C` スキームの URL ではない）のもその規則による。
    fn scheme_prefix_end(s: &str) -> Option<usize> {
        Some(url_scheme(s)?.len() + 3)
    }

    /// `L`（[`menu::IDM_NAV_GOTO`](crate::presentation::components::menu::IDM_NAV_GOTO)）:
    /// 移動先（Goto）ダイアログを開き、入力パスへナビゲートする。UNC の SMB 接続確認や
    /// クラウド表示パスの逆解決を [`Self::handle_return_key`]（Enter）と共有するため、
    /// キーボードモジュール側に置いたまま `WM_COMMAND` 経路から呼び出す（#878）。
    pub(crate) fn request_goto_dialog(window: HWND) {
        // **ここでは開かず投函する**（#1940）。呼び出し元（`WM_COMMAND` のディスパッチ）は
        // `&mut WindowState` を握っているので、ここでモーダルループを回すと再入した `wnd_proc`
        // が作る借用と重なる。開くのは [`Self::open_goto`]。
        Self::post_modal(window, ModalDialogKind::GoTo);
    }

    /// モーダルダイアログの要求を投函する（#1940）。
    fn post_modal(window: HWND, kind: ModalDialogKind) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        post_app_message(window, AppMessage::ShowModalDialog(kind));
    }

    /// 接続型スキーム（sftp / ftp(s) / webdav・davs / s3(http) / seafile(http) / mega）の入力が
    /// 未接続なら、開くべき接続ダイアログを入力の値で埋めて返す（#2720）。
    ///
    /// アドレス欄の Enter と移動先ダイアログの 2 入口が共有する。未接続かどうかは
    /// `is_connected` に任せ、**解決エラーの種類は見ない**——`resolve` が `Err` を返せば
    /// 何であれ誘導する（未登録を表すバリアントを差し替えても誘導が途切れないように）。
    fn connect_dialog_for(
        input: &str,
        is_connected: impl Fn(&VirtualPath) -> bool,
    ) -> Option<ModalDialogKind> {
        const PREFIXES: [&str; 10] = [
            "sftp://",
            "ftp://",
            "ftps://",
            "webdav://",
            "davs://",
            "s3://",
            "s3http://",
            "seafile://",
            "seafilehttp://",
            "mega://",
        ];
        if !PREFIXES.iter().any(|p| input.starts_with(p)) {
            return None;
        }
        let path = VirtualPath::from_string(input);
        if is_connected(&path) {
            return None;
        }
        let user_opt = |user: String| (!user.is_empty()).then_some(user);
        match path {
            VirtualPath::Sftp {
                host, port, user, ..
            } => Some(ModalDialogKind::SftpConnect {
                host: Some(host),
                port: Some(port),
                user: user_opt(user),
            }),
            VirtualPath::Ftp {
                host,
                port,
                user,
                secure,
                ..
            } => Some(ModalDialogKind::FtpConnect {
                host: Some(host),
                port: Some(port),
                user: user_opt(user),
                secure: Some(secure),
            }),
            VirtualPath::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => Some(ModalDialogKind::WebDavConnect {
                host: Some(host),
                port: Some(port),
                path: Some(path),
                user: user_opt(user),
                secure: Some(secure),
            }),
            VirtualPath::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => Some(ModalDialogKind::S3Connect {
                host: Some(host),
                port: Some(port),
                path: Some(path),
                access_key_id: user_opt(user),
                secure: Some(secure),
            }),
            VirtualPath::Seafile {
                host,
                port,
                user,
                secure,
                ..
            } => Some(ModalDialogKind::SeafileConnect {
                host: Some(host),
                port: Some(port),
                user: user_opt(user),
                secure: Some(secure),
            }),
            VirtualPath::Mega { user, .. } => Some(ModalDialogKind::MegaConnect {
                user: user_opt(user),
            }),
            _ => None,
        }
    }

    /// その接続型の場所を今の保存済み接続で解決できるか（[`connect_dialog_for`] の本番の判定）。
    ///
    /// [`connect_dialog_for`]: Self::connect_dialog_for
    fn endpoint_is_connected(
        services: &crate::presentation::windows::window_state::WindowServices,
        path: &VirtualPath,
    ) -> bool {
        match path {
            VirtualPath::Sftp { host, port, .. } => {
                services.sftp_connections.resolve(host, *port).is_ok()
            }
            VirtualPath::Ftp {
                host, port, secure, ..
            } => services
                .ftp_connections
                .resolve(host, *port, *secure)
                .is_ok(),
            VirtualPath::WebDav {
                host, port, secure, ..
            } => services
                .webdav_connections
                .resolve(host, *port, *secure)
                .is_ok(),
            VirtualPath::S3 {
                host,
                port,
                user,
                secure,
                ..
            } => services
                .s3_connections
                .resolve(host, *port, user, *secure)
                .is_ok(),
            VirtualPath::Seafile {
                host,
                port,
                user,
                secure,
                ..
            } => services
                .seafile_connections
                .resolve(host, *port, user, *secure)
                .is_ok(),
            // 解決は通信しない（再開は最初の操作）。最初の操作で失効と分かった接続は、ここで
            // `Unauthorized` になって接続ダイアログへ案内される。
            VirtualPath::Mega { user, .. } => services.mega_connections.resolve(user).is_ok(),
            _ => true,
        }
    }

    /// 移動先（Goto）ダイアログを開く（[`ModalDialogKind::GoTo`] の配送先, #1940）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——現在地の文字列・履歴・フォルダー管理・フォントを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して、入力を場所として解決し移動する。**この区間からさらに
    ///    モーダルが要るとき**（UNC の資格情報・未接続の SFTP など）は、そこでまた投函して
    ///    区間を終える——直に開くとこのループの中で 2 枚目が回る。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub(crate) unsafe fn open_goto(window: HWND) {
        use crate::presentation::windows::window_state::popup_host;

        // 区間 1。
        let Some((current_path_str, history_manager, folders, history, ui_font)) =
            (unsafe { popup_host::state_of(window) }).map(|state| {
                let active_idx = state.ui.pane_manager.active_pane_index();
                (
                    state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .to_input_default(),
                    state.services.history_manager.clone(),
                    state.services.registered_folder_manager.clone(),
                    state
                        .services
                        .history_manager
                        .get_history()
                        .unwrap_or_default(),
                    state.ui.theme_state.ui_font.unwrap_or_default(),
                )
            })
        else {
            return;
        };
        // 区間 2。
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            history_manager,
            folders,
        )
        .with_path_completion(window)
        // 確定でエイリアスを展開する入口なので、補完もエイリアスの親を展開する（#1461）。
        .with_location_aliases();
        let raw_path = dialog
            .show(
                &crate::fl!("op-goto-title"),
                &current_path_str,
                history,
                ui_font,
            )
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None
            });
        // 区間 3。
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let active_idx = state.ui.pane_manager.active_pane_index();
        if let Some(raw_path) = raw_path {
            let target_path = Self::normalize_goto_input(&raw_path);

            // フォルダーエイリアス（#1461）。アドレス欄（`handle_return_key`）と同じく正規化の
            // 直後に展開する。展開結果は絶対の場所なので、下の相対名の `join` には落ちない。
            // 一致しなければ入力のまま——`/foo` は従来どおり現在のドライブのルート相対になる。
            let sources = crate::presentation::location_alias_sources::AppAliasSources::new(
                state.services.registered_folder_manager.get(),
            );
            let target_path = match Self::expand_location_alias(&target_path, &sources) {
                Ok(expanded) => expanded,
                Err(e) => {
                    NavigationController::show_navigation_error(window, &e);
                    LayoutController::restore_active_pane_focus(state);
                    return;
                }
            };

            // UNCパス（\\server\share）の場合は SMB 接続チェックを行う
            if target_path.starts_with(r"\\") || target_path.starts_with("//") {
                // 接続ダイアログは区間 3 からもう一度投函する（#1940）。ここで開くと、いま
                // 閉じたばかりのループの中で 2 枚目のモーダルが回る。
                match Self::preflight_unc(window, &target_path) {
                    UncPreflight::Proceed => {}
                    UncPreflight::Failed => {
                        LayoutController::restore_active_pane_focus(state);
                        return;
                    }
                    UncPreflight::DialogPosted => return,
                }
            }

            // 接続型スキームで未接続なら接続ダイアログへ誘導する（handle_return_key と同じ導線）。
            if let Some(kind) = Self::connect_dialog_for(&target_path, |path| {
                Self::endpoint_is_connected(&state.services, path)
            }) {
                Self::post_modal(window, kind);
                return;
            }

            let virtual_path = {
                let candidate = crate::domain::virtual_path::VirtualPath::from_string(&target_path);
                if matches!(
                    candidate,
                    crate::domain::virtual_path::VirtualPath::Physical(_)
                ) {
                    // クラウド（GD / Box）表示中は "Box/Folder1" のような人間可読パスが
                    // 入力され得る。ID チェーン付き VirtualPath へ逆解決を試みる。
                    let tab = state.ui.pane_manager.panes[active_idx].active_tab();
                    let cloud_resolved = resolve_cloud_display_path(
                        &target_path,
                        tab.navigator.get_current_path(),
                        tab.list_view.as_deref(),
                    );
                    if let Some(vp) = cloud_resolved {
                        vp
                    } else if Self::is_relative_name_input(&target_path) {
                        let name = target_path.clone();
                        let joined = state.ui.pane_manager.panes[active_idx]
                            .active_tab()
                            .navigator
                            .get_current_path()
                            .join(&name);
                        // 配下を持たない場所（不透明な共有リンク、#1808）へは名前で子を
                        // 作れない。素通しすると「別の共有 URL」ができ、FS がそれを
                        // `/shares/{id}` として解決しにいく——利用者には綴りを直しても
                        // 直らない失敗として届く。ここで名指しして止める。
                        let Some(joined) = joined else {
                            NavigationController::show_navigation_error(
                                window,
                                &crate::domain::error::AppError::SharingLinkHasNoChildren(name),
                            );
                            // エラーで止めた後はペインへフォーカスを戻す（上の UNC の
                            // 「共有名なし」と同じ形）。
                            LayoutController::restore_active_pane_focus(state);
                            return;
                        };
                        joined
                    } else {
                        candidate
                    }
                } else {
                    candidate
                }
            };

            // 手入力はネイティブ表記のアーカイブ内パスであり得る（#1217）。クラウド逆解決の
            // 結果は Physical ではないので素通りし、絶対パスと相対 join の結果だけが対象になる。
            let virtual_path = Self::resolve_native_archive_path(state, active_idx, virtual_path);

            NavigationController::navigate_to_path(state, window, active_idx, virtual_path, None);
        }
        LayoutController::restore_active_pane_focus(state);
    }

    /// `\`（[`menu::IDM_NAV_ROOT`](crate::presentation::components::menu::IDM_NAV_ROOT)）:
    /// カレントドライブのルートへ移動する（#878、`WM_COMMAND` 経路から呼ぶ）。
    pub(crate) fn navigate_to_drive_root(state: &mut WindowState, window: HWND) -> Option<LRESULT> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current_path = state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .navigator
            .get_current_path();
        let physical = match &current_path {
            crate::domain::virtual_path::VirtualPath::Physical(p) => Some(p),
            crate::domain::virtual_path::VirtualPath::Archive { archive_path, .. } => {
                archive_path.outermost_physical_path()
            }
            _ => None,
        };
        if let Some(p) = physical
            && let Some(root_path) = p.ancestors().last()
        {
            let root_buf = root_path.to_path_buf();
            let virtual_root = crate::domain::virtual_path::VirtualPath::from_physical(root_buf);
            NavigationController::navigate_to_path(
                state,
                window,
                active_idx,
                virtual_root,
                Some(String::new()),
            );
        }
        Some(LRESULT(0))
    }

    /// `Tab` / `Shift+Tab`: 巡回の隣へフォーカスを移す（#827 / #1532）。
    ///
    /// アドレスバーは巡回の立ち寄り先であると同時に、フィルター・コマンドパレット・検索・マークの
    /// 入力欄でもある（Omnibar, #644）。**どちらとして扱うかはモードで決める**（#1532）:
    ///
    /// - パンくず / パス編集（[`shows_current_path`](crate::presentation::components::omnibar::OmnibarMode::shows_current_path)）＝帯が現在地を表している姿。
    ///   このときのアドレスバーは巡回の一員なので、`Tab` は次（`Shift+Tab` は前）の立ち寄り先へ進む。
    /// - フィルター / コマンド / 検索 / マーク＝ビューから呼び出した一時的な入力モード。
    ///   `Tab` は**呼び出し元のビューへ戻る**（#827 以前からの挙動）。絞り込んだ結果を
    ///   キー操作したいのであって、巡回を続けたいわけではないため。
    fn handle_tab_key(state: &mut WindowState, window: HWND, shift: bool) -> Option<LRESULT> {
        // 現在地を解決 → 次を決める → 移す。3 段に分けているのは、真ん中（順序の決定）だけが
        // このアプリ固有の規則で、両端は Win32 のフォーカス操作だからである（#827）。
        // パス編集のサブフォルダー補完（#1377）の候補が開いている間の `Tab` は、巡回ではなく
        // 候補の確定（次の階層の補完へ続く）。`Shift+Tab` は従来どおり逆回りの巡回。
        if !shift
            && OmnibarController::path_completion_open(state)
            && OmnibarController::accept_path_completion(state)
        {
            return Some(LRESULT(0));
        }

        let focus_hwnd = unsafe { GetFocus() };
        let mut current = Self::current_tab_stop(state, focus_hwnd);

        // 一時的な入力モードの Omnibar は**巡回の外**に居る。呼び出し元のビューへ戻り、
        // 戻り先が記録されていなければ現在地を「巡回に無い」に落として、`step` の
        // 「不明なら先頭ペイン」へ委ねる（#1532 以前と同じ行き先になる）。
        if current == Some(TabStop::AddressBar)
            && !state.ui.ui_components.omnibar_mode.shows_current_path()
        {
            if let Some(last_hwnd) = state.ui.last_focused_hwnd {
                unsafe {
                    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                    let _ = SetFocus(Some(last_hwnd));
                }
                return Some(LRESULT(0));
            }
            current = None;
        }

        let cycle = TabCycle::of(state);
        let target = if shift {
            cycle.prev(current)
        } else {
            cycle.next(current)
        };
        if let Some(target) = target {
            Self::focus_tab_stop(state, window, target);
        }
        Some(LRESULT(0))
    }

    /// フォーカスのある `HWND` が巡回のどこに当たるか。どこでもなければ `None`。
    ///
    /// ペインの当たり判定に**ホームビュー（#681）も含める**。`home://` を表示している間は
    /// 一覧が隠れてホームが手前に居るため、一覧のハンドルだけを見ると「どこでもない」に落ちて
    /// 巡回が先頭へ飛ぶ。
    ///
    /// アドレスバーは COMBOBOX で、`GetFocus` が返すのは入力部の **EDIT 子ウィンドウ**なので
    /// [`IsChild`] まで見る（#1532）。`Tab` の経路ではここが唯一の当たり判定で、
    /// [`handle_tab_key`](Self::handle_tab_key) は現在地が `AddressBar` かどうかだけを見る
    /// （`Enter` / `Esc` は Omnibar のモード別処理が主で、それぞれ自前の判定を持っている）。
    fn current_tab_stop(state: &WindowState, focus_hwnd: HWND) -> Option<TabStop> {
        if focus_hwnd.is_invalid() {
            return None;
        }
        if let Some(ab) = &state.ui.ui_components.address_bar {
            let ab_hwnd = ab.get_handle();
            if focus_hwnd == ab_hwnd || unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() } {
                return Some(TabStop::AddressBar);
            }
        }
        if let Some(tb) = &state.ui.ui_components.toolbar
            && focus_hwnd == tb.get_handle()
        {
            return Some(TabStop::CommandBar);
        }
        if let Some(fb) = &state.ui.ui_components.folder_bar
            && focus_hwnd == fb.get_handle()
        {
            return Some(TabStop::FolderBar);
        }
        if let Some(tv) = &state.ui.tree_view_state.view
            && focus_hwnd == tv.get_handle()
        {
            return Some(TabStop::Tree);
        }
        // プレビュー（#1362）。フォーカスはホスト自身とは限らず、本文の EDIT 子や検索の入力欄に
        // ある——アドレスバーの COMBOBOX と同じで、当たり判定は子まで見ないと「どこでもない」に
        // 落ちて巡回が先頭へ飛ぶ。判定はホストが持つ（`focus_kind`）。
        if let Some(host) = &state.ui.ui_components.preview_host
            && host.focus_kind(focus_hwnd).is_some()
        {
            return Some(TabStop::Preview);
        }
        state
            .ui
            .pane_manager
            .panes
            .iter()
            .position(|pane| {
                let on_list = pane
                    .active_tab()
                    .list_view
                    .as_ref()
                    .is_some_and(|lv| lv.get_handle() == focus_hwnd);
                let on_home = pane
                    .home_view
                    .as_ref()
                    .is_some_and(|hv| hv.handle() == focus_hwnd);
                on_list || on_home
            })
            .map(TabStop::Pane)
    }

    /// 巡回の立ち寄り先へフォーカスを移す。
    fn focus_tab_stop(state: &mut WindowState, window: HWND, stop: TabStop) {
        match stop {
            TabStop::AddressBar => {
                // 立ち寄り先は**パス編集モード**（#1532）。既定のパンくずは `set_focus` を持たない
                // 純マウス専用コントロールなので、そちらへ寄せると打つ手の無い立ち寄り先になる。
                // 入口は [`IDM_OMNIBAR_EDIT`](crate::presentation::components::menu::IDM_OMNIBAR_EDIT)
                // （`focus-address-bar`）と同じ `activate_edit` で、現在パスの流し込みと
                // フォーカスまで済ませる。
                //
                // 去るときの後始末は要らない。次の立ち寄り先へ `set_focus` した時点で COMBOBOX が
                // `CBN_KILLFOCUS` を出し、`OmnibarController::on_edit_focus_lost` がパンくずへ戻す。
                //
                // フィルター等の入力モードが生きたままここへ来ると `activate_edit` がそれを畳む
                // （`dismiss_transient_modes_except`）。パンくずクリック・コマンドパレットから入ったときと
                // 同じ扱いで、入口が増えても「アドレスバーをパス入力にすると他モードは解除される」
                // 規則は変わらない。
                crate::presentation::windows::window_state::OmnibarController::activate_edit(
                    state, window,
                );
            }
            TabStop::CommandBar => {
                if let Some(tb) = &state.ui.ui_components.toolbar {
                    tb.set_focus();
                }
            }
            TabStop::FolderBar => {
                // 着いたら `WM_SETFOCUS` が先頭の項目にフォーカス枠を出す（コマンドバーと同じ）。
                if let Some(fb) = &state.ui.ui_components.folder_bar {
                    unsafe {
                        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                        let _ = SetFocus(Some(fb.get_handle()));
                    }
                }
            }
            TabStop::Tree => {
                if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.set_focus();
                }
            }
            TabStop::Preview => {
                // ホストへ移すだけでよい。本文を映しているときは `WM_SETFOCUS` が EDIT へ
                // 送り直す（`preview_host`）ので、ここで内容ごとに行き先を分けない。
                if let Some(host) = &state.ui.ui_components.preview_host {
                    unsafe {
                        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                        let _ = SetFocus(Some(host.hwnd()));
                    }
                }
            }
            TabStop::Pane(index) => {
                // アクティブ化・帯通知・コンテンツビューへのフォーカスをまとめて行う
                // （#1261 の「隠れた一覧」対策を含め、詳細は `LayoutController::focus_pane` を参照）。
                LayoutController::focus_pane(state, window, index);
            }
        }
    }

    fn handle_escape_key(state: &mut WindowState, window: HWND) -> Option<LRESULT> {
        // Omnibar のモード中（パス編集 #676 / 即時フィルター #642 / コマンドパレット #42 /
        // 検索 #649 / マーク #860 / タブ一覧 #1392）の Esc はそのモードを畳んでパンくずへ戻す
        // だけ（マークは適用しない）。終了確認は出さない。モードごとの後始末の対応表は
        // `fold_current_mode` の網羅 `match` 1 か所（#2225）——ここに `if` を並べる形だと
        // モードを足したときの取りこぼしがコンパイルで止まらない（#1392 で Tabs を落とした）。
        // パス編集のサブフォルダー補完（#1377）の候補が開いていれば、まず候補だけを閉じる
        // （パス編集は続ける。もう一度の `Esc` で従来どおりパンくずへ戻る）。
        if OmnibarController::dismiss_path_completion_popup(state) {
            return Some(LRESULT(0));
        }
        if OmnibarController::fold_current_mode(state, window) {
            return Some(LRESULT(0));
        }

        // 内部 D&D（#587）/ ラバーバンド矩形選択（#838）進行中の Esc はドラッグ中止のみ
        // （終了確認を出さない）。キャプチャを解放すると `WM_CAPTURECHANGED` がそのビューで走り、
        // `cancel_drag` / `rubber_band::cancel` が状態を畳む。**このフィルターはビューの
        // `WM_KEYDOWN` より前に走る**ので、ビュー内の Esc 分岐だけでは終了確認を止められない。
        if crate::presentation::itemviews::item_list_view::is_drag_in_progress()
            || crate::presentation::itemviews::item_list_view::is_rubber_band_in_progress()
        {
            unsafe {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            }
            return Some(LRESULT(0));
        }

        // 保持フィルター（#1347）: モードを経ない（＝一覧などにフォーカスがある）Esc は、保持中なら
        // 解除だけして消費する。終了確認は出さない——「もう一度 Esc」で従来どおり進む。ドラッグ /
        // 矩形選択の中止より後に置く（ドラッグ中に一覧の行を入れ替えない）。
        if OmnibarController::release_held_filter(state, window) {
            return Some(LRESULT(0));
        }

        // アドレスバーにフォーカスがあるか確認
        let is_ab_focus = if let Some(ab) = &state.ui.ui_components.address_bar {
            let focus_hwnd = unsafe { GetFocus() };
            let ab_hwnd = ab.get_handle();
            focus_hwnd == ab_hwnd || unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() }
        } else {
            false
        };

        // 終了確認は**投函して開く**（#1957）。ここは `&mut WindowState` を握った文脈で、
        // `MessageBoxW` も OS の中で投函済みの `AppMessage` を同じスレッドの `wnd_proc` へ
        // 配送するため、直に出すと排他参照が重なる。**どこで `Esc` を押したか**（＝「いいえ」
        // のときフォーカスを戻す先）は投函の時点で確定させる。
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowModalDialog(
                crate::presentation::windows::main_window::app_message::ModalDialogKind::ExitConfirm {
                    restore_focus_to_address_bar: is_ab_focus,
                },
            ),
        );
        Some(LRESULT(0))
    }

    /// 終了確認を出し、承諾なら閉じる（[`ModalDialogKind::ExitConfirm`] の配送先, #1957）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。門番（ドラッグ中でないか・どこにフォーカスが
    /// あるか）は [`Self::handle_escape_key`] で済んでいて、ここに残っているのは「尋ねて、
    /// 答えを実行につなぐ」ことだけ。
    ///
    /// [`ModalDialogKind::ExitConfirm`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::ExitConfirm
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn confirm_exit(window: HWND, restore_focus_to_address_bar: bool) {
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. 開く前 ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let confirmed = dialog_service.show_confirm_dialog(
            Some(window),
            &crate::fl!("confirmation-title"),
            &crate::fl!("exit-confirmation-message"),
        );
        // --- 3. 閉じた後 ---
        if confirmed {
            // × と同じ合流点（`WM_CLOSE`）を通す（#1441）。`DestroyWindow` を直に呼ぶと、
            // この経路だけがトレイ格納をすり抜けて窓を壊す。同期送信なので、従来の
            // `DestroyWindow` と同じくここで閉じ終わる。
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    window,
                    windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                    None,
                    None,
                );
            }
            return;
        }
        if !restore_focus_to_address_bar {
            return;
        }
        // 「いいえ」の場合、アドレスバーにフォーカスを戻す。
        if let Some(state) = (unsafe { popup_host::state_of(window) })
            && let Some(ab) = &state.ui.ui_components.address_bar
        {
            ab.set_focus();
        }
    }
}

/// `Tab` 巡回（#827）の立ち寄り先。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum TabStop {
    /// アドレスバー行（#1532）。パンくずと COMBOBOX が重なる 1 行で、立ち寄り先としては 1 つ
    /// （ペインごとではない）。
    AddressBar,
    /// コマンドバー（#677 の自前描画 1 枚窓）。
    CommandBar,
    /// フォルダーバー（#1431）。表示中だけ並びに入る。画面どおりコマンドバーの次。
    FolderBar,
    /// フォルダーツリー。
    Tree,
    /// `index` 番目のペインのコンテンツビュー（一覧、`home://` 表示中はホーム）。
    Pane(usize),
    /// プレビューペイン（#1362）。表示中だけ並びに入る。
    ///
    /// 本文を映しているときはホストが `WM_SETFOCUS` を本文の EDIT へ送るので、着いた先で
    /// そのままスクロール・選択・`/` 検索ができる。
    Preview,
}

/// いま巡回に参加している立ち寄り先の並び（#827 / #1532）。
///
/// 順序は画面の読み上げ順 ―― アドレスバー行 → コマンドバー → 左のツリー → 右のペイン群 ―― で、
/// 末尾から先頭へ折り返す。上 2 段の順は実レイアウト（`MainWindowLayout::layout_header` が
/// アドレスバーを `top_margin`、ツールバーをその下へ置く）どおり。**表示されていない要素は
/// 並びから抜けるだけ**なので、「ツリー非表示」「1 ペイン」「バー未生成」を分岐で書き分けない。
/// ツリーとペイン群の相対順は #827 以前と同じ。
///
/// メインループに `IsDialogMessage` が無いため `WS_TABSTOP` は効かず、巡回はここが唯一の定義元。
struct TabCycle(Vec<TabStop>);

impl TabCycle {
    fn of(state: &WindowState) -> Self {
        Self::new(
            state.ui.ui_components.address_bar.is_some(),
            state.ui.ui_components.toolbar.is_some() && state.ui.layout_state.show_toolbar,
            state.ui.ui_components.folder_bar.is_some() && state.ui.layout_state.show_folder_bar,
            state.ui.layout_state.show_tree_view && state.ui.tree_view_state.view.is_some(),
            state.ui.pane_manager.panes.len(),
            state.ui.layout_state.preview_visible && state.ui.ui_components.preview_host.is_some(),
        )
    }

    fn new(
        has_address_bar: bool,
        has_command_bar: bool,
        has_folder_bar: bool,
        has_tree: bool,
        pane_count: usize,
        has_preview: bool,
    ) -> Self {
        let mut stops = Vec::with_capacity(pane_count + 4);
        if has_address_bar {
            stops.push(TabStop::AddressBar);
        }
        if has_command_bar {
            stops.push(TabStop::CommandBar);
        }
        if has_folder_bar {
            stops.push(TabStop::FolderBar);
        }
        if has_tree {
            stops.push(TabStop::Tree);
        }
        stops.extend((0..pane_count).map(TabStop::Pane));
        // プレビューは画面のいちばん右なので並びの末尾（#1362）。非表示なら抜けるだけで、
        // 「プレビューが無いとき用の分岐」は要らない。
        if has_preview {
            stops.push(TabStop::Preview);
        }
        Self(stops)
    }

    /// `current` の次の立ち寄り先。末尾からは先頭へ折り返す。
    fn next(&self, current: Option<TabStop>) -> Option<TabStop> {
        self.step(current, 1)
    }

    /// `current` の前の立ち寄り先（`Shift+Tab`, #1532）。先頭からは末尾へ折り返す。
    ///
    /// 立ち寄り先が増えるほど「行き過ぎて 1 つ戻りたい」が遠くなるので、逆回りを用意する。
    /// `Tab` は修飾に依らず [`is_reserved`](super::binding::parse::is_reserved) なので、
    /// `Shift+Tab` を `[keybindings]` で奪われる心配はなく、ここが唯一の定義元でいられる。
    fn prev(&self, current: Option<TabStop>) -> Option<TabStop> {
        self.step(current, -1)
    }

    /// 並びを `delta` 個ぶん進める（負なら戻る）。`next` / `prev` の共通本体。
    ///
    /// 現在地が巡回に無い（畳んだツリーなど、並びから抜けた立ち寄り先／どこにも無い）ときは
    /// **向きに依らず**先頭ペインから始める。従来の「不明なら Pane 0」を保つためで、
    /// アドレスバーとコマンドバーを並びの先頭に置いた今も、フォーカスを失った状態の
    /// `Tab` / `Shift+Tab` がいきなり帯へ入らないようにする。
    fn step(&self, current: Option<TabStop>, delta: isize) -> Option<TabStop> {
        let len = self.0.len();
        match current.and_then(|c| self.0.iter().position(|&s| s == c)) {
            Some(pos) => {
                let next = (pos as isize + delta).rem_euclid(len as isize) as usize;
                self.0.get(next).copied()
            }
            None => self
                .0
                .iter()
                .find(|s| matches!(s, TabStop::Pane(_)))
                .or_else(|| self.0.first())
                .copied(),
        }
    }
}

/// UNC の自動接続（[`KeyboardHandler::ensure_smb_connected`]）の結果（#1940）。
///
/// 「接続ダイアログが要る」を**戻り値で返す**のが肝。そこで開くと、呼び出し元が握っている
/// `&mut WindowState` をモーダルループが跨いでしまう。呼び出し側は `NeedsDialog` を受けたら
/// [`ModalDialogKind::SmbConnect`] を投函して、その場の処理を終える。
///
/// [`ModalDialogKind::SmbConnect`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::SmbConnect
enum SmbStep {
    /// 接続済み、または資格情報なしの自動接続で繋がった。そのまま進んでよい。
    Connected,
    /// 到達不可・タイムアウト等で繋がらない。エラーは提示済み。
    Failed,
    /// 資格情報が要る（または共有名が誤っている）。接続ダイアログを投函すること。
    NeedsDialog,
}

/// [`KeyboardHandler::preflight_unc`] の結果（#1489）。
pub(crate) enum UncPreflight {
    /// そのまま移動してよい（サーバーだけ、または共有に繋がった）。
    Proceed,
    /// 繋がらない・共有名が無い。通知は提示済み。
    Failed,
    /// 接続ダイアログを投函した。移動はダイアログ側が続けるので、呼び出し側は何もしない。
    DialogPosted,
}

/// UNC 入力の振り分け（[`KeyboardHandler::preflight_unc`] の純粋部分, #1489）。
#[derive(Debug, PartialEq, Eq)]
enum UncTarget {
    /// 共有名の無いサーバー（`\\HOST`）。接続は要らない。
    Server,
    /// 共有ルートまたはその配下。この共有へ繋いでから移動する。
    Share { server: String, share: String },
    /// どちらでもない（`\\` だけ等）。
    Invalid,
}

/// 分解は `unc_share_parts`（`Prefix::UNC | VerbatimUNC`）。一覧・ツリーが通す判定
/// （`unc_share_root`）と同じ関数に揃える——`SmbConnectionManager::parse_unc` は
/// `\\?\UNC\…` を受けず、ピン留め等の行が「共有名が無い」で止まっていた。
fn classify_unc(input: &str) -> UncTarget {
    let normalized = input.replace('/', "\\");
    let pb = PathBuf::from(&normalized);
    if crate::domain::virtual_path::unc_server_root(&pb).is_some() {
        return UncTarget::Server;
    }
    match crate::domain::virtual_path::unc_share_parts(&pb) {
        Some((server, share)) => UncTarget::Share { server, share },
        None => UncTarget::Invalid,
    }
}

/// UNC 自動接続の入口の関門（#1376）。接続済みなら `Some(Connected)` でプローブしない。
/// 未接続で到達不能なら `Some(Failed)`（接続を試みずに終える）。`None` は従来の接続へ進む
/// （到達可・不明）。
fn smb_gate(
    connected: bool,
    reach: impl FnOnce() -> crate::infrastructure::network_reachability::Reachability,
) -> Option<SmbStep> {
    use crate::infrastructure::network_reachability::Reachability;
    if connected {
        return Some(SmbStep::Connected);
    }
    (reach() == Reachability::Unreachable).then_some(SmbStep::Failed)
}

/// [`KeyboardHandler::try_resolve_id_cloud_display`] の結果。表示形式パス
/// （"Google Drive/..." 等）を ID クラウド VirtualPath へ解決する試行の 3 状態。
enum IdCloudResolve {
    /// 対象サービスの表示パスで、VirtualPath へ解決できた（これで navigate する）。
    Resolved(VirtualPath),
    /// ログイン確認・無効パスエラーを表示済みで、呼び出し側は即 return すべき。
    Handled,
    /// 対象サービスの表示パスではなかった（次の候補を試す）。
    NotApplicable,
}

/// 表示形式パス ("Google Drive/ABC") を、現在ペインの情報だけで GD VirtualPath に解決する。
///
/// - 完全一致: current_path をそのまま返す
/// - 祖先パス: current_path の segments を切り詰めて返す
/// - 直接子パス: ビューのモデル (#625 単一ソース) から一致する FileItem の ID を使って返す
/// - 解決不能: None（呼び出し元が gd_root にフォールバック）
// クラウド（Google Drive / Box / pCloud）の表示パス文字列（例 "Box/Folder1"）を、ID チェーンを
// 保持した VirtualPath へ解決する。current_path を基準に「完全一致・祖先・直下の子
// （子は list view の名前→id で引く）」を解決する。GoogleDrive / Box / PCloud 以外、または解決
// できない場合は None。3 者は ID チェーン構造が同一のため共通化している。
fn resolve_cloud_display_path(
    path_str: &str,
    current_path: &VirtualPath,
    lv: Option<&dyn crate::presentation::components::specs::ListViewOperation>,
) -> Option<VirtualPath> {
    let (current_segs, scheme) = match current_path {
        VirtualPath::GoogleDrive { segments } => (segments, "gdrive://"),
        VirtualPath::Box { segments } => (segments, "box://"),
        VirtualPath::PCloud { segments } => (segments, "pcloud://"),
        _ => return None,
    };
    let rebuild = |segs: Vec<(String, String)>| match current_path {
        VirtualPath::GoogleDrive { .. } => VirtualPath::GoogleDrive { segments: segs },
        VirtualPath::PCloud { .. } => VirtualPath::PCloud { segments: segs },
        _ => VirtualPath::Box { segments: segs },
    };

    // 完全一致
    if current_path.address_bar_path() == path_str {
        return Some(current_path.clone());
    }

    // 祖先パス: target の "/" 区切り数が current より少ない
    let target_depth = path_str.split('/').count();
    if target_depth < current_segs.len() {
        let candidate = rebuild(current_segs[..target_depth].to_vec());
        if candidate.address_bar_path() == path_str {
            return Some(candidate);
        }
    }

    // 直接子パス: current_display + "/" で始まり、さらに "/" を含まない
    let current_display = current_path.address_bar_path();
    let prefix = format!("{}/", current_display);
    if let Some(child_name) = path_str.strip_prefix(&prefix)
        && !child_name.contains('/')
        && let Some(lv) = lv
    {
        let mut child = None;
        lv.for_each_item(&mut |_i, _id, item| {
            if child.is_none() && item.name == child_name {
                child = Some(item.path.to_string_lossy().into_owned());
            }
        });
        if let Some(raw_path) = child {
            let child_id = raw_path
                .strip_prefix(scheme)
                .unwrap_or(&raw_path)
                .to_string();
            let mut new_segs = current_segs.clone();
            new_segs.push((child_id, child_name.to_string()));
            return Some(rebuild(new_segs));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    /// サーバーだけは接続しない／共有は（verbatim でも）分解して接続へ／それ以外は無効（#1489）。
    #[test]
    fn classify_unc_routes_server_share_and_invalid() {
        use super::{UncTarget, classify_unc};
        let share = |s: &str, h: &str| UncTarget::Share {
            server: s.to_string(),
            share: h.to_string(),
        };
        assert_eq!(classify_unc(r"\\nas"), UncTarget::Server);
        assert_eq!(classify_unc("//nas/"), UncTarget::Server);
        assert_eq!(classify_unc(r"\\nas\share"), share("nas", "share"));
        assert_eq!(classify_unc(r"\\nas\share\sub"), share("nas", "share"));
        assert_eq!(classify_unc("//nas/share"), share("nas", "share"));
        // 一覧・ツリーの判定（`unc_share_root`）が受ける綴りは、ここでも共有として受ける。
        assert_eq!(classify_unc(r"\\?\UNC\nas\share"), share("nas", "share"));
        assert_eq!(classify_unc(r"\\"), UncTarget::Invalid);
    }

    /// 接続済みならプローブしない／未接続で到達不能なら Failed／それ以外は従来の接続へ。
    #[test]
    fn smb_gate_gates_on_reachability() {
        use crate::infrastructure::network_reachability::Reachability as R;
        assert!(matches!(
            smb_gate(true, || panic!("接続済みでプローブした")),
            Some(SmbStep::Connected)
        ));
        assert!(matches!(
            smb_gate(false, || R::Unreachable),
            Some(SmbStep::Failed)
        ));
        assert!(smb_gate(false, || R::Reachable).is_none());
        assert!(smb_gate(false, || R::Unknown).is_none());
    }

    use super::KeyboardHandler;
    use super::{SmbStep, TabCycle, TabStop, smb_gate};
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::windows::main_window::app_message::ModalDialogKind;

    /// 未接続の接続型の場所は、スキームごとの接続ダイアログへ入力の値を埋めて誘導する（#2720）。
    ///
    /// 誘導は解決エラーの種類を見ない（`is_connected` が偽なら開く）。未登録を表すバリアントを
    /// `CredentialsNotConfigured` から差し替えたときに、アドレス欄・移動先ダイアログからの
    /// 誘導が途切れないことをここで固定する。
    #[test]
    fn connect_dialog_for_routes_each_unconnected_scheme_to_its_dialog() {
        let unconnected = |_: &VirtualPath| false;
        let dialog = |input: &str| KeyboardHandler::connect_dialog_for(input, unconnected);

        assert!(matches!(
            dialog("sftp://alice@nas.local:2222/home"),
            Some(ModalDialogKind::SftpConnect {
                host: Some(h), port: Some(2222), user: Some(u)
            }) if h == "nas.local" && u == "alice"
        ));
        assert!(matches!(
            dialog("ftps://bob@ftp.example.com/pub"),
            Some(ModalDialogKind::FtpConnect {
                host: Some(h), user: Some(u), secure: Some(true), ..
            }) if h == "ftp.example.com" && u == "bob"
        ));
        assert!(matches!(
            dialog("ftp://ftp.example.com/pub"),
            Some(ModalDialogKind::FtpConnect {
                user: None,
                secure: Some(false),
                ..
            })
        ));
        assert!(matches!(
            dialog("davs://carol@cloud.example.com/dav"),
            Some(ModalDialogKind::WebDavConnect {
                host: Some(h), user: Some(u), secure: Some(true), ..
            }) if h == "cloud.example.com" && u == "carol"
        ));
        assert!(matches!(
            dialog("webdav://cloud.example.com/dav"),
            Some(ModalDialogKind::WebDavConnect {
                secure: Some(false),
                ..
            })
        ));
        assert!(matches!(
            dialog("s3://AKIA1@s3.example.com/bucket"),
            Some(ModalDialogKind::S3Connect {
                host: Some(h), access_key_id: Some(k), secure: Some(true), ..
            }) if h == "s3.example.com" && k == "AKIA1"
        ));
        assert!(matches!(
            dialog("s3http://s3.example.com/bucket"),
            Some(ModalDialogKind::S3Connect {
                access_key_id: None,
                secure: Some(false),
                ..
            })
        ));
        assert!(matches!(
            dialog("seafile://a@seafile.example.com/repo"),
            Some(ModalDialogKind::SeafileConnect {
                host: Some(h), user: Some(u), secure: Some(true), ..
            }) if h == "seafile.example.com" && u == "a"
        ));
        assert!(matches!(
            dialog("seafilehttp://seafile.example.com/repo"),
            Some(ModalDialogKind::SeafileConnect {
                secure: Some(false),
                ..
            })
        ));
        // MEGA は authority 全体がログイン名（#2536）。
        assert!(matches!(
            dialog("mega://Alice@Example.com/AbCd1234"),
            Some(ModalDialogKind::MegaConnect { user: Some(u) }) if u == "alice@example.com"
        ));
        assert!(matches!(
            dialog("mega://"),
            Some(ModalDialogKind::MegaConnect { user: None })
        ));
    }

    /// 解決できる場所・接続型でない場所では開かない。接続型でない入力は判定も呼ばない。
    #[test]
    fn connect_dialog_for_stays_out_of_the_way_when_connected_or_not_a_connection() {
        assert!(
            KeyboardHandler::connect_dialog_for("sftp://nas.local/home", |_| true).is_none(),
            "解決できるなら誘導しない"
        );
        for input in [r"C:\Users", r"\\nas\share", "gdrive://root", "home://"] {
            assert!(
                KeyboardHandler::connect_dialog_for(input, |_| panic!("{input} で判定を呼んだ"))
                    .is_none(),
                "{input}"
            );
        }
    }

    /// `Tab` / `Shift+Tab` の全遷移（#827 / #1532）。
    ///
    /// 期待値は**巡回順 1 か所しか書かない**。どの立ち寄り先が居るか（`TabCycle::new` への
    /// 入力）はその並びから導くので、「フラグでは載せたのに期待値に書き忘れた」という表の
    /// 食い違いが原理的に起きない。両方向の遷移も折り返しも同じ 1 本のループが押さえる。
    ///
    /// アドレスバーは**先頭**（画面ではコマンドバーより上の段）。アドレスバーが居ない行は
    /// **#1532 以前の巡回そのもの**、そのうちコマンドバーも居ない行は **#827 以前**にあたり、
    /// どちらも既存挙動の非回帰になっている。
    #[test]
    fn tab_walks_every_stop_in_reading_order_and_wraps_both_ways() {
        use TabStop::{AddressBar, CommandBar, FolderBar, Pane, Preview, Tree};

        let cases: &[&[TabStop]] = &[
            // フォルダーバー（#1431）は画面どおりコマンドバーの次・ツリーの前。
            &[
                AddressBar,
                CommandBar,
                FolderBar,
                Tree,
                Pane(0),
                Pane(1),
                Preview,
            ],
            &[AddressBar, FolderBar, Tree, Pane(0)],
            &[FolderBar, Pane(0)],
            // プレビュー（#1362）は画面のいちばん右なので並びの末尾。
            &[AddressBar, CommandBar, Tree, Pane(0), Pane(1), Preview],
            &[AddressBar, CommandBar, Tree, Pane(0), Preview],
            &[AddressBar, Pane(0), Preview],
            &[Pane(0), Preview],
            &[AddressBar, CommandBar, Tree, Pane(0), Pane(1)],
            &[AddressBar, CommandBar, Tree, Pane(0)],
            &[AddressBar, CommandBar, Pane(0), Pane(1)],
            &[AddressBar, Tree, Pane(0), Pane(1)],
            &[AddressBar, Pane(0)],
            // ここから下はアドレスバー無し ＝ #1532 以前の巡回（非回帰）。
            &[CommandBar, Tree, Pane(0), Pane(1)],
            &[CommandBar, Tree, Pane(0)],
            &[CommandBar, Pane(0), Pane(1)],
            &[CommandBar, Pane(0)],
            &[Tree, Pane(0), Pane(1)],
            &[Tree, Pane(0)],
            &[Pane(0), Pane(1)],
            &[Pane(0)],
        ];

        for &order in cases {
            let cycle = TabCycle::new(
                order.contains(&AddressBar),
                order.contains(&CommandBar),
                order.contains(&FolderBar),
                order.contains(&Tree),
                order.iter().filter(|s| matches!(s, Pane(_))).count(),
                order.contains(&Preview),
            );
            let n = order.len();
            for (i, stop) in order.iter().enumerate() {
                let forward = order[(i + 1) % n];
                assert_eq!(
                    cycle.next(Some(*stop)),
                    Some(forward),
                    "{order:?}: {stop:?} の次は {forward:?}"
                );
                let backward = order[(i + n - 1) % n];
                assert_eq!(
                    cycle.prev(Some(*stop)),
                    Some(backward),
                    "{order:?}: {stop:?} の前は {backward:?}"
                );
            }
        }
    }

    /// 巡回に無いところからの `Tab` / `Shift+Tab` は先頭ペインへ（#827 以前と同じ）。
    ///
    /// アドレスバーとコマンドバーを並びの**先頭**へ置いたので、ここを素直に「並びの先頭
    /// （逆回りなら末尾）」にすると、フォーカスを持っていない状態の打鍵がいきなり帯へ入る。
    /// 入口はあくまでペインで、**向きに依らない**。
    #[test]
    fn an_unresolved_focus_starts_at_the_first_pane() {
        for ab in [true, false] {
            for (bar, tree) in [(true, true), (true, false), (false, true), (false, false)] {
                for preview in [true, false] {
                    let cycle = TabCycle::new(ab, bar, bar, tree, 2, preview);
                    let why = format!("ab={ab} bar={bar} tree={tree} preview={preview}");
                    assert_eq!(cycle.next(None), Some(TabStop::Pane(0)), "{why}");
                    assert_eq!(cycle.prev(None), Some(TabStop::Pane(0)), "{why}");
                }
            }
        }
        // 並びに含まれない立ち寄り先（畳んだツリー・閉じたペイン・未生成の帯）も同じ扱い。
        let cycle = TabCycle::new(false, false, false, false, 2, false);
        for absent in [
            TabStop::AddressBar,
            TabStop::CommandBar,
            TabStop::FolderBar,
            TabStop::Tree,
            TabStop::Pane(9),
            TabStop::Preview,
        ] {
            assert_eq!(
                cycle.next(Some(absent)),
                Some(TabStop::Pane(0)),
                "{absent:?}"
            );
            assert_eq!(
                cycle.prev(Some(absent)),
                Some(TabStop::Pane(0)),
                "{absent:?}"
            );
        }
    }

    /// 立ち寄り先が 1 つも無ければ行き先も無い。`step` の剰余がゼロ除算で落ちないこと。
    #[test]
    fn an_empty_cycle_has_nowhere_to_go() {
        let cycle = TabCycle::new(false, false, false, false, 0, false);
        assert_eq!(cycle.next(None), None);
        assert_eq!(cycle.next(Some(TabStop::Tree)), None);
        assert_eq!(cycle.prev(None), None);
        assert_eq!(cycle.prev(Some(TabStop::Tree)), None);
    }

    /// ペインが無ければ、帯とツリーだけで巡回が閉じる。
    #[test]
    fn without_panes_the_bars_and_the_tree_still_form_a_ring() {
        let cycle = TabCycle::new(true, true, false, true, 0, false);
        assert_eq!(
            cycle.next(Some(TabStop::AddressBar)),
            Some(TabStop::CommandBar)
        );
        assert_eq!(cycle.next(Some(TabStop::Tree)), Some(TabStop::AddressBar));
        assert_eq!(cycle.prev(Some(TabStop::AddressBar)), Some(TabStop::Tree));
        // 行き先のペインが無いので、不明なフォーカスは先頭（アドレスバー）へ落ちる。
        assert_eq!(cycle.next(None), Some(TabStop::AddressBar));
    }

    /// `start` から一周して戻るまでの並び。閉じない（`next` が `None` を返す・戻ってこない）
    /// 場合はその場で落とす。
    fn ring_from(cycle: &TabCycle, start: TabStop) -> Vec<TabStop> {
        let mut ring = vec![start];
        let mut current = start;
        loop {
            let next = cycle.next(Some(current)).expect("巡回に行き止まりは無い");
            if next == start {
                return ring;
            }
            assert!(ring.len() < 8, "巡回が閉じない: {ring:?}");
            ring.push(next);
            current = next;
        }
    }

    /// `WindowState` から並びを組む配線（#827 / #1532）。`next` の表がどれだけ正しくても、
    /// ここで「非表示のツリーを載せる」「無い帯を載せる」をやれば巡回は壊れる。受け入れ条件の
    /// 「ツリー非表示時・ペイン数 1/2 の分岐が既存どおり動く」を実際に支えているのはこの変換。
    ///
    /// アドレスバー行は表示/非表示の切り替えを持たない（パンくずと COMBOBOX のどちらかが
    /// 常に出ている）ので、条件は**コントロールの有無だけ**。コマンドバーとツリーは
    /// 「生成されているか」と「表示設定が ON か」の 2 条件を持つ（#1505 / #827）。
    #[test]
    fn the_cycle_is_built_from_what_is_actually_on_screen() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };
        use crate::tests::mocks::{MockAddressBar, MockToolbar, MockTreeView};
        // 表を 1 行 1 ケースに保つための短縮名。失敗時の表示は `Debug` なので正式名が出る。
        use TabStop::{AddressBar as Ab, CommandBar as Cb, Pane as P, Tree as Tv};

        // (画面に何が居るか, 期待する巡回)
        let cases: &[(OnScreen, &[TabStop])] = &[
            (
                screen(true, true, true, true, true, 2),
                &[P(0), P(1), Ab, Cb, Tv],
            ),
            // 表示オフのツリーは載せない（ビューは生きている）。
            (
                screen(true, true, true, true, false, 2),
                &[P(0), P(1), Ab, Cb],
            ),
            // ビューそのものが無ければ、表示オンでも載せない。
            (
                screen(true, true, true, false, true, 2),
                &[P(0), P(1), Ab, Cb],
            ),
            // 表示オフのコマンドバーも載せない（帯は生きている、#1505）。隠した窓へ `Tab` で
            // 入れると、見えないところでキー入力を吸われて脱出できなくなる。
            (
                screen(true, true, false, true, true, 2),
                &[P(0), P(1), Ab, Tv],
            ),
            // ツリーと同時に隠しても、残りの並びは崩れない。
            (screen(true, true, false, true, false, 2), &[P(0), P(1), Ab]),
            (screen(true, true, true, true, true, 1), &[P(0), Ab, Cb, Tv]),
            // アドレスバー未生成（テストの既定）は #1532 以前の巡回のまま。
            (
                screen(false, true, true, true, true, 2),
                &[P(0), P(1), Cb, Tv],
            ),
            // 帯が両方とも未生成なら #827 以前の巡回のまま。
            (screen(false, false, true, true, true, 2), &[P(0), P(1), Tv]),
            (screen(false, false, true, false, false, 1), &[P(0)]),
        ];

        for &(on_screen, expected) in cases {
            let mut state = create_test_state();
            if on_screen.panes == 2 {
                push_second_pane(&mut state);
            }
            if on_screen.address_bar {
                state.ui.ui_components.address_bar = Some(Box::new(MockAddressBar::new()));
            }
            if on_screen.toolbar {
                state.ui.ui_components.toolbar = Some(Box::new(MockToolbar::new()));
            }
            if on_screen.tree_view {
                state.ui.tree_view_state.view = Some(Box::new(MockTreeView::new(Vec::new())));
            }
            state.ui.layout_state.show_tree_view = on_screen.show_tree;
            state.ui.layout_state.show_toolbar = on_screen.show_toolbar;

            assert_eq!(
                ring_from(&TabCycle::of(&state), P(0)),
                expected,
                "{on_screen:?}"
            );
        }
    }

    /// フォルダーバー（#1431）は**表示中だけ**巡回に入る。隠した窓へ `Tab` で入れると、見えない
    /// ところでキー入力を吸われて脱出できなくなる（コマンドバーの #1505 と同じ）。
    #[test]
    fn folder_bar_joins_tab_cycle_only_when_visible() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockTreeView;
        use crate::tests::mocks::ui_mock::MockFolderBar;
        use TabStop::{FolderBar, Pane as P, Tree as Tv};

        let mut state = create_test_state();
        state.ui.ui_components.folder_bar = Some(Box::new(MockFolderBar::default()));
        state.ui.tree_view_state.view = Some(Box::new(MockTreeView::new(Vec::new())));
        state.ui.layout_state.show_tree_view = true;

        state.ui.layout_state.show_folder_bar = false;
        assert_eq!(ring_from(&TabCycle::of(&state), P(0)), &[P(0), Tv]);

        state.ui.layout_state.show_folder_bar = true;
        assert_eq!(
            ring_from(&TabCycle::of(&state), P(0)),
            &[P(0), FolderBar, Tv]
        );
    }

    /// [`the_cycle_is_built_from_what_is_actually_on_screen`] の 1 ケースぶんの画面構成。
    ///
    /// `TabCycle::of` が見る 5 つの条件を束ねる。生のタプルで並べると読み手が bool を数えることに
    /// なるうえ、`clippy::type_complexity` にも触れる。
    #[derive(Clone, Copy, Debug)]
    struct OnScreen {
        /// アドレスバー（Omnibar の COMBOBOX）が生成されているか。
        address_bar: bool,
        /// コマンドバーが生成されているか（表示オン/オフとは別）。
        toolbar: bool,
        /// コマンドバーの表示設定（#1505）。帯が生きていてもオフなら巡回に載らない。
        show_toolbar: bool,
        /// ツリービューが生成されているか（表示オン/オフとは別）。
        tree_view: bool,
        /// ツリーの表示設定。ビューが生きていてもオフなら巡回に載らない。
        show_tree: bool,
        panes: usize,
    }

    #[allow(clippy::fn_params_excessive_bools)]
    const fn screen(
        address_bar: bool,
        toolbar: bool,
        show_toolbar: bool,
        tree_view: bool,
        show_tree: bool,
        panes: usize,
    ) -> OnScreen {
        OnScreen {
            address_bar,
            toolbar,
            show_toolbar,
            tree_view,
            show_tree,
            panes,
        }
    }

    /// フォーカスのある `HWND` から現在地を引く（#827 / #1532）。ここを取り違えると、巡回の表が
    /// どれだけ正しくても行き先が 1 つずれる。
    #[test]
    fn the_focused_window_resolves_to_its_stop() {
        use crate::presentation::keyboard::handlers::test_support::test_hwnd;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };
        use crate::tests::mocks::{MockAddressBar, MockListView, MockToolbar, MockTreeView};

        let (address, bar, tree, list0, list1, stranger) = (
            test_hwnd(1),
            test_hwnd(2),
            test_hwnd(3),
            test_hwnd(4),
            test_hwnd(5),
            test_hwnd(9),
        );

        let mut state = create_test_state();
        push_second_pane(&mut state);

        let mut address_bar = MockAddressBar::new();
        address_bar.handle = address;
        state.ui.ui_components.address_bar = Some(Box::new(address_bar));

        let mut toolbar = MockToolbar::new();
        toolbar.handle = bar;
        state.ui.ui_components.toolbar = Some(Box::new(toolbar));

        let mut tree_view = MockTreeView::new(Vec::new());
        tree_view.handle = tree;
        state.ui.tree_view_state.view = Some(Box::new(tree_view));

        for (index, handle) in [list0, list1].into_iter().enumerate() {
            let mut lv = MockListView::new();
            lv.handle = handle;
            state.ui.pane_manager.panes[index]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));
        }

        let cases: &[(windows::Win32::Foundation::HWND, Option<TabStop>, &str)] = &[
            (address, Some(TabStop::AddressBar), "アドレスバー"),
            (bar, Some(TabStop::CommandBar), "コマンドバー"),
            (tree, Some(TabStop::Tree), "ツリー"),
            (list0, Some(TabStop::Pane(0)), "左ペインの一覧"),
            (list1, Some(TabStop::Pane(1)), "右ペインの一覧"),
            (stranger, None, "巡回に居ないコントロール"),
            (
                windows::Win32::Foundation::HWND(std::ptr::null_mut()),
                None,
                "フォーカス無し",
            ),
        ];
        for &(focus, expected, why) in cases {
            assert_eq!(
                KeyboardHandler::current_tab_stop(&state, focus),
                expected,
                "{why}"
            );
        }
    }

    /// コマンドバーへの移動は帯そのものへ `set_focus`（#827）。どのボタンを指すかは
    /// `WM_SETFOCUS` を受けた帯自身が決めるので、ここが呼ばれることが到達の全て。
    #[test]
    fn moving_to_the_command_bar_focuses_the_bar_itself() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockToolbar;

        let mut state = create_test_state();
        let toolbar = MockToolbar::new();
        let focus_calls = toolbar.focus_calls.clone();
        state.ui.ui_components.toolbar = Some(Box::new(toolbar));

        KeyboardHandler::focus_tab_stop(
            &mut state,
            windows::Win32::Foundation::HWND(std::ptr::null_mut()),
            TabStop::CommandBar,
        );

        assert_eq!(*focus_calls.lock().unwrap(), 1);
    }

    #[test]
    fn empty_body_cloud_scheme_survives_trim() {
        // #773: 空ボディのクラウドスキームは `://` を潰さずそのまま維持する。
        assert_eq!(KeyboardHandler::normalize_address_input("box://"), "box://");
        assert_eq!(
            KeyboardHandler::normalize_address_input("gdrive://"),
            "gdrive://"
        );
        // 末尾スラッシュが複数でも `://` を割らない。
        assert_eq!(
            KeyboardHandler::normalize_address_input("box:///"),
            "box://"
        );
        assert_eq!(
            KeyboardHandler::normalize_address_input("gdrive:////"),
            "gdrive://"
        );
    }

    #[test]
    fn scheme_body_trailing_slash_trimmed() {
        // ボディ側の末尾スラッシュは従来どおり正規化される（`://` は温存）。
        assert_eq!(
            KeyboardHandler::normalize_address_input("box://0:Box/"),
            "box://0:Box"
        );
        assert_eq!(
            KeyboardHandler::normalize_address_input("gdrive://root:Google%20Drive//"),
            "gdrive://root:Google%20Drive"
        );
        // 末尾スラッシュなしはそのまま。
        assert_eq!(
            KeyboardHandler::normalize_address_input("box://0:Box"),
            "box://0:Box"
        );
    }

    #[test]
    fn archive_root_url_survives_trim() {
        use crate::domain::virtual_path::VirtualPath;
        use std::path::PathBuf;

        // #1203: アーカイブルートの末尾 `/` は `!/` という階層境界の一部であり、
        // 削ると `!` が孤立してアーカイブファイル自身の物理パスへ落ちる。
        assert_eq!(
            KeyboardHandler::normalize_address_input("archive:///C:/work/src.zip!/"),
            "archive:///C:/work/src.zip!/"
        );
        // ネストアーカイブのルートも同じ。
        assert_eq!(
            KeyboardHandler::normalize_address_input(
                "archive:///C:/work/outer.zip!/dir/inner.zip!/"
            ),
            "archive:///C:/work/outer.zip!/dir/inner.zip!/"
        );
        // サブディレクトリ形は従来どおり末尾スラッシュを削る（元から正常だった側の非回帰）。
        assert_eq!(
            KeyboardHandler::normalize_address_input("archive:///C:/work/src.zip!/docs/"),
            "archive:///C:/work/src.zip!/docs"
        );
        // 境界の保持は `archive://` 限定。他スキームの `!` はただの名前の一部なので、
        // 末尾スラッシュは従来どおり全除去する（PR#1208 レビュー指摘 P2）。
        assert_eq!(
            KeyboardHandler::normalize_address_input("sftp://user@host/dir!/"),
            "sftp://user@host/dir!"
        );
        assert_eq!(
            KeyboardHandler::normalize_address_input("davs://user@host/dir!//"),
            "davs://user@host/dir!"
        );

        // 正規 URL（`to_input_default()` が書き出す形）を貼り付けて Enter を押したとき、
        // その場所へ戻れること。ルート・サブディレクトリのどちらも同じ規則で往復する。
        // （編集モードの初期値そのものは `address_bar_path()` の人間可読パスであり、
        //   正規 URL ではない ＝ `StatusUiController::refresh_address_drive_bar` で実測）
        for internal in ["", "docs", r"docs\api"] {
            let here = VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
                internal_path: PathBuf::from(internal),
            };
            let typed = KeyboardHandler::normalize_address_input(&here.to_input_default());
            assert_eq!(
                VirtualPath::from_string(&typed),
                here,
                "アドレスバー往復で居場所が変わった: internal={:?}",
                internal
            );
        }
    }

    #[test]
    fn local_and_unc_paths_unchanged() {
        // ローカルパス: 末尾スラッシュ全除去は従来どおり。
        assert_eq!(
            KeyboardHandler::normalize_address_input("C:/Users/"),
            "C:/Users"
        );
        // 単独ドライブレターは `C:\` へ補完。
        assert_eq!(KeyboardHandler::normalize_address_input("C"), "C:\\");
        assert_eq!(KeyboardHandler::normalize_address_input("c:"), "C:\\");
        // UNC（forward slash）はスキーム扱いされず末尾スラッシュ除去のみ。
        assert_eq!(
            KeyboardHandler::normalize_address_input("//server/share/"),
            "//server/share"
        );
        // バックスラッシュ末尾はスラッシュ除去対象外でそのまま。
        assert_eq!(
            KeyboardHandler::normalize_address_input("C:\\Users\\"),
            "C:\\Users\\"
        );
    }

    #[test]
    fn scheme_prefix_end_detects_only_valid_schemes() {
        assert_eq!(KeyboardHandler::scheme_prefix_end("box://"), Some(6));
        assert_eq!(KeyboardHandler::scheme_prefix_end("gdrive://x"), Some(9));
        assert_eq!(
            KeyboardHandler::scheme_prefix_end("https://host/a"),
            Some(8)
        );
        // スキーム区切りなし・先頭が非英字・区切りが単独スラッシュは非該当。
        assert_eq!(KeyboardHandler::scheme_prefix_end("C:/Users"), None);
        assert_eq!(KeyboardHandler::scheme_prefix_end("//server/share"), None);
        assert_eq!(KeyboardHandler::scheme_prefix_end("://nohost"), None);
        // ドライブレター + 二重スラッシュは 1 文字スキームではなく物理パス（#1302）。
        // ここを URL 扱いにすると、同じ規則を共有する解決側（`UnsupportedSchemeProvider`）が
        // `C://Windows` を「未対応スキーム `C://`」として弾く。
        assert_eq!(KeyboardHandler::scheme_prefix_end("C://Windows"), None);
        assert_eq!(KeyboardHandler::scheme_prefix_end("c://"), None);
    }

    /// #1302: ドライブレターは URL 分岐へ入らず、ドライブレター補完側で処理される。
    ///
    /// スキーム判定を domain の `url_scheme` へ寄せた際に、1 文字スキームを除いたことで
    /// `C://` がこちらへ回るようになった（従来は `C://` のまま返っていた）。
    #[test]
    fn drive_letter_with_double_slash_takes_the_drive_letter_branch() {
        assert_eq!(KeyboardHandler::normalize_address_input("C://"), "C:\\");
        assert_eq!(
            KeyboardHandler::normalize_address_input("C://Windows"),
            "C://Windows"
        );
    }

    /// #1538: 打鍵即実行の判定は**正規化のあと**に来るので、1 文字のエイリアスはドライブ
    /// レター補完に負ける（パス優先）。
    ///
    /// 判定を正規化の手前へ動かすと `n` が `N:\` になる前にエイリアスとして食われ、ドライブ
    /// レターを打つ従来の操作が外部プロセス起動へ化ける。順序そのものをここで固定する。
    #[test]
    fn a_single_letter_alias_loses_to_the_drive_letter() {
        use crate::domain::config::{AppConfig, UserCommandConfig};
        use crate::presentation::command_registry::user_entries;

        let config = || AppConfig {
            user_commands: Some(vec![
                UserCommandConfig {
                    name: Some("エディター".to_string()),
                    alias: Some("n".to_string()),
                    program: Some("notepad.exe".to_string()),
                    ..Default::default()
                },
                UserCommandConfig {
                    name: Some("メモ".to_string()),
                    alias: Some("np".to_string()),
                    program: Some("notepad.exe".to_string()),
                    ..Default::default()
                },
            ]),
            ..Default::default()
        };

        // 実際の呼び出し順（`handle_return_key`）と同じ：正規化 → 判定。
        let typed = |raw: &str| {
            user_entries::address_input_command(
                &KeyboardHandler::normalize_address_input(raw),
                config,
            )
            .map(|e| e.alias)
        };

        assert_eq!(typed("n"), None, "`n` がドライブレターより先に食われている");
        assert_eq!(typed("N"), None);
        // 前後に空白があってもドライブレター補完が先に効く（`normalize_drive_letter_input` は
        // 長さを測る前に `trim` する）。判定側が空白を落とすかどうかに関わらず成り立つ。
        assert_eq!(KeyboardHandler::normalize_address_input("n "), "N:\\");
        assert_eq!(typed("n "), None);
        assert_eq!(typed(" n"), None);
        // 2 文字以上は補完の対象外なのでエイリアスとして通る。
        assert_eq!(typed("np"), Some("np".to_string()));
    }

    /// 移動先（Goto）ダイアログで**現在地の子の名前として `join` してよい入力**の線引き
    /// （#1892）。
    ///
    /// スキーム付き URL を相対名と読むと、絶対 URL が現在地の下の項目名になり
    /// （`…/home/folder1/https%3A%2F%2F…`）、現在地の FS が「見つかりません」を返す。
    /// アドレスバー・argv は同じ入力を「この URL は開けません」で止めるので、**入口によって
    /// 答えが違う**という形で表に出た。
    #[test]
    fn a_scheme_url_is_not_a_relative_child_name() {
        // 相対名。`..` と子フォルダー名の直接入力がこの分岐の本来の目的で、ここは残す。
        for input in ["docs", "..", r"sub\dir", "sub/dir", "my folder", "."] {
            assert!(
                KeyboardHandler::is_relative_name_input(input),
                "相対名は現在地からの `join` を続けること: {input}"
            );
        }

        // スキーム付き URL。`from_string` がどれも `Physical` へ落とす＝この分岐に届く綴りで、
        // 落ちる先はルーターの未対応判定（`UnsupportedUrl` / `UnsupportedScheme`）になる。
        for input in [
            "https://www.dropbox.com/login",
            // `/scl/` の下でも `fi` / `fo` 以外は共有リンクではない（Paper など）。
            "https://www.dropbox.com/scl/pr/abc123/paper",
            "https://example.com/docs",
            "foo://bar",
            "ms-excel://ofe/open",
        ] {
            assert!(
                !KeyboardHandler::is_relative_name_input(input),
                "スキーム付き URL を子の名前として `join` しないこと: {input}"
            );
            assert!(
                matches!(
                    crate::domain::virtual_path::VirtualPath::from_string(input),
                    crate::domain::virtual_path::VirtualPath::Physical(_)
                ),
                "`Physical` のままルーターの未対応判定へ届く綴りであること: {input}"
            );
        }

        // 疑似ルート（`home://` / `cloud://` …）も `Physical` に載るスキーム付き URL なので、
        // 同じ穴に落ちていた——**対応している場所なのに**現在地の下の項目名として `join` され、
        // そこへは行けなかった。切り方を `url_scheme` へ寄せると、こちらはルーターの疑似ルート
        // プロバイダーへ届いて実際に開く側へ回る。
        for input in [
            "home://",
            "cloud://",
            "drives://",
            "pinned://",
            "onedrive-root://",
        ] {
            assert!(
                !KeyboardHandler::is_relative_name_input(input),
                "疑似ルートを子の名前として `join` しないこと: {input}"
            );
            assert!(
                crate::domain::virtual_path::is_pseudo_root_path(std::path::Path::new(input)),
                "疑似ルートとして扱われる綴りであること: {input}"
            );
        }

        // 絶対パス。従来どおり `join` しない側。二重スラッシュのドライブレター（`C://Windows`）
        // は `url_scheme` が 1 文字スキームを除くので URL ではなく、絶対パスとしてここに並ぶ。
        for input in [r"C:\Users", r"\\srv\share", "C://Windows"] {
            assert!(
                !KeyboardHandler::is_relative_name_input(input),
                "絶対パスは `join` しないこと: {input}"
            );
        }

        // サーバーだけの UNC（#1489）。`is_relative()` は真を返すが、現在地の子の名前ではなく
        // サーバーの共有一覧そのもの。`join` すると `C:\srv` や現在の共有の中の `srv` へ化ける。
        for input in [r"\\srv", r"\\srv\", "//srv"] {
            assert!(
                std::path::Path::new(input).is_relative(),
                "`\\\\HOST` は std では相対扱い（ゲートが要る根拠）: {input}"
            );
            assert!(
                !KeyboardHandler::is_relative_name_input(input),
                "サーバーだけの UNC を子の名前として `join` しないこと: {input}"
            );
            assert_eq!(
                crate::domain::virtual_path::VirtualPath::from_string(input).normalize(),
                crate::domain::virtual_path::VirtualPath::Physical(std::path::PathBuf::from(
                    r"\\srv"
                )),
                "ダイアログの入力解決はサーバーの場所へ着く: {input}"
            );
        }

        // 上の URL 行が**何を防いでいるか**の実測。`Path::is_relative()` は Windows では
        // 「ドライブレターでも UNC でもない」しか言わないので、スキーム付き URL に **true** を
        // 返す。`url_scheme` のゲートを外すとこの真値がそのまま `join` へ流れる——つまり
        // ゲートを消せば上の URL 行が落ちる。
        for input in ["https://www.dropbox.com/login", "foo://bar", "home://"] {
            assert!(
                std::path::Path::new(input).is_relative(),
                "`is_relative()` 単独では URL と相対名を区別できない（ゲートが要る根拠）: {input}"
            );
        }
    }

    /// 移動先（Goto）ダイアログで、**前後に空白の付いた URL** が #1892 のゲートを素通りしない
    /// こと（#1894）。
    ///
    /// 順序は本番（`open_goto`）と同じ「正規化 → 判定」で測る。`normalize_goto_input` が
    /// 空白を落とさないと `url_scheme(" https://…")` が `None` を返し、絶対 URL が現在地の子の
    /// 名前として `join` される——落ちる先は「無効なファイル名です」で、入力が URL だったことに
    /// 触れない。
    #[test]
    fn a_url_padded_with_whitespace_is_not_a_relative_child_name() {
        let goto = |raw: &str| KeyboardHandler::normalize_goto_input(raw);

        // 空白・タブ・全角空白のどれで囲まれても URL は URL（`str::trim` はいずれも落とす）。
        for raw in [
            " https://www.dropbox.com/login",
            "https://www.dropbox.com/login ",
            "  https://www.dropbox.com/login  ",
            "\thttps://www.dropbox.com/login\t",
            "　https://www.dropbox.com/login　",
        ] {
            let normalized = goto(raw);
            assert_eq!(
                normalized, "https://www.dropbox.com/login",
                "エラー文言に空白が載らないよう綴りごと揃えること: {raw:?}"
            );
            assert!(
                !KeyboardHandler::is_relative_name_input(&normalized),
                "空白の付いた URL を子の名前として `join` しないこと: {raw:?}"
            );
        }

        // 疑似ルートも同じ穴に落ちていた——**対応している場所なのに**開けなかった側。
        for raw in [" home://", "home:// ", "　cloud://", "\tdrives://"] {
            let normalized = goto(raw);
            assert!(
                crate::domain::virtual_path::is_pseudo_root_path(std::path::Path::new(&normalized)),
                "疑似ルートとして扱われる綴りへ揃えること: {raw:?} -> {normalized:?}"
            );
            assert!(
                !KeyboardHandler::is_relative_name_input(&normalized),
                "疑似ルートを子の名前として `join` しないこと: {raw:?}"
            );
        }

        // 絶対パスも同型の穴だった。先頭に空白があると `is_relative()` が真を返す。
        for raw in [r"  C:\Users", r" \\srv\share"] {
            assert!(
                std::path::Path::new(raw).is_relative(),
                "空白付きの絶対パスは `is_relative()` が真になる（穴の根拠）: {raw:?}"
            );
            assert!(
                !KeyboardHandler::is_relative_name_input(&goto(raw)),
                "空白付きの絶対パスを子の名前として `join` しないこと: {raw:?}"
            );
        }

        // 空白を落としても相対名の `join` は残る（この分岐の本来の目的）。名前の**途中**の空白は
        // 落ちない。
        for raw in ["docs", "..", " my folder ", "sub/dir"] {
            assert!(
                KeyboardHandler::is_relative_name_input(&goto(raw)),
                "相対名は現在地からの `join` を続けること: {raw:?}"
            );
        }
        assert_eq!(goto(" my folder "), "my folder");

        // ドライブレター補完は空白の有無に関わらず効く（従来どおり）。
        assert_eq!(goto(" c "), "C:\\");
        assert_eq!(goto(" c: "), "C:\\");
    }

    /// アドレスバーでも同じ入力が壊れないこと（#1894）。
    ///
    /// Goto の「`join` される」とは**壊れ方が違う**。先頭に空白があると `scheme_prefix_end` が
    /// スキームを見つけられず、スキーム用の分岐（ボディからだけ末尾 `/` を削る）を通らずに
    /// `raw.trim_end_matches('/')` へ落ちる——`" home://"` が `" home:"` になり、綴りそのものが
    /// 失われる。
    #[test]
    fn address_bar_keeps_the_scheme_of_a_url_padded_with_whitespace() {
        // 本番（`handle_return_key`）が場所の解決に使うのは `address_bar_inputs` の 2 番目。
        let located = |raw: &str| KeyboardHandler::address_bar_inputs(raw).1;

        assert_eq!(located(" home://"), "home://");
        assert_eq!(located("  cloud://  "), "cloud://");
        assert_eq!(located(" box://0:Box/"), "box://0:Box");
        assert_eq!(
            located(" https://www.dropbox.com/login "),
            "https://www.dropbox.com/login"
        );
        // 空白を落とさないとスキームの分岐へ入れず、末尾 `//` まで削られる（穴の実測）。
        assert_eq!(
            KeyboardHandler::normalize_address_input(" home://"),
            " home:",
            "整えない側の壊れ方（この行が変わったら上の期待値も見直す）"
        );

        // 空白は落とすが、`archive://` の階層境界 `!/` は従来どおり守られる。
        assert_eq!(
            located(" archive:///C:/work/src.zip!/ "),
            "archive:///C:/work/src.zip!/"
        );
    }

    /// 空白落としは**エイリアスの打鍵即実行（#1538）より後**に当たること。
    ///
    /// 判定が見るのは `address_bar_inputs` の 1 番目＝**未整形**の正規化結果。ここへ空白落としを
    /// 足すと `np ` が語形に入り、**外部プロセス起動の分岐が空白の有無で広がる**。
    #[test]
    fn trimming_a_location_does_not_widen_the_alias_gate() {
        use crate::domain::config::{AppConfig, UserCommandConfig};
        use crate::presentation::command_registry::user_entries;

        let config = || AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("メモ".to_string()),
                alias: Some("np".to_string()),
                program: Some("notepad.exe".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        // 門が見る値は本番（`handle_return_key`）と同じ `address_bar_inputs` の 1 番目。
        let typed = |raw: &str| {
            user_entries::address_input_command(&KeyboardHandler::address_bar_inputs(raw).0, config)
                .map(|e| e.alias)
        };

        assert_eq!(typed("np"), Some("np".to_string()));
        for raw in ["np ", " np", "  np  ", "\tnp", "　np"] {
            assert_eq!(
                typed(raw),
                None,
                "空白付きは語ではなくパスとして扱うこと（空白落としを門の手前へ動かすと落ちる）: {raw:?}"
            );
        }
        // 場所として解決する側（2 番目）は空白を落とすので語形に入る＝**2 つを分けていること
        // だけ**が門を守っている。片方に寄せるとこの assert のどちらかが落ちる。
        assert_eq!(
            user_entries::address_input_command(
                &KeyboardHandler::address_bar_inputs("  np  ").1,
                config,
            )
            .map(|e| e.alias),
            Some("np".to_string())
        );
    }

    /// Omnibar のどのモード中でも `Esc` はそのモードを畳んでパンくずへ戻し、消費する
    /// （`Some(LRESULT(0))`）——終了確認へは進まない（#2225）。
    ///
    /// 対応表は `OmnibarController::fold_current_mode` の 1 か所で、ここが見張るのは
    /// **`Esc` がその表を通ること**。`Esc` 側にモードごとの `if` を並べる形へ戻して 1 つ落とす
    /// （#1392 で `Tabs` を落とした型）と、その起点の行が赤くなる。モードの**追加**を捕まえるのは
    /// この配列ではなく、下のループの網羅 `match`（新しい腕を書かないと通らない）。
    /// Breadcrumb 起点は終了確認の投函へ進む側なので表に載せない。
    #[test]
    fn escape_folds_the_current_omnibar_mode_without_asking_to_exit() {
        use crate::presentation::components::omnibar::OmnibarMode;
        use crate::presentation::windows::window_state::OmnibarController;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::{MockAddressBar, MockListView};
        use windows::Win32::Foundation::{HWND, LRESULT};
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

        let modes = [
            OmnibarMode::Edit,
            OmnibarMode::Filter,
            OmnibarMode::TreeFilter,
            OmnibarMode::Command,
            OmnibarMode::Search,
            OmnibarMode::Mark,
            OmnibarMode::Tabs,
            OmnibarMode::Go,
        ];
        let mut failures = Vec::new();
        for from in modes {
            let mut state = create_test_state();
            state.ui.ui_components.address_bar = Some(Box::new(MockAddressBar::new()));
            state.ui.pane_manager.panes[0].active_tab_mut().list_view =
                Some(Box::new(MockListView::new()));
            let window = HWND::default();
            match from {
                OmnibarMode::Edit => OmnibarController::activate_edit(&mut state, window),
                OmnibarMode::Filter => OmnibarController::activate(&mut state, window),
                OmnibarMode::TreeFilter => {
                    OmnibarController::activate_tree_filter(&mut state, window)
                }
                OmnibarMode::Command => OmnibarController::activate_command(&mut state, window),
                OmnibarMode::Search => OmnibarController::activate_search(&mut state, window),
                OmnibarMode::Mark => OmnibarController::activate_mark(&mut state, window),
                OmnibarMode::Tabs => OmnibarController::activate_tabs(&mut state, window),
                OmnibarMode::Go => OmnibarController::activate_go(&mut state, window),
                OmnibarMode::Breadcrumb => unreachable!("表に載せない"),
            }
            assert_eq!(
                state.ui.ui_components.omnibar_mode, from,
                "前提: {from:?} へ入った"
            );

            let consumed =
                KeyboardHandler::handle_navigation(&mut state, window, VK_ESCAPE.0, false);

            let mode = state.ui.ui_components.omnibar_mode;
            if consumed != Some(LRESULT(0)) || mode != OmnibarMode::Breadcrumb {
                failures.push(format!("{from:?}: consumed={consumed:?} mode={mode:?}"));
            }
        }
        assert!(
            failures.is_empty(),
            "Esc の取りこぼし:\n{}",
            failures.join("\n")
        );
    }

    /// 保持フィルター（#1347）: モードを経ない（一覧にフォーカスがある）`Esc` は保持を解除して
    /// 消費する。`fold_current_mode` が畳む相手を持たない（Breadcrumb）ときの Esc で保持が
    /// 外れることを見る——`release_held_filter` を呼ばない実装へ戻すと `held_filter` が残って
    /// 落ちる。終了確認の投函も `Some(LRESULT(0))` を返すので、戻り値だけでは「終了確認へ
    /// 進まない」ことは区別できない（戻り値の assert は消費されたことの確認に留まる）。
    #[test]
    fn escape_releases_a_held_filter_without_asking_to_exit() {
        use crate::presentation::components::omnibar::OmnibarMode;
        use crate::presentation::components::specs::AddressBarOperation;
        use crate::presentation::windows::window_state::OmnibarController;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::{MockAddressBar, MockListView};
        use windows::Win32::Foundation::{HWND, LRESULT};
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

        let mut state = create_test_state();
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(MockListView::new()));
        let window = HWND::default();
        OmnibarController::activate(&mut state, window);
        // 照合語 "a" を打ってから保持し、モードをパンくずへ畳む（Shift+Enter 相当）。
        address_bar.set_path("a");
        OmnibarController::on_query_changed(&mut state);
        OmnibarController::hold_current_query(&mut state, window);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .as_deref(),
            Some("a"),
            "前提: 保持されている"
        );

        let consumed = KeyboardHandler::handle_navigation(&mut state, window, VK_ESCAPE.0, false);

        assert_eq!(
            consumed,
            Some(LRESULT(0)),
            "保持解除の分岐で消費し、終了確認の投函まで進まないこと"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .is_none(),
            "保持は解除される"
        );
    }

    /// 文字を変えない Enter は、控えた場所（#2420）へ戻ること。表示名「デスクトップ」を
    /// `from_string` へ通すと相対物理パスになり「パスが見つかりません」になる。
    /// `address_input_target` の判定が `from_string` 直通へ戻ると落ちる。`handle_return_key` 側の
    /// 配線（呼び出し・`raw_path` と `path_str` の渡し分け）は `GetFocus` に依存するため
    /// ここでは検査しておらず、実機検証が見る。
    #[test]
    fn address_input_target_uses_origin_when_text_is_unchanged() {
        let shell = VirtualPath::from_string("shell:Desktop");
        let origin = ("デスクトップ".to_string(), shell.clone());

        let got =
            KeyboardHandler::address_input_target("デスクトップ", Some(&origin), "デスクトップ");

        assert_eq!(got, shell);
    }

    /// 1 文字でも編集されたら手入力として `from_string` で解釈すること（控えに引きずられない）。
    /// origin が無い場合も同じ。控えを無条件に使うと、打ち直した `C:\Windows` へ移動できなくなる。
    #[test]
    fn address_input_target_parses_edited_text() {
        let origin = (
            "デスクトップ".to_string(),
            VirtualPath::from_string("shell:Desktop"),
        );

        for raw in ["デスクトップ2", r"C:\Windows"] {
            assert_eq!(
                KeyboardHandler::address_input_target(raw, Some(&origin), raw),
                VirtualPath::from_string(raw),
                "{raw}"
            );
        }
        assert_eq!(
            KeyboardHandler::address_input_target(r"C:\Windows", None, r"C:\Windows"),
            VirtualPath::from_string(r"C:\Windows")
        );
    }

    /// 未変更の判定（エイリアス判定の除外にも使う）は控えとの完全一致だけで、控えが無ければ偽。
    /// 未変更の Enter をエイリアス起動から外す条件が緩む（前方一致・空白無視）・反転すると落ちる。
    #[test]
    fn unchanged_address_text_is_an_exact_match_with_the_origin() {
        let origin = ("hr".to_string(), VirtualPath::from_string("shell:Desktop"));

        assert!(KeyboardHandler::is_unchanged_address_text(
            "hr",
            Some(&origin)
        ));
        for raw in ["hr2", "h", " hr", "HR"] {
            assert!(
                !KeyboardHandler::is_unchanged_address_text(raw, Some(&origin)),
                "{raw:?}"
            );
        }
        assert!(!KeyboardHandler::is_unchanged_address_text("hr", None));
    }

    /// フォルダーエイリアス（#1461）の供給元。登録 1 件（`proj` → `C:\p`）とホームだけ。
    struct AliasFake;

    impl crate::application::location_alias::AliasSources for AliasFake {
        fn registered(&self) -> Vec<crate::domain::config::RegisteredFolder> {
            let mut folder = crate::domain::config::RegisteredFolder::new(r"C:\p".to_string());
            folder.alias = Some("proj".to_string());
            vec![folder]
        }
        fn builtin(
            &self,
            folder: crate::application::location_alias::BuiltinFolder,
        ) -> Option<String> {
            (folder == crate::application::location_alias::BuiltinFolder::Home)
                .then(|| r"C:\Users\u".to_string())
        }
        fn volumes(&self) -> Vec<crate::application::location_alias::Volume> {
            Vec::new()
        }
    }

    /// アドレス欄は**場所として解決する側**（`address_bar_inputs` の 2 番目）を展開に渡す。
    /// 空白と末尾 `/` を落とした後なので、`" /proj/ "` も登録先へ届く。
    #[test]
    fn address_bar_expands_folder_alias_after_normalizing() {
        let expanded = |raw: &str| {
            KeyboardHandler::expand_location_alias(
                &KeyboardHandler::address_bar_inputs(raw).1,
                &AliasFake,
            )
            .unwrap()
        };
        assert_eq!(expanded("/proj"), r"C:\p");
        assert_eq!(expanded(" /proj/ "), r"C:\p");
        assert_eq!(expanded("/PROJ/sub"), r"C:\p\sub");
        assert_eq!(expanded(r"~\Documents"), r"C:\Users\u\Documents");
        // エイリアスでなければ入力のまま（従来の解釈へ落ちる）。UNC は候補にならない。
        assert_eq!(expanded("/nope"), "/nope");
        assert_eq!(expanded("//srv/share"), "//srv/share");
        assert_eq!(expanded(r"\\srv\share"), r"\\srv\share");
        assert_eq!(expanded("c"), "C:\\");
    }

    /// 移動先ダイアログでは、展開結果が絶対の場所になり相対名の `join` に落ちないこと。
    /// 一致しない `/foo` は従来どおり相対扱い（＝現在のドライブのルート相対）のまま。
    #[test]
    fn goto_expanded_alias_is_not_joined_as_a_child_name() {
        let goto = |raw: &str| {
            KeyboardHandler::expand_location_alias(
                &KeyboardHandler::normalize_goto_input(raw),
                &AliasFake,
            )
            .unwrap()
        };
        let target = goto(r" /proj\sub ");
        assert_eq!(target, r"C:\p\sub");
        assert!(!KeyboardHandler::is_relative_name_input(&target));
        let target = goto("~");
        assert!(!KeyboardHandler::is_relative_name_input(&target));

        let untouched = goto("/foo");
        assert_eq!(untouched, "/foo");
        assert!(KeyboardHandler::is_relative_name_input(&untouched));
    }
}
