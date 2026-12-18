// A GUI-subsystem binary, in every profile (#2998): a console-subsystem exe gets an empty console
// window from Windows whenever it is started outside a terminal (Explorer, a shortcut, the context
// menu, a second-instance forward). Log lines and panics still reach a parent that hands over its
// standard handles (`cargo run`, the `run-nextfiler` driver); otherwise they are in
// `logs\nextfiler.log` (`logging::install_panic_hook`). `tests/gui_subsystem_test.rs` reads the
// built exe.
#![windows_subsystem = "windows"]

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

/// Builds an `AuthService` from the 3-piece set of `OAuthTokenProvider` + `DpapiTokenStorage` +
/// `AuthConfig`. The construction steps common to every cloud authentication (6 of them) are
/// gathered in one place (the assembly of `AuthConfig` and the secret migration of GD/Box are
/// specific to each service, so they stay on the caller's side).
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

/// Tells the user why this launch stops: another primary of the same executable folder runs on a
/// different per-user data folder (#3418). There is no window yet, so a modal `MessageBox`, after
/// i18n initialization like [`show_forward_error`].
fn show_exe_folder_in_use() {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::HSTRING;
    let message = nextfiler::fl!("exe-folder-in-use-message");
    // SAFETY: Valid NUL-terminated wide strings are passed. Application-modal, without an hwnd.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(message),
            &HSTRING::from(infrastructure::i18n::APP_NAME),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Makes visible to the user that forwarding the request to the existing instance failed (#487
/// P2 re-review). The second instance has no window, so it notifies with a modal `MessageBox`.
/// Call it after i18n initialization (the call site has already initialized i18n before the
/// single-instance decision).
fn show_forward_error() {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::HSTRING;
    let title = nextfiler::fl!("ipc-forward-failed-title");
    let message = nextfiler::fl!("ipc-forward-failed-message");
    // SAFETY: Valid NUL-terminated wide strings are passed. Application-modal, without an hwnd.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(message),
            &HSTRING::from(title),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Reports that the log could not be opened (#2998). There is no log to write it to, and under the
/// GUI subsystem stderr reaches a terminal only when the app was started from one, so the line
/// also goes to the debugger output (`OutputDebugStringW`, readable with a debugger or DebugView).
fn report_logging_disabled(reason: &str) {
    report_without_window(&format!("logging is disabled: {reason}"));
}

/// Writes a line where it can be read before any window exists: stderr (a terminal, when started
/// from one) and the debugger output.
fn report_without_window(line: &str) {
    use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
    use windows::core::HSTRING;
    eprintln!("{line}");
    // SAFETY: a valid NUL-terminated wide string that lives during the call.
    unsafe { OutputDebugStringW(&HSTRING::from(format!("nextfiler: {line}\n"))) };
}

/// How long the exit waits for the sign-out clears still running (#3181). Every window is closed
/// by then, so nothing visible waits; long enough for a clear behind another instance's file
/// write, short enough that an instance suspended holding the storage does not hold the exit.
const SIGN_OUT_CLEAR_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // First, before the runtime spawns its threads and before anything can load a DLL by name
    // (#3216). The result is logged in `run`, once the logger exists.
    let dll_search = infrastructure::dll_search::restrict_to_system32();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(dll_search))
}

async fn run(dll_search: windows::core::Result<()>) -> Result<(), Box<dyn std::error::Error>> {
    // A log that cannot be opened (a read-only folder) must not stop the app: before #1398 this
    // returned the error and the process exited before showing a window.
    if let Err(e) = logging::init() {
        report_logging_disabled(&e.to_string());
    }
    // After `init`, so that a panic is written to the log file (#2998).
    logging::install_panic_hook();
    if let Err(e) = dll_search {
        log::warn!("could not restrict the DLL search to System32: {e}");
    }

    // The per-user data folder (sign-ins, connections, trusted keys) is decided before anything
    // can read it — the settings migration, the single-instance pipe and every store (#3418). An
    // override that cannot be used stops the launch: falling back to the user's folder would put
    // a launch meant to be isolated on the user's real sign-ins. Only developers set the variable,
    // and i18n is not up yet, so the reason goes to the log, stderr and the debugger output.
    match infrastructure::app_paths::init_user_data_dir() {
        Ok(dir) => match dir.instance_id() {
            None => log::info!("Per-user data folder: {}", dir.path().display()),
            Some(id) => log::warn!(
                "Per-user data folder overridden by {}: {} (instance id {id})",
                infrastructure::app_paths::USER_DATA_DIR_ENV,
                dir.path().display()
            ),
        },
        Err(e) => {
            log::error!("Not starting: {e}");
            report_without_window(&format!("not starting: {e}"));
            return Err(e.into());
        }
    }

    // Initialize the settings and i18n first. To show an i18n-ized error dialog when forwarding
    // fails in a single instance, this is done before the single-instance decision (#487 P2).
    // `app_paths` is the single source for where the settings and tags live (#1317). If the
    // convention "next to the executable" were written out file by file, a mismatch would arise
    // where only one of them reads a different location.
    let config_path = infrastructure::app_paths::config_file();
    let config_repo = ConfigRepository::new(&config_path);
    // Only the load at startup also receives the failure (#1290). That the whole settings fell
    // back to the defaults does not reach the user through a single warn log line, and "I wrote
    // it but it has no effect" could not be told apart from an implementation bug.
    // Setting aside the original rewrites a file, so it is not done until the single-instance
    // decision is finished (see below).
    let (mut config, config_load_failure) = config_repo.load_reporting();
    // The layout difference of the default key bindings (#1529). If it is not yet settled, the
    // actual layout is detected and filled in, and from then on the saved value is followed (it is
    // not rewritten even if the keyboard is swapped). It must be filled in before the binding
    // table is settled, but saving rewrites a file, so it is done after the single-instance
    // decision and the setting aside of the original — at the same place as
    // `zip_filename_encoding` below (#1290).
    let keyboard_layout_detected = infrastructure::keyboard_layout::fill_if_missing(&mut config);
    // Reflect the customization of key bindings (#41). The effective binding table is settled by
    // overlaying the `[keybindings]` of the config on the default table (an invalid entry warns
    // and falls back).
    nextfiler::presentation::keyboard::binding::init_from_config(&config);
    // Reflect natural-order sorting (#1357). The models of the list and the tree read this flag
    // at construction to make the collation key of a name, so it must be settled before the first
    // model is made.
    nextfiler::application::name_sort::set_natural_sort_enabled(config.natural_sort_enabled());
    // Reflect the always-on auto-fit (#1829). The list view is not handed this flag at creation
    // but reads it every time it re-fits, so it is enough that it is settled before the first
    // folder opens.
    nextfiler::presentation::itemviews::item_list_view::set_auto_fit_columns_enabled(
        config.auto_fit_columns_enabled(),
    );
    // Reflect the automatic hiding of columns (#1422). The view reads this flag every time it
    // re-measures the width.
    nextfiler::presentation::itemviews::item_list_view::set_auto_hide_columns_enabled(
        config.auto_hide_columns_enabled(),
    );
    infrastructure::i18n::init(config.language.clone())?;

    // Single-instance decision + external-integration IPC (#487).
    // The startup arguments (folders/files) are classified into an IpcCommand, and whether this is
    // the first instance is decided with a named pipe. If there is an existing instance, the
    // command is sent to it and this process exits without starting.
    use nextfiler::infrastructure::single_instance;
    let ipc_pipe_name = single_instance::pipe_name();
    // The classification of argv uses a reachability probe, so the budget is set at this point,
    // right after the config is read (#1376).
    infrastructure::network_reachability::set_timeout_ms(config.network_reachability_timeout_ms());
    // `unreachable_hosts` are the hosts this process already found unreachable while classifying;
    // a forwarding Secondary hands them over, and a process that starts records them again right
    // before `MainWindow::new` (below).
    let (startup_command, launch_switches, unreachable_hosts) =
        single_instance::command_from_args();
    // A launch with only `--tray` (the automatic launch at sign-in) has nothing to forward — it
    // does not pull an already running window to the front (#2191).
    let forwarded = single_instance::command_to_forward(startup_command.clone(), launch_switches);
    let launch = single_instance::settle(
        ipc_pipe_name.as_deref(),
        forwarded.as_ref(),
        &unreachable_hosts,
    );
    let ipc_server: Option<single_instance::PipeServer> = match launch {
        single_instance::Launch::Start(Some(server)) => {
            log::info!("This is the primary NextFiler instance");
            Some(server)
        }
        single_instance::Launch::Start(None) => {
            log::warn!("No instance of this user is confirmed; starting standalone");
            None
        }
        single_instance::Launch::Exit => {
            if forwarded.is_some() {
                log::info!("Forwarded command to existing instance; exiting");
            } else {
                log::info!("Tray launch while an instance is running; exiting");
            }
            return Ok(());
        }
        single_instance::Launch::ExitWithError(e) => {
            log::error!("Failed to forward to existing instance: {e}");
            show_forward_error();
            return Ok(());
        }
    };
    // One primary per executable folder (#3418). A launch on another per-user data folder does not
    // forward (its pipe name differs), but the files next to the executable are shared, and two
    // primaries would save their `config.toml` and tags over each other. Taken here, before the
    // first write next to the executable (the set-aside of an unreadable config below). Held until
    // the process exits.
    let _exe_folder_lock = match single_instance::claim_exe_folder() {
        single_instance::ExeFolderClaim::Held(lock) => Some(lock),
        single_instance::ExeFolderClaim::Unavailable => None,
        single_instance::ExeFolderClaim::Taken => {
            // Let go of this data folder's pipe first: while the dialog is open, a valid launch on
            // the same data folder from another executable folder would otherwise connect to it,
            // hand over its command and exit, and the command would be lost (no receive loop runs
            // here).
            drop(ipc_server);
            log::error!(
                "Not starting: another NextFiler of this executable folder runs on a different \
                 per-user data folder ({})",
                infrastructure::app_paths::user_data_dir().display()
            );
            show_exe_folder_in_use();
            return Ok(());
        }
    };
    // If the settings could not be read, set the original aside before a later save overwrites it
    // (#1290). The config that fell back to the defaults is written back in the middle of this
    // startup (for example, the initialization of `zip_filename_encoding`), so by the time the
    // notification appears, the original is gone from the file too.
    //
    // Place this **after the single-instance decision**. Setting aside is an operation that
    // rewrites a file, and if it were done before the decision, all the processes launched at the
    // same time would write to the same `.invalid`. If a later process copied after an earlier
    // process saved the defaults, it would overwrite the original, which was supposed to be
    // preserved, with the default values, and only then find out it is Secondary and exit (the
    // load itself has to come first for i18n). Secondary never reaches here (it has already
    // returned above), and setting aside is done only by Primary / a standalone launch.
    let config_backup_dir = config_repo
        .preserve_if_unreadable(config_load_failure)
        .and_then(|backup| {
            backup
                .parent()
                // If the parent of the set-aside destination is not UTF-8, no click target is
                // given (only the route from the toast is lost; the setting aside itself is
                // done). For a relative path `parent()` is an empty string, and passing it would
                // only make `ShellExecuteW` fail, so it is dropped in the same way.
                .and_then(|dir| dir.to_str())
                .filter(|dir| !dir.is_empty())
                .map(|dir| dir.to_string())
        });

    // The crypto provider for TLS (aws-lc-rs) is registered as the process default at startup
    // (with more than one provider compiled in, creating a Client before registration panics).
    infrastructure::http_client::ensure_crypto_provider();

    // Settle the initial code page for decoding ZIP file names.
    // On the first launch the system's ANSI code page (`GetACP()`) is obtained and saved as a
    // setting. From then on the saved value is used, so it does not implicitly depend on the
    // viewer's OS locale.
    let mut first_run_values_filled = keyboard_layout_detected;
    if config.zip_filename_encoding.is_none() {
        let acp = unsafe { windows::Win32::Globalization::GetACP() };
        config.zip_filename_encoding = Some(acp);
        first_run_values_filled = true;
    }
    // Save together the values decided on the first run (`keyboard_layout` #1529 /
    // `zip_filename_encoding`).
    if first_run_values_filled && let Err(e) = config_repo.save(&config) {
        log::warn!(
            "Failed to persist initial keyboard_layout ({:?}) / zip_filename_encoding ({:?}) to config: {:?}",
            config.keyboard_layout,
            config.zip_filename_encoding,
            e
        );
    }

    // Dark mode support: set the mode of the whole app with the undocumented API of uxtheme.dll
    // (Win10 1903+ / Win11. Does nothing in an environment where the API does not exist)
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

    // It always becomes `Some(_)` through the initialization on the first launch, but as a
    // safeguard it falls back to UTF-8. This one value is handed to **both the browsing side
    // (`ZipArchiveProvider`) and the extraction side (`LocalFileSystem`)**. If it were handed to
    // only one of them, the name in the listing and the extracted file name of the same archive
    // would disagree (#1283).
    //
    // Since the per-archive override (#1502) came in, what is handed out is not "one value" but
    // **one resolver**. Only one `ArchiveEncoding`, which holds the overrides, is made here, and
    // the same `Arc` is passed to the three parties: the browsing side, the extraction side, and
    // the UI that specifies it.
    let zip_code_page = config
        .zip_filename_encoding
        .unwrap_or(nextfiler::infrastructure::code_page::CP_UTF8);
    let archive_encoding =
        Arc::new(nextfiler::application::archive_encoding::ArchiveEncoding::new(zip_code_page));

    // The keys of encrypted archives are handed out in the same way (#1397). The browsing-side
    // provider and the extraction job look at the same store, so with a key entered once for
    // extraction, the listing and the preview can be read as they are.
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

    // The provider and the factory are assembled **from the same store** (#1972). Passing a
    // different `Arc` would still compile, so the place of assembly is made one and the tests go
    // through the same function.
    let (providers, factory) = nextfiler::infrastructure::archive_wiring::archive_wiring(
        archive_encoding.clone(),
        archive_password.clone(),
    );

    let config_store = Arc::new(config_repo);

    // Initialize Microsoft Business Authentication (common to SharePoint + OneDrive for Business)
    // Both services can authenticate with the same Azure AD tenant, so a single AuthService is
    // shared
    let ms_business_config =
        nextfiler::domain::auth::AuthConfig::from_microsoft_business_config(&config.sharepoint);
    let ms_business_auth_service =
        make_auth_service(STORAGE_KEY_MICROSOFT_BUSINESS, ms_business_config);

    // Initialize OneDrive Personal Authentication (MSA has a different tenant and scope, so it is
    // independent)
    let odp_auth_config =
        nextfiler::domain::auth::AuthConfig::from_onedrive_personal_config(&config.onedrive);
    let odp_auth_service = make_auth_service(STORAGE_KEY_ONEDRIVE_PERSONAL, odp_auth_config);

    // Initialize Google Drive Authentication (Bring-your-own credentials)
    // client_id is resolved from config.toml, and client_secret from the DPAPI store.
    // If a plaintext secret remains in config.toml, it is migrated to DPAPI and removed from the
    // toml only once DPAPI holds a value (#3107: on a failed move it stays and is retried).
    let gd_client_id = config
        .google_drive
        .as_ref()
        .and_then(|c| c.client_id.clone());
    let gd_legacy_secret = config
        .google_drive
        .as_ref()
        .and_then(|c| c.client_secret.clone());
    let gd_resolution =
        nextfiler::infrastructure::auth::dpapi_secret_store::resolve_or_migrate_google_drive_secret(
            gd_legacy_secret.as_deref(),
        );
    let gd_client_secret = gd_resolution.secret;
    if gd_resolution.strip_legacy {
        // DPAPI holds a value: drop the plain text so the next save removes it from the toml.
        // When strip_legacy is false it stays, so a failed move never loses the secret.
        if let Some(gd) = config.google_drive.as_mut() {
            gd.client_secret = None;
        }
        if let Err(e) = config_store.save(&config) {
            log::warn!("Failed to persist Google Drive client_secret migration: {e:?}");
        } else {
            log::info!("Removed Google Drive client_secret from config.toml (DPAPI holds a value)");
        }
    }
    let gd_auth_config =
        nextfiler::domain::auth::AuthConfig::for_google_drive(gd_client_id, gd_client_secret);
    let gd_auth_service = make_auth_service(STORAGE_KEY_GOOGLE_DRIVE, gd_auth_config);

    // Initialize Dropbox Authentication
    let db_auth_config = nextfiler::domain::auth::AuthConfig::from_dropbox_config(&config.dropbox);
    let db_auth_service = make_auth_service(STORAGE_KEY_DROPBOX, db_auth_config);

    // Initialize Box Authentication (Bring-your-own credentials)
    // As with Google Drive, client_id is resolved from config.toml and client_secret from the
    // DPAPI store. If a plaintext secret remains in config.toml, it is migrated to DPAPI and
    // removed from the toml only once DPAPI holds a value (#3107).
    let box_client_id = config
        .box_storage
        .as_ref()
        .and_then(|c| c.client_id.clone());
    let box_legacy_secret = config
        .box_storage
        .as_ref()
        .and_then(|c| c.client_secret.clone());
    let box_resolution =
        nextfiler::infrastructure::auth::dpapi_secret_store::resolve_or_migrate_box_secret(
            box_legacy_secret.as_deref(),
        );
    let box_client_secret = box_resolution.secret;
    if box_resolution.strip_legacy {
        // DPAPI holds a value: drop the plain text so the next save removes it from the toml.
        // When strip_legacy is false it stays, so a failed move never loses the secret.
        if let Some(b) = config.box_storage.as_mut() {
            b.client_secret = None;
        }
        if let Err(e) = config_store.save(&config) {
            log::warn!("Failed to persist Box client_secret migration: {e:?}");
        } else {
            log::info!("Removed Box client_secret from config.toml (DPAPI holds a value)");
        }
    }
    // Decide whether to do the startup update check (#803) this time. It can be disabled in the
    // config, and it does not query again for 24 hours after the last one. The actual query is
    // done on a background thread after the window is created, but the decision and the saving of
    // the "time of the attempt" are finished before `MainWindow` does `config_store.load()` (if
    // saved later, it would disagree with the config the window side read, and be erased by the
    // next save).
    //
    // The time is recorded at the moment of "attempting", not by whether the query succeeded or
    // not. This is so that it does not retry on every launch when it failed because of being
    // offline or rate limiting.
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

    // pCloud (#2534). It works with an embedded client_id and the token flow, so no setting is
    // needed.
    let pcloud_auth_service = make_auth_service(
        STORAGE_KEY_PCLOUD,
        nextfiler::domain::auth::AuthConfig::for_pcloud(),
    );

    // Bundle the AuthService of every service into the ServiceType registry. From here on, the
    // constructors of each layer share this one registry (formerly: 6 AuthService arguments were
    // passed along like a bucket brigade through all layers). SharePoint and OneDrive for Business
    // register the same instance under 2 keys.
    let mut auth_services = AuthServices::new();
    auth_services.insert(ServiceType::SharePoint, ms_business_auth_service.clone());
    auth_services.insert(ServiceType::OneDriveBusiness, ms_business_auth_service);
    auth_services.insert(ServiceType::OneDrivePersonal, odp_auth_service);
    auth_services.insert(ServiceType::GoogleDrive, gd_auth_service);
    auth_services.insert(ServiceType::Dropbox, db_auth_service);
    auth_services.insert(ServiceType::Box, box_auth_service);
    auth_services.insert(ServiceType::PCloud, pcloud_auth_service);
    let auth_services = Arc::new(auth_services);
    // Kept for the exit, which waits for the sign-out clears still running (#3181).
    let exit_auth_services = Arc::clone(&auth_services);
    // A session dropped by an on-demand token refresh (inside a file system, on a worker thread)
    // reaches the windows like a failed background refresh does (#3151).
    nextfiler::presentation::windows::main_window::app_messages::register_session_lost_listeners(
        &auth_services,
    );

    // Try to restore sessions
    // The AuthService of each service is looked up from the registry by ServiceType.
    // If the Microsoft Business authentication can be restored, both SharePoint and OneDrive
    // Business are enabled (because of the asymmetry of making 2 file systems from 1 authentication
    // instance, this is not turned into a loop).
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

    // The export formats of Google native formats (#1885). **Make it before the FS** — the
    // restored FS, the lazy creation of the router, and the settings dialog see the same choice
    // only when they share this one cell.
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

    // The history and the bookmarks are restored from the config only once per process (if each
    // window re-read them, building a second window would overwrite the history the first window
    // accumulated with the old values of the config).
    if let Some(history_config) = &config.history {
        history_manager.load_state(history_config).ok();
    }
    if let Some(folders) = &config.registered_folders {
        registered_folder_manager.load_state(folders);
    }

    // The per-process group of shared services (#798). All windows hold this one.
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

    // Initialize the UI thread (OLE / GDI+). Keep it alive longer than the windows — declare it
    // before the window handles so that `Drop` runs after all windows (#798).
    let _ui_thread = nextfiler::presentation::windows::ui_thread::init();

    // The host window of resident operation (#1441). It is the receiver of the tray icon and the
    // global hotkey, and lives longer than the windows (cleaned up by the `Drop` of
    // `ResidentGuard`) and shorter than the UI thread (declaration order).
    let _resident = nextfiler::presentation::windows::resident::init(shared.clone());

    // Reflect the settings of resident operation (#1441) to the OS. The host window has been built
    // above, so the registration of the tray icon and the hotkey can be finished here (it does not
    // depend on the main window). It is done **before the first window is built** because the
    // `--tray` launch (#2191) decides "whether to build it hidden" not by `tray = true` in the
    // config but by **whether the icon actually appeared** — when there is no taskbar right after
    // sign-in and `NIM_ADD` fails, hiding by the config would create a window with no means of
    // bringing it back (the same rule as storing in the tray (#1441)). Failures (another app holds
    // the same hotkey, a hand-written value in the config does not pass validation, the icon cannot
    // be shown) are queued to a toast after the window is built (below) — with a log alone, "I
    // wrote it but it has no effect" would silently continue on every launch.
    let resident_failures = nextfiler::presentation::windows::resident::apply(&config);

    // If it was launched from not-running by `--new-window <paths>`, those paths are used for **the
    // first window** (#798 review). Posting `NewWindow` after building the default window would
    // open 2 windows. The interpretation of archives (reading `C:\a.zip` as a place to enter) is
    // done by `WindowState::with_shared` after it assembles the router, so here the paths are
    // only turned into `VirtualPath` with a predicate that does not look at archives.
    let (first_window_paths, startup_command) =
        single_instance::consume_new_window_for_first_instance(startup_command);

    // Whether to build it hidden for `--tray` (#2191). In addition to the icon actually existing
    // (above), it is also a condition that no location to open in the first window is specified —
    // `--tray -n C:\foo` is consumed into the tab row and does not go through the IPC bring-to-
    // front, so if hidden, the window holding the location it was told to open would not appear.
    let start_hidden = single_instance::first_window_starts_hidden(
        launch_switches,
        nextfiler::presentation::windows::resident::tray_enabled(),
        first_window_paths.is_some(),
    );
    if launch_switches.tray && !start_hidden {
        if config.tray_enabled() && first_window_paths.is_none() {
            // It was wanted but could not be shown (`TrayIconFailed` also becomes a toast).
            log::warn!("--tray requested but the tray icon is not shown; starting visible");
        } else {
            // Registered for startup while storing in the tray is disabled / a location to open is
            // attached. A legitimate form.
            log::info!("--tray requested but not applicable; starting visible");
        }
    }

    let first_open = match first_window_paths {
        Some(paths) => nextfiler::presentation::windows::window_state::WindowOpen::Tabs(
            nextfiler::presentation::windows::window_state::startup_tabs::StartupTabs {
                tabs: paths
                    .iter()
                    .map(|p| {
                        let vpath = single_instance::virtual_path_from_arg(p, |_| false);
                        let kind_unknown = single_instance::new_window_arg_kind_unknown(p, &vpath);
                        nextfiler::presentation::windows::window_state::startup_tabs::StartupTab::argument(
                            vpath,
                            kind_unknown,
                        )
                    })
                    .collect(),
                active_index: 0,
            },
        ),
        None => nextfiler::presentation::windows::window_state::WindowOpen::Startup,
    };
    // This process opens the window itself, and its archive check (#3171) asks the verdicts the
    // argv classification cached. They expire 10 seconds after their probe started, and much can
    // run in between: the probes go one after another (with several unreachable hosts the first
    // ones had expired), and the session restore above may wait for a token refresh (up to its
    // 60-second request limit). An expired verdict is probed again on the UI thread while the
    // window is being built, so the hosts are recorded again right here, the last step before the
    // window. A forwarding Secondary has returned above.
    for host in &unreachable_hosts {
        infrastructure::network_reachability::note_unreachable(host);
    }
    let window = MainWindow::new(
        &nextfiler::presentation::window_title::window_title(),
        shared,
        first_open,
        nextfiler::presentation::windows::main_window::Placement::FromConfig { start_hidden },
    )?;

    // Start the IPC receive thread (background). Received commands are handed to the UI thread via
    // AppMessage. As with the token refresh, the HWND is turned into isize to cross threads. The
    // handle lives until the process ends. In a fallback launch (ipc_server is None) there is no
    // server, so the thread is not started.
    use nextfiler::presentation::windows::main_window::app_message::{
        AppMessage, post_app_message,
    };

    // Report that the whole settings fell back to the defaults (#1290). The `ToastManager` that
    // shows the toast is already initialized inside `MainWindow::new`, so it may be queued before
    // the message loop starts.
    if let Some(failure) = config_load_failure {
        post_app_message(
            window.handle,
            AppMessage::ConfigLoadFailed {
                failure,
                backup_dir: config_backup_dir,
            },
        );
    }

    // The destination is looked up from the ledger at every delivery (#798) — the window that was
    // active last. If the HWND at startup were held on to, a request after that window is closed
    // would be posted to a broken HWND and vanish.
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

    // The update check itself (#803). It runs on a background thread so as not to hit HTTP on the
    // UI thread, and posts `UpdateAvailable` only when a new version is found (a toast guides to
    // the release page). A failure (offline, rate limiting, not yet released) is written to the
    // log on the service side and ends silently.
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

    // Delete the old sessions among the temporary files fetched to hand to the diff tool (#1382).
    // It is not known when the diff tool closed, so the cleanup is done here, not right after the
    // comparison. Deletion can take time when there are many, so it is done on a background thread
    // so as not to make startup wait.
    std::thread::spawn(|| {
        use nextfiler::infrastructure::diff_temp;
        let removed = diff_temp::sweep_stale(
            &diff_temp::root(),
            std::time::SystemTime::now(),
            diff_temp::STALE_AFTER,
        );
        if removed > 0 {
            log::info!("Deleted old diff tool temporary files of {removed} sessions");
        }
        // The temporary copies of remote editing (#1458). They are deleted at the end of the
        // session, but those that had edits not yet written back are kept (the user's edits exist
        // only there). They are deleted after waiting longer than the ones for diffs. The session
        // being edited is recreated per process, so it does not exist yet here, right after
        // startup.
        let removed = diff_temp::sweep_stale(
            &diff_temp::edit_root(),
            std::time::SystemTime::now(),
            diff_temp::EDIT_STALE_AFTER,
        );
        if removed > 0 {
            log::info!("Deleted old remote-edit temporary copies of {removed} sessions");
        }
        let removed = diff_temp::sweep_stale(
            &diff_temp::open_root(),
            std::time::SystemTime::now(),
            diff_temp::OPEN_STALE_AFTER,
        );
        if removed > 0 {
            log::info!("Deleted old temporary copies of opened files of {removed} sessions");
        }
    });

    // The items that failed in the reflection of resident operation (#1441) (above, before the
    // window is built) are queued before the loop starts, like `ConfigLoadFailed`, and become a
    // toast.
    if !resident_failures.is_empty() {
        for failure in &resident_failures {
            log::warn!("[resident] startup apply failed: {failure:?}");
        }
        post_app_message(
            window.handle,
            AppMessage::ResidentApplyFailed(resident_failures),
        );
    }

    // Apply the startup arguments of the first instance itself. They are queued so that they are
    // processed after the message loop starts (the same way as ApplyTheme). No arguments
    // (Activate) is the first launch, so nothing is done.
    if !matches!(startup_command, single_instance::IpcCommand::Activate) {
        post_app_message(window.handle, AppMessage::IpcCommand(startup_command));
    }

    nextfiler::presentation::windows::ui_thread::run_message_loop();

    // Write out the queue of the persistent operation log (#1449). The writer thread is detached,
    // and if we did not wait here, the record of an operation that ended just before closing would
    // vanish with the end of the process. All windows are already closed, so there is no window
    // whose responsiveness would stop by waiting.
    nextfiler::infrastructure::operation_log_repository::OperationLogWriter::global().flush();

    // Let a sign-out just before closing finish clearing the stored token (#3181). Normally it is
    // done within milliseconds; the deadline covers another instance holding the storage without
    // end, and then the signed-out session is recorded so the next startup does not restore it
    // (each service logs that itself).
    if !exit_auth_services.wait_for_sign_out_clears(SIGN_OUT_CLEAR_EXIT_WAIT) {
        log::warn!(
            "A sign-out had not cleared the stored token within {SIGN_OUT_CLEAR_EXIT_WAIT:?} of \
             the exit"
        );
    }

    Ok(())
}
