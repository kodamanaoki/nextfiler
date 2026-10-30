use nextfiler::application::auth_service::AuthService;
use nextfiler::application::auth_services::AuthServices;
use nextfiler::application::history_manager::HistoryManager;
use nextfiler::application::registered_folder_manager::RegisteredFolderManager;
use nextfiler::domain::auth::ServiceType;
use nextfiler::domain::config::ConfigStore;
use nextfiler::infrastructure;
use nextfiler::infrastructure::auth::dpapi_token_storage::{
    DpapiTokenStorage, STORAGE_KEY_BOX, STORAGE_KEY_DROPBOX, STORAGE_KEY_GOOGLE_DRIVE,
    STORAGE_KEY_MICROSOFT_BUSINESS, STORAGE_KEY_ONEDRIVE_PERSONAL, STORAGE_KEY_PCLOUD,
};
use nextfiler::infrastructure::auth::oauth_token_provider::OAuthTokenProvider;
use nextfiler::infrastructure::config_repository::ConfigRepository;
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;
use nextfiler::presentation::windows::main_window::MainWindow;
use std::sync::Arc;

mod logging;

/// `OAuthTokenProvider` + `DpapiTokenStorage` + `AuthConfig` の 3 点セットで
/// `AuthService` を構築する。5 系統のクラウド認証で共通の生成手順を 1 箇所に集約する
/// （`AuthConfig` の組み立てと GD/Box の secret 移行は各サービス固有なので呼び出し側に残す）。
fn make_auth_service(
    storage_key: &str,
    config: nextfiler::domain::auth::AuthConfig,
) -> Arc<AuthService> {
    Arc::new(AuthService::new(
        Arc::new(OAuthTokenProvider::new()),
        Arc::new(DpapiTokenStorage::with_key(storage_key)),
        config,
    ))
}

/// 既存インスタンスへの要求転送に失敗したことをユーザーへ可視化する（#487 P2 再レビュー）。
/// 第 2 インスタンスはウィンドウを持たないため、モーダルの `MessageBox` で通知する。
/// i18n 初期化後に呼ぶこと（呼び出し箇所は single-instance 判定前に i18n を初期化済み）。
fn show_forward_error() {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::HSTRING;
    let title = nextfiler::fl!("ipc-forward-failed-title");
    let message = nextfiler::fl!("ipc-forward-failed-message");
    // SAFETY: 有効な NUL 終端ワイド文字列を渡す。hwnd なしのアプリケーションモーダル。
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(message),
            &HSTRING::from(title),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    logging::init()?;

    // 設定と i18n を先に初期化する。単一インスタンスの転送失敗時に i18n 化したエラー
    // ダイアログを出すため、single-instance 判定より前に済ませておく (#487 P2)。
    // 設定・タグの置き場所は `app_paths` が単一ソース（#1317）。実行ファイルの隣という規約を
    // ファイルごとに書き下すと、片方だけ別の場所を読む食い違いが生まれる。
    let config_path = infrastructure::app_paths::config_file();
    let config_repo = ConfigRepository::new(&config_path);
    // 起動時の読み込みだけは失敗も受け取る（#1290）。設定全体が既定へ落ちたことは warn ログ
    // 1 行では利用者に届かず、「書いたのに効かない」が実装のバグと区別できないため。
    // 原本の退避はファイルを書き換えるので、single-instance の判定が済むまで行わない（後述）。
    let (mut config, config_load_failure) = config_repo.load_reporting();
    // 既定キーバインドの配列差（#1529）。未確定なら実際の配列を判定して埋め、以後は保存値に
    // 従う（キーボードを差し替えても書き換えない）。束縛表の確定より前に埋める必要があるが、
    // 保存はファイルを書き換えるので single-instance の判定と原本の退避より後——下の
    // `zip_filename_encoding` と同じ場所で行う（#1290）。
    let keyboard_layout_detected = infrastructure::keyboard_layout::fill_if_missing(&mut config);
    // キーバインディングのカスタマイズ（#41）を反映する。config の `[keybindings]` を
    // 既定表へ重ねた実効束縛表を確定する（不正エントリは warn してフォールバック）。
    nextfiler::presentation::keyboard::binding::init_from_config(&config);
    // 自然順ソート（#1357）を反映する。一覧・ツリーのモデルは構築時にこのフラグを読んで
    // 名前の照合キーを作るので、最初のモデルが作られるより前に確定させる必要がある。
    nextfiler::application::name_sort::set_natural_sort_enabled(config.natural_sort_enabled());
    // 常時オートフィット（#1829）を反映する。一覧ビューは生成時にこのフラグを配られるのではなく
    // 合わせ直すたびに読むので、最初のフォルダーが開くより前に確定していれば足りる。
    nextfiler::presentation::itemviews::item_list_view::set_auto_fit_columns_enabled(
        config.auto_fit_columns_enabled(),
    );
    // 列の自動非表示（#1422）を反映する。ビューは幅を測り直すたびにこのフラグを読む。
    nextfiler::presentation::itemviews::item_list_view::set_auto_hide_columns_enabled(
        config.auto_hide_columns_enabled(),
    );
    infrastructure::i18n::init(config.language.clone())?;

    // シングルインスタンス判定 + 外部連携 IPC (#487)。
    // 起動引数（フォルダー/ファイル）を IpcCommand へ分類し、名前付きパイプで最初のインスタンス
    // かどうかを判定する。既存インスタンスがあれば、そこへコマンドを送って自身は起動せず終了する。
    use nextfiler::infrastructure::single_instance;
    let ipc_pipe_name = single_instance::pipe_name();
    // argv の分類は到達性プローブを使うので、config を読んだこの時点で予算を張る（#1376）。
    infrastructure::network_reachability::set_timeout_ms(config.network_reachability_timeout_ms());
    let (startup_command, launch_switches) = single_instance::command_from_args();
    // 第 1 インスタンスならサーバーを保持する。単独起動へフォールバックするのは Undetermined
    // （既存インスタンスの有無が不明）のときだけ。Secondary（既存インスタンス確認済み）は
    // 2 つ目を起動しない（シングルインスタンス保証を守る, #487 P2 再レビュー）。
    let ipc_server: Option<single_instance::PipeServer> =
        match single_instance::acquire(&ipc_pipe_name) {
            single_instance::InstanceRole::Primary(server) => {
                log::info!("This is the primary NextFiler instance (pipe: {ipc_pipe_name})");
                Some(server)
            }
            single_instance::InstanceRole::Secondary => {
                // 既存インスタンスへ起動要求を転送する（send_command は内部で数回リトライ）。
                // `--tray` だけの起動（サインイン時の自動起動）は転送しない——既に動いている
                // 窓を前面へ引き出さない（#2191）。
                match single_instance::command_to_forward(startup_command, launch_switches) {
                    None => log::info!("Tray launch while an instance is running; exiting"),
                    Some(command) => {
                        match single_instance::send_command(&ipc_pipe_name, &command) {
                            Ok(()) => log::info!("Forwarded command to existing instance; exiting"),
                            Err(e) => {
                                // 既存インスタンスは確認済み。ここで単独起動すると 2 つ目が
                                // 立ち上がりシングルインスタンス保証を破るため、フォールバックは
                                // しない。要求失敗はダイアログで可視化して終了する。
                                log::error!("Failed to forward to existing instance: {e}");
                                show_forward_error();
                            }
                        }
                    }
                }
                // 成功・失敗どちらでも 2 つ目のインスタンスは起動しない。
                return Ok(());
            }
            single_instance::InstanceRole::Undetermined => {
                // 既存インスタンスの有無を確定できない。単独通常起動へフォールバックする。
                log::warn!("Could not determine existing instance; starting standalone");
                None
            }
        };

    // 設定を読めなかったなら、この後の save で原本が上書きされる前に退避する（#1290）。
    // 既定へ落ちた config はこの起動の途中（`zip_filename_encoding` の初期化など）で
    // 書き戻されるため、通知が出るころには原本がファイルからも消えている。
    //
    // **single-instance の判定より後**に置くこと。退避はファイルを書き換える操作で、
    // 判定前に行うと同時起動した全プロセスが同じ `.invalid` へ書く。先行プロセスが既定を
    // 保存した後に後発プロセスがコピーすると、保全したはずの原本を既定値で上書きしてから
    // Secondary と判って終了する（読み込み自体は i18n のために先行させる必要がある）。
    // Secondary はここへ到達せず（上で return 済み）、退避は Primary / 単独起動だけが行う。
    let config_backup_dir = config_repo
        .preserve_if_unreadable(config_load_failure)
        .and_then(|backup| {
            backup
                .parent()
                // 退避先の親が非 UTF-8 ならクリック先は持たせない（トーストの導線が無くなる
                // だけで、退避そのものは済んでいる）。相対パスなら `parent()` は空文字で、
                // 渡しても `ShellExecuteW` が失敗するだけなので同じく落とす。
                .and_then(|dir| dir.to_str())
                .filter(|dir| !dir.is_empty())
                .map(|dir| dir.to_string())
        });

    // reqwest を rustls-no-provider 構成にしているため、TLS 用の暗号 provider (ring) を
    // プロセス既定として起動時に登録しておく (登録前に Client を生成すると panic する)。
    infrastructure::http_client::ensure_crypto_provider();

    // ZIP ファイル名復号用のコードページ初期値を確定する。
    // 初回起動時はシステムの ANSI コードページ (`GetACP()`) を取得し、設定として保存する。
    // 以後は保存済みの値を使うため、閲覧者の OS ロケールに暗黙依存しない。
    let mut first_run_values_filled = keyboard_layout_detected;
    if config.zip_filename_encoding.is_none() {
        let acp = unsafe { windows::Win32::Globalization::GetACP() };
        config.zip_filename_encoding = Some(acp);
        first_run_values_filled = true;
    }
    // 初回に判定した値（`keyboard_layout` #1529 / `zip_filename_encoding`）をまとめて保存する。
    if first_run_values_filled && let Err(e) = config_repo.save(&config) {
        log::warn!(
            "Failed to persist initial keyboard_layout ({:?}) / zip_filename_encoding ({:?}) to config: {:?}",
            config.keyboard_layout,
            config.zip_filename_encoding,
            e
        );
    }

    // ダークモード対応: uxtheme.dll の非公開 API でアプリ全体のモードを設定する
    // (Win10 1903+ / Win11。APIが存在しない環境では何もしない)
    {
        use nextfiler::presentation::dark_mode::{self, app_mode};
        use nextfiler::presentation::theme::ThemeMode;
        let mode_str = config
            .theme
            .as_ref()
            .map(|t| t.mode.as_str())
            .unwrap_or("system");
        let preferred = match ThemeMode::from(mode_str) {
            ThemeMode::Dark => app_mode::FORCE_DARK,
            ThemeMode::Light => app_mode::FORCE_LIGHT,
            ThemeMode::System => app_mode::ALLOW_DARK,
        };
        dark_mode::set_preferred_app_mode(preferred);
    }

    // 初回起動時の初期化で常に `Some(_)` になるが、保険として UTF-8 にフォールバック。
    // この 1 つの値を**閲覧側（`ZipArchiveProvider`）と展開側（`LocalFileSystem`）の双方**へ
    // 配る。片方だけに配ると、同じ書庫で一覧の名前と展開されるファイル名が食い違う（#1283）。
    //
    // 書庫ごとの上書き（#1502）が入ったので、配るのは「1 つの値」ではなく**1 つの解決器**に
    // なった。上書きを預かる `ArchiveEncoding` をここで 1 つだけ作り、閲覧側・展開側・
    // 指定 UI の 3 者へ同じ `Arc` を渡す。
    let zip_code_page = config
        .zip_filename_encoding
        .unwrap_or(nextfiler::infrastructure::code_page::CP_UTF8);
    let archive_encoding =
        Arc::new(nextfiler::application::archive_encoding::ArchiveEncoding::new(zip_code_page));

    // 暗号化書庫の鍵も同じ形で配る（#1397）。閲覧側 provider と展開ジョブが同じ預かり所を
    // 見るので、展開のために 1 度入れた鍵でそのまま一覧もプレビューも読める。
    let archive_password =
        Arc::new(nextfiler::application::archive_password::ArchivePassword::new());

    let fs = Arc::new(LocalFileSystem::with_zip_encoding(archive_encoding.clone()));
    let shell_fs = Arc::new(
        nextfiler::infrastructure::shell_filesystem::ShellFileSystem::with_network_hosts(Arc::new(
            nextfiler::infrastructure::known_network_hosts::known_network_hosts,
        )),
    );
    let history_manager = Arc::new(HistoryManager::new());
    let registered_folder_manager = Arc::new(RegisteredFolderManager::new());

    // provider と生成器は**同じ預かり所から**組む（#1972）。別の `Arc` を渡してもコンパイルは
    // 通るので、組み立てる場所を 1 つにしてテストも同じ関数を通す。
    let (providers, factory) = nextfiler::infrastructure::archive_wiring::archive_wiring(
        archive_encoding.clone(),
        archive_password.clone(),
    );

    let config_store = Arc::new(config_repo);

    // Initialize Microsoft Business Authentication (SharePoint + OneDrive for Business 共通)
    // 両サービスは同一の Azure AD テナントで認証できるため、単一の AuthService を共有する
    let ms_business_config =
        nextfiler::domain::auth::AuthConfig::from_microsoft_business_config(&config.sharepoint);
    let ms_business_auth_service =
        make_auth_service(STORAGE_KEY_MICROSOFT_BUSINESS, ms_business_config);

    // Initialize OneDrive Personal Authentication (MSA は別テナント・別スコープのため独立)
    let odp_auth_config =
        nextfiler::domain::auth::AuthConfig::from_onedrive_personal_config(&config.onedrive);
    let odp_auth_service = make_auth_service(STORAGE_KEY_ONEDRIVE_PERSONAL, odp_auth_config);

    // Initialize Google Drive Authentication (Bring-your-own credentials)
    // client_id は config.toml、client_secret は DPAPI ストアから解決する。
    // 旧 config.toml に平文 secret が残っていれば DPAPI へ移行し、toml から除去する。
    let gd_client_id = config
        .google_drive
        .as_ref()
        .and_then(|c| c.client_id.clone());
    let gd_legacy_secret = config
        .google_drive
        .as_ref()
        .and_then(|c| c.client_secret.clone());
    let (gd_client_secret, gd_secret_migrated) =
        nextfiler::infrastructure::auth::dpapi_secret_store::resolve_or_migrate_google_drive_secret(
            gd_legacy_secret.as_deref(),
        );
    if gd_secret_migrated {
        // skip_serializing により再保存で平文 secret が toml から取り除かれる
        if let Some(gd) = config.google_drive.as_mut() {
            gd.client_secret = None;
        }
        if let Err(e) = config_store.save(&config) {
            log::warn!("Failed to persist Google Drive client_secret migration: {e:?}");
        } else {
            log::info!("Migrated Google Drive client_secret from config.toml to DPAPI store");
        }
    }
    let gd_auth_config =
        nextfiler::domain::auth::AuthConfig::for_google_drive(gd_client_id, gd_client_secret);
    let gd_auth_service = make_auth_service(STORAGE_KEY_GOOGLE_DRIVE, gd_auth_config);

    // Initialize Dropbox Authentication
    let db_auth_config = nextfiler::domain::auth::AuthConfig::from_dropbox_config(&config.dropbox);
    let db_auth_service = make_auth_service(STORAGE_KEY_DROPBOX, db_auth_config);

    // Initialize Box Authentication (Bring-your-own credentials)
    // Google Drive と同じく client_id は config.toml、client_secret は DPAPI ストアから
    // 解決する。旧 config.toml に平文 secret が残っていれば DPAPI へ移行し toml から除去する。
    let box_client_id = config
        .box_storage
        .as_ref()
        .and_then(|c| c.client_id.clone());
    let box_legacy_secret = config
        .box_storage
        .as_ref()
        .and_then(|c| c.client_secret.clone());
    let (box_client_secret, box_secret_migrated) =
        nextfiler::infrastructure::auth::dpapi_secret_store::resolve_or_migrate_box_secret(
            box_legacy_secret.as_deref(),
        );
    if box_secret_migrated {
        // skip_serializing により再保存で平文 secret が toml から取り除かれる
        if let Some(b) = config.box_storage.as_mut() {
            b.client_secret = None;
        }
        if let Err(e) = config_store.save(&config) {
            log::warn!("Failed to persist Box client_secret migration: {e:?}");
        } else {
            log::info!("Migrated Box client_secret from config.toml to DPAPI store");
        }
    }
    // 起動時の更新チェック（#803）を今回行うか決める。config で無効化でき、前回から 24 時間は
    // 再問い合わせしない。実際の問い合わせはウィンドウ生成後に背景スレッドで行うが、判定と
    // 「試みた時刻」の保存は `MainWindow` が `config_store.load()` する前に済ませる
    // （後から保存すると、ウィンドウ側が読んだ config と食い違い、次の保存で消える）。
    //
    // 時刻は問い合わせの成否ではなく「試みた」時点で記録する。オフラインやレート制限で
    // 失敗したときに毎回起動のたび再試行しないため。
    let update_check_due = {
        let now = chrono::Utc::now();
        let due = nextfiler::application::update_check_service::should_check(
            config.update_check_enabled(),
            config.update_check_last_checked(),
            now,
        );
        if due {
            config.set_update_check_last_checked(now.to_rfc3339());
            if let Err(e) = config_store.save(&config) {
                log::warn!("Failed to persist update_check.last_checked: {e:?}");
            }
        }
        due
    };

    let box_auth_config =
        nextfiler::domain::auth::AuthConfig::for_box(box_client_id, box_client_secret);
    let box_auth_service = make_auth_service(STORAGE_KEY_BOX, box_auth_config);

    // pCloud（#2534）。埋め込みの client_id とトークンフローで動くので設定は要らない。
    let pcloud_auth_service = make_auth_service(
        STORAGE_KEY_PCLOUD,
        nextfiler::domain::auth::AuthConfig::for_pcloud(),
    );

    // 全サービスの AuthService を ServiceType レジストリへ束ねる。以降、各層のコンストラクタは
    // このレジストリ 1 つを共有する（旧: 6 個の AuthService 引数を全層でバケツリレー）。
    // SharePoint と OneDrive for Business は同一インスタンスを 2 キーで共有登録する。
    let mut auth_services = AuthServices::new();
    auth_services.insert(ServiceType::SharePoint, ms_business_auth_service.clone());
    auth_services.insert(ServiceType::OneDriveBusiness, ms_business_auth_service);
    auth_services.insert(ServiceType::OneDrivePersonal, odp_auth_service);
    auth_services.insert(ServiceType::GoogleDrive, gd_auth_service);
    auth_services.insert(ServiceType::Dropbox, db_auth_service);
    auth_services.insert(ServiceType::Box, box_auth_service);
    auth_services.insert(ServiceType::PCloud, pcloud_auth_service);
    let auth_services = Arc::new(auth_services);

    // Try to restore sessions
    // 各サービスの AuthService はレジストリから ServiceType で引く。
    // Microsoft Business 認証が復元できた場合は SharePoint と OneDrive Business の両方を有効化
    // する（1 認証インスタンスから 2 つの FS を生成する非対称性のため、ここはループ化しない）。
    let mut sharepoint_fs = None;
    let mut onedrive_business_fs = None;
    if let Some(ms_business_auth) = auth_services.get(ServiceType::SharePoint)
        && let Ok(true) = ms_business_auth.try_restore_session()
    {
        log::info!(
            "Microsoft Business (SharePoint + OneDrive for Business) authentication session restored"
        );
        sharepoint_fs = Some(Arc::new(
            nextfiler::infrastructure::sharepoint_filesystem::SharePointFileSystem::new(
                ms_business_auth.clone(),
            ),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
        onedrive_business_fs = Some(Arc::new(
            nextfiler::infrastructure::onedrive_filesystem::OneDriveFileSystem::new(
                ms_business_auth,
                nextfiler::infrastructure::onedrive_filesystem::OneDriveType::Business,
            ),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let mut onedrive_personal_fs = None;
    if let Some(odp_auth) = auth_services.get(ServiceType::OneDrivePersonal)
        && let Ok(true) = odp_auth.try_restore_session()
    {
        log::info!("OneDrive Personal authentication session restored");
        onedrive_personal_fs = Some(Arc::new(
            nextfiler::infrastructure::onedrive_filesystem::OneDriveFileSystem::new(
                odp_auth,
                nextfiler::infrastructure::onedrive_filesystem::OneDriveType::Personal,
            ),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    // Google ネイティブ形式の書き出し形式（#1885）。**FS より前に作る**——復元済みの FS も
    // ルーターの遅延生成も設定ダイアログも、この 1 つのセルを共有して初めて同じ選択を見る。
    let google_export_formats =
        nextfiler::domain::google_export::ExportFormatCell::new(config.google_export_formats());

    let mut google_drive_fs = None;
    if let Some(gd_auth) = auth_services.get(ServiceType::GoogleDrive)
        && let Ok(true) = gd_auth.try_restore_session()
    {
        log::info!("Google Drive authentication session restored");
        google_drive_fs = Some(Arc::new(
            nextfiler::infrastructure::google_drive_filesystem::google_drive_filesystem(
                gd_auth,
                google_export_formats.clone(),
            ),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let mut dropbox_fs = None;
    if let Some(db_auth) = auth_services.get(ServiceType::Dropbox)
        && let Ok(true) = db_auth.try_restore_session()
    {
        log::info!("Dropbox authentication session restored");
        dropbox_fs = Some(Arc::new(
            nextfiler::infrastructure::dropbox_filesystem::DropboxFileSystem::new(db_auth),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let mut box_fs = None;
    if let Some(box_auth) = auth_services.get(ServiceType::Box)
        && let Ok(true) = box_auth.try_restore_session()
    {
        log::info!("Box authentication session restored");
        box_fs = Some(Arc::new(
            nextfiler::infrastructure::box_filesystem::BoxFileSystem::new(box_auth),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    let mut pcloud_fs = None;
    if let Some(pcloud_auth) = auth_services.get(ServiceType::PCloud)
        && let Ok(true) = pcloud_auth.try_restore_session()
    {
        log::info!("pCloud authentication session restored");
        pcloud_fs = Some(Arc::new(
            nextfiler::infrastructure::pcloud_filesystem::PCloudFileSystem::new(pcloud_auth),
        ) as Arc<dyn nextfiler::domain::FileSystem>);
    }

    // 履歴と登録フォルダーはプロセスで 1 回だけ config から復元する（窓ごとに読み直すと、
    // 2 枚目の窓を建てたときに 1 枚目が積んだ履歴を config の古い値で上書きする）。
    if let Some(history_config) = &config.history {
        history_manager.load_state(history_config).ok();
    }
    if let Some(folders) = &config.registered_folders {
        registered_folder_manager.load_state(folders);
    }

    // プロセス単位の共有サービス群（#798）。全窓がこの 1 つを持つ。
    use nextfiler::presentation::windows::shared_services::{CloudSeeds, SharedServices};
    let shared = Arc::new(SharedServices::new(
        &config,
        fs,
        shell_fs,
        history_manager,
        registered_folder_manager,
        config_store,
        factory,
        providers,
        archive_encoding,
        archive_password,
        auth_services,
        google_export_formats,
        CloudSeeds {
            sharepoint: sharepoint_fs,
            onedrive_business: onedrive_business_fs,
            onedrive_personal: onedrive_personal_fs,
            google_drive: google_drive_fs,
            dropbox: dropbox_fs,
            box_storage: box_fs,
            pcloud: pcloud_fs,
        },
    ));

    // UI スレッドの初期化（OLE / GDI+）。窓より長く生かす——`Drop` が全窓の後に走るよう、
    // 窓のハンドルより前に宣言する（#798）。
    let _ui_thread = nextfiler::presentation::windows::ui_thread::init();

    // 常駐運用（#1441）のホスト窓。トレイアイコン・グローバルホットキーの受け口で、窓より
    // 長く（`ResidentGuard` の `Drop` で片付ける）、UI スレッドより短く生きる（宣言順）。
    let _resident = nextfiler::presentation::windows::resident::init(shared.clone());

    // 常駐運用（#1441）の設定を OS へ反映する。ホスト窓は上で建ててあるので、トレイアイコンと
    // ホットキーの登録はここで済む（主窓には依存しない）。**最初の窓を建てる前**に行うのは、
    // `--tray` 起動（#2191）が「隠したまま建てるか」を config の `tray = true` ではなく
    // **アイコンが実際に出たか**で決めるため——サインイン直後にタスクバーが無く `NIM_ADD` が
    // 失敗したとき、config で隠すと戻す手段の無い窓を作る（#1441 の格納と同じ規則）。
    // 失敗（他アプリが同じホットキーを握っている・config の手書き値が検証を通らない・アイコンを
    // 出せない）は窓が建った後にトーストへ積む（下）——ログだけでは「書いたのに効かない」が
    // 毎回の起動で黙って続く。
    let resident_failures = nextfiler::presentation::windows::resident::apply(&config);

    // `--new-window <paths>` で未起動から起動したなら、そのパス群を**最初の 1 枚**に使う
    // （#798 レビュー）。既定の窓を建ててから `NewWindow` を投函すると 2 枚開く。
    // 書庫の解釈（`C:\a.zip` を中へ入る場所として読む）は `WindowState::with_shared` が
    // ルーターを組んでから行うので、ここでは書庫を見ない述語で `VirtualPath` にするだけ。
    let (first_window_paths, startup_command) =
        single_instance::consume_new_window_for_first_instance(startup_command);

    // `--tray`（#2191）で隠したまま建てるか。アイコンの実在（上）に加えて、最初の窓に開く
    // 場所が指定されていないことも条件——`--tray -n C:\foo` はタブ列へ消費されて IPC の
    // 前面化を通らないので、隠すと開けと言われた場所を持った窓が出てこない。
    let start_hidden = single_instance::first_window_starts_hidden(
        launch_switches,
        nextfiler::presentation::windows::resident::tray_enabled(),
        first_window_paths.is_some(),
    );
    if launch_switches.tray && !start_hidden {
        if config.tray_enabled() && first_window_paths.is_none() {
            // 望んだのに出せなかった（`TrayIconFailed` がトーストにもなる）。
            log::warn!("--tray requested but the tray icon is not shown; starting visible");
        } else {
            // 格納無効のままスタートアップ登録している／開く場所が添えられている。正当な形。
            log::info!("--tray requested but not applicable; starting visible");
        }
    }

    let first_open = match first_window_paths {
        Some(paths) => nextfiler::presentation::windows::window_state::WindowOpen::Tabs(
            nextfiler::presentation::windows::window_state::startup_tabs::StartupTabs {
                tabs: paths
                    .iter()
                    .map(|p| {
                        nextfiler::presentation::windows::window_state::startup_tabs::StartupTab::unlocked(
                            single_instance::virtual_path_from_arg(p, |_| false),
                        )
                    })
                    .collect(),
                active_index: 0,
            },
        ),
        None => nextfiler::presentation::windows::window_state::WindowOpen::Startup,
    };
    let window = MainWindow::new(
        infrastructure::i18n::APP_NAME,
        shared,
        first_open,
        nextfiler::presentation::windows::main_window::Placement::FromConfig { start_hidden },
    )?;

    // IPC 受信スレッドを起動する（背景）。受信コマンドは AppMessage 経由で UI スレッドへ渡す。
    // token refresh と同じく HWND は isize 化してスレッドを跨ぐ。ハンドルはプロセス終了まで生きる。
    // フォールバック起動（ipc_server が None）ではサーバーを持たないためスレッドは起動しない。
    use nextfiler::presentation::windows::main_window::app_message::{
        AppMessage, post_app_message,
    };

    // 設定が丸ごと既定へ落ちていたことを知らせる（#1290）。トーストを出す `ToastManager` は
    // `MainWindow::new` の中で初期化済みなので、メッセージループ開始前に積んでよい。
    if let Some(failure) = config_load_failure {
        post_app_message(
            window.handle,
            AppMessage::ConfigLoadFailed {
                failure,
                backup_dir: config_backup_dir,
            },
        );
    }

    // 宛先は配送のたびに台帳から引く（#798）——最後にアクティブだった窓。起動時の HWND を
    // 握ったままにすると、その窓を閉じた後の要求が壊れた HWND へ投函されて消える。
    if let Some(ipc_server) = ipc_server {
        std::thread::spawn(move || {
            ipc_server.serve(|cmd| {
                match nextfiler::presentation::windows::window_registry::most_recent() {
                    Some(hwnd) => {
                        post_app_message(hwnd, AppMessage::IpcCommand(cmd));
                    }
                    None => log::warn!("IPC command dropped: no window is open ({cmd:?})"),
                }
            });
        });
    }

    // 更新チェック本体（#803）。HTTP を UI スレッドで叩かないよう背景スレッドで実行し、
    // 新版が見つかったときだけ `UpdateAvailable` を投函する（トーストでリリースページへ誘導）。
    // 失敗（オフライン・レート制限・未リリース）はサービス側でログに落として黙って終わる。
    if update_check_due {
        let hwnd_val = window.handle.0 as isize;
        std::thread::spawn(move || {
            use nextfiler::application::update_check_service;
            use nextfiler::infrastructure::github_release_source::GitHubReleaseSource;
            let source = GitHubReleaseSource::new();
            if let Some(release) =
                update_check_service::check_for_update(&source, env!("CARGO_PKG_VERSION"))
            {
                let hwnd = windows::Win32::Foundation::HWND(hwnd_val as *mut std::ffi::c_void);
                post_app_message(hwnd, AppMessage::UpdateAvailable(release));
            }
        });
    }

    // 差分ツールへ渡すために取得した一時ファイル（#1382）のうち、古いセッションを消す。
    // 差分ツールがいつ閉じたかは分からないので、比較の直後ではなくここで掃除する。
    // 件数が多いと削除に時間がかかりうるので、起動を待たせないよう背景スレッドで行う。
    std::thread::spawn(|| {
        use nextfiler::infrastructure::diff_temp;
        let removed = diff_temp::sweep_stale(
            &diff_temp::root(),
            std::time::SystemTime::now(),
            diff_temp::STALE_AFTER,
        );
        if removed > 0 {
            log::info!("差分ツールの古い一時ファイルを {removed} 件のセッション分消した");
        }
        // リモート編集（#1458）の一時コピー。セッションの終わりに消すが、書き戻していない
        // 編集が残っていたものは残してある（利用者の編集がそこにしか無い）。差分用より長く
        // 待ってから消す。編集中のセッションはプロセスごとに作り直すので、起動直後のここには
        // まだ無い。
        let removed = diff_temp::sweep_stale(
            &diff_temp::edit_root(),
            std::time::SystemTime::now(),
            diff_temp::EDIT_STALE_AFTER,
        );
        if removed > 0 {
            log::info!("リモート編集の古い一時コピーを {removed} 件のセッション分消した");
        }
        let removed = diff_temp::sweep_stale(
            &diff_temp::open_root(),
            std::time::SystemTime::now(),
            diff_temp::OPEN_STALE_AFTER,
        );
        if removed > 0 {
            log::info!("開いたファイルの古い一時コピーを {removed} 件のセッション分消した");
        }
    });

    // 常駐運用（#1441）の反映（上、窓を建てる前）で失敗した項目を `ConfigLoadFailed` と同じく
    // ループ開始前に積んでトーストにする。
    if !resident_failures.is_empty() {
        for failure in &resident_failures {
            log::warn!("[resident] startup apply failed: {failure:?}");
        }
        post_app_message(
            window.handle,
            AppMessage::ResidentApplyFailed(resident_failures),
        );
    }

    // 第 1 インスタンス自身の起動引数を適用する。メッセージループ開始後に処理されるよう
    // キューへ積む（ApplyTheme と同じ流儀）。引数なし（Activate）は初回起動なので何もしない。
    if !matches!(startup_command, single_instance::IpcCommand::Activate) {
        post_app_message(window.handle, AppMessage::IpcCommand(startup_command));
    }

    nextfiler::presentation::windows::ui_thread::run_message_loop();

    // 永続操作ログ（#1449）の待ち行列を書き切る。書き込みスレッドは切り離してあり、ここで
    // 待たないと閉じる直前に終わった操作の記録がプロセスの終了とともに消える。全窓は閉じた
    // 後なので、待っても応答の止まる窓は無い。
    nextfiler::infrastructure::operation_log_repository::OperationLogWriter::global().flush();

    Ok(())
}
